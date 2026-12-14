use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn fixture() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "keel-backpass-sync-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(root.join("home")).unwrap();
    root
}

fn run(root: &PathBuf, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_keel"))
        .current_dir(root)
        .env("HOME", root.join("home"))
        .args(args)
        .output()
        .unwrap()
}

fn lock() -> Value {
    json!({"schema_version":"1","components":{"git":{
        "version":"9.9.9","sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "source":"https://example.org/release/git","binary_name":"git","optional":false
    }}})
}

#[test]
fn check_pins_accepts_valid_lock_and_reports_host_drift() {
    let root = fixture();
    fs::write(
        root.join("components.lock.yaml"),
        serde_yaml_ng::to_string(&lock()).unwrap(),
    )
    .unwrap();
    let passing = run(
        &root,
        &[
            "component",
            "check-pins",
            "--lock",
            "components.lock.yaml",
            "--json",
        ],
    );
    assert!(
        passing.status.success(),
        "{}",
        String::from_utf8_lossy(&passing.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&passing.stdout).unwrap()["status"],
        "ok"
    );
    fs::write(root.join("fleet.yaml"), "schema_version: '2'\nrung: 1\nhosts:\n  local:\n    profile: laptop\n    connection: {kind: local}\n").unwrap();
    let drift = run(
        &root,
        &[
            "component",
            "check-pins",
            "--lock",
            "components.lock.yaml",
            "--config",
            "fleet.yaml",
            "--json",
        ],
    );
    assert_eq!(
        drift.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&drift.stderr)
    );
    let report: Value = serde_json::from_slice(&drift.stdout).unwrap();
    assert_eq!(report["status"], "drifted");
    assert_eq!(report["pins_checked"], 1);
    assert_eq!(report["host_drift"][0]["tool"], "git");
    assert!(
        !report["host_drift"][0]["remediation_command"]
            .as_str()
            .unwrap()
            .contains("check-pins")
    );
    let git_output = Command::new("git").arg("--version").output().unwrap();
    let git_version = String::from_utf8(git_output.stdout).unwrap();
    let git_version = git_version.split_whitespace().nth(2).unwrap();
    let mut aligned = lock();
    aligned["components"]["git"]["version"] = json!(git_version);
    fs::write(
        root.join("components.lock.yaml"),
        serde_yaml_ng::to_string(&aligned).unwrap(),
    )
    .unwrap();
    let aligned_result = run(
        &root,
        &[
            "component",
            "check-pins",
            "--lock",
            "components.lock.yaml",
            "--config",
            "fleet.yaml",
            "--json",
        ],
    );
    assert!(
        aligned_result.status.success(),
        "{}",
        String::from_utf8_lossy(&aligned_result.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&aligned_result.stdout).unwrap()["host_drift"],
        json!([])
    );
    let mut invalid = lock();
    invalid["components"]["git"]["version"] = json!("bad version");
    fs::write(
        root.join("components.lock.yaml"),
        serde_yaml_ng::to_string(&invalid).unwrap(),
    )
    .unwrap();
    assert!(
        !run(
            &root,
            &["component", "check-pins", "--lock", "components.lock.yaml"]
        )
        .status
        .success()
    );
    let duplicate = "schema_version: '1'\ncomponents:\n  git: {version: 1.0.0, sha256: ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad, source: https://example.org/git, binary_name: git, optional: false}\n  git: {version: 1.0.0, sha256: ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad, source: https://example.org/git, binary_name: git, optional: false}\n";
    fs::write(root.join("components.lock.yaml"), duplicate).unwrap();
    assert!(
        !run(
            &root,
            &["component", "check-pins", "--lock", "components.lock.yaml"]
        )
        .status
        .success()
    );
}

#[test]
fn hygiene_flags_large_instructions_and_retries_and_rejects_symlinks() {
    let root = fixture();
    fs::create_dir(root.join("kit")).unwrap();
    fs::write(root.join("kit/AGENTS.md"), "# Rule\n".repeat(201)).unwrap();
    fs::create_dir_all(root.join("kit/skills/unused")).unwrap();
    fs::create_dir_all(root.join("kit/skills/audit")).unwrap();
    fs::create_dir(root.join("traces")).unwrap();
    fs::write(root.join("kit/skills/unused/SKILL.md"), "# Unused\n").unwrap();
    fs::write(root.join("kit/skills/audit/SKILL.md"), "# Audit\n").unwrap();
    fs::write(
        root.join("traces/receipts.jsonl"),
        json!({
            "session_id":"old", "timestamp":"2020-01-01T00:00:00Z", "model":"fixture",
            "skills_loaded":["audit"], "tool_retries":2, "hook_blocks":1,
            "tokens_used":1, "outcome":"failed", "notes":[]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(root.join("fleet.yaml"), "schema_version: '2'\nrung: 1\nhosts:\n  local:\n    profile: laptop\n    connection: {kind: local}\nmethod: {path: kit, traces_path: traces}\n").unwrap();
    fs::write(
        root.join("cohort.jsonl"),
        json!({
            "session_id":"s1", "timestamp":"2026-12-01", "model":"fixture", "skills_loaded":[],
            "tool_retries":5, "hook_blocks":0, "tokens_used":1, "outcome":"merged", "notes":[]
        })
        .to_string(),
    )
    .unwrap();
    let result = run(
        &root,
        &[
            "backpass",
            "hygiene",
            "--config",
            "fleet.yaml",
            "--method-root",
            "kit",
            "--cohort",
            "cohort.jsonl",
            "--json",
        ],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["summary"]["oversized_instructions"], 1);
    assert!(report["summary"]["dormant_skills"].as_u64().unwrap() >= 1);
    assert!(report["summary"]["high_friction_skills"].as_u64().unwrap() >= 1);
    assert_eq!(report["l1_index_candidates"][0]["kind"], "tool_loop");
    fs::write(root.join("cohort.jsonl"), json!({
        "session_id":"latency", "timestamp":"2026-12-01", "model":"fixture", "skills_loaded":[],
        "tool_retries":0, "latency_overhead_ratio":4.5, "hook_blocks":0, "tokens_used":1, "outcome":"merged", "notes":[]
    }).to_string()).unwrap();
    let latency = run(
        &root,
        &[
            "backpass",
            "hygiene",
            "--config",
            "fleet.yaml",
            "--method-root",
            "kit",
            "--cohort",
            "cohort.jsonl",
            "--json",
        ],
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&latency.stdout).unwrap()["l1_index_candidates"][0]["kind"],
        "tool_loop"
    );
    let advice = run(
        &root,
        &["advise", "--config", "fleet.yaml", "--local-only", "--json"],
    );
    assert!(
        advice.status.success(),
        "{}",
        String::from_utf8_lossy(&advice.stderr)
    );
    assert!(
        serde_json::from_slice::<Value>(&advice.stdout).unwrap()["backpass_hygiene"].is_object()
    );
    fs::remove_file(root.join("kit/AGENTS.md")).unwrap();
    std::os::unix::fs::symlink("../cohort.jsonl", root.join("kit/AGENTS.md")).unwrap();
    assert!(
        !run(
            &root,
            &[
                "backpass",
                "hygiene",
                "--config",
                "fleet.yaml",
                "--method-root",
                "kit"
            ]
        )
        .status
        .success()
    );
    fs::write(root.join("secret.jsonl"), concat!("sk", "-fixture")).unwrap();
    assert!(
        !run(
            &root,
            &[
                "backpass",
                "hygiene",
                "--config",
                "fleet.yaml",
                "--cohort",
                "secret.jsonl"
            ]
        )
        .status
        .success()
    );
}
