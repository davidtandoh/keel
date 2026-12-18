use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use keel::discover::{
    SshProbeStatus, classify_ssh_failure, merge_discovered, parse_ssh_config,
    parse_tailscale_status, pin_known_host, render_fleet_addition, ssh_config_host_key_alias,
    ssh_config_known_hosts_files, with_host_key_alias,
};
use keel::schema::{self, Profile};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct TempHome {
    root: PathBuf,
}

impl TempHome {
    fn new(prefix: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("bin")).unwrap();
        Self {
            root: root.canonicalize().unwrap(),
        }
    }

    fn write_exec(&self, name: &str, script: &str) {
        let path = self.root.join("bin").join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_keel"));
        let path = format!(
            "{}:{}",
            self.root.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        cmd.current_dir(&self.root)
            .env("HOME", &self.root)
            .env("USER", "tester")
            .env_remove("XDG_CONFIG_HOME")
            .env("PATH", path);
        cmd
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn tailscale_ssh_parse_and_merge_keep_policies_strict() {
    let ts_json = br#"{
      "BackendState": "Running",
      "Self": { "HostName": "controller", "OS": "macOS", "Online": true },
      "Peer": {
        "nodekey:1": {
          "HostName": "build-linux",
          "DNSName": "build-linux.tailnet.ts.net.",
          "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::10"],
          "OS": "linux",
          "Online": true
        },
        "nodekey:2": {
          "HostName": "mac-studio",
          "DNSName": "mac-studio.tailnet.ts.net.",
          "TailscaleIPs": ["100.64.0.11"],
          "OS": "macOS",
          "Online": false
        },
        "nodekey:3": {
          "HostName": "phone",
          "DNSName": "phone.tailnet.ts.net.",
          "TailscaleIPs": ["100.64.0.12"],
          "OS": "iOS",
          "Online": true
        }
      }
    }"#;
    let peers = parse_tailscale_status(ts_json, "tester").unwrap();
    assert_eq!(peers.len(), 3);
    let linux = peers.iter().find(|p| p.id == "build-linux").unwrap();
    assert_eq!(linux.suggested_profile, Profile::LinuxWorker);
    assert!(linux.supported);
    assert!(linux.online);
    let mac = peers.iter().find(|p| p.id == "mac-studio").unwrap();
    assert_eq!(mac.suggested_profile, Profile::Station);
    let phone = peers.iter().find(|p| p.id == "phone").unwrap();
    assert!(!phone.supported);

    let ssh_cfg = r#"
Host *
    ServerAliveInterval 60

Match host build-linux exec "touch /tmp/must-never-run"
    User wrong

Host build-alias
    HostName build-linux.tailnet.ts.net
    User deploy

Host bastion-box
    HostName 10.0.0.5
    ProxyJump jumpbox

Host direct-box
    HostName 100.64.0.22
    User alice
"#;
    let aliases = parse_ssh_config(ssh_cfg, "tester");
    assert_eq!(aliases.len(), 3);
    let bastion = aliases.iter().find(|a| a.label == "bastion-box").unwrap();
    assert!(!bastion.supported);
    assert!(
        bastion
            .unsupported_reason
            .as_deref()
            .unwrap()
            .contains("ProxyJump")
    );
    let direct = aliases.iter().find(|a| a.label == "direct-box").unwrap();
    assert!(direct.supported);
    assert_eq!(direct.suggested_user, "alice");

    // Quoted UserKnownHostsFile with spaces and Host * inheritance.
    let kh_cfg = r#"
Host *
    UserKnownHostsFile "~/.ssh/shared known hosts" ~/.ssh/global_kh

Host alias-box
    HostName 10.0.0.88
    User deploy
    UserKnownHostsFile="/tmp/host specific kh"
"#;
    let kh_aliases = parse_ssh_config(kh_cfg, "tester");
    assert_eq!(kh_aliases.len(), 1);
    assert_eq!(kh_aliases[0].label, "alias-box");
    let resolved_kh = ssh_config_known_hosts_files(kh_cfg, "alias-box");
    assert_eq!(
        resolved_kh,
        vec![
            "~/.ssh/shared known hosts",
            "~/.ssh/global_kh",
            "/tmp/host specific kh",
        ]
    );

    let existing = schema::parse(
        "schema_version: '2'\nrung: 2\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n  mac-studio: {profile: station, connection: {kind: ssh, identity: 'tester@mac-studio.tailnet.ts.net'}}\nquota: {probe_mode: cli_only}\n",
    )
    .unwrap();
    let merged = merge_discovered(peers, aliases, Some(&existing));
    let merged_linux = merged.iter().find(|m| m.id == "build-linux").unwrap();
    assert_eq!(merged_linux.source, "both");
    assert_eq!(merged_linux.suggested_user, "deploy");
    assert_eq!(merged_linux.suggested_identity, "build-alias");
    assert!(!merged_linux.in_fleet);
    let merged_mac = merged.iter().find(|m| m.id == "mac-studio").unwrap();
    assert!(merged_mac.in_fleet);
}

