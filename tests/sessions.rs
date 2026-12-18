use std::fs;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "keel-sessions-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn write(&self, relative: &str, rows: &[Value]) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lines = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(path, format!("{lines}\n")).unwrap();
    }

    fn run(&self, args: &[&str], input: &str) -> Value {
        let mut child = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .env("KEEL_TEST_HOME", &self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn seeded() -> Fixture {
    let fixture = Fixture::new();
    let secret = format!(
        "{}{} {}{} {}{} {}{} {}{} {}{} {}{}\n-----BEGIN {}-----\nsynthetic-private-key\n-----END {}-----",
        "sk-",
        "synthetic-secret",
        "tskey-",
        "synthetic-secret",
        "xoxb-",
        "synthetic-secret",
        "AK",
        "IASYNTHETIC",
        "AIza",
        "synthetic-secret",
        "password=",
        "synthetic-secret",
        "token=",
        "synthetic-secret",
        "PRIVATE KEY",
        "PRIVATE KEY"
    );
    let key = format!("{}{}", "gh", "p_synthetic-secret");
    fixture.write(".claude/projects/example/claude-one.jsonl", &[
        json!({"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":format!("Find cedar map {secret}")}}),
        json!({"type":"assistant","timestamp":"2026-01-01T00:01:00Z","message":{"role":"assistant","content":[{"type":"text","text":format!("Cedar map is here {key}")}]}}),
    ]);
    fixture.write(".codex/sessions/2026/01/rollout-one.jsonl", &[
        json!({"type":"response_item","timestamp":"2026-01-02T00:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Find amber compass Bearer synthetic-token"}]}}),
        json!({"type":"response_item","timestamp":"2026-01-02T00:01:00Z","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cat notes\"}"}}),
    ]);
    fixture.write(".gemini/antigravity-cli/brain/ag-one/.system_generated/logs/transcript.jsonl", &[
        json!({"type":"turn","role":"user","timestamp":"2026-01-03T00:00:00Z","content":"Find violet ledger tskey-synthetic-secret"}),
        json!({"type":"message","role":"assistant","timestamp":"2026-01-03T00:01:00Z","text":"Violet ledger found"}),
    ]);
    fixture
}

#[test]
fn lists_searches_and_pages_all_harnesses_without_leaking_secrets() {
    let fixture = seeded();
    let list = fixture.run(&["sessions", "list", "--json"], "");
    assert_eq!(list.as_array().unwrap().len(), 3);
    assert_eq!(list[0]["session_id"], "antigravity:ag-one");
    assert_eq!(list[1]["session_id"], "codex:rollout-one");
    assert_eq!(list[2]["session_id"], "claude:claude-one");
    assert_eq!(list[2]["turn_count"], 2);
    let filtered = fixture.run(&["sessions", "list", "--since", "2026-01-02", "--json"], "");
    assert_eq!(filtered.as_array().unwrap().len(), 2);
    for (word, harness) in [
        ("cedar", "claude"),
        ("amber", "codex"),
        ("violet", "antigravity"),
    ] {
        let result = fixture.run(
            &["sessions", "search", word, "--harness", harness, "--json"],
            "",
        );
        assert_eq!(result[0]["harness"], harness);
        assert!(result[0]["score"].as_f64().unwrap() > 0.0);
        let id = result[0]["session_id"].as_str().unwrap();
        let read = fixture.run(
            &["sessions", "read", id, "--from", "0", "--to", "1", "--json"],
            "",
        );
        assert_eq!(read["total_turns"], 2);
        assert_eq!(read["from"], 0);
        assert_eq!(read["to"], 1);
        assert!(read["turns"][0]["text"].as_str().unwrap().contains(word));
        for output in [&list, &result, &read] {
            let output = output.to_string();
            for secret in [
                "synthetic-secret",
                "synthetic-token",
                "synthetic-private-key",
            ] {
                assert!(!output.contains(secret));
            }
        }
    }
    let second = fixture.run(
        &[
            "sessions",
            "read",
            "claude:claude-one",
            "--from",
            "1",
            "--to",
            "2",
            "--json",
        ],
        "",
    );
    assert_eq!(second["from"], 1);
    assert_eq!(second["to"], 2);
    assert!(!second.to_string().contains("synthetic-secret"));
}

#[test]
fn refuses_symlinks_and_bounds_read_output() {
    let fixture = seeded();
    let outside = fixture.0.join("outside.jsonl");
    fs::write(&outside, "{}\n").unwrap();
    symlink(
        &outside,
        fixture.0.join(".claude/projects/example/linked.jsonl"),
    )
    .unwrap();
    let list = fixture.run(&["sessions", "list", "--json"], "");
    assert_eq!(list.as_array().unwrap().len(), 3);
    let read = fixture.run(
        &[
            "sessions",
            "read",
            "claude:claude-one",
            "--max-bytes",
            "8",
            "--json",
        ],
        "",
    );
    assert_eq!(read["truncated"], true);
    assert!(read["turns"][0]["text"].as_str().unwrap().len() <= 8);
    for args in [
        vec!["sessions", "list", "--limit", "101", "--json"],
        vec!["sessions", "search", "cedar", "--limit", "51", "--json"],
        vec![
            "sessions",
            "read",
            "claude:claude-one",
            "--max-bytes",
            "65537",
            "--json",
        ],
        vec!["sessions", "read", "claude:linked", "--json"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .env("KEEL_TEST_HOME", &fixture.0)
            .output()
            .unwrap();
        assert!(!output.status.success());
    }
}

#[test]
fn mcp_exposes_and_calls_all_session_tools() {
    let fixture = seeded();
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"keel_sessions_list","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"keel_sessions_search","arguments":{"query":"violet"}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"keel_sessions_read","arguments":{"session_id":"antigravity:ag-one","from":0,"to":1}}}),
    ];
    let input = requests
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let mut child = Command::new(env!("CARGO_BIN_EXE_keel"))
        .arg("mcp")
        .env("HOME", &fixture.0)
        .env_remove("XDG_CONFIG_HOME")
        .env("KEEL_TEST_HOME", &fixture.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let rows: Vec<Value> = output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect();
    let tools = rows[0]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 23);
    for name in [
        "keel_fleet_sync_plan",
        "keel_sessions_list",
        "keel_sessions_search",
        "keel_sessions_read",
    ] {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
        assert_eq!(
            tool["annotations"],
            json!({"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false})
        );
    }
    assert!(
        rows[1]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("ag-one")
    );
    assert!(
        rows[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("violet")
    );
    assert!(
        rows[3]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("violet")
    );
}
