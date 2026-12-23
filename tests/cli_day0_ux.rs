use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "keel-day0-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        for path in ["repo", "xdg/keel", ".config/keel"] {
            fs::create_dir_all(root.join(path)).unwrap();
        }
        Self(root)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", self.0.join("xdg"))
            .env_remove("REX_SERVER")
            .env_remove("XDG_RUNTIME_DIR")
            .current_dir(self.0.join("repo"));
        command
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.command().args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn config(&self, dir: &str, id: &str) -> PathBuf {
        let path = self.0.join(dir).join("fleet.yaml");
        fs::write(&path, format!("schema_version: '2'\nrung: 1\nhosts:\n  {id}:\n    profile: laptop\n    connection: {{kind: local}}\n")).unwrap();
        path
    }

    fn host(&self) -> String {
        let json: Value =
            serde_json::from_str(&self.run(&["workers", "backends", "--json"])).unwrap();
        json[0]["host"].as_str().unwrap().to_owned()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn bare_cli_shows_local_readiness_without_reading_or_writing_repo_config() {
    let home = Home::new();
    let text = home.run(&[]);
    for expected in [
        env!("CARGO_PKG_VERSION"),
        "Host local",
        "Session backends",
        "Config   none",
        "keel init --write",
        "keel status",
        "keel run --",
        "keel doctor",
        #[cfg(feature = "ui")]
        "keel ui",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(
        ["GREEN", "YELLOW", "RED"]
            .iter()
            .any(|state| text.contains(state))
    );
    assert!(text.lines().count() <= 20);
    assert!(!home.0.join(".keel").exists());
    assert!(!home.0.join("repo/fleet.yaml").exists());
    home.config("repo", "untrusted");
    assert_eq!(home.host(), "local");
    assert!(home.run(&[]).contains("Host local"));
}

#[test]
fn explicit_config_wins_and_nonempty_xdg_never_falls_back_to_home() {
    let home = Home::new();
    home.config("repo", "explicit");
    home.config(".config/keel", "fallback");
    assert_eq!(home.host(), "local");
    let xdg = home.config("xdg/keel", "trusted");
    for xdg_value in [None, Some("")] {
        let mut cmd = home.command();
        cmd.env_remove("XDG_CONFIG_HOME");
        if let Some(value) = xdg_value {
            cmd.env("XDG_CONFIG_HOME", value);
        }
        let output = cmd
            .args(["workers", "backends", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let json: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json[0]["host"], "fallback");
    }
    assert_eq!(home.host(), "trusted");
    assert!(home.run(&[]).contains(xdg.to_str().unwrap()));
    for (args, id) in [
        (&["status", "--json"][..], "trusted"),
        (
            &["status", "--config", "fleet.yaml", "--json"][..],
            "explicit",
        ),
    ] {
        let json: Value = serde_json::from_str(&home.run(args)).unwrap();
        assert_eq!(json["hosts"][0]["id"], id);
    }
}

#[test]
fn unsafe_files_links_and_relative_xdg_are_ignored() {
    let home = Home::new();
    home.config(".config/keel", "fallback");
    let file = home.config("xdg/keel", "unsafe");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
    assert_eq!(home.host(), "local");
    fs::remove_file(&file).unwrap();
    symlink(home.config("repo", "untrusted"), &file).unwrap();
    assert_eq!(home.host(), "local");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert_eq!(home.host(), "local");
    fs::create_dir(home.0.join("repo/keel")).unwrap();
    home.config("repo/keel", "relative");
    let output = home.command().env("XDG_CONFIG_HOME", ".").output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Host local"));
}

#[test]
fn dashboard_and_reap_warn_and_stay_local_when_discovery_fails() {
    let home = Home::new();
    home.config(".config/keel", "fallback");
    let file = home.config("xdg/keel", "unsafe");
    for mode in [0o666, 0o000, 0o600] {
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        if mode == 0o600 {
            fs::write(&file, "invalid: [").unwrap();
        }
        for args in [&[][..], &["workers", "reap", "--json"]] {
            let output = home.command().args(args).output().unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("keel doctor"),
                "{output:?}"
            );
            if args.is_empty() {
                assert!(String::from_utf8_lossy(&output.stdout).contains("Host local"));
            } else {
                let json: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(json["dry_run"], true);
            }
        }
    }
    let explicit = home
        .command()
        .args(["workers", "reap", "--config"])
        .arg(file)
        .output()
        .unwrap();
    assert!(!explicit.status.success());
}

#[test]
fn mcp_uses_discovered_config_and_keeps_parse_failures_private() {
    let home = Home::new();
    fs::write(home.0.join("xdg/keel/fleet.yaml"), "private_marker: [").unwrap();
    let mut child = home
        .command()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"keel_governor_status","arguments":{}}});
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    let text = json["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Diagnostic unavailable"), "{text}");
    assert!(!text.contains("private_marker"));
}