#[test]
fn classify_stderr_handles_all_failure_modes() {
    assert_eq!(
        classify_ssh_failure(
            "@@@@@@@@@@@@@@@@\n@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @"
        ),
        SshProbeStatus::HostKeyChanged
    );
    assert_eq!(
        classify_ssh_failure(
            "No ED25519 host key is known for build-linux and you have requested strict checking.\nHost key verification failed."
        ),
        SshProbeStatus::UnknownHostKey
    );
    assert_eq!(
        classify_ssh_failure("tester@build-linux: Permission denied (publickey)."),
        SshProbeStatus::AuthDenied
    );
    assert_eq!(
        classify_ssh_failure("ssh: connect to host build-linux port 22: Operation timed out"),
        SshProbeStatus::Unreachable
    );
}

#[test]
fn render_fleet_addition_seeds_local_and_upgrades_rungs_safely() {
    let station_yaml = render_fleet_addition(
        None,
        "mac-station",
        Profile::Station,
        "tester@mac-station.tailnet.ts.net",
        &[],
    )
    .unwrap();
    let parsed_station = schema::parse(&station_yaml).unwrap();
    assert!(parsed_station.hosts.contains_key("local"));
    assert!(parsed_station.hosts.contains_key("mac-station"));
    if cfg!(target_os = "macos") {
        assert_eq!(parsed_station.rung, schema::Rung::Two);
    }

    let appended = render_fleet_addition(
        Some(&station_yaml),
        "build-linux",
        Profile::LinuxWorker,
        "tester@build-linux.tailnet.ts.net",
        &[],
    )
    .unwrap();
    let parsed_appended = schema::parse(&appended).unwrap();
    assert_eq!(parsed_appended.rung, schema::Rung::Three);
    assert_eq!(parsed_appended.hosts.len(), 3);

    assert!(
        render_fleet_addition(
            Some(&appended),
            "build-linux",
            Profile::LinuxWorker,
            "tester@100.64.0.10",
            &[],
        )
        .is_err()
    );
    assert!(
        render_fleet_addition(None, "local", Profile::Station, "tester@100.64.0.10", &[]).is_err()
    );
}

#[test]
fn pin_known_host_isolates_xdg_file_and_rejects_conflicts() {
    let temp = TempHome::new("keel-kh");
    let kh = temp.root.join(".config/keel/known_hosts");
    let line1 = "build-linux.tailnet.ts.net ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINdamAGCsQq31Uv+08lkBzoO4XLz2qYjJa8CGmj3B1Ea";
    let written = pin_known_host(&kh, line1).unwrap();
    assert_eq!(written, kh);
    assert_eq!(
        fs::metadata(&kh).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!temp.root.join(".ssh").exists());

    // Idempotent second call succeeds without duplicate lines.
    pin_known_host(&kh, line1).unwrap();
    assert_eq!(fs::read_to_string(&kh).unwrap().lines().count(), 1);

    // Different key for same host fails closed.
    let line_conflict = "build-linux.tailnet.ts.net ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAID1AF8PoQ4lakrcKp00bfrycmCzPLsSWjMDNVfEq9GYM";
    assert!(pin_known_host(&kh, line_conflict).is_err());
}

