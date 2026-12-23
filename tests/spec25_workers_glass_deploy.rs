use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use anyhow::{Context, Result, ensure};
use keel::schema::{Fleet, SessionBackendKind};
use keel::session_backend::{
    RexDiscovery, check_rex_data_endpoint, parse_rex_ls, parse_rex_whoami,
};
use keel::terminal_ws::{RexTarget, build_rex_capture_args, parse_rex_target_output};
use keel::workers::{enrich_worker_glass, parse_host_workers};
use serde_json::{Value, json};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new(prefix: &str) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(dir.join("bin"))?;
        Ok(Self(dir.canonicalize()?))
    }

    fn script(&self, name: &str, body: &str) -> Result<PathBuf> {
        let path = self.0.join("bin").join(name);
        fs::write(&path, body)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let paths = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(self.0.join("bin")).chain(std::env::split_paths(&paths)),
        )
        .unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("KEEL_TEST_HOME", &self.0)
            .env("PATH", path);
        command
    }

    fn json(&self, args: &[&str]) -> Result<Value> {
        let output = self.cmd(args).output()?;
        ensure!(
            output.status.success(),
            "CLI failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parses_rex_whoami_and_ls_without_hardcoded_hosts() {
    let whoami = "\
you: uid 1000 over unix, acting as operator
endpoint: unix:///tmp/rex/server.sock
listener: unix:///tmp/rex/server.sock (unix, peer_credentials, primary)
pid: 4200
sessions: 2
tailscale: running · worker-one.example.ts.net
  https: https://worker-one.example.ts.net
session: session:01a276ed-0173-7ab6-9e1a-e17b1510a84b
window: window:01a276fb-ff74-7c11-b0a3-883b47df11f3
block: block:01a276fb-ff4d-7b90-b2fb-c92440f16370
";
    let parsed = parse_rex_whoami(whoami);
    assert_eq!(
        parsed,
        RexDiscovery {
            https_url: Some("https://worker-one.example.ts.net".into()),
            session_id: Some("session:01a276ed-0173-7ab6-9e1a-e17b1510a84b".into()),
            window_id: Some("window:01a276fb-ff74-7c11-b0a3-883b47df11f3".into()),
            block_id: Some("block:01a276fb-ff4d-7b90-b2fb-c92440f16370".into()),
            endpoint: Some("unix:///tmp/rex/server.sock".into()),
        }
    );
    assert!(parsed.loopback_url().is_none());

    let loopback = parse_rex_whoami("endpoint: http://127.0.0.1:4100\n");
    assert_eq!(loopback.loopback_url(), Some("http://127.0.0.1:4100"));

    // Reject credentialed or invalid URLs/IDs.
    let bad = parse_rex_whoami("  https: https://user:pass@evil.example\nsession: ../bad\n");
    assert!(bad.is_empty());

    let ls_out = "\
LABEL          ID
Onboarding     10a84b
Build Lane     session:01a276ed-0173-7ab6-9e1a-e17b1510a84b
";
    let sessions = parse_rex_ls(ls_out);
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].label, "Onboarding");
    assert_eq!(sessions[0].id, "10a84b");
    assert_eq!(sessions[1].label, "Build Lane");
    assert_eq!(
        sessions[1].id,
        "session:01a276ed-0173-7ab6-9e1a-e17b1510a84b"
    );
    assert!(parse_rex_ls("No sessions found.\n").is_empty());
}

#[test]
fn rex_data_endpoint_check_and_capture_args_work_offline() {
    let target = parse_rex_target_output(
        r#"{"has_rex_origin":true,"block_id":"block:11","session_id":"session:22","server_url":"http://127.0.0.1:9999"}"#,
    );
    assert!(target.has_rex_origin);
    assert_eq!(
        build_rex_capture_args(&target, None),
        vec![
            "capture",
            "-b",
            "block:11",
            "--format=vt",
            "--trim",
            "--autostart=false"
        ]
    );
    let disc = RexDiscovery {
        session_id: Some("session:99".into()),
        ..RexDiscovery::default()
    };
    assert_eq!(
        build_rex_capture_args(&RexTarget::default(), Some(&disc)),
        vec![
            "capture",
            "-s",
            "session:99",
            "--format=vt",
            "--trim",
            "--autostart=false"
        ]
    );

    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        return;
    };
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.contains("GET /api/data"));
            assert!(req.contains("Sec-WebSocket-Protocol: rex.data.terminal.v1"));
            let _ = stream.write_all(
                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n",
            );
        }
    });
    assert!(check_rex_data_endpoint(&format!("http://127.0.0.1:{port}")));
    let _ = handle.join();
}