#[test]
fn help_is_curated_and_full_catalog_keeps_power_commands_callable() {
    let home = Home::new();
    assert_eq!(home.run(&["-V"]), home.run(&["--version"]));
    let help = home.run(&["--help"]);
    let commands = help
        .split_once("Commands:\n")
        .unwrap()
        .1
        .split_once("\nOptions:")
        .unwrap()
        .0;
    let listed: Vec<_> = commands
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    assert_eq!(
        listed,
        [
            "init",
            "status",
            "run",
            "workers",
            "cleanup",
            "decisions",
            #[cfg(feature = "ui")]
            "ui",
            "doctor",
            "stop"
        ]
    );
    assert!(help.contains("keel help-all"));
    assert!(
        help.contains("dashboard") && help.contains("exits 0"),
        "{help}"
    );
    let full = home.run(&["help-all"]);
    for name in [
        "replay",
        "backpass",
        "loop",
        "proposals",
        "governor",
        "mcp",
        "plan",
        "apply",
        "traces",
        "dispatch",
    ] {
        assert!(!listed.contains(&name), "{name}");
        assert!(
            full.lines()
                .any(|line| line.split_whitespace().next() == Some(name)),
            "{name}"
        );
        assert!(home.run(&[name, "--help"]).contains("Usage:"));
    }
    assert!(!full.contains("_run-job") && !full.contains("_exec-worker"));
    assert!(home.run(&["help", "governor"]).contains("status"));
    assert!(
        home.run(&["proposals", "status", "--help"])
            .contains("--store")
    );
}

