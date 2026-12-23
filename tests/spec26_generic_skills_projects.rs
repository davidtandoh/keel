include!("../src/main.rs");

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Command as ProcessCommand;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "keel-spec26-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("home")).unwrap();
        fs::create_dir_all(path.join("bin")).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    fn write(&self, relative: &str, content: &str) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn executable(&self, name: &str, content: &str) {
        let path = self.0.join("bin").join(name);
        fs::write(&path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn run_json(&self, args: &[&str], extra_env: &[(&str, &Path)]) -> Value {
        let mut cmd = ProcessCommand::new(env!("CARGO_BIN_EXE_keel"));
        cmd.current_dir(&self.0)
            .env_clear()
            .env("HOME", self.home())
            .env("PATH", self.0.join("bin"))
            .env("KEEL_QUOTA_PROBE_MODE", "cli_only")
            .args(args);
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "keel {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn find_skill<'a>(method: &'a Value, name: &str) -> &'a Value {
    method["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|skill| skill["name"] == name)
        .unwrap_or_else(|| panic!("missing skill {name} in {method}"))
}

#[test]
fn schema_validates_method_kit_root_and_skill_roots() {
    let valid = r#"
schema_version: "2"
rung: 1
hosts:
  local: {profile: laptop, connection: {kind: local}}
method:
  kit_root: ~/kit
  skill_roots:
    - custom-skills
    - ~/extra-skills
"#;
    let parsed = keel::schema::parse(valid).unwrap();
    let method = parsed.method.as_ref().unwrap();
    assert_eq!(method.kit_root.as_deref(), Some("~/kit"));
    assert_eq!(method.skill_roots, vec!["custom-skills", "~/extra-skills"]);

    for bad in [
        "method:\n  kit_root: ../outside\n",
        "method:\n  kit_root: '   '\n",
        "method:\n  skill_roots: ['nested/../bad']\n",
        "method:\n  skill_roots: ['']\n",
    ] {
        let yaml = format!(
            "schema_version: '2'\nrung: 1\nhosts:\n  local: {{profile: laptop, connection: {{kind: local}}}}\n{bad}"
        );
        assert!(keel::schema::parse(&yaml).is_err(), "{bad}");
    }
}

#[test]
fn generic_discovery_covers_cursor_plugins_env_skill_roots_projects_symlinks_and_subagents() {
    let f = Fixture::new();

    // Standalone instruction files without PAK configured.
    f.write("home/.claude/CLAUDE.md", "# Standalone Claude\n");
    f.write("home/.codex/AGENTS.md", "# Standalone Codex\n");

    // Cursor skills and rules.
    f.write(
        "home/.cursor/skills/cursor-skill/SKILL.md",
        "---\nname: cursor-skill\ndescription: Cursor skill.\n---\n",
    );
    f.write(
        "home/.cursor/rules/cursor-rule.mdc",
        "---\ndescription: Cursor rule.\n---\n# Cursor Rule\n",
    );

    // Standard Claude and Gemini plugin skills (depth <= 3).
    f.write(
        "home/.claude/plugins/sample-plugin/skills/claude-plugin-skill/SKILL.md",
        "---\nname: claude-plugin-skill\n---\n",
    );
    f.write(
        "home/.gemini/config/plugins/gemini-plugin/skills/gemini-plugin-skill/SKILL.md",
        "---\nname: gemini-plugin-skill\n---\n",
    );

    // Env-overridden config directories.
    f.write(
        "env-claude/skills/env-claude-skill/SKILL.md",
        "---\nname: env-claude-skill\n---\n",
    );
    f.write(
        "env-codex/skills/env-codex-skill/SKILL.md",
        "---\nname: env-codex-skill\n---\n",
    );
    f.write(
        "env-xdg/agents/skills/env-xdg-skill/SKILL.md",
        "---\nname: env-xdg-skill\n---\n",
    );

    // Explicit fleet.method.skill_roots.
    f.write(
        "extra-root/configured-root-skill/SKILL.md",
        "---\nname: configured-root-skill\n---\n",
    );
    f.write(
        "fleet.yaml",
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\nmethod:\n  skill_roots: [extra-root]\n",
    );

    // Workspace repo-local skills and repo-local subagents.
    fs::create_dir_all(f.home().join("workspace/app/.git")).unwrap();
    f.write(
        "home/workspace/app/.claude/skills/repo-claude-skill/SKILL.md",
        "---\nname: repo-claude-skill\n---\n",
    );
    f.write(
        "home/workspace/app/.agents/skills/repo-agents-skill/SKILL.md",
        "---\nname: repo-agents-skill\n---\n",
    );
    f.write(
        "home/workspace/app/.codex/skills/repo-codex-skill/SKILL.md",
        "---\nname: repo-codex-skill\n---\n",
    );
    f.write(
        "home/workspace/app/.cursor/rules/repo-cursor-rule.mdc",
        "# Repo Cursor Rule\n",
    );
    f.write(
        "home/.claude/agents/global-reviewer.md",
        "---\ndescription: Global standalone reviewer.\n---\n",
    );
    f.write(
        "home/workspace/app/.claude/agents/repo-tester.md",
        "---\ndescription: Repo tester agent.\n---\n",
    );

    // Symlinked skill inside $HOME (trusted root) vs untrusted symlink outside.
    f.write(
        "home/shared-store/linked-skill/SKILL.md",
        "---\nname: linked-skill\ndescription: Linked inside home.\n---\n",
    );
    fs::create_dir_all(f.home().join(".claude/skills")).unwrap();
    symlink(
        f.home().join("shared-store/linked-skill"),
        f.home().join(".claude/skills/linked-skill"),
    )
    .unwrap();
    f.write("outside/SKILL.md", "---\nname: untrusted-link\n---\n");
    symlink(
        f.0.join("outside"),
        f.home().join(".claude/skills/untrusted-link"),
    )
    .unwrap();

    let claude_dir = f.0.join("env-claude");
    let codex_dir = f.0.join("env-codex");
    let xdg_dir = f.0.join("env-xdg");
    let method = f.run_json(
        &["method", "--config", "fleet.yaml", "--json"],
        &[
            ("CLAUDE_CONFIG_DIR", &claude_dir),
            ("CODEX_HOME", &codex_dir),
            ("XDG_CONFIG_HOME", &xdg_dir),
        ],
    );

    assert_eq!(method["pak_configured"], false);
    assert_eq!(method["instructions"][0]["sync_status"], "local_only");
    assert_eq!(method["instructions"][1]["sync_status"], "local_only");

    for (name, scope, origin, project) in [
        ("cursor-skill", "global", "custom", None),
        ("cursor-rule", "global", "custom", None),
        ("claude-plugin-skill", "plugin", "plugin", None),
        ("gemini-plugin-skill", "plugin", "plugin", None),
        ("env-claude-skill", "global", "custom", None),
        ("env-codex-skill", "global", "custom", None),
        ("env-xdg-skill", "global", "custom", None),
        ("configured-root-skill", "global", "custom", None),
        ("linked-skill", "global", "symlink", None),
        ("repo-claude-skill", "project", "custom", Some("app")),
        ("repo-agents-skill", "project", "custom", Some("app")),
        ("repo-codex-skill", "project", "custom", Some("app")),
        ("repo-cursor-rule", "project", "custom", Some("app")),
    ] {
        let skill = find_skill(&method, name);
        assert_eq!(skill["scope"], scope, "{name}: {skill}");
        assert_eq!(skill["origin"], origin, "{name}: {skill}");
        if let Some(proj) = project {
            assert_eq!(skill["project"], proj, "{name}: {skill}");
        } else {
            assert!(skill.get("project").is_none(), "{name}: {skill}");
        }
    }
    assert!(
        !method["skills"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "untrusted-link")
    );

    let subagent_names: Vec<&str> = method["subagents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(subagent_names.contains(&"global-reviewer"));
    assert!(subagent_names.contains(&"repo-tester"));

    // Explicit kit_root flips pak_configured to true.
    f.write(
        "kit/skills/kit-skill/SKILL.md",
        "---\nname: kit-skill\n---\n",
    );
    f.write(
        "fleet-kit.yaml",
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\nmethod:\n  kit_root: kit\n",
    );
    let with_kit = f.run_json(&["method", "--config", "fleet-kit.yaml", "--json"], &[]);
    assert_eq!(with_kit["pak_configured"], true);
}

#[test]
fn telemetry_scans_alternate_profiles_kiro_cursor_and_64_antigravity_sessions() {
    let f = Fixture::new();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    for name in [
        "alt-claude-skill",
        "alt-codex-skill",
        "kiro-skill",
        "cursor-skill",
        "agy-old-skill",
        "never-used",
    ] {
        f.write(
            &format!("home/.agents/skills/{name}/SKILL.md"),
            &format!("---\nname: {name}\n---\n"),
        );
    }

    // Alternate profile directories (.claude-work, .codex-work) + symlinked alternate ignored.
    f.write(
        "home/.claude-work/history.jsonl",
        &format!(
            "{}\n",
            json!({"timestamp": now * 1000, "session_id": "s-alt-c", "display": "/alt-claude-skill"})
        ),
    );
    f.write(
        "home/.codex-work/history.jsonl",
        &format!(
            "{}\n",
            json!({"timestamp": now, "session_id": "s-alt-x", "display": "/alt-codex-skill"})
        ),
    );
    f.write(
        "outside-profile/history.jsonl",
        &format!(
            "{}\n",
            json!({"timestamp": now * 1000, "display": "/never-used"})
        ),
    );
    symlink(
        f.0.join("outside-profile"),
        f.home().join(".claude-symlinked"),
    )
    .unwrap();

    // Kiro & Cursor transcripts.
    f.write(
        "home/.kiro/sessions/session-1.jsonl",
        &format!(
            "{}\n",
            json!({
                "timestamp": "2026-01-01T00:00:00Z",
                "type": "tool_use",
                "name": "read_file",
                "input": {"path": "/workspace/skills/kiro-skill/SKILL.md"}
            })
        ),
    );
    f.write(
        "home/.cursor/projects/app/agent-transcripts/run-1.jsonl",
        &format!(
            "{}\n",
            json!({
                "timestamp": "2026-01-01T00:00:00Z",
                "type": "tool_use",
                "name": "readFile",
                "input": {"path": "/workspace/skills/cursor-skill/SKILL.md"}
            })
        ),
    );

    // 25 Antigravity sessions (> old 16 cap, within new 64 cap).
    let old_ts = UNIX_EPOCH + std::time::Duration::from_secs(now - 3600);
    for i in 0..25 {
        let dir = format!("home/.gemini/antigravity-cli/brain/agy-{i:02}");
        let file = format!("{dir}/transcript.jsonl");
        if i == 0 {
            f.write(
                &file,
                &format!(
                    "{}\n",
                    json!({"message": "Read /workspace/skills/agy-old-skill/SKILL.md"})
                ),
            );
            fs::File::open(f.0.join(&file))
                .unwrap()
                .set_modified(old_ts)
                .unwrap();
        } else {
            f.write(&file, "{}\n");
        }
    }

    let method = f.run_json(&["method", "--json"], &[]);
    assert_eq!(method["telemetry_coverage"]["antigravity_limit"], 64);
    assert_eq!(method["telemetry_coverage"]["is_partial"], false);
    assert_eq!(
        find_skill(&method, "alt-claude-skill")["invocations_total"],
        1
    );
    assert_eq!(
        find_skill(&method, "alt-codex-skill")["invocations_total"],
        1
    );
    assert_eq!(find_skill(&method, "kiro-skill")["invocations_total"], 1);
    assert_eq!(find_skill(&method, "cursor-skill")["invocations_total"], 1);
    assert_eq!(find_skill(&method, "agy-old-skill")["invocations_total"], 1);
    assert_eq!(
        find_skill(&method, "never-used")["coverage_status"],
        "unused"
    );

    // Verify export_host_telemetry works directly too.
    let exported = method::export_host_telemetry(Some(&f.home()), None).unwrap();
    assert_eq!(exported.host, "local");
    assert!(exported.skills.contains(&"kiro-skill".to_owned()));
}

#[test]
fn ssh_host_telemetry_merge_coverage_and_advise_flows_parity() {
    let f = Fixture::new();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let now_i64 = i64::try_from(now).unwrap();

    for name in [
        "local-active",
        "remote-active",
        "historic-dormant",
        "zero-skill",
    ] {
        f.write(
            &format!("home/.agents/skills/{name}/SKILL.md"),
            &format!("---\nname: {name}\n---\n"),
        );
    }
    // Local recent invocation + historical (>30d) invocation.
    f.write(
        "home/.claude/history.jsonl",
        &format!(
            "{}\n{}\n",
            json!({"timestamp": now * 1000, "session_id": "loc-1", "display": "/local-active"}),
            json!({"timestamp": (now - 45 * 86400) * 1000, "session_id": "loc-old", "display": "/historic-dormant"}),
        ),
    );
    f.write(
        "fleet.yaml",
        r#"schema_version: "2"
rung: 3
hosts:
  local: {profile: laptop, connection: {kind: local}}
  worker: {profile: station, connection: {kind: ssh, identity: ssh-worker}}
  offline: {profile: station, connection: {kind: ssh, identity: ssh-offline}}
"#,
    );

    // Fake `sh` for local system probe in `keel advise`.
    f.executable(
        "sh",
        "#!/bin/sh\nprintf 'hostname\\tlocal\\nos\\tLinux\\narch\\tx86_64\\nram_total_bytes\\t17179869184\\nram_used_bytes\\t4294967296\\nswap_used_bytes\\t0\\nfree_disk_bytes\\t42949672960\\ngit\\tgit version 2.40.0\\n'\n",
    );

    let remote_payload = json!({
        "snapshot": {
            "host": "worker",
            "collected_at": now_i64,
            "stale": false,
            "skills": ["remote-active", "zero-skill"],
            "events": [{
                "session_id": "rem-1",
                "skill": "remote-active",
                "timestamp_bucket": now_i64 - 60,
                "harness": "codex",
                "friction": 0,
                "review_needed": false
            }],
            "counters": {},
            "counter_window_days": 30,
            "reviews": [],
            "truncated": false
        }
    });
    f.executable(
        "ssh",
        &format!(
            r#"#!/bin/sh
dest=""
cmd=""
for arg do
  cmd="$arg"
  case "$arg" in
    ssh-worker|ssh-offline) dest="$arg" ;;
  esac
done
if [ "$dest" = "ssh-offline" ]; then
  exit 1
fi
case "$cmd" in
  *"keel method telemetry --json"*)
    printf '%s\n' '{}'
    ;;
  *)
    printf 'hostname\tworker\nos\tLinux\narch\tx86_64\nram_total_bytes\t17179869184\nram_used_bytes\t4294967296\nswap_used_bytes\t0\nfree_disk_bytes\t42949672960\ngit\tgit version 2.40.0\n'
    ;;
esac
"#,
            remote_payload
        ),
    );

    let method = f.run_json(&["method", "--config", "fleet.yaml", "--json"], &[]);
    let cov = &method["telemetry_coverage"];
    assert_eq!(cov["hosts_sampled"], 2);
    assert_eq!(cov["hosts_total"], 3);
    assert_eq!(cov["hosts_missing"], json!(["offline"]));
    assert_eq!(cov["is_partial"], true);

    assert_eq!(
        find_skill(&method, "local-active")["coverage_status"],
        "active"
    );
    assert_eq!(
        find_skill(&method, "remote-active")["coverage_status"],
        "active"
    );
    assert_eq!(find_skill(&method, "remote-active")["invocations_total"], 1);
    assert_eq!(
        find_skill(&method, "historic-dormant")["coverage_status"],
        "dormant"
    );
    assert_eq!(
        find_skill(&method, "zero-skill")["coverage_status"],
        "not_seen_in_sample"
    );

    let advise = f.run_json(&["advise", "--config", "fleet.yaml", "--json"], &[]);
    let hygiene = &advise["backpass_hygiene"];
    assert_eq!(hygiene["active_skills"], 2);
    assert_eq!(hygiene["dormant_skills"], 1);
    assert_eq!(hygiene["not_seen_in_sample"], 1);
    assert_eq!(hygiene["unused_skills"], 0);
    assert_eq!(advise["method_and_skills"]["not_seen_in_sample_count"], 1);
    assert_eq!(advise["method_and_skills"]["unused_skill_count"], 0);

    // Complete fleet coverage (2/2 reachable) labels zero-count skills as "unused".
    f.write(
        "fleet-online.yaml",
        r#"schema_version: "2"
rung: 2
hosts:
  local: {profile: laptop, connection: {kind: local}}
  worker: {profile: station, connection: {kind: ssh, identity: ssh-worker}}
"#,
    );
    let complete_method = f.run_json(&["method", "--config", "fleet-online.yaml", "--json"], &[]);
    assert_eq!(complete_method["telemetry_coverage"]["hosts_sampled"], 2);
    assert_eq!(complete_method["telemetry_coverage"]["hosts_total"], 2);
    assert_eq!(complete_method["telemetry_coverage"]["is_partial"], false);
    assert_eq!(
        find_skill(&complete_method, "zero-skill")["coverage_status"],
        "unused"
    );

    let complete_advise = f.run_json(&["advise", "--config", "fleet-online.yaml", "--json"], &[]);
    assert_eq!(complete_advise["backpass_hygiene"]["active_skills"], 2);
    assert_eq!(complete_advise["backpass_hygiene"]["dormant_skills"], 1);
    assert_eq!(complete_advise["backpass_hygiene"]["not_seen_in_sample"], 0);
    assert_eq!(complete_advise["backpass_hygiene"]["unused_skills"], 1);

    // Pure helper check.
    assert_eq!(
        method::telemetry::skill_health_with_coverage(0, 0, 0, false, true),
        "not_seen_in_sample"
    );
    assert_eq!(
        method::telemetry::skill_health_with_coverage(0, 0, 0, false, false),
        "unused"
    );
}

#[test]
fn projects_classify_linked_worktrees_by_structure_and_honour_exclusions() {
    let f = Fixture::new();
    let workspace = f.0.join("home/workspace");
    let git = |dir: &std::path::Path, args: &[&str]| {
        fs::create_dir_all(dir).unwrap();
        let status = ProcessCommand::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Example",
                "-c",
                "user.email=example@example.invalid",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    // Real repositories keep their place whatever they are called.
    for name in ["wt-tools", "org/wt-nested", "scratch/clone", "scratch/kept"] {
        git(&workspace.join(name), &["init", "-q"]);
    }
    let tools = workspace.join("wt-tools");
    git(&tools, &["commit", "-qm", "seed", "--allow-empty"]);
    git(&tools, &["worktree", "add", "-q", "--detach", "../feature"]);
    git(&tools, &["worktree", "add", "-q", "--detach", "../org/fix"]);
    // A relocated Git directory is still a primary repository.
    let separate = f.0.join("separate-git-dir");
    git(
        &workspace.join("relocated"),
        &[
            "init",
            "-q",
            "--separate-git-dir",
            separate.to_str().unwrap(),
        ],
    );
    f.write(
        "home/.config/keel/workspace.toml",
        "exclude_projects = ['scratch/cl*']\n",
    );

    let report = f.run_json(&["projects", "--json"], &[]);
    let names = |linked: bool| -> Vec<&str> {
        report["projects"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["is_linked_worktree"] == linked)
            .map(|row| row["name"].as_str().unwrap())
            .collect()
    };
    assert_eq!(
        names(false),
        ["org/wt-nested", "relocated", "scratch/kept", "wt-tools"]
    );
    assert_eq!(names(true), ["feature", "org/fix"]);
    assert_eq!(report["total_projects"], 4);
}

#[test]
fn adapters_live_choices_reports_ready_configured_missing_prereq_and_disabled() {
    let f = Fixture::new();
    f.write("kb/records/DEC-2025-001.md", "# Decision\n");
    f.write(
        "fleet.yaml",
        r#"schema_version: "2"
rung: 3
hosts:
  local: {profile: laptop, connection: {kind: local}}
glass: {adapter: terminal}
knowledge: {adapter: git-markdown-fts, source_path: kb}
front_door: {adapter: external-relay, enabled: true}
voice: {enabled: true, provider: local, transport: keel-ui-webrtc, coordinator_bridge: coordinator-inbox, tier2_policy: visual-confirm}
secrets: {provider: infisical}
previews: {adapter: tailscale-serve, enabled: false, exposure: tailnet-only}
"#,
    );
    let mut fleet = keel::schema::load(&f.0.join("fleet.yaml")).unwrap();
    fleet.config_path = Some(f.0.join("fleet.yaml"));

    let choices = adapters::live_choices(Some(&fleet));
    let status_for = |slot: &str| choices.iter().find(|c| c.slot == slot).unwrap().live_status;

    assert_eq!(status_for("glass"), "ready");
    assert_eq!(status_for("knowledge"), "ready");
    assert_eq!(status_for("voice"), "configured");
    assert_eq!(status_for("secrets"), "missing_prereq");
    assert_eq!(status_for("previews"), "disabled");

    // When knowledge source_path does not exist, it reports missing_prereq.
    fleet.knowledge.source_path = Some("missing-kb".into());
    let updated = adapters::live_choices(Some(&fleet));
    assert_eq!(
        updated
            .iter()
            .find(|c| c.slot == "knowledge")
            .unwrap()
            .live_status,
        "missing_prereq"
    );
}

#[test]
fn capped_session_scan_and_stale_remote_telemetry_mark_partial_without_double_counting() {
    let f = Fixture::new();
    f.write(
        "home/.claude/skills/zero-skill/SKILL.md",
        "---\nname: zero-skill\n---\n",
    );
    f.write(
        "fleet.yaml",
        "schema_version: '2'\nrung: 2\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n  worker: {profile: station, connection: {kind: ssh, identity: ssh-worker}}\n",
    );
    // 101 sessions exceeds SESSION_FILES (100) so `keel method telemetry` must mark `truncated: true`.
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for idx in 0..101 {
        f.write(
            &format!("home/.claude/projects/sess-{idx:03}.jsonl"),
            &format!(
                "{{\"timestamp\":{now_secs},\"sessionId\":\"sess-{idx:03}\",\"message\":\"hello\"}}\n"
            ),
        );
    }

    let telemetry = f.run_json(
        &["method", "telemetry", "--config", "fleet.yaml", "--json"],
        &[],
    );
    assert_eq!(telemetry["snapshot"]["truncated"], true);
    assert_eq!(
        telemetry["usage"]["zero-skill"]["coverage_status"],
        "not_seen_in_sample"
    );

    // Remote host returns stale=true with 0 events; controller must propagate is_partial=true -> not_seen_in_sample.
    let stale_payload = serde_json::json!({
        "host": "worker",
        "collected_at": now_secs,
        "stale": true,
        "skills": ["zero-skill"],
        "events": [],
        "counters": {},
        "reviews": [],
        "truncated": false
    });
    f.executable(
        "ssh",
        &format!(
            r#"#!/bin/sh
for arg in "$@"; do cmd="$arg"; done
case "$cmd" in
  *"keel method telemetry --json"*) printf '%s\n' '{}' ;;
  *) printf 'hostname\tworker\nos\tLinux\narch\tx86_64\nram_total_bytes\t17179869184\nram_used_bytes\t4294967296\nswap_used_bytes\t0\nfree_disk_bytes\t42949672960\ngit\tgit version 2.40.0\n' ;;
esac
"#,
            stale_payload
        ),
    );
    let method = f.run_json(&["method", "--config", "fleet.yaml", "--json"], &[]);
    assert_eq!(method["telemetry_coverage"]["is_partial"], true);
    assert_eq!(
        find_skill(&method, "zero-skill")["coverage_status"],
        "not_seen_in_sample"
    );

    // Under complete coverage, one never-invoked skill counts ONLY in unused (never dormant).
    let complete = Fixture::new();
    complete.write(
        "home/.claude/skills/zero-skill/SKILL.md",
        "---\nname: zero-skill\n---\n",
    );
    complete.write(
        "home/.claude/projects/sess-0.jsonl",
        &format!("{{\"timestamp\":{now_secs},\"sessionId\":\"sess-0\",\"message\":\"hello\"}}\n"),
    );
    complete.write(
        "fleet.yaml",
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n",
    );
    let advise = complete.run_json(&["advise", "--config", "fleet.yaml", "--json"], &[]);
    assert_eq!(advise["method_and_skills"]["dormant_skill_count"], 0);
    assert_eq!(advise["method_and_skills"]["unused_skill_count"], 1);
    assert_eq!(advise["backpass_hygiene"]["dormant_skills"], 0);
    assert_eq!(advise["backpass_hygiene"]["unused_skills"], 1);
}
