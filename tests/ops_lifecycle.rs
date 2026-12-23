use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

static NEXT: AtomicUsize = AtomicUsize::new(0);

const FLEET: &str = r#"
schema_version: "2"
rung: 3
hosts:
  local-host: {profile: station, connection: {kind: local}}
  build-host: {profile: linux-worker, connection: {kind: ssh, identity: relay.example.ts.net}}
topology:
  control_plane: {host: local-host, label: Private console, adapter: private-cli, exposure: tailscale-serve, url: "https://console.example.org"}
schedules:
  - id: audit
    host: all
    kind: inspect-clean
    cron: "*/15 4 * * mon-fri"
knowledge:
  source_path: /home/example/knowledge
"#;

#[test]
fn retro_schedule_uses_absolute_builtin_on_both_platforms() {
    let fixture = Fixture::new();
    fixture.write(
        "fleet.yaml",
        &FLEET.replace("kind: inspect-clean", "kind: backpass"),
    );
    let output = fixture.run(&[
        "schedule",
        "render",
        "--config",
        "fleet.yaml",
        "--output-dir",
        "units",
        "--apply",
    ]);
    assert!(output.status.success(), "{output:?}");
    for path in [
        "units/local-host/io.keel.audit.plist",
        "units/build-host/io.keel.audit.service",
    ] {
        let unit = fs::read_to_string(fixture.0.join(path)).unwrap();
        if path.ends_with(".service") {
            assert!(unit.contains("/usr/local/bin/keel"));
            assert!(!unit.contains("--config"));
            assert!(!unit.contains(env!("CARGO_BIN_EXE_keel")));
        } else {
            assert!(unit.contains(env!("CARGO_BIN_EXE_keel")));
            assert!(unit.contains("--config"));
        }
        assert!(unit.contains("retro") && unit.contains("digest"));
        assert!(!unit.contains("keel-job-") && !unit.contains("/usr/bin/env"));
    }
    fixture.write(
        "fleet.yaml",
        &FLEET.replace("knowledge:", "  - id: unsupported\n    host: all\n    kind: fork-sync\n    cron: '0 2 * * *'\nknowledge:"),
    );
    let output = fixture.run(&[
        "schedule",
        "render",
        "--config",
        "fleet.yaml",
        "--output-dir",
        "unsupported",
        "--apply",
    ]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("unimplemented"));
    let list = fixture.run(&["schedule", "list", "--config", "fleet.yaml", "--json"]);
    assert!(list.status.success());
    assert!(list.stderr.is_empty());
    let rows: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "unsupported" && row["status"] == "unimplemented")
    );
    let next = fixture.json(&["schedule", "next", "--config", "fleet.yaml", "--json"]);
    assert_eq!(next["skipped"][0]["status"], "unimplemented");
    assert!(
        next["schedules"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["id"] != "unsupported")
    );
    let validation = fixture.run(&["validate", "--config", "fleet.yaml", "--json"]);
    assert!(validation.status.success());
    assert!(validation.stderr.is_empty());
    let validation: Value = serde_json::from_slice(&validation.stdout).unwrap();
    assert_eq!(validation["warnings"].as_array().unwrap().len(), 1);
    assert!(
        fixture
            .0
            .join("unsupported/local-host/io.keel.audit.plist")
            .exists()
    );
    assert!(
        !fixture
            .0
            .join("unsupported/local-host/io.keel.unsupported.plist")
            .exists()
    );
}

#[test]
fn notify_and_retro_schedules_render_together() {
    let schema: Value = serde_json::from_str(include_str!("../schema/fleet-v2.json")).unwrap();
    let kinds = schema["$defs"]["ScheduleKind"]["enum"].as_array().unwrap();
    for kind in ["backpass", "retro", "notify-eval"] {
        assert!(kinds.iter().any(|value| value == kind), "{kind}");
    }

    let fixture = Fixture::new();
    fixture.write(
        "fleet.yaml",
        &FLEET.replace("kind: inspect-clean", "kind: retro").replace(
            "knowledge:",
            "  - id: notify\n    host: local-host\n    kind: notify-eval\n    cron: '*/5 * * * *'\nknowledge:",
        ),
    );
    let plan = fixture.json(&["schedule", "render", "--config", "fleet.yaml", "--json"]);
    assert_eq!(plan["warnings"].as_array().unwrap().len(), 0);
    let unit = |name: &str| {
        plan["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["path"] == name)
            .and_then(|file| file["content"].as_str())
            .unwrap()
    };
    assert!(
        unit("local-host/io.keel.notify.plist")
            .contains("<string>notify</string><string>eval</string><string>--config</string>")
    );
    assert!(
        unit("local-host/io.keel.audit.plist")
            .contains("<string>retro</string><string>digest</string>")
    );
    let list = fixture.json(&["schedule", "list", "--config", "fleet.yaml", "--json"]);
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .all(|row| row["status"] == "implemented")
    );
}

