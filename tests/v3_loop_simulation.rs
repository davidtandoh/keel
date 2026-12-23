use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, ensure};

#[expect(dead_code, reason = "integration test imports the production module")]
#[path = "../src/accounts.rs"]
mod accounts;
#[path = "../src/factory/scope.rs"]
mod factory;
#[expect(dead_code, reason = "integration test imports the production module")]
#[path = "../src/input.rs"]
mod input;
#[expect(dead_code, reason = "integration test imports the production module")]
#[path = "../src/local_file.rs"]
mod local_file;
#[expect(dead_code, reason = "integration test imports the production module")]
#[path = "../src/loop_engine.rs"]
mod loop_engine;
#[expect(dead_code, reason = "integration test imports the production module")]
#[path = "../src/managed_fs.rs"]
mod managed_fs;
// The loop never probes a method kit, so its dependencies stay out of this test.
mod method_sync {
    pub fn expectations(_: Option<&crate::schema::Fleet>) -> serde_json::Value {
        serde_json::Value::Null
    }
}

#[expect(dead_code, reason = "integration test imports the production module")]
#[path = "../src/process.rs"]
mod process;
#[expect(dead_code, reason = "integration test imports the production module")]
#[path = "../src/schema.rs"]
mod schema;
#[expect(dead_code, reason = "integration test imports the production module")]
#[path = "../src/sessions.rs"]
mod sessions;
#[expect(dead_code, reason = "integration test imports the production module")]
#[path = "../src/utc.rs"]
mod utc;
fn terminal(value: &str) -> String {
    value.to_owned()
}

use loop_engine::{
    Effect, EscalationCategory, Event, HumanAction, MilestoneState, Phase, Provider, QaVerdict,
    QuotaSnapshot, check_locked_paths, step,
};

fn state(max_iterations: u32) -> MilestoneState {
    MilestoneState {
        milestone_id: "test-loop".into(),
        factory: None,
        ai_dlc_mechanism: None,
        coder_profile: None,
        reviewer_profile: None,
        coder_provider: None,
        reviewer_provider: None,
        repo: "/tmp/project".into(),
        charter: "Finish verified increments".into(),
        branch: "keel/milestone/test-loop".into(),
        locked_globs: vec!["tests/conformance*".into()],
        allowed_providers: vec![Provider::Claude, Provider::Codex],
        max_iterations,
        quota_floor: 40,
        quota: QuotaSnapshot {
            claude_fresh_pct: Some(80),
            codex_fresh_pct: Some(80),
            claude_locked_or_stale: false,
            codex_locked_or_stale: false,
        },
        phase: Phase::Planning { iteration: 1 },
        completed_iterations: 0,
        last_commit_sha: None,
        revision: 0,
    }
}

#[test]
fn seventy_iterations_finish_with_opposite_vendor_qa() {
    let mut current = state(70);
    for iteration in 1..=70 {
        let (next, effects) = step(
            current,
            Event::PlanReady {
                increment_id: format!("inc-{iteration}"),
                summary: "planned".into(),
            },
        );
        current = next;
        let builder = match &current.phase {
            Phase::Building {
                builder_provider, ..
            } => *builder_provider,
            phase => panic!("expected build, got {phase:?}"),
        };
        assert_eq!(
            builder,
            if iteration % 2 == 1 {
                Provider::Claude
            } else {
                Provider::Codex
            }
        );
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::EmitBuilder { .. }))
        );
        let sha = format!("commit-{iteration}");
        (current, _) = step(
            current,
            Event::BuilderFinished {
                commit_sha: sha.clone(),
            },
        );
        assert!(matches!(current.phase, Phase::PreservationGate { .. }));
        (current, _) = step(
            current,
            Event::PreservationChecked {
                passed: true,
                touched_locked_paths: Vec::new(),
                receipt_id: format!("receipt-{iteration}"),
                detail: "clean".into(),
            },
        );
        match &current.phase {
            Phase::CrossModelQA {
                evaluator_provider,
                builder_provider,
                ..
            } => {
                assert_eq!(*builder_provider, builder);
                assert_eq!(*evaluator_provider, builder.opposite());
            }
            phase => panic!("expected cross-model QA, got {phase:?}"),
        }
        let (next, effects) = step(
            current,
            Event::EvaluatorVerdict {
                verdict: QaVerdict::Accept,
                summary: "verified".into(),
            },
        );
        assert!(effects.iter().any(|effect| matches!(effect,
            Effect::AdvanceMilestoneBranch { iteration: n, .. } if *n == iteration)));
        current = next;
        assert_eq!(current.completed_iterations, iteration);
        assert_eq!(current.last_commit_sha.as_deref(), Some(sha.as_str()));
    }
    assert!(matches!(
        current.phase,
        Phase::Complete {
            completed_iterations: 70,
            ..
        }
    ));
    let (unchanged, effects) = step(
        current.clone(),
        Event::PlanReady {
            increment_id: "extra".into(),
            summary: "extra".into(),
        },
    );
    assert_eq!(unchanged, current);
    assert!(effects.is_empty());
}

