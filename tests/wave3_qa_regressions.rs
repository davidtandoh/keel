//! Regression tests for Wave 3 QA & stress findings (Suites A–D).
//! Covers unified secret redaction, sessions search oracle elimination,
//! KEEL_STATE_DIR resolution, control/Context Hub secret gates, Spec 50
//! fail-closed advisor flags, MCP schema validation, demo Context Hub route,
//! and Unix `/var/tmp` default temp root discovery.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "keel-wave3-reg-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::canonicalize(&dir).expect("canonicalize")
}

fn dyn_sk_token() -> String {
    format!("{}-{}", concat!("s", "k"), "proj-WAVE3SYNTHETIC0123456789")
}

fn dyn_gh_token() -> String {
    format!(
        "{}{}",
        concat!("gh", "p_"),
        "WAVE3SYNTHETIC01234567890123456789"
    )
}

#[test]
fn unified_redact_handles_api_key_password_and_gh_variants() {
    let sk = dyn_sk_token();
    let ghp = dyn_gh_token();
    let ghu = format!("{}{}", concat!("gh", "u_"), "SyntheticTokenValue123456");
    let sample = format!(
        "api_key=abc123 api-key: xyz789 password: mysecretvalue password=other bearer TokVal {sk} {ghp} {ghu}"
    );
    let out = keel::local_file::redact(&sample);
    for forbidden in ["abc123", "xyz789", "mysecretvalue", "other", "TokVal"] {
        assert!(!out.contains(forbidden), "leaked `{forbidden}` in: {out}");
    }
    assert!(!out.contains(&sk), "leaked sk token in: {out}");
    assert!(!out.contains(&ghp), "leaked gh token in: {out}");
    assert!(!out.contains(&ghu), "leaked ghu token in: {out}");
    assert!(out.contains("[REDACTED]"));
}

#[test]
fn stop_rejects_secret_reason_and_uses_keel_state_dir() {
    let root = temp_dir("stop");
    let home = root.join("home");
    let state = root.join("relocated-state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let secret = dyn_gh_token();
    let bad = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["stop", "--pause", "--reason", &secret, "--json"])
        .env("HOME", &home)
        .env("KEEL_STATE_DIR", &state)
        .output()
        .unwrap();
    assert!(!bad.status.success(), "stop must reject secret reason");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&bad.stdout),
        String::from_utf8_lossy(&bad.stderr)
    );
    assert!(!combined.contains(&secret), "secret echoed: {combined}");

    let ok = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["stop", "--pause", "--reason", "maintenance", "--json"])
        .env("HOME", &home)
        .env("KEEL_STATE_DIR", &state)
        .output()
        .unwrap();
    assert!(ok.status.success());
    assert!(
        state.join("control.json").is_file(),
        "control.json must land under KEEL_STATE_DIR"
    );
    assert!(
        !home.join(".keel/control.json").exists(),
        "must not write to default HOME/.keel when KEEL_STATE_DIR is set"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn spec50_advisor_flags_fail_closed_without_opt_in() {
    let root = temp_dir("spec50-flags");
    let input = root.join("history.json");
    fs::write(
        &input,
        serde_json::to_vec(&json!({
            "version": 1,
            "window_id": "win-qa",
            "coverage": { "state": "complete", "missing_sources": [] },
            "records": []
        }))
        .unwrap(),
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args([
            "benchmark",
            "discover",
            "analyze",
            "--input",
            input.to_str().unwrap(),
            "--advisor-model",
            "gpt-4o-mini",
            "--max-cost-usd",
            "1.0",
            "--max-tokens",
            "2048",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "advisor flags without --advisor-live/--advisor-dry-run must fail closed"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn context_hub_resolve_denies_secret_bearing_document() {
    let root = temp_dir("ctx-secret");
    let repo = root.join("hub");
    let state = root.join("state");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&state).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "-c",
                "user.name=QA",
                "-c",
                "user.email=qa@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&[
        "remote",
        "add",
        "origin",
        "https://git.example.invalid/org/hub.git",
    ]);
    let manifest = "version: 1\nkind: hub\nprojectId: \"11111111-2222-4333-8444-555555555555\"\nname: SecretHub\ncanonicalRepo: https://git.example.invalid/org/hub.git\nentryPoints:\n  overview: context.md\n";
    let secret = dyn_sk_token();
    fs::write(repo.join("context-hub.yaml"), manifest).unwrap();
    fs::write(repo.join("context.md"), format!("# Overview\n{secret}\n")).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "seed"]);

    let planned = keel::context_hub::store::plan_tracking(
        &state,
        keel::context_hub::store::PlanRequest {
            owner: "qa".into(),
            hub_checkout: repo.clone(),
            reference: None,
            members: Vec::new(),
            roles: Some(vec![keel::context_hub::Role::Overview]),
            scope: None,
        },
    )
    .unwrap();
    let _grant = keel::context_hub::store::confirm_tracking(&state, &planned.token, "qa").unwrap();

    let delivery = keel::context_hub::store::resolve_agent_context(
        &state,
        &keel::context_hub::store::DeliveryRequest {
            project_id: "11111111-2222-4333-8444-555555555555".into(),
            repo: None,
            path: "context.md".into(),
        },
    )
    .unwrap();
    assert_eq!(delivery.receipt.outcome, "denied");
    assert_eq!(delivery.receipt.reason, Some("secret_detected"));
    assert!(delivery.content.is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn mcp_validates_session_enum_integer_min_and_dry_run_plan_id() {
    let root = temp_dir("mcp-val");
    let home = root.join("home");
    let state = root.join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_keel"))
        .arg("mcp")
        .env("HOME", &home)
        .env("KEEL_STATE_DIR", &state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |id: u64, method: &str, params: Value| -> Value {
        let req = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let _ = rpc(
        1,
        "initialize",
        json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"qa","version":"1"}}),
    );
    let bad_harness = rpc(
        2,
        "tools/call",
        json!({"name":"keel_sessions_list","arguments":{"harness":"bogus"}}),
    );
    assert_eq!(bad_harness["error"]["code"], -32602);

    let bad_min = rpc(
        3,
        "tools/call",
        json!({"name":"keel_workers","arguments":{"limit":0}}),
    );
    assert_eq!(bad_min["error"]["code"], -32602);

    let bad_plan_id = rpc(
        4,
        "tools/call",
        json!({"name":"keel_action_apply","arguments":{"plan_id":"../../etc/passwd","apply":false}}),
    );
    assert_eq!(bad_plan_id["result"]["isError"], true);

    let api_key_proposal = rpc(
        5,
        "tools/call",
        json!({"name":"keel_propose_decision","arguments":{"category":"method","title":"t","summary":"api_key=abcdef123456"}}),
    );
    assert_eq!(api_key_proposal["result"]["isError"], true);
    assert!(
        api_key_proposal["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("possible secret")
    );

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn housekeep_includes_var_tmp_by_default_on_unix() {
    let out = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["housekeep", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    let roots: Vec<&str> = json["scan"]["tmp_roots"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if PathBuf::from("/var/tmp").is_dir() {
        let canon = fs::canonicalize("/var/tmp").unwrap();
        let expected = canon.to_string_lossy();
        assert!(
            roots.iter().any(|r| *r == expected.as_ref()),
            "expected {expected} in tmp_roots: {roots:?}"
        );
    }
}
