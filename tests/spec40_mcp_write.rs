#[path = "../src/mcp_write.rs"]
mod mcp_write;
use anyhow::Result;
use mcp_write::*;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(std::env::temp_dir().join(format!(
            "keel-write-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn ready() -> ReadinessSnapshot {
    ReadinessSnapshot {
        governor_state: "GREEN".into(),
        allow_background_spawns: true,
        control_paused: false,
        control_block_new: false,
        control_revoke_l3: false,
        reasons: vec![],
    }
}
fn context<'a>(
    f: &Fixture,
    state: &'a RefCell<ReadinessSnapshot>,
    calls: &'a Cell<usize>,
) -> WriteContext<'a> {
    WriteContext {
        state_dir: f.0.clone(),
        read_readiness: Box::new(|| Ok(state.borrow().clone())),
        list_actions: Box::new(|| {
            Ok(
                json!([{"action_id":"security.scan"},{"action_id":"network.sample"},{"action_id":"fleet.deploy_self"}]),
            )
        }),
        plan_action: Box::new(|_, _| {
            Ok(
                json!({"plan_id":"plan-1","confirm_label":"Run","expires_utc":"2099-01-01T00:00:00Z","preview":{}}),
            )
        }),
        confirm_action: Box::new(|_| {
            calls.set(calls.get() + 1);
            Ok(json!({"output":"private-label"}))
        }),
        redact: Box::new(|s| s.replace("private-label", "[redacted]")),
    }
}
#[test]
fn proposals_are_pending_deduplicated_and_decided_without_apply() -> Result<()> {
    let f = Fixture::new();
    let state = RefCell::new(ready());
    let calls = Cell::new(0);
    let ctx = context(&f, &state, &calls);
    assert_eq!(tool_definitions().len(), 5);
    assert!(handles("keel_action_plan"));
    assert!(!handles("shell"));
    for (name, args, approve) in [
        (
            "keel_propose_decision",
            json!({"category":"security","title":"Review","summary":"Evidence"}),
            true,
        ),
        (
            "keel_propose_method_update",
            json!({"kind":"skill_update","target":"sample","rationale":"Improve"}),
            false,
        ),
    ] {
        let proposal = dispatch(&ctx, name, &args)?;
        assert_eq!(proposal["auto_applied"], false);
        assert_eq!(proposal, dispatch(&ctx, name, &args)?);
        assert_eq!(list_pending_proposals(&f.0)?.len(), 1);
        let id = proposal["proposal_id"].as_str().unwrap();
        let receipt = decide_proposal(&f.0, id, approve)?;
        assert_eq!(receipt["auto_applied"], false);
        assert!(decide_proposal(&f.0, id, approve).is_err());
        assert!(list_pending_proposals(&f.0)?.is_empty());
    }
    for bad in ["../escape", "a/b", "a\\b", "bad\ntext", "sk-secret"] {
        assert!(
            dispatch(
                &ctx,
                "keel_propose_decision",
                &json!({"category":"method","title":bad,"summary":"ok"})
            )
            .is_err()
        );
    }
    assert!(decide_proposal(&f.0, "../bad", true).is_err());
    assert_eq!(calls.get(), 0);
    Ok(())
}
#[test]
fn pending_proposals_survive_more_than_128_resolved_records() -> Result<()> {
    let f = Fixture::new();
    let state = RefCell::new(ready());
    let calls = Cell::new(0);
    let ctx = context(&f, &state, &calls);
    for index in 0..129 {
        let proposal = dispatch(
            &ctx,
            "keel_propose_decision",
            &json!({"category":"security","title":format!("Review {index}"),"summary":"Evidence"}),
        )?;
        decide_proposal(
            &f.0,
            proposal["proposal_id"].as_str().unwrap(),
            index % 2 == 0,
        )?;
    }
    let pending = dispatch(
        &ctx,
        "keel_propose_decision",
        &json!({"category":"method","title":"Still open","summary":"Evidence"}),
    )?;
    let rows = list_pending_proposals(&f.0)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["proposal_id"], pending["proposal_id"]);
    let id = pending["proposal_id"].as_str().unwrap();
    assert_eq!(pending_proposal(&f.0, id)?, rows[0]);
    decide_proposal(&f.0, id, false)?;
    assert!(pending_proposal(&f.0, id).is_err());
    assert!(list_pending_proposals(&f.0)?.is_empty());
    Ok(())
}