#[test]
fn preservation_tamper_never_advances_branch() {
    let changed = vec![
        ".keel/receipts/x.json".into(),
        "tests/conformance.rs".into(),
        "src/main.rs".into(),
    ];
    assert_eq!(
        check_locked_paths(&changed, &["tests/conformance*".into()]),
        changed[..2]
    );
    let (current, _) = step(
        state(1),
        Event::PlanReady {
            increment_id: "inc".into(),
            summary: String::new(),
        },
    );
    let (current, _) = step(
        current,
        Event::BuilderFinished {
            commit_sha: "sha".into(),
        },
    );
    let (current, effects) = step(
        current,
        Event::PreservationChecked {
            passed: true,
            touched_locked_paths: changed[..2].to_vec(),
            receipt_id: "receipt".into(),
            detail: String::new(),
        },
    );
    assert!(matches!(
        current.phase,
        Phase::AwaitingHuman {
            category: EscalationCategory::Irreversible,
            ..
        }
    ));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::AdvanceMilestoneBranch { .. }))
    );
}

#[test]
fn stale_quota_and_project_boundary_fail_closed() {
    let mut current = state(2);
    current.allowed_providers = vec![Provider::Claude];
    let (next, _) = step(
        current,
        Event::QuotaEvaluated {
            claude_fresh_pct: Some(52),
            codex_fresh_pct: Some(99),
            claude_locked_or_stale: true,
            codex_locked_or_stale: false,
        },
    );
    let (next, effects) = step(
        next,
        Event::PlanReady {
            increment_id: "inc".into(),
            summary: String::new(),
        },
    );
    assert!(matches!(
        next.phase,
        Phase::AwaitingQuota {
            required_provider: Provider::Claude,
            ..
        }
    ));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::EmitBuilder { .. }))
    );

    let (next, _) = step(
        next,
        Event::QuotaEvaluated {
            claude_fresh_pct: Some(52),
            codex_fresh_pct: Some(99),
            claude_locked_or_stale: false,
            codex_locked_or_stale: false,
        },
    );
    assert!(matches!(
        next.phase,
        Phase::Building {
            builder_provider: Provider::Claude,
            ..
        }
    ));
    let (next, _) = step(
        next,
        Event::BuilderFinished {
            commit_sha: "sha".into(),
        },
    );
    let (next, effects) = step(
        next,
        Event::PreservationChecked {
            passed: true,
            touched_locked_paths: Vec::new(),
            receipt_id: "receipt".into(),
            detail: String::new(),
        },
    );
    assert!(matches!(
        next.phase,
        Phase::AwaitingQuota {
            required_provider: Provider::Codex,
            ..
        }
    ));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::EmitCrossModelQA { .. }))
    );
}

#[test]
fn three_strikes_require_human_and_resume_same_iteration() {
    let (mut current, _) = step(
        state(2),
        Event::PlanReady {
            increment_id: "inc".into(),
            summary: String::new(),
        },
    );
    for attempt in 1..=3 {
        let (next, effects) = step(
            current,
            Event::BuilderFailed {
                reason: "failed".into(),
            },
        );
        current = next;
        if attempt < 3 {
            assert!(
                matches!(current.phase, Phase::Repairing { attempt: n, .. } if n == attempt + 1)
            );
        } else {
            assert!(matches!(
                current.phase,
                Phase::AwaitingHuman {
                    category: EscalationCategory::CircuitBreaker,
                    ..
                }
            ));
            assert!(effects.iter().any(|effect| matches!(
                effect,
                Effect::RecordDecision {
                    category: EscalationCategory::CircuitBreaker,
                    ..
                }
            )));
        }
    }
    let (current, effects) = step(
        current,
        Event::HumanResolved {
            action: HumanAction::Resume,
        },
    );
    assert!(matches!(
        current.phase,
        Phase::Repairing {
            iteration: 1,
            attempt: 1,
            ..
        }
    ));
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::EmitBuilder { .. }))
    );
}