#[test]
fn live_worker_glass_annotations_merge_omnigent_rex_and_loop_leases() -> Result<()> {
    let fleet: Fleet = serde_yaml_ng::from_str(
        r#"
schema_version: "2"
rung: 2
hosts:
  local:
    profile: laptop
    connection: {kind: local}
    session_backend: {default: auto}
  remote-rex:
    profile: linux-worker
    connection: {kind: ssh, identity: worker.example}
    session_backend: {default: rex}
topology:
  control_plane:
    host: local
    url: https://control.example.ts.net
    exposure: tailscale-serve
"#,
    )?;

    let raw = json!([
        {
            "pid": 101,
            "harness": "codex",
            "elapsed": "01:00",
            "cpu_percent": 1.2,
            "rss_mb": 120,
            "glass_kind": "rex",
            "glass_session": "session:abc-123"
        },
        {
            "pid": 102,
            "harness": "claude",
            "elapsed": "02:00",
            "cpu_percent": 0.0,
            "rss_mb": 80,
            "glass_kind": "omnigent",
            "glass_session": "omni-42",
            "glass_url": "https://evil.example/sk-secret"
        },
        {
            "pid": 103,
            "harness": "keel-loop",
            "elapsed": "00:45",
            "cpu_percent": 2.0,
            "rss_mb": 40
        }
    ]);

    let mut local_workers = parse_host_workers("local", &raw.to_string());
    assert_eq!(local_workers.len(), 3);
    // Secret marker in sample glass_url was scrubbed at decode time.
    assert!(local_workers[1].glass_url.is_none());
    assert!(local_workers[2].has_loop_lease);
    assert!(!local_workers[0].has_loop_lease);

    let rex = RexDiscovery {
        https_url: Some("https://rex-local.example.ts.net".into()),
        session_id: Some("session:fallback".into()),
        ..RexDiscovery::default()
    };
    for worker in &mut local_workers {
        enrich_worker_glass(worker, Some(&fleet), Some(&rex));
    }

    assert_eq!(local_workers[0].glass_kind.as_deref(), Some("rex"));
    assert_eq!(
        local_workers[0].glass_url.as_deref(),
        Some("https://rex-local.example.ts.net")
    );
    assert_eq!(
        local_workers[0].glass_session.as_deref(),
        Some("session:abc-123")
    );

    assert_eq!(local_workers[1].glass_kind.as_deref(), Some("omnigent"));
    assert_eq!(
        local_workers[1].glass_url.as_deref(),
        Some("https://control.example.ts.net")
    );
    assert_eq!(local_workers[1].glass_session.as_deref(), Some("omni-42"));

    // Explicit `session_backend: rex` promotes unmanaged workers on that host to REx glass.
    let mut remote_workers = parse_host_workers(
        "remote-rex",
        &json!([{"pid": 201, "harness": "codex", "elapsed": "00:10", "cpu_percent": 1.0, "rss_mb": 50}]).to_string(),
    );
    assert_eq!(
        fleet.hosts["remote-rex"]
            .session_backend
            .as_ref()
            .map(|c| c.default),
        Some(SessionBackendKind::Rex)
    );
    enrich_worker_glass(&mut remote_workers[0], Some(&fleet), Some(&rex));
    assert_eq!(remote_workers[0].glass_kind.as_deref(), Some("rex"));
    assert_eq!(
        remote_workers[0].glass_url.as_deref(),
        Some("https://rex-local.example.ts.net")
    );
    assert_eq!(
        remote_workers[0].glass_session.as_deref(),
        Some("session:fallback")
    );
    Ok(())
}

