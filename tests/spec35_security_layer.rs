#![allow(dead_code)] // Shared Studio fixture includes helpers for other actions.

include!("support/interactive.rs");

use std::os::unix::fs::symlink;

impl Fixture {
    fn put(&self, relative: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        path
    }

    fn security(&self, args: &[&str], success: bool) -> Value {
        let output = self
            .command()
            .env("PATH", self.root.join("bin"))
            .arg("security")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(output.status.success(), success, "{args:?} {output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let value = serde_json::from_slice(&output.stdout).unwrap();
        self.redacted(&value);
        value
    }

    fn redacted(&self, value: &Value) {
        let body = value.to_string();
        for private in [self.root.to_str().unwrap(), "hidden-marker"] {
            assert!(!body.contains(private), "{body}");
        }
    }
}

fn secret() -> String {
    ["s", "k", "-hidden-marker"].concat()
}

#[test]
fn clean_scan_and_help_need_no_manifest_and_create_no_state() {
    let f = Fixture::new();
    let report = f.security(&["scan"], true);
    assert_eq!(report["status"], "ok");
    assert_eq!(report["posture"]["grade"], "clean");
    assert_eq!(report["posture"]["open_findings"], 0);
    assert_eq!(report["findings"], json!([]));
    assert!(
        report["posture"]["scanned_utc"]
            .as_str()
            .unwrap()
            .ends_with('Z')
    );
    assert_eq!(report["watchdog"]["installed"], false);
    assert_eq!(report["watchdog"]["interval_seconds"], 900);
    assert!(report["watchdog"]["last_run_utc"].is_null());
    assert_eq!(report["sensors"], f.security(&["sensors"], true));
    let help = f.command().arg("help-all").output().unwrap();
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .lines()
            .any(|s| s.split_whitespace().next() == Some("security"))
    );
    assert!(!f.root.join(".keel").exists());
    assert!(!f.root.join(".config").exists());
    assert!(!f.root.join("Library").exists());

    f.put("report.md", vec![b'x'; 256 * 1024 + 1]);
    let warning = f.security(&["scan"], true);
    assert_eq!(warning["posture"]["grade"], "warning");
    assert_eq!(warning["posture"]["low_count"], 1);
}

#[test]
fn structured_mcp_checks_distinguish_scoped_pins_wrappers_and_unrelated_strings() {
    let f = Fixture::new();
    f.put(
        ".claude.json",
        json!({"projects":{"hidden-marker":{"mcpServers":{"hidden-marker":{
        "command":"npx","args":["-y","@scope/tool"],"env":{"TOKEN":secret()}}}}}})
        .to_string(),
    );
    f.put(".claude/settings.json", r#"{"mcpServers":{"example":{"command":"npx","args":["-y","@scope/tool@1.2.3"]}},"note":"npx -y unrelated"}"#);
    f.put(
        ".codex/config.toml",
        "[mcp_servers.example]\ncommand = '/bin/sh'\nargs = ['-c','hidden-marker']\n",
    );
    f.put(
        ".cursor/mcp.json",
        r#"{"mcpServers":{"example":{"url":"https://hidden-marker.example/mcp"}}}"#,
    );
    f.put(
        ".kiro/settings/mcp.json",
        r#"{"mcpServers":{"example":{"command":"npx","args":["--yes","tool@latest"]}}}"#,
    );
    f.put(
        ".gemini/config/mcp_config.json",
        r#"{"mcpServers":{"example":{"command":"npx","args":["tool@2.0.1"]}}}"#,
    );
    let report = f.security(&["scan"], true);
    let targets: Vec<_> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["category"] == "mcp")
        .map(|row| row["target"].as_str().unwrap())
        .collect();
    assert_eq!(
        targets,
        [
            "~/.claude.json",
            "~/.codex/config.toml",
            "~/.cursor/mcp.json",
            "~/.kiro/settings/mcp.json"
        ]
    );
    assert!(report["posture"]["high_count"].as_u64().unwrap() >= 1);
    assert!(report["posture"]["medium_count"].as_u64().unwrap() >= 1);
}