#[test]
fn retro_schedule_preserves_stable_symlink_install() {
    let fixture = Fixture::new();
    let link = fixture.0.join("bin/keel");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_keel"), &link).unwrap();
    for kind in ["retro", "inspect-clean", "watch-resources", "state-backup"] {
        fixture.write(
            "fleet.yaml",
            &FLEET.replace("kind: inspect-clean", &format!("kind: {kind}")),
        );
        let output = Command::new(&link)
            .current_dir(&fixture.0)
            .env("HOME", &fixture.0)
            .env_remove("CODEX_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .args(["schedule", "render", "--config", "fleet.yaml"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{kind}: {output:?}");
        if kind == "retro" {
            assert!(String::from_utf8_lossy(&output.stdout).contains(link.to_str().unwrap()));
        }
    }
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "keel-ops-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let fixture = Self(path.canonicalize().unwrap());
        for dir in ["bin", ".codex", ".npm", "active", "receipts"] {
            fs::create_dir(fixture.0.join(dir)).unwrap();
        }
        fixture.write("fleet.yaml", FLEET);
        fixture
    }

    fn write(&self, path: &str, content: &str) {
        fs::write(self.0.join(path), content).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .current_dir(&self.0)
            // Inherited variables such as Cargo's CARGO_HOME relocate caches to the host.
            .env_clear()
            .env("HOME", &self.0)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.0.join("bin").display()),
            )
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn cleanup_previews_then_backs_up_and_prunes_only_dead_projects() {
    let fixture = Fixture::new();
    fixture.write("bin/uname", "#!/bin/sh\nprintf 'Darwin\\n'\n");
    fs::set_permissions(
        fixture.0.join("bin/uname"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    fixture.write(
        "bin/npm",
        "#!/bin/sh\n[ \"$1 $2 $3\" = 'cache clean --force' ]\n",
    );
    fs::set_permissions(fixture.0.join("bin/npm"), fs::Permissions::from_mode(0o700)).unwrap();
    let before = format!(
        "# keep this comment\n[projects.\"{0}/dead\"]\ntrust_level = 'trusted'\n[projects.\"{0}/active\"]\ntrust_level = 'trusted'\n",
        fixture.0.display()
    );
    fixture.write(".codex/config.toml", &before);
    let preview = fixture.json(&["inspect", "--clean", "--json"]);
    assert_eq!(preview["status"], "planned");
    assert!(!fixture.0.join(".npm/.metadata_never_index").exists());
    assert!(!fixture.0.join(".codex/config.toml.bak").exists());
    let receipt = fixture.json(&["inspect", "--clean", "--apply", "--json"]);
    assert_eq!(receipt["status"], "applied");
    assert!(fixture.0.join(".npm/.metadata_never_index").is_file());
    assert_eq!(
        fs::read_to_string(fixture.0.join(".codex/config.toml.bak")).unwrap(),
        before
    );
    let after = fs::read_to_string(fixture.0.join(".codex/config.toml")).unwrap();
    assert!(after.contains("# keep this comment"));
    assert!(after.contains("/active"));
    assert!(!after.contains("/dead"));
}

#[test]
fn cleanup_follows_relocated_caches_and_marks_discovered_worktree_pools() {
    let fixture = Fixture::new();
    for (tool, body) in [
        ("uname", "printf 'Darwin\\n'"),
        ("npm", "exit 0"),
        ("uv", "exit 0"),
    ] {
        let path = format!("bin/{tool}");
        fixture.write(&path, &format!("#!/bin/sh\n{body}\n"));
        fs::set_permissions(fixture.0.join(path), fs::Permissions::from_mode(0o700)).unwrap();
    }
    for worktree in [
        ".tool/pools/a/one",
        ".tool/pools/b/two",
        ".single",
        "visible/three",
    ] {
        let dir = fixture.0.join(worktree);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".git"), "gitdir: /missing/worktrees/x\n").unwrap();
    }
    for dir in [
        "moved-npm/_cacache",
        ".cache/uv",
        "extra pool",
        ".config/keel",
    ] {
        fs::create_dir_all(fixture.0.join(dir)).unwrap();
    }
    fixture.write(
        ".config/keel/workspace.toml",
        "managed_dirs = ['~/extra pool']\n",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["inspect", "--clean", "--json"])
        .current_dir(&fixture.0)
        .env_clear()
        .env("HOME", &fixture.0)
        .env("npm_config_cache", fixture.0.join("moved-npm"))
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", fixture.0.join("bin").display()),
        )
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let plan: Value = serde_json::from_slice(&output.stdout).unwrap();
    let paths = |kind: &str| -> Vec<String> {
        let mut paths: Vec<_> = plan["actions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|action| action["kind"] == kind)
            .map(|action| {
                let path = PathBuf::from(action["path"].as_str().unwrap());
                let rel = path.strip_prefix(&fixture.0).unwrap();
                rel.to_str().unwrap().to_owned()
            })
            .collect();
        paths.sort();
        paths
    };
    assert_eq!(paths("clean_cache"), [".cache/uv", "moved-npm/_cacache"]);
    assert_eq!(
        paths("add_spotlight_marker"),
        [
            ".cache/uv/.metadata_never_index",
            ".tool/pools/.metadata_never_index",
            "extra pool/.metadata_never_index",
            "moved-npm/.metadata_never_index",
        ]
    );
}