#[test]
fn workers_probe_python_keeps_codex_daemon_filter_and_scrubs_glass_env() -> Result<()> {
    let probe_script = include_str!("../src/workers_probe.py");
    let check = r#"
import ast, sys
src = sys.stdin.read()
tree = ast.parse(src)
wanted = [
    n for n in tree.body
    if (isinstance(n, ast.Assign) and any(getattr(t, "id", "") in {"CODEX_DAEMON_SUBCOMMANDS", "CODEX_VALUE_FLAGS"} for t in n.targets))
    or (isinstance(n, ast.FunctionDef) and n.name in {"is_codex_daemon", "safe_glass_id"})
]
import re
ns = {"re": re, "Path": __import__("pathlib").Path, "SECRET_MARKER": re.compile(r"(?:^|[^a-z0-9])(?:sk-|bearer)")}
exec(compile(ast.Module(body=wanted, type_ignores=[]), "workers_probe.py", "exec"), ns)
assert ns["is_codex_daemon"](["codex", "app-server"]) is True
assert ns["is_codex_daemon"](["codex", "exec", "fix bug"]) is False
assert ns["safe_glass_id"]("session:abc-123") == "session:abc-123"
assert ns["safe_glass_id"]("sk-leak") is None

exec(sys.argv[1], ns)
def classify(env, chain):
    return ns["classify_session"](env, chain, ns["safe_glass_id"])
def ran(comm, *words):
    return classify({}, [(10, comm, list(words))])[0]
assert classify({"REX_BLOCK": "block:1"}, []) == ("rex", "block:1")
assert classify({"OMNIGENT_SESSION": "om-9"}, []) == ("omnigent", "om-9")
assert classify({"TMUX": "/tmp/tmux-501/default,1,0"}, []) == ("tmux", None)
assert classify({}, []) == ("cli", None)
# Exact executable names, directly or behind a launcher.
assert ran("node", "omnigent", "run") == "omnigent"
assert ran("node", "/usr/bin/node", "--no-warnings", "/opt/bin/omnigent.js") == "omnigent"
assert ran("python3", "python3.12", "-m", "omnigent.cli") == "omnigent"
assert ran("uv", "uv", "run", "omnigent") == "omnigent"
assert ran("tmux: server", "tmux", "new") == "tmux"
assert ran("bash", "-bash") == "cli"
# A name inside a path, an argument or a longer word is not a session.
assert ran("codex", "codex", "exec", "fix omnigent") == "cli"
assert ran("vim", "vim", "/work/omnigent/README.md") == "cli"
assert ran("python3", "python3", "/work/omnigent/tests/probe.py") == "cli"
assert ran("node", "node", "my-omnigent-helper") == "cli"
assert ran("sh", "sh", "-c", "rex") == "cli"
# An adapter without a descriptor can declare itself; a bad name cannot.
assert classify({"KEEL_SESSION_KIND": "zellij", "KEEL_SESSION_ID": "s-1"}, []) == ("zellij", "s-1")
assert classify({"KEEL_SESSION_KIND": "Bad Kind"}, []) == ("cli", None)
"#;
    let mut child = Command::new("python3")
        .args([
            "-IBS",
            "-c",
            check,
            include_str!("../src/session_adapters.py"),
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("stdin")?
        .write_all(probe_script.as_bytes())?;
    let out = child.wait_with_output()?;
    ensure!(
        out.status.success(),
        "python check failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[test]
fn cross_os_release_deploy_uses_verified_cached_artifact_without_remote_cargo() -> Result<()> {
    let fixture = Fixture::new("keel-cross-deploy")?;
    let ver = env!("CARGO_PKG_VERSION");
    // Mock a remote whose platform is opposite the host so the cross-OS
    // copy_verified_release path is exercised on both Linux and macOS runners.
    let (remote_os, remote_arch, remote_target) = if cfg!(target_os = "linux") {
        ("Darwin", "arm64", "aarch64-apple-darwin")
    } else {
        ("Linux", "x86_64", "x86_64-unknown-linux-musl")
    };
    let target_dir = fixture
        .0
        .join(format!(".cache/keel/releases/{ver}/{remote_target}"));
    fs::create_dir_all(&target_dir)?;
    let cached_bin = target_dir.join("keel");
    fs::write(&cached_bin, "#!/bin/sh\necho 'keel 0.1.1-linux'\n")?;
    fs::set_permissions(&cached_bin, fs::Permissions::from_mode(0o755))?;

    // Sign SHA256SUMS with an ephemeral ed25519 keypair.
    let key = fixture.0.join("release_key");
    ensure!(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()?
            .success(),
        "ssh-keygen failed"
    );
    let pub_key = fs::read_to_string(fixture.0.join("release_key.pub"))?;
    let allowed_signers = fixture.0.join("allowed_signers");
    fs::write(&allowed_signers, format!("release@keel {pub_key}"))?;

    let shasum_out = Command::new("shasum")
        .args(["-a", "256"])
        .arg(&cached_bin)
        .output()?;
    let bin_sha = String::from_utf8(shasum_out.stdout)?
        .split_whitespace()
        .next()
        .context("missing shasum")?
        .to_owned();
    let sums = fixture
        .0
        .join(format!(".cache/keel/releases/{ver}/SHA256SUMS"));
    fs::write(&sums, format!("{bin_sha}  {remote_target}/keel\n"))?;
    ensure!(
        Command::new("ssh-keygen")
            .args(["-Y", "sign", "-f"])
            .arg(&key)
            .args(["-n", "keel-release"])
            .arg(&sums)
            .status()?
            .success(),
        "ssh-keygen -Y sign failed"
    );
    fs::rename(
        fixture
            .0
            .join(format!(".cache/keel/releases/{ver}/SHA256SUMS.sig")),
        fixture
            .0
            .join(format!(".cache/keel/releases/{ver}/SHA256SUMS.sshsig")),
    )?;

    let remote_home = fixture.0.join("remote-home");
    fs::create_dir_all(&remote_home)?;
    let install_dir = remote_home.join("bin");

    // Mock ssh simulating a worker on the opposite OS/arch with NO cargo and NO source checkout.
    fixture.script(
        "ssh",
        &format!(
            r#"#!/bin/sh
set -eu
while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
shift
[ "$1" = "worker.example" ] || exit 255
shift
export HOME="{}"
cat > "$HOME/.mock_uname.sh" <<'EOF'
#!/bin/sh
case "${{1:-}}" in
  -s) echo "{remote_os}" ;;
  -m) echo "{remote_arch}" ;;
  *) /usr/bin/uname "$@" ;;
esac
EOF
chmod 755 "$HOME/.mock_uname.sh"
mkdir -p "$HOME/.shim"
cp "$HOME/.mock_uname.sh" "$HOME/.shim/uname"
PATH="$HOME/.shim:$PATH" exec sh -c "$1"
"#,
            remote_home.display(),
            remote_os = remote_os,
            remote_arch = remote_arch
        ),
    )?;

    let fleet_path = fixture.0.join("fleet.yaml");
    fs::write(
        &fleet_path,
        r#"
schema_version: "2"
rung: 3
hosts:
  worker:
    profile: linux-worker
    connection: {kind: ssh, identity: worker.example}
"#,
    )?;

    let mut plan_cmd = fixture.cmd(&[
        "fleet",
        "deploy-self",
        "--config",
        fleet_path.to_str().unwrap(),
        "--install-dir",
        install_dir.to_str().unwrap(),
        "--json",
    ]);
    plan_cmd.env("KEEL_RELEASE_ALLOWED_SIGNERS", &allowed_signers);
    let plan_out = plan_cmd.output()?;
    ensure!(
        plan_out.status.success(),
        "deploy-self preview failed: stdout={} stderr={}",
        String::from_utf8_lossy(&plan_out.stdout),
        String::from_utf8_lossy(&plan_out.stderr)
    );
    let plan: Value = serde_json::from_slice(&plan_out.stdout)?;
    assert_eq!(plan["status"], "planned");
    assert_eq!(plan["hosts"][0]["strategy"], "copy_verified_release");
    assert_eq!(plan["hosts"][0]["target"], remote_target);
    assert_eq!(plan["hosts"][0]["artifact_sha256"], bin_sha);
    assert_eq!(plan["hosts"][0]["signature_verified"], true);

    let mut apply_cmd = fixture.cmd(&[
        "fleet",
        "deploy-self",
        "--config",
        fleet_path.to_str().unwrap(),
        "--install-dir",
        install_dir.to_str().unwrap(),
        "--apply",
        "--json",
    ]);
    apply_cmd.env("KEEL_RELEASE_ALLOWED_SIGNERS", &allowed_signers);
    let apply_out = apply_cmd.output()?;
    ensure!(
        apply_out.status.success(),
        "deploy-self apply failed: stdout={} stderr={}",
        String::from_utf8_lossy(&apply_out.stdout),
        String::from_utf8_lossy(&apply_out.stderr)
    );
    let applied: Value = serde_json::from_slice(&apply_out.stdout)?;
    assert_eq!(applied["status"], "applied");
    assert_eq!(applied["hosts"][0]["after_sha256"], bin_sha);
    assert_eq!(applied["hosts"][0]["version"], "keel 0.1.1-linux");
    assert_eq!(fs::read(install_dir.join("keel"))?, fs::read(&cached_bin)?);
    Ok(())
}

#[test]
fn inspect_uses_python_fallback_when_keel_absent_and_classifies_ssh_unreachable() -> Result<()> {
    let fixture = Fixture::new("keel-inspect-fallback")?;
    let remote_home = fixture.0.join("remote-home");
    fs::create_dir_all(remote_home.join(".npm"))?;
    fs::write(remote_home.join(".npm/cache.tgz"), vec![b'z'; 1024])?;
    fs::create_dir_all(remote_home.join(".codex/sessions/2026/01"))?;
    fs::write(
        remote_home.join(".codex/sessions/2026/01/sess.jsonl"),
        "{}\n",
    )?;

    // Mock ssh:
    // - `offline.example` exits 255 -> ssh_unreachable
    // - `worker.example` fails `inventory` (no `du` in minimal shim) while `python3` succeeds -> ssh_python_fallback + keel_not_installed
    fixture.script(
        "ssh",
        &format!(
            r#"#!/bin/sh
set -eu
while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
shift
host=$1
shift
case "$host" in
  offline.example) exit 255 ;;
  worker.example)
    export HOME="{}"
    export PATH="/usr/bin:/bin"
    case "$1" in
      *"du -skx"*) exit 1 ;;
      *) exec sh -c "$1" ;;
    esac
    ;;
  *) exit 255 ;;
