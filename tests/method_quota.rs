use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const FLEET: &str = r#"schema_version: "2"
rung: 1
hosts:
  local: {profile: laptop, connection: {kind: local}}
"#;

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn fixture() -> std::path::PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "keel-method-{}-{stamp}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).unwrap();
    root.canonicalize().unwrap()
}

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn method(root: &Path, config: bool) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
    command
        .current_dir(root)
        .env("HOME", root.join("home"))
        .args(["method", "--json"]);
    if config {
        command.args(["--config", "config/fleet.yaml"]);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    for private in [
        "PRIVATE_PROMPT",
        "PRIVATE_BODY",
        "PRIVATE_ENV",
        "PRIVATE_LINK",
    ] {
        assert!(!text.contains(private), "leaked {private}");
    }
    serde_json::from_str(&text).unwrap()
}

#[test]
fn discovers_bounded_method_metadata_and_telemetry() {
    let root = fixture();
    write(
        &root,
        "config/fleet.yaml",
        &format!(
            "{FLEET}method: {{path: kit, traces_path: traces}}\nknowledge: {{source_path: kb}}\n"
        ),
    );
    let core = "## Shared policy\nPRIVATE_BODY\n";
    write(&root, "config/kit/global-instructions/core.md", core);
    write(&root, "config/kit/global-instructions/CLAUDE.md", core);
    write(&root, "config/kit/global-instructions/AGENTS.md", core);
    write(
        &root,
        "home/.claude/CLAUDE.md",
        &format!(
            "Local policy\n<!-- agent-kit:claude-global:begin -->\n{core}<!-- agent-kit:claude-global:end -->\n"
        ),
    );
    write(
        &root,
        "home/.codex/AGENTS.md",
        "## Changed policy\nPRIVATE_BODY\n",
    );
    write(&root, "home/.gemini/config/GEMINI.md", "## Local policy\n");
    write(
        &root,
        "home/.claude/rules/rust.md",
        "---\npaths:\n  - '**/*.rs'\n---\n# Rust checks\nPRIVATE_BODY",
    );
    write(
        &root,
        "config/kit/global-instructions/kiro-steering/rust.md",
        "---\nglobs: ['**/*.rs']\n---\n# Rust checks\n",
    );
    write(&root, "home/.agents/hooks/session-lock.py", "PRIVATE_BODY");
    write(&root, "home/.claude/settings.json", &json!({"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"PRIVATE_ENV=some-value python3 \"$HOME/.agents/hooks/session-lock.py\" --secret=PRIVATE_ENV"}]}]}}).to_string());
    write(
        &root,
        "config/kit/global-instructions/hooks/skill-router.py",
        "PRIVATE_BODY",
    );
    write(
        &root,
        "config/kit/global-instructions/hooks/skill-triggers.json",
        r#"{"rows":[{"skills":["audit"],"keywords":["check code"]}]}"#,
    );
    let skill = "---\nname: audit\ndescription: Inspect code.\n---\nPRIVATE_BODY\n";
    write(&root, "home/.agents/skills/audit/SKILL.md", skill);
    write(&root, "config/kit/skills/audit/SKILL.md", skill);
    write(
        &root,
        "home/.agents/skills/unused/SKILL.md",
        "---\nname: unused\n---\nPRIVATE_BODY",
    );
    write(&root, "outside/SKILL.md", "---\nname: PRIVATE_LINK\n---");
    symlink(
        root.join("outside"),
        root.join("home/.agents/skills/symlink"),
    )
    .unwrap();
    write(
        &root,
        "home/.agents/skills/oversized/SKILL.md",
        &"x".repeat(32 * 1024 + 1),
    );
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let history = |display| json!({"timestamp":stamp,"display":display}).to_string();
    write(
        &root,
        "home/.claude/history.jsonl",
        &format!(
            "{}\n{}\n{}\n{}\n{}\n",
            history("/audit PRIVATE_PROMPT"),
            "x".repeat(2 * 1024 * 1024),
            history("/audit PRIVATE_PROMPT"),
            history("/audit-other"),
            history("please audit this")
        ),
    );
    write(
        &root,
        "config/traces/receipts.jsonl",
        &format!(
            "{}\n",
            json!({
                "session_id":"run-1","timestamp":"2020-01-01T00:00:00Z","model":"sample",
                "skills_loaded":["audit"],"tool_retries":2,"hook_blocks":1,"tokens_used":100,
                "outcome":"failed","notes":["PRIVATE_PROMPT"]
            })
        ),
    );
    write(
        &root,
        "config/traces/report.json",
        r#"{"skill_proposals":[{"skill":"audit","kind":"model_shift_drift","note":"PRIVATE_PROMPT"}]}"#,
    );
    write(
        &root,
        "config/kit/playbooks/review/README.md",
        "# Review\nPRIVATE_BODY",
    );
    write(
        &root,
        "config/kit/packs/rust/README.md",
        "# Rust stack\nPRIVATE_BODY",
    );
    write(&root, "config/kit/packs/_base/README.md", "# Base");
    write(
        &root,
        "config/kit/harness-profiles/claude.md",
        "# Claude profile",
    );
    write(
        &root,
        "config/kit/global-instructions/claude-agents/reviewer.md",
        "# Reviewer",
    );
    for (tier, id, kind, status) in [
        ("records", "DEC-2025-001", "decision", "active"),
        ("proposals", "LES-2025-002", "lesson", "proposed"),
    ] {
        write(
            &root,
            &format!("config/kb/{tier}/{id}.md"),
            &format!(
                "---\nid: {id}\nkind: {kind}\nstatus: {status}\ntitle: Review telemetry\nprovenance: fixture\ncreated_at: 2025-01-01\n---\nPRIVATE_BODY\n"
            ),
        );
    }
    let result = method(&root, true);
    let instructions = result["instructions"].as_array().unwrap();
    for (harness, status) in [
        ("claude", "synced"),
        ("codex", "drifted"),
        ("gemini", "drifted"),
        ("kiro", "missing"),
    ] {
        assert_eq!(
            instructions
                .iter()
                .find(|row| row["harness"] == harness)
                .unwrap()["sync_status"],
            status
        );
    }
    assert_eq!(instructions[0]["headings"], json!(["Shared policy"]));
    assert_eq!(result["rules"][0]["globs"], json!(["**/*.rs"]));
    let lock = result["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hook| hook["name"] == "session-lock.py")
        .unwrap();
    assert_eq!(lock["stage"], "PreToolUse");
    assert_eq!(lock["role"], "guard");
    assert_eq!(lock["wired_harnesses"], json!(["claude"]));
    assert_eq!(result["skills"].as_array().unwrap().len(), 2);
    let audit = &result["skills"][0];
    assert_eq!(audit["name"], "audit");
    assert_eq!(audit["invocations_7d"], 1);
    assert_eq!(audit["invocations_30d"], 1);
    assert_eq!(audit["invocations_total"], 2);
    assert_eq!(audit["friction_count"], 3);
    assert_eq!(audit["review_flags"], json!(["model_shift_drift"]));
    assert_eq!(audit["health_status"], "review_needed");
    assert_eq!(audit["triggers"], json!(["check code"]));
    assert_eq!(audit["sources"].as_array().unwrap().len(), 2);
    assert!(audit["last_invoked_utc"].as_str().unwrap().ends_with('Z'));
    assert_eq!(result["skills"][1]["health_status"], "dormant");
    assert_eq!(result["playbooks"][0]["name"], "review");
    assert_eq!(result["packs"].as_array().unwrap().len(), 1);
    assert_eq!(result["kb"]["decisions"], 1);
    assert_eq!(result["kb"]["pending"][0]["id"], "LES-2025-002");
    assert!(
        result["kb"]["pending"][0]["approve_command"]
            .as_str()
            .unwrap()
            .starts_with("keel kb approve LES-2025-002 ")
    );
    let local = method(&root, false);
    assert_eq!(local["instructions"][0]["sync_status"], "local_only");
    assert_eq!(local["skills"][0]["health_status"], "active");
    fs::remove_file(root.join("home/.claude/history.jsonl")).unwrap();
    assert_eq!(
        method(&root, false)["skills"][0]["health_status"],
        "unobserved"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn counts_only_known_skill_reads_once_per_local_session() {
    let root = fixture();
    for name in ["frontend-design", "ship", "diagnosing-bugs", "unused"]
        .into_iter()
        .map(str::to_owned)
        .chain((0..15).map(|index| format!("catalog-{index}")))
    {
        write(
            &root,
            &format!("home/.agents/skills/{name}/SKILL.md"),
            "# Skill",
        );
    }
    let claude = json!({"type":"assistant","message":{"content":[
        {"type":"tool_use","name":"Read","input":{"file_path":"skills/frontend-design/SKILL.md"}},
        {"type":"tool_use","name":"Skill","input":{"skill":"frontend-design"}}
    ]},"prompt":"PRIVATE_PROMPT"});
    let codex = json!({"type":"response_item","payload":{
        "type":"function_call","name":"exec_command",
        "arguments":json!({"cmd":"cat /local/skills/ship/SKILL.md","note":"PRIVATE_PROMPT"}).to_string()
    }});
    let antigravity = json!({"type":"PLANNER_RESPONSE","tool_calls":[
        {"name":"read_file","args":{"Path":r#""/local/skills/diagnosing-bugs/SKILL.md""#}}
    ],"prompt":"PRIVATE_PROMPT"});
    let mut older_claude = claude.clone();
    older_claude["timestamp"] = json!("2020-01-01T00:00:00Z");
    let catalog = (0..15)
        .map(|index| format!("skills/catalog-{index}/SKILL.md"))
        .collect::<Vec<_>>();
    let catalog_dump =
        json!({"type":"system","content":format!("<skills>{}</skills>", catalog.join(" "))});
    let catalog_call = json!({"type":"function_call","name":"exec_command",
        "arguments":{"cmd":format!("cat {}", catalog.join(" "))}
    });
    let listing = json!({"type":"function_call","name":"exec_command",
        "arguments":{"cmd":"ls skills/unused/SKILL.md"}
    });
    let near_match = json!({"type":"function_call","name":"exec_command",
        "arguments":{"cmd":"cat skills/unused/SKILL.md.bak otherskills/unused/SKILL.md"}
    });
    let echo = json!({"type":"response_item","payload":{
        "type":"function_call_output","name":"exec_command",
        "cmd":"cat skills/unused/SKILL.md","output":"PRIVATE_PROMPT"
    }});
    write(
        &root,
        "home/.claude/projects/project/session.jsonl",
        &format!("{claude}\n{older_claude}\n"),
    );
    write(
        &root,
        "home/.codex/sessions/2026/01/01/session.jsonl",
        &format!(
            "{codex}\n{codex}\n{catalog_dump}\n{catalog_call}\n{listing}\n{near_match}\n{echo}\n"
        ),
    );
    write(
        &root,
        "home/.gemini/antigravity-cli/brain/session/.system_generated/logs/transcript.jsonl",
        &format!("{antigravity}\n{antigravity}\n"),
    );
    symlink(
        root.join("home/.claude/projects/project"),
        root.join("home/.claude/projects/linked-project"),
    )
    .unwrap();
    symlink(
        root.join("home/.codex/sessions/2026/01/01/session.jsonl"),
        root.join("home/.codex/sessions/2026/01/01/linked.jsonl"),
    )
    .unwrap();

    let result = method(&root, false);
    assert_eq!(
        result["telemetry_sources"],
        json!(["antigravity_sessions", "claude_sessions", "codex_sessions"])
    );
    for skill in result["skills"].as_array().unwrap() {
        let harness = match skill["name"].as_str().unwrap() {
            "frontend-design" => Some("claude"),
            "ship" => Some("codex"),
            "diagnosing-bugs" => Some("antigravity"),
            _ => None,
        };
        for counter in ["invocations_7d", "invocations_30d", "invocations_total"] {
            assert_eq!(skill[counter], u64::from(harness.is_some()), "{skill}");
        }
        if let Some(harness) = harness {
            assert_eq!(skill["harnesses"], json!([harness]));
            assert_eq!(skill["health_status"], "active");
        } else {
            assert_eq!(skill["harnesses"], json!([]));
            assert_eq!(skill["health_status"], "dormant");
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn scans_newest_session_files_and_only_their_bounded_tails() {
    let root = fixture();
    write(&root, "home/.agents/skills/ship/SKILL.md", "# Ship");
    write(&root, "home/.agents/skills/unused/SKILL.md", "# Unused");
    let read = |skill| json!({"type":"tool_use","name":"Read","input":{"file_path":format!("skills/{skill}/SKILL.md")}});
    let old = UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let stale = "home/.claude/projects/a/00.jsonl";
    write(&root, stale, &format!("{}\n", read("unused")));
    fs::File::open(root.join(stale))
        .unwrap()
        .set_modified(old)
        .unwrap();
    for index in 1..=30 {
        let content = if index == 30 {
            format!(
                "{}\n{}\n{}\n",
                read("unused"),
                "x".repeat(512 * 1024),
                read("ship")
            )
        } else {
            format!("{}\n", read("ship"))
        };
        let project = if index % 2 == 0 { "a" } else { "b" };
        write(
            &root,
            &format!("home/.claude/projects/{project}/{index:02}.jsonl"),
            &content,
        );
    }
    let result = method(&root, false);
    assert_eq!(result["skills"][0]["invocations_total"], 30);
    assert_eq!(result["skills"][1]["invocations_total"], 0);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn method_paths_reject_traversal_and_control_characters() {
    assert!(keel::schema::parse(FLEET).unwrap().method.is_none());
    for declaration in [
        "method: {path: '../outside'}",
        "method: {traces_path: 'nested/../outside'}",
        "method: {path: \"bad\\0path\"}",
        "method: {traces_path: ''}",
        "method: {unexpected: true}",
    ] {
        assert!(
            keel::schema::parse(&format!("{FLEET}{declaration}\n")).is_err(),
            "{declaration}"
        );
    }
}

#[test]
fn projects_open_outlines_without_following_linked_inputs_or_echoing_credentials() {
    let root = fixture();
    write(
        &root,
        "config/fleet.yaml",
        &format!("{FLEET}method: {{path: method}}\n"),
    );
    write(
        &root,
        "config/method/global-instructions/AGENTS.md",
        "## Same\n",
    );
    write(
        &root,
        "home/.codex/AGENTS.md",
        "<!-- agent-kit:codex-global:end -->\n<!-- agent-kit:codex-global:begin -->\n## Same\n",
    );
    let mut text = "~~~text\n## PRIVATE_BODY\n~~~\n## password: PRIVATE_ENV\n".to_owned();
    for index in 0..18 {
        text.push_str(&format!("## Heading {index}\n"));
    }
    write(&root, "home/.claude/CLAUDE.md", &text);
    write(&root, "outside/GEMINI.md", "## PRIVATE_LINK\n");
    symlink(root.join("outside"), root.join("home/.gemini")).unwrap();
    let result = method(&root, true);
    assert_eq!(
        result["instructions"][0]["headings"]
            .as_array()
            .unwrap()
            .len(),
        12
    );
    assert_eq!(result["instructions"][1]["sync_status"], "drifted");
    assert_eq!(result["instructions"][2]["present"], false);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_proposal_scan_does_not_confirm_an_empty_inbox() {
    let root = fixture();
    write(
        &root,
        "home/.keel/kb-proposals.json",
        r#"{"version":1,"checked_at":1,"mode":"unavailable","partial":true,"items":[]}"#,
    );
    let output = Command::new(env!("CARGO_BIN_EXE_keel"))
        .current_dir(&root)
        .env("HOME", root.join("home"))
        .arg("method")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let line = text
        .lines()
        .find(|line| line.starts_with("PAK proposals"))
        .unwrap();
    for warning in ["stale", "unavailable", "partial", "totals unknown"] {
        assert!(line.contains(warning), "{line}");
    }
    assert!(!line.contains('0'), "{line}");
    fs::remove_dir_all(root).unwrap();
}