#[test]
fn schedules_render_both_platforms_and_find_next_due_time() {
    let fixture = Fixture::new();
    let query = [
        "schedule",
        "render",
        "--config",
        "fleet.yaml",
        "--output-dir",
        "units",
    ];
    assert!(fixture.run(&query).status.success());
    assert!(!fixture.0.join("units").exists());
    assert!(
        fixture
            .run(&[query.as_slice(), &["--apply"]].concat())
            .status
            .success()
    );
    let mac = fs::read_to_string(fixture.0.join("units/local-host/io.keel.audit.plist")).unwrap();
    let service =
        fs::read_to_string(fixture.0.join("units/build-host/io.keel.audit.service")).unwrap();
    let timer = fs::read_to_string(fixture.0.join("units/build-host/io.keel.audit.timer")).unwrap();
    assert!(mac.starts_with("<?xml") && mac.contains("<key>StartCalendarInterval</key>"));
    if cfg!(target_os = "macos") {
        let verified = Command::new("/usr/bin/plutil")
            .arg("-lint")
            .arg(fixture.0.join("units/local-host/io.keel.audit.plist"))
            .output()
            .unwrap();
        assert!(verified.status.success(), "{verified:?}");
    }

    assert!(service.contains("ExecStart=") && service.contains("inspect"));
    assert!(timer.contains("OnCalendar=Mon,Tue,Wed,Thu,Fri *-*-* 04:00,15,30,45:00"));
    let next = fixture.json(&[
        "schedule",
        "next",
        "--config",
        "fleet.yaml",
        "--now",
        "2026-12-04T04:45:00Z",
        "--json",
    ]);
    assert_eq!(next["next_at"], "2026-12-07T04:00:00Z");
    assert_eq!(next["schedules"].as_array().unwrap().len(), 2);
    assert!(
        !fixture
            .run(&[
                "schedule",
                "render",
                "--config",
                "fleet.yaml",
                "--output-dir",
                "../outside",
                "--apply"
            ])
            .status
            .success()
    );
}

#[test]
fn yield_card_counts_receipts_and_escapes_html_evidence() {
    let fixture = Fixture::new();
    for (name, body) in [
        (
            "cleanup",
            r#"{"kind":"cleanup","status":"applied","bytes_reclaimed":42}"#,
        ),
        (
            "upgrade",
            r#"{"component":"console","target_sha":"abc","mode":"apply","status":"upgraded","hosts":[]}"#,
        ),
        (
            "backpass",
            r#"{"kind":"backpass","skill_proposals_filed":3}"#,
        ),
        (
            "summary",
            r#"{"kind":"session","id":"<img src=x>","tasks_completed":1,"prs_opened":2,"gate_passed":1,"gate_failed":1,"governor_alerts":2}"#,
        ),
    ] {
        fixture.write(&format!("receipts/{name}.json"), body);
    }
    let query = [
        "report",
        "--receipts-dir",
        "receipts",
        "--html-out",
        "card.html",
    ];
    let report = fixture.json(&[query.as_slice(), &["--json"]].concat());
    assert_eq!(report["gate_pass_rate"], 0.5);
    assert_eq!(report["bytes_reclaimed"], 42);
    assert_eq!(report["skill_proposals_filed"], 3);
    assert_eq!(report["governor_alerts"], 2);
    assert_eq!(report["upgrades_completed"], 1);
    let html = fs::read_to_string(fixture.0.join("card.html")).unwrap();
    assert!(html.contains("&lt;img src=x&gt;"));
    let output = fixture.run(&["report", "--receipts-dir", "receipts"]);
    assert!(String::from_utf8_lossy(&output.stdout).contains("Factory Yield Card"));
}