#[test]
fn posture_counts_redacted_artifacts_and_scopes_tailnet_policy_to_one_listener() {
    let f = Fixture::new();
    f.put("hidden-marker.yaml", "studio: {bind: '0.0.0.0:8080'}\ndaemon: {bind: '100.70.1.2:8081', bind_mode: tailnet-only}\n");
    f.put(
        ".keel/reports/hidden-marker.json",
        json!({"content":format!("{} {} hidden-marker.local", secret(), f.root.display())})
            .to_string(),
    );
    f.put(
        ".mcp.json",
        r#"{"mcpServers":{},"memo":"hidden-marker.ts.net"}"#,
    );
    let report = f.security(&["scan", "--config", "hidden-marker.yaml"], true);
    let p = &report["posture"];
    assert_eq!(p["paths_leaked"], 1);
    assert_eq!(p["secrets_leaked"], 1);
    assert_eq!(p["hostnames_leaked"], 2);
    let findings = report["findings"].as_array().unwrap();
    assert_eq!(
        findings
            .iter()
            .filter(|x| x["category"] == "network")
            .count(),
        1
    );
    assert_eq!(p["open_findings"], findings.len());
    assert_eq!(p["grade"], "critical");
    for level in ["high", "medium", "low"] {
        assert_eq!(
            p[format!("{level}_count")],
            findings.iter().filter(|x| x["severity"] == level).count()
        );
    }
    for row in findings {
        assert_eq!(row["source"], "builtin");
        for key in ["id", "category", "title", "detail", "target", "remediation"] {
            assert!(!row[key].as_str().unwrap().is_empty());
        }
    }
    f.put(
        "hidden-marker.yaml",
        "studio: {bind: '[::1]:8080'}\ndaemon: {bind: localhost:8081}",
    );
    let safe = f.security(&["scan", "--config", "hidden-marker.yaml"], true);
    assert!(
        !safe["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["category"] == "network")
    );
}

#[test]
fn inputs_are_bounded_and_unsafe_files_are_reported_without_reading_them() {
    let f = Fixture::new();
    let bait = f.put("outside/settings.json", secret());
    symlink(bait.parent().unwrap(), f.root.join(".claude")).unwrap();
    fs::create_dir(f.root.join(".keel")).unwrap();
    symlink(&bait, f.root.join(".keel/hidden-marker")).unwrap();
    let state = f.put(".config/keel/state", "");
    fs::set_permissions(state, fs::Permissions::from_mode(0o606)).unwrap();
    f.put(
        ".claude.json",
        format!("{}{}", " ".repeat(256 * 1024), secret()),
    );
    f.put(".codex/config.toml", "[bad hidden-marker");
    let report = f.security(&["scan"], true);
    let findings = report["findings"].as_array().unwrap();
    assert_eq!(report["posture"]["secrets_leaked"], 0);
    assert!(
        findings
            .iter()
            .filter(|row| row["category"] == "filesystem")
            .count()
            >= 4,
        "{report}"
    );
    assert!(
        findings
            .iter()
            .any(|row| row["target"] == "~/.codex/config.toml")
    );
    assert_eq!(fs::read_to_string(bait).unwrap(), secret());
    for i in 0..300 {
        f.put(&format!(".keel/reports/{i}.md"), secret());
    }
    let bounded = f.security(&["scan"], true);
    assert!(bounded["posture"]["secrets_leaked"].as_u64().unwrap() < 300);
    assert!(
        bounded["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["title"].as_str().unwrap().contains("limit"))
    );
}

#[test]
fn sensor_alternatives_only_prove_prerequisites_and_never_execute_programs() {
    let f = Fixture::new();
    let missing = f.security(&["sensors"], true);
    for (id, group) in [
        ("osquery", "osqueryi|osqueryd"),
        ("mcp-scan", "mcp-scan|uv|pipx"),
        ("falco", "falco|docker"),
        ("lulu", "lulu|brew"),
        ("lynis", "lynis|brew"),
    ] {
        let row = missing
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap();
        assert_eq!(row["missing_prerequisites"], json!([group]));
        assert_eq!(row["requires"], json!([group]));
        assert_eq!(row["prerequisites_met"], false);
        assert_eq!(row["installed"], false);
        let preview = f.security(&["bootstrap", "--sensor", id], true);
        assert_eq!(preview["operation"], "prerequisite_check");
        assert!(preview["description"].as_str().unwrap().contains("recipe"));
        assert_eq!(preview["applied"], false);
        assert_eq!(preview["recipe"], *row);
        assert!(!preview["commands"].as_array().unwrap().is_empty());
        assert!(preview["config_snippet"].as_str().unwrap().contains(id));
        f.security(&["bootstrap", "--sensor", id, "--apply"], false);
    }
    for name in ["uv", "osqueryd", "brew", "docker"] {
        f.executable(name, "#!/bin/sh\n: > executed\n");
    }
    let available = f.security(&["sensors"], true);
    for row in available.as_array().unwrap() {
        assert_eq!(row["prerequisites_met"], true);
        assert_eq!(row["installed"], row["id"] == "osquery");
        assert_eq!(row["missing_prerequisites"], json!([]));
    }
    let receipt = f.security(&["bootstrap", "--sensor", "mcp-scan", "--apply"], true);
    assert_eq!(receipt["applied"], true);
    assert!(!receipt["receipt"].is_null());
    assert!(!f.root.join("executed").exists());
    f.security(&["bootstrap", "--sensor", "hidden-marker"], false);
    f.security(
        &["bootstrap", "--sensor", "falco", "--dry-run", "--apply"],
        false,
    );
}

fn installed_path(f: &Fixture, watchdog: &Value) -> PathBuf {
    let relative = watchdog["unit_path"]
        .as_str()
        .unwrap()
        .strip_prefix("~/")
        .unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(watchdog["platform"], "launchd");
        assert!(relative.starts_with("Library/LaunchAgents/"));
        assert!(relative.ends_with(".plist"));
    } else {
        assert_eq!(watchdog["platform"], "systemd");
        assert!(relative.starts_with(".config/systemd/user/"));
        assert!(relative.ends_with(".timer"));
    }
    f.root.join(relative)
}

#[test]
fn scheduler_is_opt_in_bounded_idempotent_and_only_replaces_owned_files() {
    let f = Fixture::new();
    let preview = f.security(&["watchdog", "--enable"], true);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["interval_seconds"], 900);
    assert_eq!(
        preview,
        f.security(&["watchdog", "--enable", "--dry-run"], true)
    );
    let path = installed_path(&f, &preview);
    assert!(!path.exists());
    for args in [
        &["watchdog"][..],
        &["watchdog", "--enable", "--disable"],
        &["watchdog", "--enable", "--interval", "299", "--apply"],
        &["watchdog", "--enable", "--interval", "86401", "--apply"],
        &["watchdog", "--disable", "--apply", "--dry-run"],
    ] {
        f.security(args, false);
    }
    assert!(!path.exists());
    for seconds in ["300", "300", "86400"] {
        let apply = f.security(
            &["watchdog", "--enable", "--interval", seconds, "--apply"],
            true,
        );
        assert_eq!(apply["applied"], true);
        for unit in apply["units"].as_array().unwrap() {
            let file = f
                .root
                .join(unit["path"].as_str().unwrap().strip_prefix("~/").unwrap());
            let actual = fs::read_to_string(file).unwrap();
            assert_eq!(unit["content"], actual);
            assert!(actual.contains("Generated by Keel"));
        }
        let contents = apply["units"].to_string();
        assert!(
            contents.contains("security")
                && contents.contains("scan")
                && contents.contains("--json")
        );
        assert!(fs::read_to_string(&path).unwrap().contains(seconds));
        let report = f.security(&["scan"], true);
        assert_eq!(report["watchdog"]["installed"], true);
        assert_eq!(
            report["watchdog"]["interval_seconds"],
            seconds.parse::<u32>().unwrap()
        );
    }
    let disable = f.security(&["watchdog", "--disable", "--dry-run"], true);
    assert_eq!(
        disable["units"][0]["content"],
        fs::read_to_string(&path).unwrap()
    );
    let backup = disable["units"][0]["move_to"]
        .as_str()
        .unwrap()
        .strip_prefix("~/")
        .unwrap();
    assert!(path.is_file());
    f.security(&["watchdog", "--disable", "--apply"], true);
    assert_eq!(
        fs::read_to_string(f.root.join(backup)).unwrap(),
        disable["units"][0]["content"]
    );
    assert!(!path.exists());
    assert_eq!(f.security(&["scan"], true)["watchdog"]["installed"], false);
    fs::write(&path, "hidden-marker").unwrap();
    for action in ["--disable", "--enable"] {
        f.security(&["watchdog", action, "--apply"], false);
        assert_eq!(fs::read_to_string(&path).unwrap(), "hidden-marker");
    }
}