#[test]
fn codex_daemon_filter_excludes_app_and_exec_servers_but_keeps_sessions() {
    let script = include_str!("../src/workers_probe.py");
    let check = r#"
import ast, sys
tree = ast.parse(sys.stdin.read())
wanted = [
    node for node in tree.body
    if (isinstance(node, ast.Assign) and any(getattr(t, "id", "") in {"CODEX_DAEMON_SUBCOMMANDS", "CODEX_VALUE_FLAGS"} for t in node.targets))
    or (isinstance(node, ast.FunctionDef) and node.name == "is_codex_daemon")
]
ns = {}
exec(compile(ast.Module(body=wanted, type_ignores=[]), "workers_probe.py", "exec"), ns)
fn = ns["is_codex_daemon"]
assert fn(["codex", "app-server", "--managed-daemon"]) is True
assert fn(["codex", "-c", "features.code_mode_host=true", "app-server", "--analytics-default-enabled"]) is True
assert fn(["codex", "-c", "forced_login_method=chatgpt", "exec-server", "--concurrent-requests", "32"]) is True
assert fn(["codex", "mcp-server"]) is True
assert fn(["codex"]) is False
assert fn(["codex", "--model", "gpt-6.3-astra", "exec", "build an app-server"]) is False
assert fn(["codex", "resume", "abc"]) is False
"#;
    let mut child = Command::new("python3")
        .args(["-c", check])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cli_host_discover_and_add_work_without_config_flag() {
    let temp = TempHome::new("keel-cli-discover");
    temp.write_exec(
        "tailscale",
        r#"#!/bin/sh
cat <<'JSON'
{
  "BackendState": "Running",
  "Self": {"HostName": "laptop", "OS": "macOS", "Online": true},
  "Peer": {
    "k1": {
      "HostName": "build-linux",
      "DNSName": "build-linux.tailnet.ts.net.",
      "TailscaleIPs": ["100.64.0.10"],
      "OS": "linux",
      "Online": true
    }
  }
}
JSON
"#,
    );

    let discover_out = temp
        .cmd()
        .args(["host", "discover", "--json"])
        .output()
        .unwrap();
    assert!(discover_out.status.success(), "{:?}", discover_out);
    let report: serde_json::Value = serde_json::from_slice(&discover_out.stdout).unwrap();
    assert_eq!(report["tailscale_available"], true);
    assert_eq!(report["candidates"][0]["id"], "build-linux");
    assert_eq!(report["candidates"][0]["in_fleet"], false);

    // Preview does not create ~/.config/keel/fleet.yaml.
    let preview_out = temp
        .cmd()
        .args(["host", "add", "build-linux", "--json"])
        .output()
        .unwrap();
    assert!(preview_out.status.success(), "{:?}", preview_out);
    let cfg_path = temp.root.join(".config/keel/fleet.yaml");
    assert!(!cfg_path.exists());

    // Apply seeds controller + remote host in ~/.config/keel/fleet.yaml without passing --config.
    let apply_out = temp
        .cmd()
        .args(["host", "add", "build-linux", "--apply", "--json"])
        .output()
        .unwrap();
    assert!(apply_out.status.success(), "{:?}", apply_out);
    assert!(cfg_path.is_file());
    assert_eq!(
        fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // `host list` and `host discover` both pick up the new XDG config automatically.
    let list_out = temp
        .cmd()
        .args(["host", "list", "--json"])
        .output()
        .unwrap();
    assert!(list_out.status.success());
    let list_json: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_json["hosts"].as_array().unwrap().len(), 2);

    let rediscover = temp
        .cmd()
        .args(["host", "discover", "--json"])
        .output()
        .unwrap();
    let rediscover_json: serde_json::Value = serde_json::from_slice(&rediscover.stdout).unwrap();
    assert_eq!(rediscover_json["candidates"][0]["in_fleet"], true);
}

#[test]
fn ssh_config_preserves_custom_known_hosts_and_host_key_alias() {
    let ssh_cfg = r#"
Host worker-custom
  HostName 100.64.0.42
  HostKeyAlias 192.0.2.42
  User operator
  UserKnownHostsFile ~/.ssh/known_hosts_custom /etc/ssh/ssh_known_hosts
"#;
    assert_eq!(
        ssh_config_host_key_alias(ssh_cfg, "worker-custom").as_deref(),
        Some("192.0.2.42")
    );
    assert_eq!(
        ssh_config_known_hosts_files(ssh_cfg, "worker-custom"),
        vec![
            "~/.ssh/known_hosts_custom".to_owned(),
            "/etc/ssh/ssh_known_hosts".to_owned()
        ]
    );
    let aliased_line = with_host_key_alias(
        "worker.tailnet.ts.net ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINdamAGCsQq31Uv+08lkBzoO4XLz2qYjJa8CGmj3B1Ea",
        Some("192.0.2.42"),
    )
    .unwrap();
    assert!(aliased_line.starts_with("worker.tailnet.ts.net,192.0.2.42 ssh-ed25519 "));

    let temp = TempHome::new("keel-custom-kh");
    fs::create_dir_all(temp.root.join(".ssh")).unwrap();
    fs::write(temp.root.join(".ssh/config"), ssh_cfg).unwrap();
    let custom_kh = temp.root.join(".ssh/known_hosts_custom");
    fs::write(
        &custom_kh,
        "192.0.2.42 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINdamAGCsQq31Uv+08lkBzoO4XLz2qYjJa8CGmj3B1Ea\n",
    )
    .unwrap();
    pin_known_host(&temp.root.join(".config/keel/known_hosts"), &aliased_line).unwrap();

    // Verify `keel host add` + `keel workers --host worker-custom` preserves ~/.ssh/known_hosts_custom alongside Keel's isolated file.
    let add = temp
        .cmd()
        .args(["host", "add", "worker-custom", "--apply", "--json"])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "add stderr: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    temp.write_exec(
        "ssh",
        r#"#!/bin/sh
if printf '%s' "$*" | grep -q 'known_hosts_custom'; then
  printf '[]\n'
  exit 0
fi
printf 'missing custom UserKnownHostsFile: %s\n' "$*" >&2
exit 255
"#,
    );
    let workers = temp
        .cmd()
        .args(["workers", "--host", "worker-custom", "--json"])
        .output()
        .unwrap();
    assert!(
        workers.status.success(),
        "workers stderr: {}",
        String::from_utf8_lossy(&workers.stderr)
    );
    let workers_json: serde_json::Value = serde_json::from_slice(&workers.stdout).unwrap();
    assert_eq!(workers_json["hosts_unavailable"], serde_json::json!([]));
}