esac
"#,
            remote_home.display()
        ),
    )?;

    let fleet_path = fixture.0.join("fleet.yaml");
    fs::write(
        &fleet_path,
        r#"
schema_version: "2"
rung: 3
hosts:
  local:
    profile: laptop
    connection: {kind: local}
  worker:
    profile: linux-worker
    connection: {kind: ssh, identity: worker.example}
  offline:
    profile: linux-worker
    connection: {kind: ssh, identity: offline.example}
"#,
    )?;

    let out = fixture
        .cmd(&[
            "inspect",
            "--config",
            fleet_path.to_str().unwrap(),
            "--json",
        ])
        .output()?;
    // `offline` host makes exit code non-zero while still emitting valid JSON.
    let report: Value = serde_json::from_slice(&out.stdout)?;
    let hosts = report["hosts"].as_array().context("missing hosts")?;

    let worker = hosts
        .iter()
        .find(|h| h["id"] == "worker")
        .context("missing worker")?;
    assert_eq!(worker["data"]["source"], "ssh_python_fallback");
    assert_eq!(worker["data"]["unavailable_reason"], "keel_not_installed");
    assert!(worker["data"]["finding_groups"]["dev_cache"]["count"].as_u64() >= Some(1));
    assert_eq!(
        worker["data"]["finding_groups"]["codex_sessions"]["count"],
        1
    );

    let offline = hosts
        .iter()
        .find(|h| h["id"] == "offline")
        .context("missing offline")?;
    assert!(
        offline["error"]
            .as_str()
            .unwrap_or_default()
            .contains("ssh_unreachable")
    );
    Ok(())
}