#[test]
fn gate_and_review_failures_share_the_three_attempt_limit() {
    let (mut current, _) = step(
        state(1),
        Event::PlanReady {
            increment_id: "inc".into(),
            summary: String::new(),
        },
    );
    for attempt in 1..=3 {
        (current, _) = step(
            current,
            Event::BuilderFinished {
                commit_sha: format!("sha-{attempt}"),
            },
        );
        let (next, effects) = if attempt == 2 {
            let (qa, _) = step(
                current,
                Event::PreservationChecked {
                    passed: true,
                    touched_locked_paths: Vec::new(),
                    receipt_id: "receipt".into(),
                    detail: String::new(),
                },
            );
            step(
                qa,
                Event::EvaluatorVerdict {
                    verdict: QaVerdict::Repair,
                    summary: "review failed".into(),
                },
            )
        } else {
            step(
                current,
                Event::PreservationChecked {
                    passed: false,
                    touched_locked_paths: Vec::new(),
                    receipt_id: String::new(),
                    detail: "gate failed".into(),
                },
            )
        };
        current = next;
        if attempt == 3 {
            assert!(matches!(
                current.phase,
                Phase::AwaitingHuman {
                    category: EscalationCategory::CircuitBreaker,
                    ..
                }
            ));
            assert!(
                effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::RecordDecision { .. }))
            );
        } else {
            assert!(matches!(current.phase, Phase::Repairing { .. }));
        }
    }
}

static NEXT: AtomicU64 = AtomicU64::new(0);

fn temp_home() -> Result<PathBuf> {
    let path = std::env::temp_dir().join(format!(
        "keel-loop-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&path)?;
    Ok(path)
}

fn cli(home: &PathBuf, args: &[&str], success: bool) -> Result<serde_json::Value> {
    let output = Command::new(env!("CARGO_BIN_EXE_keel"))
        .env("KEEL_TEST_HOME", home)
        .args(args)
        .output()?;
    ensure!(
        output.status.success() == success,
        "unexpected CLI status: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = if success {
        &output.stdout
    } else {
        &output.stderr
    };
    if success {
        Ok(serde_json::from_slice(bytes)?)
    } else {
        Ok(serde_json::Value::String(
            String::from_utf8_lossy(bytes).into_owned(),
        ))
    }
}

#[test]
fn ledger_recovery_lease_and_symlink_refusal() -> Result<()> {
    let home = temp_home()?;
    let repo = home.join("repo");
    fs::create_dir(&repo)?;
    let repo_arg = repo.to_str().context("temporary path is not UTF-8")?;
    let created = cli(
        &home,
        &[
            "loop",
            "init",
            "sample",
            "--repo",
            repo_arg,
            "--charter",
            "Deliver verified work",
            "--json",
        ],
        true,
    )?;
    assert_eq!(created["phase"]["kind"], "planning");
    let listed = cli(&home, &["loop", "list", "--json"], true)?;
    assert_eq!(listed["milestones"][0]["branch"], "keel/milestone/sample");
    let paused = cli(&home, &["loop", "pause", "sample", "--json"], true)?;
    assert_eq!(paused["state"]["phase"]["kind"], "paused");
    let resumed = cli(&home, &["loop", "resume", "sample", "--json"], true)?;
    assert_eq!(resumed["state"]["phase"]["kind"], "planning");
    let dir = home.join(".keel/milestones/sample");
    let ledger_before = fs::read(dir.join("events.jsonl"))?;
    fs::remove_file(dir.join("state.json"))?;
    let status = cli(&home, &["loop", "status", "sample", "--json"], true)?;
    assert_eq!(status["event_count"], 3);
    assert_eq!(status["snapshot_stale"], true);
    let tick = cli(
        &home,
        &["loop", "tick", "sample", "--dry-run", "--json"],
        true,
    )?;
    assert_eq!(tick["effects"][0]["kind"], "emit_planner");
    assert!(!dir.join("state.json").exists());
    assert_eq!(fs::read(dir.join("events.jsonl"))?, ledger_before);
    cli(&home, &["loop", "tick", "sample", "--json"], true)?;
    assert!(dir.join("state.json").exists());
    fs::write(dir.join("loop.lock"), b"held")?;
    let locked = cli(&home, &["loop", "tick", "sample", "--dry-run"], false)?;
    assert!(
        locked
            .as_str()
            .is_some_and(|message| message.contains("locked"))
    );
    fs::remove_file(dir.join("loop.lock"))?;
    let invalid = cli(&home, &["loop", "status", "../etc"], false)?;
    assert!(
        invalid
            .as_str()
            .is_some_and(|message| message.contains("invalid milestone id"))
    );
    let other = temp_home()?;
    fs::create_dir(other.join(".keel"))?;
    symlink(
        home.join(".keel/milestones"),
        other.join(".keel/milestones"),
    )?;
    let refused = cli(&other, &["loop", "list"], false)?;
    assert!(
        refused
            .as_str()
            .is_some_and(|message| message.contains("symlink"))
    );
    fs::remove_dir_all(home)?;
    fs::remove_dir_all(other)?;
    Ok(())
}