#[cfg(feature = "ui")]
mod ui_onboarding_tests {
    #![allow(dead_code)]
    include!("support/interactive.rs");

    #[test]
    fn studio_onboarding_enforces_loopback_pins_known_hosts_and_binds_deploy_digest() {
        let f = Fixture::new();
        f.executable(
            "tailscale",
            r#"#!/bin/sh
cat <<'JSON'
{
  "BackendState": "Running",
  "Self": {"HostName": "laptop", "OS": "macOS", "Online": true},
  "Peer": {
    "k1": {
      "HostName": "build-linux",
      "DNSName": "build-linux.example.ts.net.",
      "TailscaleIPs": ["100.64.0.10"],
      "OS": "linux",
      "Online": true
    }
  }
}
JSON
"#,
        );
        f.executable(
        "ssh-keyscan",
        "#!/bin/sh\nprintf 'build-linux.example.ts.net ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINdamAGCsQq31Uv+08lkBzoO4XLz2qYjJa8CGmj3B1Ea\\n'\n",
    );
        f.executable(
        "ssh",
        r#"#!/bin/sh
if printf '%s' "$*" | grep -q 'known_hosts'; then
  kh="$HOME/.config/keel/known_hosts"
  if [ -f "$kh" ] && grep -q 'build-linux.example.ts.net' "$kh"; then
    printf 'Linux\nx86_64\ntester\n'
    exit 0
  fi
fi
printf 'No ED25519 host key is known for build-linux.example.ts.net.\nHost key verification failed.\n' >&2
exit 255
"#,
    );

        // 1. Read-only mode permits GET /api/hosts/discover and blocks POST /api/hosts/probe.
        let (mut ro_server, ro_addr) = f.ui(&["--read-only"], None);
        let ro_discover = request(
            ro_addr,
            "GET",
            "/api/hosts/discover",
            &local(ro_addr),
            &[],
            None,
        );
        assert_eq!(ro_discover.code, 200);
        assert_eq!(ro_discover.body["tailscale_available"], true);
        let probe_payload = json!({
            "identity": "tester@build-linux.example.ts.net",
            "id": "build-linux",
            "profile": "linux-worker"
        });
        let ro_probe = request(
            ro_addr,
            "POST",
            "/api/hosts/probe",
            &local(ro_addr),
            &[("Origin", &format!("http://{}", local(ro_addr)))],
            Some(&probe_payload),
        );
        assert_eq!(ro_probe.code, 405);
        let _ = ro_server.kill();
        let _ = ro_server.wait();

        // 2. Interactive server with allow-tailnet-actions STILL blocks forwarded onboarding probes/plans.
        let (mut server, addr) = f.ui(&["--allow-tailnet-actions"], Some("tailnet-secret"));
        let secret = token(addr);

        let fwd_probe = request(
            addr,
            "POST",
            "/api/hosts/probe",
            "studio.example.ts.net",
            &[("Authorization", "Bearer tailnet-secret")],
            Some(&probe_payload),
        );
        assert_eq!(fwd_probe.code, 403);

        let onboard_plan_payload = json!({
            "action_id": "host.onboard",
            "params": {
                "id": "build-linux",
                "profile": "linux-worker",
                "identity": "tester@build-linux.example.ts.net"
            }
        });
        let fwd_plan = request(
            addr,
            "POST",
            "/api/actions/plan",
            "studio.example.ts.net",
            &[("Authorization", "Bearer tailnet-secret")],
            Some(&onboard_plan_payload),
        );
        assert_eq!(fwd_plan.code, 403);

        // 3. Loopback probe returns UnknownHostKey with fingerprint + yaml_preview.
        let probed = local_post(addr, "/api/hosts/probe", &secret, &probe_payload);
        assert_eq!(probed.code, 200, "{:?}", probed.body);
        assert_eq!(probed.body["probe"]["status"], "unknown_host_key");
        assert_eq!(
            probed.body["probe"]["host_key"]["fingerprint"],
            "SHA256:bbXpuKG6zhzdmnxq256TlqzFBzRl2f6OOg722cYNbU8"
        );
        let key_line = probed.body["probe"]["host_key"]["key_line"]
            .as_str()
            .unwrap()
            .to_owned();

        // 4. Loopback Plan -> Confirm writes isolated known_hosts and XDG fleet.yaml, and Studio picks it up live.
        let plan = local_post(
            addr,
            "/api/actions/plan",
            &secret,
            &json!({
                "action_id": "host.onboard",
                "params": {
                    "id": "build-linux",
                    "profile": "linux-worker",
                    "identity": "tester@build-linux.example.ts.net",
                    "pin_host_key": key_line
                }
            }),
        );
        assert_eq!(plan.code, 200, "{:?}", plan.body);
        let receipt = local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({ "plan_id": plan.body["plan_id"] }),
        );
        assert_eq!(receipt.code, 200, "{:?}", receipt.body);
        assert_eq!(receipt.body["status"], "succeeded");
        assert!(f.root.join(".config/keel/known_hosts").is_file());
        assert!(f.root.join(".config/keel/fleet.yaml").is_file());
        assert!(!f.root.join(".ssh").exists());

