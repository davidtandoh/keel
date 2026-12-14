use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "keel-v1-{}-{}",
            std::process::id(),
            stamp.as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        let workspace = Self(path);
        let ssh = workspace.0.join("ssh");
        fs::write(
            &ssh,
            r#"#!/bin/sh
if [ "$#" -eq 1 ] && [ "$1" = -V ]; then
  printf 'OpenSSH_9.9p2\n' >&2
  exit 0
fi
: > "$HOME/ssh-transport-attempted"
exit 99
"#,
        )
        .unwrap();
        fs::set_permissions(ssh, fs::Permissions::from_mode(0o700)).unwrap();
        workspace
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .arg("--json")
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", &self.0)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.0.display()),
            )
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn help_lists_every_v1_command() {
    let output = Command::new(env!("CARGO_BIN_EXE_keel"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    let commands = help.split_once("Commands:\n").unwrap().1;
    let commands = commands.split_once("\nOptions:").unwrap().0;
    let names: Vec<_> = commands
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    for command in [
        "status",
        "doctor",
        "inspect",
        "governor",
        "schema",
        "upgrade",
        "kb",
        "backpass",
        "schedule",
        "report",
        "export",
        "eject",
        "hook",
        "replay",
        "init",
        "mcp",
        "component",
        "watch",
        "demo",
        "plan",
        "apply",
        "host",
        "adapter",
    ] {
        assert!(names.contains(&command), "missing command {command}");
    }
    #[cfg(feature = "ui")]
    assert!(names.contains(&"ui"));
    #[cfg(not(feature = "ui"))]
    assert!(!names.contains(&"ui"));
}

#[test]
fn initialized_fleet_runs_the_local_workflow_without_ssh_transport() {
    let workspace = Workspace::new();
    let config = workspace.0.join("fleet.yaml");
    let init = workspace.json(&[
        "init",
        "--profile",
        "station",
        "--output",
        "fleet.yaml",
        "--apply",
    ]);
    assert_eq!(init["applied"], true);
    let original = fs::read_to_string(&config).unwrap();
    assert_eq!(init["yaml"], original);
    let configured = format!(
        "{original}\n{}",
        concat!(
            "glass: {adapter: herdr}\n",
            "schedules:\n",
            "  - {id: audit, host: local, kind: inspect-clean, cron: '0 4 * * *'}\n",
        )
    );
    fs::write(&config, &configured).unwrap();

    let plan = workspace.json(&["plan", "--config", "fleet.yaml", "--state-dir", "state"]);
    let actions = plan["actions"].as_array().unwrap();
    assert!(!actions.is_empty());
    assert!(actions.iter().all(|action| action["operation"] == "create"));
    assert!(!workspace.0.join("state").exists());

    let apply = [
        "apply",
        "--apply",
        "--config",
        "fleet.yaml",
        "--state-dir",
        "state",
    ];
    let first = workspace.json(&apply);
    assert_eq!(first["created"], actions.len());
    assert_eq!(first["config_digest"], plan["config_digest"]);
    for action in actions {
        let path = PathBuf::from(action["path"].as_str().unwrap());
        assert!(path.starts_with(workspace.0.join("state/rendered")));
        assert_eq!(action["content"], fs::read_to_string(path).unwrap());
    }
    let second = workspace.json(&apply);
    assert_eq!(second["created"], 0);
    assert_eq!(second["updated"], 0);
    assert_eq!(second["noop"], first["created"]);
    assert_eq!(second["paths_touched"], json!([]));
    assert_eq!(second["config_digest"], first["config_digest"]);

    let adapters = workspace.json(&["adapter", "list", "--config", "fleet.yaml"]);
    let adapters = adapters["adapters"].as_array().unwrap();
    assert_eq!(adapters.len(), 6);
    assert!(
        adapters
            .iter()
            .any(|entry| entry["slot"] == "glass" && entry["choice"] == "herdr")
    );

    fs::write(
        workspace.0.join("body.md"),
        "Run the reconciliation offline.",
    )
    .unwrap();
    let proposal = workspace.json(&[
        "kb",
        "propose",
        "--kb-dir",
        "knowledge",
        "--kind",
        "decision",
        "--title",
        "Offline reconciliation",
        "--body-file",
        "body.md",
        "--provenance",
        "commit:0000001",
    ]);
    let id = proposal["id"].as_str().unwrap();
    assert_eq!(proposal["status"], "proposed");
    let query = ["kb", "query", "reconciliation", "--kb-dir", "knowledge"];
    assert_eq!(workspace.json(&query)["results"], json!([]));
    let approval = workspace.json(&["kb", "approve", id, "--kb-dir", "knowledge", "--apply"]);
    assert_eq!(approval["applied"], true);
    assert_eq!(workspace.json(&query)["results"][0]["id"], id);

    let schedules = workspace.json(&["schedule", "list", "--config", "fleet.yaml"]);
    assert_eq!(schedules[0]["id"], "audit");
    assert_eq!(schedules[0]["host"], "local");

    let receipts = workspace.0.join("state/receipts");
    let saved: Value =
        serde_json::from_slice(&fs::read(receipts.join("apply-latest.json")).unwrap()).unwrap();
    assert_eq!(saved, second);
    let report = workspace.json(&["report", "--receipts-dir", "state/receipts"]);
    assert_eq!(report["receipts_read"], 1);

    let public = workspace.json(&["export", "--public", "--config", "fleet.yaml"]);
    assert_eq!(public["status"], "exported");
    let bundle = &public["bundle"];
    assert_eq!(bundle["stack_version"], 1);
    assert_eq!(bundle["hosts"]["node-1"]["profile"], "station");
    assert!(bundle["hosts"]["node-1"].get("connection").is_none());
    assert_eq!(bundle["schedules"][0]["host"], "node-1");
    assert_eq!(fs::read_to_string(config).unwrap(), configured);
    assert!(!workspace.0.join("ssh-transport-attempted").exists());
}