#[test]
fn full_pending_queue_allows_retries_but_refuses_new_proposals() -> Result<()> {
    let f = Fixture::new();
    let state = RefCell::new(ready());
    let calls = Cell::new(0);
    let ctx = context(&f, &state, &calls);
    let submit = |index| {
        dispatch(
            &ctx,
            "keel_propose_decision",
            &json!({"category":"security","title":format!("Review {index}"),"summary":"Evidence"}),
        )
    };
    let first = submit(0)?;
    for index in 1..128 {
        submit(index)?;
    }
    assert_eq!(submit(0)?, first);
    assert!(submit(128).is_err());
    assert_eq!(list_pending_proposals(&f.0)?.len(), 128);
    decide_proposal(&f.0, first["proposal_id"].as_str().unwrap(), true)?;
    submit(128)?;
    assert_eq!(list_pending_proposals(&f.0)?.len(), 128);
    Ok(())
}

#[test]
fn catalog_and_grant_lifecycle() -> Result<()> {
    let f = Fixture::new();
    let state = RefCell::new(ready());
    let calls = Cell::new(0);
    let ctx = context(&f, &state, &calls);
    assert_eq!(
        dispatch(&ctx, "keel_action_catalog", &json!({}))?["actions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        dispatch(
            &ctx,
            "keel_action_plan",
            &json!({"action_id":"network.sample"})
        )
        .is_err()
    );
    let plan = dispatch(&ctx, "keel_action_plan", &json!({"action_id":"fleet.sync"}))?;
    assert_eq!(plan["dry_run"], true);
    assert_eq!(calls.get(), 0);
    assert_eq!(
        dispatch(
            &ctx,
            "keel_action_apply",
            &json!({"plan_id":"plan-1","apply":false})
        )?["applied"],
        false
    );
    assert!(
        dispatch(
            &ctx,
            "keel_action_apply",
            &json!({"plan_id":"plan-1","apply":true,"confirm_digest":"wrong"})
        )
        .is_err()
    );
    let receipt = dispatch(
        &ctx,
        "keel_action_apply",
        &json!({"plan_id":"plan-1","apply":true,"confirm_digest":plan["digest"]}),
    )?;
    assert_eq!(receipt["applied"], true);
    assert!(!receipt.to_string().contains("private-label"));
    assert!(
        dispatch(
            &ctx,
            "keel_action_apply",
            &json!({"plan_id":"plan-1","apply":true})
        )
        .is_err()
    );
    assert_eq!(calls.get(), 1);
    Ok(())
}
#[test]
fn readiness_refusals_preserve_grant_and_expiry_refuses() -> Result<()> {
    let f = Fixture::new();
    let state = RefCell::new(ready());
    let calls = Cell::new(0);
    let ctx = context(&f, &state, &calls);
    dispatch(&ctx, "keel_action_plan", &json!({"action_id":"fleet.sync"}))?;
    for (mode, error) in [
        ("RED", "readiness_blocked"),
        ("UNKNOWN", "readiness_blocked"),
        ("YELLOW", "readiness_yellow_held"),
        ("paused", "control_stop_active"),
        ("blocked", "control_stop_active"),
        ("revoked", "l3_revoked"),
    ] {
        let mut r = ready();
        match mode {
            "paused" => r.control_paused = true,
            "blocked" => r.control_block_new = true,
            "revoked" => r.control_revoke_l3 = true,
            _ => {
                r.governor_state = mode.into();
                r.allow_background_spawns = false;
            }
        }
        *state.borrow_mut() = r;
        let err = dispatch(
            &ctx,
            "keel_action_apply",
            &json!({"plan_id":"plan-1","apply":true}),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), error);
    }
    *state.borrow_mut() = ready();
    let path = f.0.join("mcp-grants/plan-1.json");
    let mut grant: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    assert_eq!(grant["used"], false);
    grant["expires_epoch_s"] = json!(0);
    std::fs::write(path, serde_json::to_vec(&grant)?)?;
    assert_eq!(
        dispatch(
            &ctx,
            "keel_action_apply",
            &json!({"plan_id":"plan-1","apply":true})
        )
        .unwrap_err()
        .to_string(),
        "grant_expired"
    );
    assert_eq!(calls.get(), 0);
    Ok(())
}