#[test]
fn antigravity_sessions_list_populates_redacted_human_previews() -> Result<()> {
    let fixture = Fixture::new("keel-ag-preview")?;
    let ag_user = fixture
        .0
        .join(".gemini/antigravity-cli/brain/ag-user/.system_generated/logs");
    fs::create_dir_all(&ag_user)?;
    fs::write(
        ag_user.join("transcript.jsonl"),
        concat!(
            r#"{"type":"SYSTEM_MESSAGE","source":"SYSTEM_SDK","created_at":"2026-12-15T01:00:00Z","content":"The Data Agent Kit plugin needs to be configured."}"#,
            "\n",
            r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-15T01:00:01Z","content":"Fix REx discovery Bearer secret-tok"}"#,
            "\n"
        ),
    )?;

    let ag_subagent = fixture
        .0
        .join(".gemini/antigravity-cli/brain/ag-sub/.system_generated/logs");
    fs::create_dir_all(&ag_subagent)?;
    fs::write(
        ag_subagent.join("transcript.jsonl"),
        concat!(
            r#"{"type":"SYSTEM_MESSAGE","source":"SYSTEM_SDK","created_at":"2026-12-15T02:00:00Z","content":"[Message] priority=HIGH content=Implement Spec 25 workers glass deploy token=secret123\n</SYSTEM_MESSAGE>"}"#,
            "\n",
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","created_at":"2026-12-15T02:00:02Z","response":"Working on it"}"#,
            "\n"
        ),
    )?;

    let list = fixture.json(&["sessions", "list", "--harness", "antigravity", "--json"])?;
    let rows = list.as_array().context("expected array")?;
    assert_eq!(rows.len(), 2);
    let user_row = rows
        .iter()
        .find(|r| r["session_id"] == "antigravity:ag-user")
        .context("missing ag-user")?;
    assert_eq!(user_row["preview"], "Fix REx discovery [REDACTED]");

    let sub_row = rows
        .iter()
        .find(|r| r["session_id"] == "antigravity:ag-sub")
        .context("missing ag-sub")?;
    let sub_preview = sub_row["preview"].as_str().unwrap_or_default();
    assert!(sub_preview.contains("Implement Spec 25 workers glass deploy"));
    assert!(sub_preview.contains("[REDACTED]"));
    assert!(!sub_preview.contains("secret123"));
    assert!(!sub_preview.contains("secret-tok"));
    Ok(())
}