        // `/api/shell` now sees the newly onboarded host without restarting the daemon!
        let shell_after = request(addr, "GET", "/api/shell", &local(addr), &[], None);
        assert_eq!(shell_after.code, 200);
        assert_eq!(shell_after.body["meta"]["config_loaded"], true);
        assert!(shell_after.body["hosts_meta"]["build-linux"].is_object());

        // Second loopback probe now passes SSH with Keel-isolated known_hosts!
        let re_probed = local_post(addr, "/api/hosts/probe", &secret, &probe_payload);
        assert_eq!(re_probed.code, 200, "{:?}", re_probed.body);
        assert_eq!(re_probed.body["probe"]["status"], "ok");
        assert_eq!(re_probed.body["probe"]["remote_arch"], "x86_64");

        // 5. Digest-bound FleetDeploySelf rejects modified binary bytes between plan and confirm.
        let (uname_s, uname_m) = if cfg!(target_os = "macos") {
            ("Darwin", "arm64")
        } else if cfg!(target_arch = "aarch64") {
            ("Linux", "aarch64")
        } else {
            ("Linux", "x86_64")
        };
        f.executable(
            "uname",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = -m ]; then echo {uname_m}; else echo {uname_s}; fi\n"
            ),
        );
        let bin_path = f.root.join("candidate-keel");
        fs::write(&bin_path, b"original binary bytes").unwrap();
        let deploy_plan = local_post(
            addr,
            "/api/actions/plan",
            &secret,
            &json!({
                "action_id": "fleet.deploy_self",
                "params": {
                    "host": "local",
                    "binary": bin_path
                }
            }),
        );
        assert_eq!(deploy_plan.code, 200, "{:?}", deploy_plan.body);
        fs::write(&bin_path, b"tampered binary bytes").unwrap();
        let deploy_receipt = local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({ "plan_id": deploy_plan.body["plan_id"] }),
        );
        assert_eq!(deploy_receipt.code, 200);
        assert_eq!(deploy_receipt.body["status"], "failed");
        assert!(
            deploy_receipt.body["output_preview"]
                .as_str()
                .unwrap()
                .contains("changed since plan")
        );

        let _ = server.kill();
        let _ = server.wait();
    }
}