#[test]
fn public_export_projects_typed_settings_and_blocks_leaks() {
    let fixture = Fixture::new();
    let query = ["export", "--config", "fleet.yaml", "--public"];
    fixture.write(
        "fleet.yaml",
        &FLEET.replace(
            "profile: station",
            "profile: station, tracing_endpoint: 'http://internal-trace.example:4318', coordinator_checkout: '/srv/internal-checkout'",
        ),
    );
    let output = fixture.run(&query);
    assert!(output.status.success(), "{output:?}");
    let yaml = String::from_utf8(output.stdout).unwrap();
    assert!(!yaml.contains("relay.example.ts.net"));
    assert!(!yaml.contains("/home/example"));
    assert!(!yaml.contains("local-host"));
    assert!(!yaml.contains("internal-trace.example"));
    assert!(!yaml.contains("internal-checkout"));
    assert!(!yaml.contains("console.example.org"));
    assert!(!yaml.contains("Private console"));
    assert!(!yaml.contains("private-cli"));
    for value in [
        "x.example.ts.net",
        "acct@example.invalid",
        "sk-example",
        concat!("gh", "p_example"),
        concat!("AK", "IA0123"),
        "192.168.1.2",
    ] {
        fixture.write(
            "fleet.yaml",
            &FLEET.replace(
                "kind: inspect-clean",
                &format!("kind: backpass\n    target_repos: ['{value}']"),
            ),
        );
        assert!(
            !fixture.run(&query).status.success(),
            "export accepted {value}"
        );
    }
}

#[test]
fn eject_preserves_data_and_previews_owned_timer_unregister() {
    let fixture = Fixture::new();
    for path in ["active/.git", "SKILL.md", "knowledge.md"] {
        fixture.write(path, "keep");
    }
    let plan = fixture.json(&["eject", "--config", "fleet.yaml", "--json"]);
    assert_eq!(plan["status"], "planned");
    assert_eq!(plan["preserved"]["repositories"], true);
    assert_eq!(plan["preserved"]["git_history"], true);
    assert_eq!(plan["preserved"]["markdown_skills"], true);
    assert_eq!(plan["preserved"]["kb_records"], true);
    let actions = plan["actions"].as_array().unwrap();
    assert!(
        actions
            .iter()
            .any(|action| action["argv"][0] == "launchctl")
    );
    assert!(
        actions
            .iter()
            .any(|action| action["argv"][0] == "systemctl")
    );
    for path in ["active/.git", "SKILL.md", "knowledge.md"] {
        assert_eq!(fs::read_to_string(fixture.0.join(path)).unwrap(), "keep");
    }
}

#[test]
fn cleanup_keeps_git_cache_and_preserves_earlier_backups() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.0.join(".npm/_cacache/checkout/.git")).unwrap();
    fixture.write(".npm/_cacache/checkout/dirty.txt", "uncommitted");
    fixture.write("bin/npm", "#!/bin/sh\nexit 7\n");
    fs::set_permissions(fixture.0.join("bin/npm"), fs::Permissions::from_mode(0o700)).unwrap();
    let mut earlier = String::new();
    for name in ["first-gone", "second-gone"] {
        let before = format!(
            "[projects.\"{}/{name}\"]\ntrust_level = 'trusted'\n",
            fixture.0.display()
        );
        fixture.write(".codex/config.toml", &before);
        let result = fixture.json(&["inspect", "--clean", "--apply", "--json"]);
        assert_eq!(result["status"], "applied");
        assert!(
            !result["plan"]["actions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["kind"] == "clean_cache")
        );
        if earlier.is_empty() {
            earlier = before;
        } else {
            assert_eq!(
                fs::read_to_string(fixture.0.join(".codex/config.toml.bak.1")).unwrap(),
                before
            );
        }
    }
    assert_eq!(
        fs::read_to_string(fixture.0.join(".codex/config.toml.bak")).unwrap(),
        earlier
    );
    assert_eq!(
        fs::read_to_string(fixture.0.join(".npm/_cacache/checkout/dirty.txt")).unwrap(),
        "uncommitted"
    );
}