#[test]
fn discovered_invalid_policy_is_reported_by_fleet_commands() {
    let home = Home::new();
    let config = home.config("xdg/keel", "trusted");
    fs::write(
        config,
        "schema_version: '2'\nrung: 1\nhosts: {}\nunknown_fixture_field: true\n",
    )
    .unwrap();
    for args in [
        &["workers", "--json"][..],
        &["doctor", "--json"],
        &["cleanup", "--host", "trusted", "--dry-run", "--json"],
        &["housekeep", "--host", "trusted", "--dry-run", "--json"],
        &["governor", "status", "--json"],
        &["watch", "--once", "--json"],
        &["inspect", "--json"],
        &["network", "--json"],
        &["accounts", "--json"],
        &["decisions", "--json"],
        &["proposals", "--json"],
        #[cfg(feature = "ui")]
        &["ui", "--once-json"],
    ] {
        let output = home.command().args(args).output().unwrap();
        assert!(!output.status.success(), "{args:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("unknown field"), "{args:?}: {output:?}");
    }
}

#[test]
fn init_write_rejects_untrusted_parents_and_invalid_xdg() {
    let home = Home::new();
    let linked = home.0.join("linked");
    symlink(home.0.join("repo"), &linked).unwrap();
    let writable = home.0.join("xdg/keel");
    fs::set_permissions(&writable, fs::Permissions::from_mode(0o777)).unwrap();
    for base in [linked, home.0.join("xdg")] {
        let output = home
            .command()
            .env("XDG_CONFIG_HOME", &base)
            .args(["init", "--write"])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("XDG_CONFIG_HOME"));
        assert!(!base.join("keel/fleet.yaml").exists());
    }
    for invalid_xdg in [".", "/tmp/../xdg"] {
        let output = home
            .command()
            .env("XDG_CONFIG_HOME", invalid_xdg)
            .args(["init", "--write"])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{invalid_xdg}: {output:?}");
        assert!(!home.0.join(".config/keel/fleet.yaml").exists());
    }
    let output = home
        .command()
        .env("XDG_CONFIG_HOME", "")
        .args(["init", "--write"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(home.0.join(".config/keel/fleet.yaml").is_file());
    assert!(!home.0.join("repo/keel").exists());
}

#[test]
fn init_writes_are_human_by_default_and_preview_stays_yaml() {
    let home = Home::new();
    assert!(home.run(&["init"]).contains("schema_version:"));
    for (args, path, next) in [
        (&["init", "--write"][..], "keel/fleet.yaml", "keel status"),
        (
            &["init", "--output", "local.yaml", "--apply"],
            "local.yaml",
            "keel status --config",
        ),
    ] {
        let text = home.run(args);
        for expected in [path, next, "laptop", "workers", "GiB", "MiB"] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(text.lines().count() <= 6 && !text.contains("hardware"));
    }
    let receipt: Value =
        serde_json::from_str(&home.run(&["init", "--output", "other.yaml", "--apply", "--json"]))
            .unwrap();
    assert_eq!(receipt["applied"], true);
    assert!(receipt["hardware"].is_object());
}

#[test]
fn doctor_diagnoses_bad_roots_and_unreadable_files_alongside_local_checks() {
    let home = Home::new();
    let path = home.config("xdg/keel", "ignored");
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
    for base in [PathBuf::from("relative"), home.0.join("xdg")] {
        let output = home
            .command()
            .env("XDG_CONFIG_HOME", base)
            .args(["doctor", "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let rows = report["checks"].as_array().unwrap();
        assert_eq!(rows[0]["id"], "fleet_config");
        assert_eq!(rows[0]["outcome"], "fail");
        assert!(
            rows[0]["fix_hint"]
                .as_str()
                .unwrap()
                .contains("keel doctor")
        );
        assert!(rows.iter().any(|row| row["id"] == "free_disk"));
    }
}

#[test]
fn recovery_hints_and_resume_work_without_json() {
    let home = Home::new();
    home.run(&["stop", "--pause"]);
    let hint = "Run keel stop --clear to resume.";
    assert!(home.run(&["stop", "--status"]).contains(hint));
    for (args, code, expected) in [
        (&["run", "--", "true"][..], 125, hint),
        (&["run", "echo", "hi"], 2, "keel run -- echo"),
        (
            &["status", "--config", "missing.yaml"],
            1,
            "config file not found: missing.yaml",
        ),
        (
            &["workers", "--host", "absent"],
            1,
            "unknown host 'absent' — run keel host list",
        ),
    ] {
        let output = home.command().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(code));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("control_stop_active"));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{output:?}"
        );
    }
    assert!(home.run(&["stop", "--resume"]).contains("Paused: false"));
    assert!(!home.run(&["stop", "--status"]).contains(hint));
}

#[test]
fn completion_follows_public_commands_and_stops_at_literal_arguments() {
    let home = Home::new();
    for shell in ["bash", "zsh", "fish"] {
        let script = home.run(&["completions", shell]);
        for name in ["housekeep", "inbox", "skill-review", "--resume"] {
            assert!(script.contains(name), "{shell}: {name}");
        }
        assert!(!script.contains("_run-job") && !script.contains("_exec-worker"));
    }
    let script = home.run(&["completions", "bash"]);
    fs::write(home.0.join("repo/complete.bash"), script).unwrap();
    for (line, expected) in [
        ("governor status --j", "--json"),
        ("hous", "housekeep"),
        ("housekeep --dry", "--dry-run"),
        ("workers --config reap backends --j", "--json"),
        ("run -- --j", ""),
        ("stop --res", "--resume"),
    ] {
        let output = Command::new("bash").current_dir(home.0.join("repo")).args(["-c", &format!("source complete.bash; COMP_WORDS=(keel {line}); COMP_CWORD=$((${{#COMP_WORDS[@]}}-1)); _keel_complete; printf '%s' \"${{COMPREPLY[*]}}\"")]).output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected, "{line}");
    }
}