#[test]
fn terminal_ws_auto_discovers_rex_and_streams_capture_in_watch_mode() -> Result<()> {
    use keel::terminal_ws::{WsFrame, read_ws_frame, serve, write_ws_frame};
    use std::net::TcpStream;

    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        return Ok(());
    };
    let addr = listener.local_addr()?;

    // Use a fleet with `session_backend: {default: rex}` and NO `rex_url`,
    // and check `serve` rejects stdin while streaming `rex capture` or activity fallback.
    let fleet: Fleet = serde_yaml_ng::from_str(
        r#"
schema_version: "2"
rung: 1
hosts:
  local:
    profile: laptop
    connection: {kind: local}
    session_backend: {default: rex}
"#,
    )?;

    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = serve(
                &mut stream,
                "dGhlIHNhbXBsZSBub25jZQ==",
                "local:1",
                Some(&fleet),
                |s, timeout| s.set_read_timeout(timeout),
            );
        }
    });

    let mut client = TcpStream::connect(addr)?;
    client.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    let mut header = Vec::new();
    let mut byte = [0u8; 1];
    while header.len() < 4096 {
        client.read_exact(&mut byte)?;
        header.push(byte[0]);
        if header.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header_str = String::from_utf8_lossy(&header);
    assert!(header_str.starts_with("HTTP/1.1 101"));

    // Read initial mode_change (input locked).
    let first = read_ws_frame(&mut client, false)?;
    assert!(matches!(first, Some(WsFrame::Text(ref t)) if t.contains("\"write_enabled\":false")));

    // Attempted stdin write must be rejected with watch_mode_read_only.
    write_ws_frame(
        &mut client,
        0x1,
        br#"{"type":"stdin","data":"ls\n"}"#,
        Some([1, 2, 3, 4]),
    )?;
    let mut saw_read_only = false;
    for _ in 0..8 {
        if let Ok(Some(WsFrame::Text(t))) = read_ws_frame(&mut client, false)
            && t.contains("watch_mode_read_only")
        {
            saw_read_only = true;
            break;
        }
    }
    assert!(saw_read_only);
    let _ = write_ws_frame(&mut client, 0x8, &[], Some([1, 2, 3, 4]));
    let _ = server.join();
    Ok(())
}