#[test]
fn linked_scheduler_parent_is_refused_even_in_preview() {
    let f = Fixture::new();
    let path = installed_path(&f, &f.security(&["watchdog", "--enable"], true));
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent.parent().unwrap()).unwrap();
    symlink(f.root.join("bin"), parent).unwrap();
    for mode in ["--dry-run", "--apply"] {
        f.security(&["watchdog", "--enable", mode], false);
        assert!(!path.exists());
    }
}

#[cfg(feature = "ui")]
#[test]
fn studio_get_refresh_and_single_use_plans_share_cli_policy() {
    let f = Fixture::new();
    // Saving a plan creates a sibling directory, which must not change this finding's ID.
    let state = f.put(".keel/state.json", "{}");
    fs::set_permissions(state, fs::Permissions::from_mode(0o606)).unwrap();
    f.executable("lynis", "#!/bin/sh\n: > executed\n");
    f.put(
        ".cursor/mcp.json",
        json!({"mcpServers":{"hidden-marker":{"command":"bash","args":["-c",secret()]}}})
            .to_string(),
    );
    let config = "hidden-marker.yaml";
    f.put(config, "schema_version: '2'\nrung: 1\nhosts: {}\n");
    let mut command = f.command();
    command.env("PATH", f.root.join("bin"));
    let (mut server, addr) = Fixture::start_ui(command, &["--config", config]);
    let get = |path| request(addr, "GET", path, &local(addr), &[], None);
    let without_clock = |mut v: Value| {
        v["posture"]["scanned_utc"] = Value::Null;
        v
    };
    let cli = f.security(&["scan", "--config", config], true);
    let path = installed_path(&f, &cli["watchdog"]);
    for url in ["/api/security", "/api/security?refresh=1"] {
        let response = get(url);
        assert_eq!(response.code, 200);
        assert_eq!(without_clock(response.body), without_clock(cli.clone()));
    }
    assert!(!path.exists());
    let secret = token(addr);
    let catalog = get("/api/actions").body;
    let plan = |id: &str, params: Value| {
        let response = local_post(
            addr,
            "/api/actions/plan",
            &secret,
            &json!({"action_id":id,"params":params}),
        );
        f.redacted(&response.body);
        response
    };
    let confirm = |p: &Value| {
        let response = local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":p["plan_id"]}),
        );
        f.redacted(&response.body);
        response
    };
    for (id, params) in [
        ("security.scan", json!({"hidden-marker":true})),
        ("security.bootstrap", json!({"sensor":"hidden-marker"})),
        (
            "security.watchdog",
            json!({"enable":true,"interval_seconds":1}),
        ),
        ("security.watchdog", json!({"enable":true,"apply":true})),
    ] {
        assert_eq!(plan(id, params).code, 400);
    }
    for (id, params) in [
        ("security.scan", json!({})),
        ("security.bootstrap", json!({"sensor":"lynis"})),
        (
            "security.watchdog",
            json!({"enable":true,"interval_seconds":301}),
        ),
        ("security.watchdog", json!({"enable":false})),
    ] {
        assert!(
            catalog
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["action_id"] == id)
        );
        let before = path.exists();
        let result = plan(id, params.clone());
        assert_eq!(result.code, 200, "{}", result.body);
        let p = result.body;
        assert_eq!(p["requires_confirm"], true);
        assert!(p["preview"].is_object());
        if id == "security.bootstrap" {
            assert_eq!(p["preview"]["operation"], "prerequisite_check");
            assert!(p["summary"].as_str().unwrap().contains("prerequisites"));
            assert!(p["blast_radius"].as_str().unwrap().contains("recipe"));
        }
        assert_eq!(before, path.exists());
        let record = f
            .root
            .join(".keel/plans")
            .join(format!("{}.json", p["plan_id"].as_str().unwrap()));
        let saved: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
        f.redacted(&saved);
        assert_eq!(saved["preview_digest"].as_str().unwrap().len(), 64);
        let receipt = confirm(&p);
        assert_eq!(receipt.code, 200);
        assert_eq!(receipt.body["status"], "succeeded", "{}", receipt.body);
        assert_eq!(receipt.body["action_id"], id);
        assert_eq!(confirm(&p).code, 409);
        assert_eq!(path.exists(), params["enable"] == true);
        if path.exists() {
            assert_eq!(
                get("/api/security").body["watchdog"]["interval_seconds"],
                301
            );
        }
    }
    assert!(!f.root.join("executed").exists());
    let scan = plan("security.scan", json!({})).body;
    f.put(
        config,
        "schema_version: '2'\nrung: 1\nhosts: {}\n# changed\n",
    );
    assert_eq!(confirm(&scan).body["status"], "failed");
    let scan = plan("security.scan", json!({})).body;
    // Changing a server argument need not change the aggregate findings.
    let harness = f.root.join(".cursor/mcp.json");
    let mut changed = fs::read_to_string(&harness).unwrap();
    changed.push('\n');
    fs::write(harness, changed).unwrap();
    assert_eq!(confirm(&scan).body["status"], "failed");
    let bootstrap = plan("security.bootstrap", json!({"sensor":"lynis"})).body;
    fs::set_permissions(f.root.join("bin/lynis"), fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(confirm(&bootstrap).body["status"], "failed");
    let watchdog = plan("security.watchdog", json!({"enable":true})).body;
    let bait = f.put("outside", "hidden-marker");
    symlink(&bait, &path).unwrap();
    assert_eq!(confirm(&watchdog).body["status"], "failed");
    assert_eq!(plan("security.watchdog", json!({"enable":true})).code, 400);
    assert_eq!(fs::read_to_string(bait).unwrap(), "hidden-marker");
    fs::rename(f.root.join(".keel/plans"), f.root.join("moved")).unwrap();
    symlink(f.root.join("moved"), f.root.join(".keel/plans")).unwrap();
    assert_eq!(plan("security.scan", json!({})).code, 400);
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
}