#[test]
fn decision_details_are_visible_and_json_keeps_its_command() {
    let home = Home::new();
    let sh = home.0.join("sh");
    fs::write(&sh, r#"#!/bin/sh
printf 'hostname\tfixture\nos\tLinux\narch\tx86_64\nswap_used_bytes\t4294967296\npsi_some_avg10\t20\n'
"#).unwrap();
    fs::set_permissions(sh, fs::Permissions::from_mode(0o700)).unwrap();
    let run = |args: &[&str]| {
        let output = home
            .command()
            .env("PATH", format!("{}:/usr/bin:/bin", home.0.display()))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let text = run(&["decisions"]);
    let report: Value = serde_json::from_str(&run(&["decisions", "--json"])).unwrap();
    let item = &report["items"][0];
    assert_eq!(item["command_hint"], "keel doctor --json");
    for field in [
        "[urgent] host_swap:local",
        "Why",
        "Next",
        "keel doctor",
        item["title"].as_str().unwrap(),
    ] {
        assert!(text.contains(field), "{text}");
    }
    assert!(!text.contains("--json"));
    assert!(
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains(item["why"].as_str().unwrap())
    );
}

#[test]
fn day_zero_help_and_plain_tables_fit_a_terminal() {
    let home = Home::new();
    for name in [
        "init",
        "run",
        "stop",
        "workers",
        "cleanup",
        "status",
        "decisions",
        "doctor",
        #[cfg(feature = "ui")]
        "ui",
    ] {
        let text = home.run(&[name, "--help"]);
        for line in text.lines() {
            assert!(line.chars().count() <= 80, "{line}");
        }
    }
    assert!(
        home.run(&["cleanup", "--dry-run", "--root", "."])
            .starts_with("cleanup [")
    );
    let workers = home.run(&["workers"]);
    for label in ["HOST", "PID", "WORKER", "STATE", "ELAPSED", "CPU", "MEM"] {
        assert!(workers.contains(label), "{workers}");
    }
    let status = home.run(&["status"]);
    for label in [
        "Host state   local",
        "Config   none",
        "Session backends",
        "TOOL            VERSION",
    ] {
        assert!(status.contains(label), "{status}");
    }
    for text in [home.run(&["--help"]), workers, status] {
        assert!(!text.contains('\x1b'));
        assert!(
            text.lines().all(|line| line.chars().count() <= 80),
            "{text}"
        );
    }
}

#[cfg(feature = "ui")]
#[test]
fn studio_mode_and_busy_port_are_actionable() {
    let home = Home::new();
    let help = home.run(&["ui", "--help"]);
    for phrase in [
        "loopback controls",
        "--read-only",
        "Watch starts read-only",
        "Reserve CLI control",
    ] {
        assert!(help.contains(phrase), "{help}");
    }
    for (flags, mode) in [
        (&[][..], "local loopback controls enabled"),
        (&["--read-only"], "(read-only)"),
    ] {
        let output = home
            .command()
            .args(["ui", "--bind", "127.0.0.1:0", "--shutdown-on-eof"])
            .args(flags)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(mode));
    }
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let output = home
        .command()
        .args([
            "ui",
            "--bind",
            &occupied.local_addr().unwrap().to_string(),
            "--shutdown-on-eof",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("bind Keel Studio listener") && error.contains("--bind 127.0.0.1:"),
        "{error}"
    );
}

#[test]
fn writing_a_prebuilt_json_value_preserves_canonical_bytes() {
    let value = serde_json::json!({"z":null, "a":[{"z":"a","a":true}]});
    let mut direct = Vec::new();
    let mut normal = Vec::new();
    keel::json_value(&mut direct, &value).unwrap();
    keel::json(&mut normal, &value).unwrap();
    assert_eq!(normal, direct);
    assert_eq!(
        String::from_utf8(direct).unwrap(),
        "{\n  \"a\": [\n    {\n      \"a\": true,\n      \"z\": \"a\"\n    }\n  ],\n  \"z\": null\n}\n"
    );
}