#[test]
fn terminal_ws_does_not_attach_unrelated_rex_to_non_rex_worker() -> Result<()> {
    use keel::terminal_ws::{WsFrame, read_ws_frame, serve, write_ws_frame};
    use std::net::TcpStream;

    let fixture = Fixture::new("keel-non-rex")?;
    let marker = fixture.0.join("rex-capture-called");
    fixture.script(
        "rex",
        &format!(
            r#"#!/bin/sh
case "${{1:-}}" in
  whoami)
    printf 'session: session:unrelated-99\nblock: block:unrelated-99\n'
    ;;
  capture)
    printf 'called\n' >> "{}"
    printf 'UNRELATED_REX_TERMINAL_OUTPUT\n'
    ;;
esac
"#,
            marker.display()
        ),
    )?;

    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        return Ok(());
    };
    let addr = listener.local_addr()?;

    let fleet: Fleet = serde_yaml_ng::from_str(
        r#"
schema_version: "2"
rung: 1
hosts:
  local:
    profile: laptop
    connection: {kind: local}
    session_backend: {default: auto}
"#,
    )?;

    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = serve(
                &mut stream,
                "dGhlIHNhbXBsZSBub25jZQ==",
                "local:1",
                Some(&fleet),
                |s, timeout| s.set_read_timeout(timeout),
            );
        }
    });

    let mut client = TcpStream::connect(addr)?;
    client.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    let mut header = Vec::new();
    let mut byte = [0u8; 1];
    while header.len() < 4096 {
        client.read_exact(&mut byte)?;
        header.push(byte[0]);
        if header.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let mut frames = Vec::new();
    for _ in 0..4 {
        if let Ok(Some(WsFrame::Text(t))) = read_ws_frame(&mut client, false) {
            frames.push(t);
            if frames
                .iter()
                .any(|f| f.contains("\"backend\":\"activity\""))
            {
                break;
            }
        }
    }
    let _ = write_ws_frame(&mut client, 0x8, &[], Some([1, 2, 3, 4]));
    let _ = server.join();
    assert!(!marker.exists(), "non-REx worker invoked rex capture");
    assert!(
        !frames.iter().any(|f| f.contains("\"backend\":\"rex\"")),
        "unexpected rex backend selected: {frames:?}"
    );
    Ok(())
}

#[test]
fn deploy_self_cross_os_requires_from_source_and_cleans_up_failed_first_install() -> Result<()> {
    let fixture = Fixture::new("keel-deploy-from-source")?;
    let remote_home = fixture.0.join("remote-home");
    // One repository holds the crate in a subfolder, the other is the crate itself.
    for manifest in ["monorepo/keel", "standalone"] {
        fs::create_dir_all(remote_home.join(manifest))?;
        fs::write(
            remote_home.join(manifest).join("Cargo.toml"),
            "[package]\nname = \"keel\"\nversion = \"0.1.1\"\n",
        )?;
    }
    fixture.script(
        "cargo",
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/cargo-args"
mkdir -p "$HOME/.keel/build/release"
printf '#!/bin/sh\necho keel 0.1.1\n' > "$HOME/.keel/build/release/keel"
"#,
    )?;
    let target_os = if cfg!(target_os = "macos") {
        "Linux"
    } else {
        "Darwin"
    };
    let target_arch = if cfg!(target_os = "macos") {
        "x86_64"
    } else {
        "arm64"
    };
    fixture.script(
        "ssh",
        &format!(
            r#"#!/bin/sh
set -eu
while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
shift
[ "$1" = "worker.example" ] || exit 255
shift
export HOME="{}"
cat > "$HOME/.mock_uname.sh" <<'EOF'
#!/bin/sh
case "${{1:-}}" in
  -s) echo "{}" ;;
  -m) echo "{}" ;;
  *) /usr/bin/uname "$@" ;;
