use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "keel-v2-live-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("home")).unwrap();
        Self(path)
    }

    fn write(&self, path: &str, body: &str) {
        let target = self.0.join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, body).unwrap();
    }

    fn run(&self, args: &[&str]) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_keel"))
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env("KEEL_TEST_HOME", self.0.join("home"))
            .args(args)
            .output()
            .unwrap();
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

fn fleet(root: &Fixture) {
    root.write("fleet.yaml", "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\nmethod: {path: kit}\n");
}

#[test]
fn hung_version_is_bounded_and_host_remains_available() {
    let root = Fixture::new();
    root.write("bin/kiro-cli", "#!/bin/sh\nsleep 10\n");
    fs::set_permissions(
        root.0.join("bin/kiro-cli"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    for name in [
        "git",
        "claude",
        "codex",
        "omnigent",
        "herdr",
        "treehouse",
        "no-mistakes",
        "tailscale",
        "gh",
        "ssh",
        "agy",
        "uv",
        "rex",
        "agent-kit",
    ] {
        root.write(
            &format!("bin/{name}"),
            "#!/bin/sh\nprintf 'fixture 1.0\\n'\n",
        );
        fs::set_permissions(
            root.0.join("bin").join(name),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let path = format!(
        "{}:{}",
        root.0.join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    let start = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_keel"))
        .current_dir(&root.0)
        .env("HOME", root.0.join("home"))
        .env("PATH", path)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let data = &value["hosts"][0]["data"];
    assert_eq!(data["tools"]["kiro-cli"]["present"], true);
    assert!(data["tools"]["kiro-cli"]["version"].is_null());
    assert!(data["metrics"].get("load_1m").is_some());
    assert!(data["metrics"].get("cpu_cores").is_some());
    assert!(data["extra_tools"]["rex"].is_object());
}

#[test]
fn sessions_use_real_prompt_and_latest_created_at_from_tail() {
    let root = Fixture::new();
    let path = "home/.gemini/antigravity-cli/brain/case/.system_generated/logs/transcript.jsonl";
    let mut body = String::new();
    for text in [
        "# AGENTS.md framing",
        "<INSTRUCTIONS> framing",
        "Find the real answer",
    ] {
        body.push_str(
            &json!({"role":"user","created_at":"2026-12-01T00:00:00Z","content":text}).to_string(),
        );
        body.push('\n');
    }
    for _ in 0..25_000 {
        body.push_str(&json!({"role":"assistant","content":"padding record"}).to_string());
        body.push('\n');
    }
    assert!(body.len() > 1024 * 1024);
    body.push_str(
        &json!({"role":"assistant","created_at":"2026-12-04T12:00:00Z","content":"done"})
            .to_string(),
    );
    body.push('\n');
    root.write(path, &body);
    let rows = root.run(&["sessions", "list", "--harness", "antigravity", "--json"]);
    assert_eq!(rows[0]["preview"], "Find the real answer");
    assert_eq!(rows[0]["updated_utc"], "2026-12-04T12:00:00Z");
}

#[test]
fn codex_instruction_budget_is_bytes_and_claude_budget_is_lines() {
    let root = Fixture::new();
    fleet(&root);
    root.write(
        "kit/.codex/AGENTS.md",
        &format!("{}{}", "a\n".repeat(321), "a".repeat(24_165 - 642)),
    );
    root.write("kit/.claude/CLAUDE.md", &"b\n".repeat(201));
    let report = root.run(&[
        "backpass",
        "hygiene",
        "--config",
        "fleet.yaml",
        "--method-root",
        "kit",
        "--json",
    ]);
    assert_eq!(report["summary"]["oversized_instructions"], 1);
    assert!(report["l0_candidates"].as_array().unwrap().iter().any(|v| {
        v["target_path"]
            .as_str()
            .unwrap()
            .ends_with(".claude/CLAUDE.md")
            && v["reason"].as_str().unwrap().contains("/ 200 lines")
    }));
    root.write("kit/.codex/AGENTS.md", &"c".repeat(24_577));
    let report = root.run(&[
        "backpass",
        "hygiene",
        "--config",
        "fleet.yaml",
        "--method-root",
        "kit",
        "--json",
    ]);
    assert_eq!(report["summary"]["oversized_instructions"], 2);
    assert!(report["l0_candidates"].as_array().unwrap().iter().any(|v| {
        v["target_path"]
            .as_str()
            .unwrap()
            .ends_with(".codex/AGENTS.md")
            && v["reason"].as_str().unwrap().contains("/ 24576 bytes")
    }));
}

#[test]
fn antigravity_head_and_tail_calls_credit_active_skill() {
    let root = Fixture::new();
    fleet(&root);
    root.write(
        "kit/skills/grill-me/SKILL.md",
        "---\nname: grill-me\n---\n# Instructions\n",
    );
    root.write(
        "kit/skills/review-me/SKILL.md",
        "---\nname: review-me\n---\n# Instructions\n",
    );
    root.write(
        "kit/global-instructions/hooks/skill-triggers.json",
        &json!({
            "rows":[{"skills":[{"name":"grill-me","topics":["plan"]}],"keywords":["grill"]}]
        })
        .to_string(),
    );
    root.write("kit/global-instructions/hooks/hook_state.py", "# helper\n");
    root.write(
        "kit/global-instructions/hooks/skill-router.py",
        "#!/usr/bin/env python3\n",
    );
    for name in ["hook_state.py", "skill-router.py"] {
        fs::set_permissions(
            root.0.join("kit/global-instructions/hooks").join(name),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    root.write("home/.claude/settings.json", &json!({"hooks":{"UserPromptSubmit":[{"hooks":[{"command":"python3 kit/global-instructions/hooks/skill-router.py"}]}]}}).to_string());
    let call = json!({"type":"PLANNER_RESPONSE","role":"assistant","created_at":"2026-12-03T12:00:00Z",
        "tool_calls":[{"name":"read_file","args":{"Path":"\"/fixture/skills/grill-me/SKILL.md\""}}]});
    let tail_call = json!({"type":"PLANNER_RESPONSE","role":"assistant","created_at":"2026-12-03T12:01:00Z",
        "tool_calls":[{"name":"read_file","args":{"Path":"\"/fixture/skills/review-me/SKILL.md\""}}]});
    let mut body = format!("{call}\n");
    body.push_str(&format!("{}\n", "p".repeat(600 * 1024)));
    body.push_str(&format!("{tail_call}\n"));
    root.write(
        "home/.gemini/antigravity-cli/brain/case/.system_generated/logs/transcript.jsonl",
        &body,
    );
    let method = root.run(&["method", "--config", "fleet.yaml", "--json"]);
    assert_eq!(method["trigger_count"], 1);
    let skill = method["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "grill-me")
        .unwrap();
    assert_eq!(skill["health_status"], "active");
    assert_eq!(skill["invocations_total"], 1);
    assert_eq!(skill["triggers"][0], "grill");
    let tail_skill = method["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "review-me")
        .unwrap();
    assert_eq!(tail_skill["health_status"], "active");
    let hooks = method["hooks"].as_array().unwrap();
    assert!(
        hooks
            .iter()
            .any(|hook| hook["stage"] == "UserPromptSubmit" && hook["name"] == "skill-router.py")
    );
    assert!(!hooks.iter().any(|hook| hook["name"] == "hook_state.py"));
}