#[test]
fn exact_limit_reports_are_checked_and_the_next_file_is_skipped() {
    let f = Fixture::new();
    let marker = secret();
    let artifact = format!("{}{marker}", "x ".repeat((256 * 1024 - marker.len()) / 2));
    assert_eq!(artifact.len(), 256 * 1024);
    for i in 0..17 {
        f.put(&format!(".keel/reports/share-{i}.md"), &artifact);
    }
    let start = std::time::Instant::now();
    let report = f.security(&["scan"], true);
    eprintln!("4 MiB report scan took {:?}", start.elapsed());
    assert_eq!(report["posture"]["secrets_leaked"], 16);
    assert_eq!(report["posture"]["low_count"], 1);
}

#[test]
fn scoped_settings_and_nested_state_use_local_metadata_only() {
    let f = Fixture::new();
    f.put(".config/keel/studio.json", r#"{"bind_addr":"[::]:8090"}"#);
    f.put(
        ".config/keel/daemon.toml",
        "bind = '10.1.2.3:9999'\ntailnet_mode = true\n",
    );
    let private = f.put(".keel/receipts/private.json", secret());
    fs::set_permissions(&private, fs::Permissions::from_mode(0o602)).unwrap();
    symlink(&private, f.root.join(".keel/receipts/hidden-marker")).unwrap();
    f.put("report.md", "token=hidden-marker");
    let report = f.security(&["scan"], true);
    let rows = report["findings"].as_array().unwrap();
    let network: Vec<_> = rows
        .iter()
        .filter(|row| row["category"] == "network")
        .collect();
    assert_eq!(network.len(), 1, "{report}");
    assert_eq!(network[0]["target"], "~/.config/keel/studio.json");
    assert_eq!(report["posture"]["secrets_leaked"], 1);
    assert_eq!(
        rows.iter()
            .filter(|row| row["category"] == "filesystem")
            .count(),
        2
    );
}

#[test]
fn missing_or_invalid_explicit_config_does_not_echo_the_input() {
    let f = Fixture::new();
    f.security(&["scan", "--config", "hidden-marker.yaml"], false);
    f.put("hidden-marker.yaml", format!("broken: [{}", secret()));
    let report = f.security(&["scan", "--config", "hidden-marker.yaml"], true);
    assert_eq!(report["posture"]["secrets_leaked"], 1);
    assert_eq!(report["posture"]["low_count"], 1);
}
