use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn fixture() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "keel-dataset-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).unwrap();
    root
}

fn run(root: &PathBuf, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_keel"))
        .env("KEEL_TEST_HOME", root)
        .args(["backpass", "dataset"])
        .args(args)
        .output()
        .unwrap()
}

fn input(root: &Path) -> PathBuf {
    let path = root.join("turns.jsonl");
    let mut lines = String::new();
    for session in ["a", "b", "c", "d"] {
        for (role, text) in [
            ("user", "question"),
            ("assistant", "first"),
            ("user", "follow up"),
            ("assistant", "second"),
        ] {
            lines.push_str(&format!(
                "{}\n",
                serde_json::json!({"session_id":session,"role":role,"text":text})
            ));
        }
    }
    fs::write(&path, lines).unwrap();
    path
}

#[test]
fn plans_without_writing_and_splits_by_session() {
    let root = fixture();
    let source = input(&root);
    let out = root.join("output");
    let args = [
        "--input",
        source.to_str().unwrap(),
        "--holdout",
        "0.5",
        "--out-dir",
        out.to_str().unwrap(),
        "--json",
    ];
    let first = run(&root, &args);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let second = run(&root, &args);
    assert_eq!(first.stdout, second.stdout);
    let plan: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(plan["sessions_total"], 4);
    assert_eq!(
        plan["train_examples"].as_u64().unwrap() + plan["holdout_examples"].as_u64().unwrap(),
        8
    );
    assert!(plan["duplication_ratio"].as_f64().unwrap() > 1.0);
    assert_eq!(
        plan["estimated_tokens"],
        plan["raw_message_bytes"].as_u64().unwrap() / 4
    );
    assert_eq!(plan["applied"], false);
    assert!(!out.exists());
}

#[test]
fn applies_digest_manifest_and_redacts_secrets() {
    let root = fixture();
    let secret = root.join("secret.jsonl");
    let marker = ["gh", "p_example"].concat();
    let rows = format!(
        "{}\n{}\n",
        serde_json::json!({"session_id":"secret","role":"user","text":format!("sk-example {marker} Bearer example")}),
        serde_json::json!({"session_id":"secret","role":"assistant","text":"safe"}),
    );
    fs::write(&secret, rows).unwrap();
    let out = root.join("output");
    let result = run(
        &root,
        &[
            "--input",
            secret.to_str().unwrap(),
            "--holdout",
            "0",
            "--apply",
            "--out-dir",
            out.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let plan: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(plan["applied"], true);
    let train = fs::read(out.join("train.jsonl")).unwrap();
    let holdout = fs::read(out.join("holdout.jsonl")).unwrap();
    let manifest: Value =
        serde_json::from_slice(&fs::read(out.join("post-train.manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["train_sha256"].as_str().unwrap(), digest(&train));
    assert_eq!(
        manifest["holdout_sha256"].as_str().unwrap(),
        digest(&holdout)
    );
    assert_eq!(manifest["applied"], true);
    let text = String::from_utf8(train).unwrap();
    assert!(text.contains("[REDACTED]"));
    assert!(!text.contains("sk-example"));
    assert!(!text.contains(&marker));
    assert!(!text.contains("Bearer example"));
    let example: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(example["messages"].as_array().unwrap().len(), 2);
}

#[test]
fn split_never_leaks_a_session() {
    let root = fixture();
    let source = input(&root);
    let out = root.join("output");
    let result = run(
        &root,
        &[
            "--input",
            source.to_str().unwrap(),
            "--holdout",
            "0.5",
            "--apply",
            "--out-dir",
            out.to_str().unwrap(),
        ],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let ids = |name| -> BTreeSet<String> {
        fs::read_to_string(out.join(name))
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["session_id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    };
    assert!(ids("train.jsonl").is_disjoint(&ids("holdout.jsonl")));
}

#[test]
fn rejects_unsafe_paths_and_invalid_options() {
    let root = fixture();
    let source = input(&root);
    let linked_input = root.join("linked.jsonl");
    symlink(&source, &linked_input).unwrap();
    assert!(
        !run(&root, &["--input", linked_input.to_str().unwrap()])
            .status
            .success()
    );
    let real_out = root.join("real-out");
    fs::create_dir(&real_out).unwrap();
    let linked_out = root.join("linked-out");
    symlink(&real_out, &linked_out).unwrap();
    assert!(
        !run(
            &root,
            &[
                "--input",
                source.to_str().unwrap(),
                "--apply",
                "--out-dir",
                linked_out.to_str().unwrap()
            ]
        )
        .status
        .success()
    );
    symlink(&source, real_out.join("train.jsonl")).unwrap();
    assert!(
        !run(
            &root,
            &[
                "--input",
                source.to_str().unwrap(),
                "--apply",
                "--out-dir",
                real_out.to_str().unwrap()
            ]
        )
        .status
        .success()
    );
    for ratio in ["0.51", "-0.1"] {
        assert!(
            !run(
                &root,
                &["--input", source.to_str().unwrap(), "--holdout", ratio]
            )
            .status
            .success()
        );
    }
    assert!(
        !run(&root, &["--input", source.to_str().unwrap(), "--apply"])
            .status
            .success()
    );
}

#[test]
fn local_sessions_handle_developer_roles_and_bounded_truncation() {
    let root = fixture();
    let codex_dir = root.join(".codex/sessions/2026/12/03");
    fs::create_dir_all(&codex_dir).unwrap();
    let big_body = "x".repeat(40_000);
    let lines = [
        serde_json::json!({
            "timestamp": "2026-12-03T10:00:00Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "developer",
                "content": [{"type": "input_text", "text": "system framing"}]
            }
        }),
        serde_json::json!({
            "timestamp": "2026-12-03T10:00:01Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "summarize status"}]
            }
        }),
        serde_json::json!({
            "timestamp": "2026-12-03T10:00:02Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": big_body}]
            }
        }),
        serde_json::json!({
            "timestamp": "2026-12-03T10:00:03Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": big_body}]
            }
        }),
    ]
    .into_iter()
    .map(|row| row.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    fs::write(codex_dir.join("rollout-local.jsonl"), format!("{lines}\n")).unwrap();

    let output = run(&root, &["--harness", "codex", "--dry-run", "--json"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(plan["sessions_total"], 1);
    assert_eq!(plan["truncated_sessions"], 1);
    assert!(
        plan["train_examples"].as_u64().unwrap() + plan["holdout_examples"].as_u64().unwrap() >= 1
    );
}

fn digest(bytes: &[u8]) -> String {
    use std::io::Write;
    let path = fixture().join("digest-source");
    fs::File::create(&path).unwrap().write_all(bytes).unwrap();
    let output = Command::new("shasum")
        .args(["-a", "256", path.to_str().unwrap()])
        .output()
        .unwrap();
    String::from_utf8(output.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned()
}