#[test]
fn concurrent_apply_consumes_once() -> Result<()> {
    let f = Fixture::new();
    let state = RefCell::new(ready());
    let calls = Cell::new(0);
    dispatch(
        &context(&f, &state, &calls),
        "keel_action_plan",
        &json!({"action_id":"security.scan"}),
    )?;
    let barrier = std::sync::Barrier::new(2);
    let total = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let mut threads = Vec::new();
        for _ in 0..2 {
            threads.push(scope.spawn(|| {
                let state = RefCell::new(ready());
                let calls = Cell::new(0);
                let mut ctx = context(&f, &state, &calls);
                ctx.confirm_action = Box::new(|_| {
                    total.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({}))
                });
                barrier.wait();
                dispatch(
                    &ctx,
                    "keel_action_apply",
                    &json!({"plan_id":"plan-1","apply":true}),
                )
                .is_ok()
            }));
        }
        let successes = threads
            .into_iter()
            .filter(|t| t.thread().id() != std::thread::current().id())
            .map(|t| usize::from(t.join().unwrap()))
            .sum::<usize>();
        assert_eq!(successes, 1);
    });
    assert_eq!(total.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn linked_and_oversized_records_are_refused() -> Result<()> {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let dir = f.0.join("mcp-proposals");
    std::fs::create_dir_all(&dir)?;
    let target = f.0.join("record");
    std::fs::write(&target, br#"{"status":"pending_review"}"#)?;
    let path = dir.join("record.json");
    symlink(&target, &path)?;
    assert!(list_pending_proposals(&f.0).is_err());
    std::fs::remove_file(&path)?;
    std::fs::hard_link(&target, &path)?;
    assert!(list_pending_proposals(&f.0).is_err());
    std::fs::remove_file(&path)?;
    std::fs::write(&path, vec![b' '; 65537])?;
    assert!(list_pending_proposals(&f.0).is_err());
    Ok(())
}

#[test]
fn secret_markers_in_proposals_and_nested_action_params_fail_closed_before_writes() -> Result<()> {
    let f = Fixture::new();
    let state = RefCell::new(ready());
    let calls = Cell::new(0);
    let plan_calls = Cell::new(0);
    let mut ctx = context(&f, &state, &calls);
    ctx.plan_action = Box::new(|_, _| {
        plan_calls.set(plan_calls.get() + 1);
        Ok(
            json!({"plan_id":"plan-1","confirm_label":"Run","expires_utc":"2099-01-01T00:00:00Z","preview":{}}),
        )
    });

    assert!(
        dispatch(
            &ctx,
            "keel_propose_decision",
            &json!({
                "category": "security",
                "title": "Check secret handling",
                "summary": concat!("gh", "o_secret999 bearer token123 tskey-auth-999")
            })
        )
        .is_err()
    );
    assert!(
        dispatch(
            &ctx,
            "keel_propose_method_update",
            &json!({
                "kind": "skill_update",
                "target": "design-skill",
                "rationale": concat!("gh", "o_abc123456789")
            })
        )
        .is_err()
    );
    assert!(
        dispatch(
            &ctx,
            "keel_action_plan",
            &json!({
                "action_id": "catalog.init",
                "params": {"project": "demo", "system": "tskey-auth-123"}
            })
        )
        .is_err()
    );
    assert_eq!(plan_calls.get(), 0);
    for dir in ["mcp-proposals", "mcp-grants", "plans"] {
        let path = f.0.join(dir);
        if path.exists() {
            assert_eq!(std::fs::read_dir(&path)?.count(), 0, "{dir} not empty");
        }
    }
    Ok(())
}