#[test]
fn schedule_does_not_write_into_symlinked_host_directory() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.0.join("units")).unwrap();
    std::os::unix::fs::symlink(fixture.0.join("active"), fixture.0.join("units/local-host"))
        .unwrap();
    let output = fixture.run(&[
        "schedule",
        "render",
        "--config",
        "fleet.yaml",
        "--output-dir",
        "units",
        "--apply",
        "--json",
    ]);
    assert!(!output.status.success());
    assert_eq!(fs::read_dir(fixture.0.join("active")).unwrap().count(), 0);
    assert!(!fixture.0.join("units/build-host").exists());
}

#[test]
fn report_refuses_oversize_and_linked_receipts() {
    let fixture = Fixture::new();
    fixture.write("receipts/large.json", &" ".repeat(65_537));
    let query = ["report", "--receipts-dir", "receipts", "--json"];
    let output = fixture.run(&query);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("65536"));
    fs::remove_file(fixture.0.join("receipts/large.json")).unwrap();
    fixture.write("unrelated.json", "{}");
    std::os::unix::fs::symlink(
        fixture.0.join("unrelated.json"),
        fixture.0.join("receipts/link.json"),
    )
    .unwrap();
    assert!(!fixture.run(&query).status.success());
}

#[test]
fn eject_apply_unregisters_owned_local_timer_and_direct_hooks() {
    let fixture = Fixture::new();
    let render = fixture.run(&[
        "schedule",
        "render",
        "--config",
        "fleet.yaml",
        "--output-dir",
        "units",
        "--apply",
    ]);
    assert!(render.status.success(), "{render:?}");
    let (directory, name, generated, tool, script) = if cfg!(target_os = "macos") {
        (
            "Library/LaunchAgents",
            "io.keel.audit.plist",
            "units/local-host",
            "launchctl",
            "#!/bin/sh\n[ \"$1 $2\" = 'unload -w' ] && printf '%s\\n' \"$3\" > \"$HOME/calls\"\n",
        )
    } else {
        (
            ".config/systemd/user",
            "io.keel.audit.timer",
            "units/build-host",
            "systemctl",
            "#!/bin/sh\ncase \"$1 $2\" in\n'--user show') printf '%s\\n' \"$HOME/.config/systemd/user/$6\";;\n'--user disable') printf '%s\\n' \"$5\" > \"$HOME/calls\";;\n*) exit 2;; esac\n",
        )
    };
    fs::create_dir_all(fixture.0.join(directory)).unwrap();
    let unit = fixture.0.join(directory).join(name);
    fs::copy(fixture.0.join(generated).join(name), &unit).unwrap();
    fixture.write(&format!("bin/{tool}"), script);
    fs::set_permissions(
        fixture.0.join("bin").join(tool),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let hooks = r#"{"hooks":{"PreToolUse":[{"matcher":"Write","hooks":[{"type":"command","command":"keel hook pre-tool-use"},{"type":"command","command":"other-tool"}]}]},"extra":true}"#;
    fixture.write(".codex/hooks.json", hooks);
    fixture.write("active/.git", "keep Git metadata");
    fixture.write("active/SKILL.md", "keep skills");
    fixture.write("active/knowledge.md", "keep knowledge");

    let preview = fixture.json(&["eject", "--dry-run", "--json"]);
    assert_eq!(
        preview["actions"][1]["registrations"][0]["event"],
        "PreToolUse"
    );
    assert!(!fixture.0.join("calls").exists());
    assert_eq!(
        fs::read_to_string(fixture.0.join(".codex/hooks.json")).unwrap(),
        hooks
    );
    let receipt = fixture.json(&["eject", "--apply", "--json"]);
    assert_eq!(receipt["status"], "applied");
    assert!(
        fs::read_to_string(fixture.0.join("calls"))
            .unwrap()
            .contains(name)
    );
    assert!(unit.is_file());
    assert_eq!(
        fs::read_to_string(fixture.0.join(".codex/hooks.json.bak")).unwrap(),
        hooks
    );
    let after = fs::read_to_string(fixture.0.join(".codex/hooks.json")).unwrap();
    assert!(
        after.contains("other-tool") && after.contains("extra") && !after.contains("keel hook")
    );
    for path in ["active/.git", "active/SKILL.md", "active/knowledge.md"] {
        assert!(
            fs::read_to_string(fixture.0.join(path))
                .unwrap()
                .starts_with("keep ")
        );
    }
}