esac
EOF
chmod 755 "$HOME/.mock_uname.sh"
mkdir -p "$HOME/.shim"
cp "$HOME/.mock_uname.sh" "$HOME/.shim/uname"
PATH="$HOME/.shim:$PATH" exec sh -c "$1"
"#,
            remote_home.display(),
            target_os,
            target_arch
        ),
    )?;
    let fleet_path = fixture.0.join("fleet.yaml");
    fs::write(
        &fleet_path,
        "schema_version: '2'\nrung: 3\nhosts:\n  worker: {profile: linux-worker, connection: {kind: ssh, identity: worker.example}}\n",
    )?;

    // Without --from-source, cross-OS deploy with --binary or no cached release must fail rather than silently selecting remote_cargo_build.
    let bad_bin = fixture.script("broken-keel", "#!/bin/sh\nexit 42\n")?;
    let without_flag = fixture
        .cmd(&[
            "fleet",
            "deploy-self",
            "--config",
            fleet_path.to_str().unwrap(),
            "--binary",
            bad_bin.to_str().unwrap(),
            "--json",
        ])
        .output()?;
    assert!(!without_flag.status.success());

    let without_bin = fixture
        .cmd(&[
            "fleet",
            "deploy-self",
            "--config",
            fleet_path.to_str().unwrap(),
            "--json",
        ])
        .output()?;
    assert!(!without_bin.status.success());
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&without_bin.stdout),
        String::from_utf8_lossy(&without_bin.stderr)
    );
    assert!(combined.contains("--from-source"), "{combined}");

    // A source build needs an explicit checkout; no folder is guessed.
    let from_source = [
        "fleet",
        "deploy-self",
        "--config",
        fleet_path.to_str().unwrap(),
        "--from-source",
        "--json",
    ];
    let unset = fixture.cmd(&from_source).output()?;
    assert!(!unset.status.success());
    let report = String::from_utf8_lossy(&unset.stdout) + String::from_utf8_lossy(&unset.stderr);
    assert!(report.contains("KEEL_DEPLOY_SOURCE"), "{unset:?}");

    // Both layouts resolve, from the flag or the environment.
    let mut by_flag = from_source.to_vec();
    by_flag.extend(["--source-repo", "~/monorepo"]);
    let planned = fixture.json(&by_flag)?;
    assert_eq!(planned["hosts"][0]["strategy"], "remote_cargo_build");
    assert_eq!(planned["hosts"][0]["source_repo"], "~/monorepo");
    by_flag.push("--apply");
    assert_eq!(fixture.json(&by_flag)?["hosts"][0]["status"], "applied");
    let by_env = fixture
        .cmd(&from_source)
        .arg("--apply")
        .env("KEEL_DEPLOY_SOURCE", remote_home.join("standalone"))
        .output()?;
    assert!(by_env.status.success(), "{by_env:?}");
    let cargo_args = fs::read_to_string(remote_home.join("cargo-args"))?;
    for manifest in ["monorepo/keel/Cargo.toml", "standalone/Cargo.toml"] {
        let expected = format!("--manifest-path {}", remote_home.join(manifest).display());
        assert!(cargo_args.contains(&expected), "{cargo_args}");
    }
    let relative = fixture
        .cmd(&from_source)
        .env("KEEL_DEPLOY_SOURCE", "relative/checkout")
        .output()?;
    assert!(!relative.status.success());

    // Failed first install on local host (no .bak) must delete the failing target binary.
    let local_fleet = fixture.0.join("local-fleet.yaml");
    fs::write(
        &local_fleet,
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n",
    )?;
    let install_dir = fixture.0.join("fresh-install");
    let fail_apply = fixture
        .cmd(&[
            "fleet",
            "deploy-self",
            "--config",
            local_fleet.to_str().unwrap(),
            "--binary",
            bad_bin.to_str().unwrap(),
            "--install-dir",
            install_dir.to_str().unwrap(),
            "--apply",
            "--json",
        ])
        .output()?;
    assert!(!fail_apply.status.success());
    assert!(!install_dir.join("keel").exists());
    Ok(())
}
