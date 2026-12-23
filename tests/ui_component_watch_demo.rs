use std::fs;
use std::io::Write;
#[cfg(feature = "ui")]
use std::io::{BufRead, BufReader, Read};
#[cfg(feature = "ui")]
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(feature = "ui")]
use std::time::Duration;

use serde_json::Value;

#[cfg(feature = "ui")]
include!("support/fixture_disk.rs");

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn workspace() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "keel-slice4b-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("home")).unwrap();
    root
}

fn keel(root: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
    command.current_dir(root).env("HOME", root.join("home"));
    command
}

fn json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

#[test]
fn component_list_and_verify_report_every_pin() {
    let root = workspace();
    let entry = |name| {
        serde_json::json!({
            "version": "1.2.0", "source": "https://example.org/releases",
            "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "binary_name": name, "optional": name == "missing"
        })
    };
    let lock = serde_json::json!({
        "schema_version": "1",
        "components": {"good": entry("good"), "missing": entry("missing"), "wrong": entry("wrong")}
    });
    fs::write(root.join("fleet.lock.json"), lock.to_string()).unwrap();
    fs::write(root.join("good"), "abc").unwrap();
    fs::write(root.join("wrong"), "wrong").unwrap();
    let run = |action| {
        keel(&root)
            .args([
                "component",
                action,
                "--lock",
                "fleet.lock.json",
                "--bin-dir",
                ".",
                "--json",
            ])
            .output()
            .unwrap()
    };
    let listing = run("list");
    assert!(listing.status.success());
    assert_eq!(json(&listing.stdout), lock);
    let verification = run("verify");
    assert_eq!(verification.status.code(), Some(1));
    let result = json(&verification.stdout);
    assert_eq!(result["components"]["good"]["status"], "ok");
    assert_eq!(result["components"]["missing"]["status"], "missing");
    assert_eq!(result["components"]["wrong"]["status"], "digest_mismatch");
    fs::write(root.join("wrong"), "abc").unwrap();
    assert!(run("verify").status.success());

    let mut bad_lock = lock;
    bad_lock["components"]["missing"]["binary_name"] = "../outside".into();
    fs::write(root.join("fleet.lock.json"), bad_lock.to_string()).unwrap();
    assert!(!run("verify").status.success());
}

#[cfg(feature = "ui")]
fn request(addr: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(
            reader.read_line(&mut line).unwrap_or_else(|error| {
                panic!(
                    "read response for {}: {error}",
                    request.lines().next().unwrap()
                )
            }),
            0,
            "{headers}"
        );
        headers.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let size = headers
        .lines()
        .find_map(|line| line.strip_prefix("Content-Length: "))
        .unwrap()
        .parse::<usize>()
        .unwrap();
    if !request.starts_with("HEAD ") {
        let mut body = vec![0; size];
        reader.read_exact(&mut body).unwrap();
        headers.push_str(&String::from_utf8_lossy(&body));
    }
    headers
}

#[cfg(feature = "ui")]
struct Server(std::process::Child);

#[cfg(feature = "ui")]
impl Server {
    fn stop(&mut self) {
        drop(self.0.stdin.take());
        assert!(self.0.wait().unwrap().success());
    }
}

#[cfg(feature = "ui")]
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(feature = "ui")]
fn start_server(command: &mut Command, options: &[&str]) -> (Server, SocketAddr) {
    let mut server = Server(
        command
            .args(["ui", "--bind", "127.0.0.1:0", "--shutdown-on-eof"])
            .args(options)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut ready = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    let addr = ready
        .trim()
        .strip_prefix("Listening on http://")
        .unwrap()
        .parse()
        .unwrap();
    (server, addr)
}

#[cfg(feature = "ui")]
fn get(addr: SocketAddr, path: &str) -> String {
    request(
        addr,
        &format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
    )
}

#[cfg(feature = "ui")]
fn response_json(response: &str) -> Value {
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    json(response.split_once("\r\n\r\n").unwrap().1.as_bytes())
}

#[test]
#[cfg(feature = "ui")]
fn ui_serves_live_read_only_routes_and_stops_on_eof() {
    let root = workspace().canonicalize().unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    confine_disk_probes(&root.join("bin"));
    let forbidden = keel(&root)
        .args(["ui", "--bind", "0.0.0.0:0"])
        .output()
        .unwrap();
    assert!(!forbidden.status.success());
    assert!(String::from_utf8_lossy(&forbidden.stderr).contains("loopback"));
    let mut server_cmd = keel(&root);
    server_cmd.env(
        "PATH",
        format!(
            "{}:/usr/bin:/bin:/usr/sbin:/sbin",
            root.join("bin").display()
        ),
    );
    let (mut server, addr) = start_server(&mut server_cmd, &[]);
    let get = |path: &str| get(addr, path);
    let get_json = |path: &str| response_json(&get(path));
    let start = std::time::Instant::now();
    let shell = get_json("/api/shell");
    assert!(start.elapsed() < Duration::from_millis(200));
    assert_eq!(shell["meta"]["config_loaded"], false);
    assert_eq!(shell["hosts_meta"]["local"]["connection_kind"], "local");
    assert!(shell["topology"].is_object());
    assert!(shell["adapters"].is_array());
    assert!(shell["schedules"].is_array());
    assert_eq!(get_json("/api/tracing")["status"], "unconfigured");
    assert!(get_json("/api/advise")["fleet_health"].is_object());
    for route in ["/api/tracing", "/api/advise"] {
        assert_eq!(get_json(route)["cached"], true);
        assert!(
            request(
                addr,
                &format!("POST {route} HTTP/1.1\r\nHost: {addr}\r\n\r\n")
            )
            .starts_with("HTTP/1.1 405")
        );
    }
    for route in ["/api/status", "/api/inspect"] {
        let first = get_json(route);
        assert_eq!(first["cached"], false);
        assert!(first["probe_duration_ms"].is_u64());
        let cached = get_json(route);
        assert_eq!(cached["cached"], true);
        assert_eq!(cached["probe_duration_ms"], first["probe_duration_ms"]);
        let fresh = get_json(&format!("{route}?refresh=1"));
        assert_eq!(fresh["cached"], false);
        if route == "/api/status" {
            assert_eq!(fresh["status"]["hosts"][0]["id"], "local");
            assert!(fresh["governor"]["state"].is_string());
            assert!(fresh["tool_matrix"].is_object());
        } else {
            assert!(fresh["inspect"]["hosts"][0]["finding_groups"].is_object());
            assert!(fresh["inspect"]["estimated_reclaimable_bytes"].is_u64());
        }
    }
    assert_overview(&get_json("/api/overview?refresh=1"));
    assert!(get("/api/status?refresh=%0a").starts_with("HTTP/1.1 400"));
    assert!(get("/missing?refresh=1").starts_with("HTTP/1.1 404"));
    for path in ["/", "/api/health", "/api/overview", "/app.webmanifest"] {
        let response = get(path);
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.1 200 OK"), "{headers}");
        assert!(headers.contains("Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self' ws: wss:; img-src 'self' data:; font-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n"));
        assert!(headers.contains("X-Content-Type-Options: nosniff"));
        match path {
            "/" => {
                assert!(body.contains("Keel Studio"));
                assert!(!body.contains(" style="));
                assert!(!body.contains("<style"));
                assert!(!body.contains("<script>"));
            }
            "/api/health" => assert_eq!(
                json(body.as_bytes()),
                serde_json::json!({"status":"ok","service":"keel-ui"})
            ),
            "/api/overview" => assert_overview(&json(body.as_bytes())),
            _ => assert!(!body.is_empty()),
        }
    }
    assert!(
        request(addr, &format!("POST / HTTP/1.1\r\nHost: {addr}\r\n\r\n"))
            .starts_with("HTTP/1.1 405")
    );
    assert!(
        request(addr, "GET / HTTP/1.1\r\nHost: outside.example\r\n\r\n")
            .starts_with("HTTP/1.1 400")
    );
    // Fill the complete budget without a header terminator. A valid request
    // would need more bytes, so the server must reject it at this boundary.
    let prefix = format!("GET / HTTP/1.1\r\nHost: {addr}\r\nX-Large: ");
    let oversized = format!("{prefix}{}", "a".repeat(16384 - prefix.len()));
    assert!(request(addr, &oversized).starts_with("HTTP/1.1 431"));
    let head = request(
        addr,
        &format!("HEAD /api/health HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
    );
    assert!(head.starts_with("HTTP/1.1 200"));
    assert!(head.ends_with("\r\n\r\n"));
    assert!(get("/missing").starts_with("HTTP/1.1 404"));
    assert!(
        request(
            addr,
            "GET /api/health HTTP/1.1\r\nHost: console.tailnet.ts.net\r\n\r\n"
        )
        .starts_with("HTTP/1.1 200")
    );
    // Clients that have connected but have not sent headers occupy all slots.
    let occupied: Vec<_> = (0..48)
        .map(|_| TcpStream::connect_timeout(&addr, Duration::from_secs(1)).unwrap())
        .collect();
    let overflow = TcpStream::connect_timeout(&addr, Duration::from_secs(1)).unwrap();
    overflow
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut status_line = String::new();
    BufReader::new(overflow)
        .read_line(&mut status_line)
        .unwrap();
    assert_eq!(status_line, "HTTP/1.1 503 Service Unavailable\r\n");
    drop(occupied);
    server.stop();

    let once = keel(&root).args(["ui", "--once-json"]).output().unwrap();
    assert!(once.status.success());
    assert_overview(&json(&once.stdout));
}

#[test]
fn embedded_ui_assets_stay_within_csp_motion_and_size_budgets() {
    let manifest_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let ui_dist = manifest_root.join("ui-dist");
    let budget: Value =
        serde_json::from_slice(&fs::read(ui_dist.join("budget.json")).unwrap()).unwrap();
    let brotli_total = budget["brotli_total"].as_u64().unwrap();
    assert!(
        brotli_total <= 650 * 1024,
        "embedded Studio brotli uses {brotli_total} bytes (budget: 650 KiB)"
    );
    let html = fs::read_to_string(ui_dist.join("index.html")).unwrap();
    for forbidden in [" style=", "<style", "<script>", "http://", "https://"] {
        assert!(!html.contains(forbidden), "index.html contains {forbidden}");
    }
    let source = fs::read_to_string(manifest_root.join("src/ui.rs")).unwrap();
    assert!(source.contains("include!(\"../ui-dist/assets.rs\")"));
    assert!(source.contains("frame-ancestors 'none'"));
}

#[cfg(feature = "ui")]
fn assert_overview(value: &Value) {
    assert_eq!(value["status"]["hosts"][0]["id"], "local");
    assert!(value["governor"]["state"].is_string());
    assert!(value["inspect"]["hosts"][0]["id"].is_string());
    assert_eq!(value["meta"]["config_loaded"], false);
    assert!(value["meta"]["rung"].is_null());
    assert_eq!(value["hosts_meta"]["local"]["connection_kind"], "local");
}

#[cfg(feature = "ui")]
const UI_FLEET: &str = r#"
schema_version: "2"
rung: 3
hosts:
  station:
    profile: station
    connection: {kind: local}
    capabilities: [core, control-plane, tailnet-serve]
  worker:
    profile: linux-worker
    connection: {kind: ssh, identity: worker.example}
  offline:
    profile: linux-worker
    connection: {kind: ssh, identity: offline.example}
topology:
  control_plane: {host: station, exposure: tailscale-serve}
  tracing: {primary_host: station, retention_max_gb: 12, export_from: [worker]}
glass: {adapter: omnigent}
schedules:
  - {id: inventory, host: all, kind: inspect-clean, cron: "* * * * *", dry_run: true}
"#;

#[test]
#[cfg(feature = "ui")]
fn ui_probes_hosts_in_parallel_and_serves_fast_routes_during_inspection() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    let root = workspace().canonicalize().unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    confine_disk_probes(&root.join("bin"));
    fs::write(root.join("fleet.yaml"), UI_FLEET).unwrap();
    let ssh = root.join("bin/ssh");
    fs::write(
        &ssh,
        r#"#!/bin/sh
set -eu
printf 'ssh\n' >> "$HOME/ssh-attempts"
if [ "$1" = "-V" ]; then
  printf 'OpenSSH_9.9p2\n' >&2
  exit 0
fi
while [ "$1" != -- ]; do shift; done
shift
case "$2" in
  *'worktree list'*) : > "$HOME/worktrees-$1"; exit 0 ;;
  *'du -skx'*)
    : > "$HOME/started-$1"
    for n in 1 2 3 4 5 6 7 8 9 10; do
      [ ! -f "$HOME/release-scan" ] || break
      sleep 0.5
    done
    [ -f "$HOME/release-scan" ] || exit 1
    exit 0 ;;
  *active_workers*) printf 'hostname\tfixture\nos\tLinux\narch\tx86_64\nswap_used_bytes\t0\npsi_some_avg10\t0\n' ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    let mut command = keel(&root);
    command.env_clear().env("HOME", root.join("home")).env(
        "PATH",
        format!(
            "{}:/usr/bin:/bin:/usr/sbin:/sbin",
            root.join("bin").display()
        ),
    );
    let (mut server, addr) = start_server(&mut command, &["--config", "fleet.yaml"]);
    let start = Instant::now();
    let shell = response_json(&get(addr, "/api/shell"));
    assert!(start.elapsed() < Duration::from_millis(200));
    assert!(!root.join("home/ssh-attempts").exists());
    assert_eq!(
        shell["schedules"][0]["platforms_by_host"]["worker"],
        "systemd"
    );
    assert!(shell["schedules"][0]["next_due_utc"].is_string());

    let pending = std::thread::spawn(move || get(addr, "/api/inspect"));
    let deadline = Instant::now() + Duration::from_secs(3);
    for host in ["offline.example", "worker.example"] {
        let marker = root.join("home").join(format!("started-{host}"));
        while !marker.is_file() {
            assert!(
                Instant::now() < deadline,
                "inventory did not start for {host}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!root.join("home").join(format!("worktrees-{host}")).exists());
    }
    let start = Instant::now();
    assert_eq!(
        response_json(&get(addr, "/api/shell"))["hosts_meta"],
        shell["hosts_meta"]
    );
    assert_eq!(response_json(&get(addr, "/api/health"))["status"], "ok");
    assert!(start.elapsed() < Duration::from_millis(200));
    assert!(
        !pending.is_finished(),
        "inspection finished before the gate opened"
    );
    let status = response_json(&get(addr, "/api/status"));
    assert!(!pending.is_finished(), "status waited for inspection");
    fs::write(root.join("home/release-scan"), "").unwrap();
    let inspection = response_json(&pending.join().unwrap());
    for host in ["offline.example", "worker.example"] {
        assert!(
            root.join("home")
                .join(format!("worktrees-{host}"))
                .is_file()
        );
    }
    for (hosts, path) in [(&status, "status"), (&inspection, "inspect")] {
        let ids: Vec<_> = hosts[path]["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|host| host["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["station", "offline", "worker"]);
    }
    let attempts = root.join("home/ssh-attempts");
    let before = fs::metadata(&attempts).unwrap().len();
    let overview = response_json(&get(addr, "/api/overview"));
    assert_eq!(overview["status"], status["status"]);
    assert_eq!(overview["inspect"], inspection["inspect"]);
    assert_eq!(fs::metadata(&attempts).unwrap().len(), before);
    response_json(&get(addr, "/api/overview?refresh=1"));
    assert!(fs::metadata(&attempts).unwrap().len() > before);
    assert_eq!(response_json(&get(addr, "/api/status"))["cached"], true);
    assert_eq!(response_json(&get(addr, "/api/inspect"))["cached"], true);
    server.stop();
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(feature = "ui")]
fn overview_reports_manifest_topology_versions_and_schedule_targets() {
    use std::os::unix::fs::PermissionsExt;

    let root = workspace().canonicalize().unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    confine_disk_probes(&root.join("bin"));
    fs::create_dir(root.join("home/.codex")).unwrap();
    let projects: String = (0..10)
        .map(|n| format!("[projects.\"/missing/project-{n}\"]\n"))
        .collect();
    fs::write(root.join("home/.codex/config.toml"), &projects).unwrap();
    for (name, body) in [
        (
            "ssh",
            r#"
case "$1" in
  -V)
    if [ "${FIXTURE_REMOTE:-}" = yes ]; then
      printf 'OpenSSH_8.9p1, OpenSSL 3.0\n' >&2
    else
      printf 'OpenSSH_9.9p2, LibreSSL 3.3.6\nunrelated diagnostic\n' >&2
    fi
    exit 0 ;;
esac
for argument do
  [ "$argument" != offline.example ] || exit 1
  last="$argument"
done
FIXTURE_REMOTE=yes sh -c "$last"
"#,
        ),
        (
            "omnigent",
            r#"
if [ "${FIXTURE_REMOTE:-}" = yes ]; then
  printf 'omnigent 0.23.0\n'
else
  printf 'omnigent 0.3.0\n'
fi
"#,
        ),
    ] {
        let path = root.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(root.join("fleet.yaml"), UI_FLEET).unwrap();
    let run = |args: &[&str]| {
        let output = keel(&root)
            .env_clear()
            .env("HOME", root.join("home"))
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    root.join("bin").display()
                ),
            )
            .args(args)
            .args(["--config", "fleet.yaml"])
            .output()
            .unwrap();
        let value = json(&output.stdout);
        assert_eq!(
            output.status.code(),
            Some(i32::from(args[0] == "status")),
            "{args:?}: {}",
            value["error"]
        );
        assert!(output.stderr.is_empty());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("unrelated diagnostic"));
        value
    };
    let preview = run(&["inspect", "--clean", "--dry-run", "--json"]);
    assert_eq!(preview["status"], "planned");
    assert_eq!(
        fs::read_to_string(root.join("home/.codex/config.toml")).unwrap(),
        projects
    );
    let conflicting = keel(&root)
        .args(["inspect", "--clean", "--dry-run", "--apply"])
        .output()
        .unwrap();
    assert_eq!(conflicting.status.code(), Some(2));
    let status = run(&["status", "--json"]);
    let ssh_versions = |id| {
        status["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|host| host["id"] == id)
            .unwrap()["data"]["tools"]["ssh"]["version"]
            .as_str()
    };
    assert_eq!(ssh_versions("station"), Some("OpenSSH_9.9p2"));
    assert_eq!(ssh_versions("worker"), Some("OpenSSH_8.9p1"));

    let view = run(&["ui", "--once-json"]);
    assert_eq!(view["status"]["hosts"][0]["id"], "station");
    assert_eq!(view["meta"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(view["meta"]["config_loaded"], true);
    assert_eq!(view["meta"]["rung"], 3);
    assert!(view["meta"]["probe_duration_ms"].is_u64());
    assert_eq!(
        view["hosts_meta"]["station"]["roles"],
        serde_json::json!(["control_plane", "trace_store"])
    );
    assert_eq!(view["hosts_meta"]["worker"]["roles"][0], "trace_exporter");
    assert_eq!(view["hosts_meta"]["station"]["profile"], "station");
    assert_eq!(view["hosts_meta"]["worker"]["connection_kind"], "ssh");
    assert_eq!(
        view["hosts_meta"]["station"]["resources"]["max_concurrent_workers"],
        2
    );
    assert_eq!(
        view["topology"]["control_plane"]["exposure"],
        "tailscale-serve"
    );
    assert_eq!(view["topology"]["tracing"]["retention_max_gb"], 12);
    assert_eq!(view["adapters"].as_array().unwrap().len(), 6);
    assert_eq!(view["adapters"][0]["choice"], "omnigent");
    assert_eq!(view["adapters"][0]["layer"], "delivery");
    assert_eq!(view["adapters"][1]["status"], "contract-only");
    assert!(view["adapters"][1]["safety_invariant"].is_string());
    assert_eq!(view["tool_matrix"].as_object().unwrap().len(), 15);
    assert_eq!(view["tool_matrix"]["omnigent"]["drift"], true);
    assert_eq!(
        view["tool_matrix"]["omnigent"]["hosts"]["offline"],
        Value::Null
    );
    assert_eq!(
        view["tool_matrix"]["ssh"]["hosts"]["worker"]["version"],
        "OpenSSH_8.9p1"
    );
    let audit = &view["inspect"]["hosts"][0];
    assert_eq!(audit["findings"]["dead_codex_project"], 10);
    let group = &audit["finding_groups"]["dead_codex_project"];
    assert_eq!(group["count"], 10);
    assert_eq!(group["sample_paths"].as_array().unwrap().len(), 8);
    let offline_inspect = view["inspect"]["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == "offline")
        .unwrap();
    assert_eq!(offline_inspect["unavailable"], true);
    assert!(offline_inspect["unavailable_reason"].is_string());
    assert!(offline_inspect["error"].is_string());
    let worker_inspect = view["inspect"]["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == "worker")
        .unwrap();
    assert_eq!(worker_inspect["keel_installed"], false);
    assert_eq!(worker_inspect["unavailable_reason"], "keel_not_installed");
    let timer = &view["schedules"][0];
    assert_eq!(timer["host"], "all");
    assert_eq!(timer["kind"], "inspect-clean");
    assert_eq!(timer["dry_run"], true);
    assert_eq!(timer["platforms_by_host"]["station"], "launchd");
    assert_eq!(timer["platforms_by_host"]["worker"], "systemd");
    assert!(timer["next_due_utc"].as_str().unwrap().ends_with(":00Z"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn watch_writes_the_same_structured_snapshot_printed_on_stdout() {
    let root = workspace();
    fs::write(root.join("state.json"), "previous snapshot").unwrap();
    let output = keel(&root)
        .args(["watch", "--once", "--state-out", "state.json", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let snapshot = json(&output.stdout);
    assert!(matches!(
        snapshot["state"].as_str(),
        Some("GREEN" | "YELLOW" | "RED")
    ));
    assert!(snapshot["allow_background_spawns"].is_boolean());
    assert!(snapshot["metrics"].is_object());
    assert!(snapshot.get("pressure").is_some());
    assert_eq!(fs::read(root.join("state.json")).unwrap(), output.stdout);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 2);

    let mut child = keel(&root)
        .args(["watch", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"refresh\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let mut snapshots = serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Value>();
    assert!(snapshots.next().unwrap().is_ok());
    assert!(snapshots.next().unwrap().is_ok());
    assert!(snapshots.next().is_none());
}

#[test]
fn demo_previews_then_creates_an_isolated_repo_with_a_real_regression() {
    let root = workspace();
    let mut command = keel(&root);
    command.args(["demo", "--dir", "sandbox", "--json"]);
    let preview = command.output().unwrap();
    assert!(preview.status.success());
    assert_eq!(json(&preview.stdout)["applied"], false);
    let sandbox = root.join("sandbox");
    assert!(!sandbox.exists());
    let applied = command.arg("--apply").output().unwrap();
    assert!(applied.status.success(), "{:?}", applied);
    assert_eq!(json(&applied.stdout)["applied"], true);
    assert!(sandbox.join(".git/HEAD").is_file());
    assert!(sandbox.join("fleet.yaml").is_file());
    let verify = || {
        Command::new("sh")
            .arg("test.sh")
            .current_dir(&sandbox)
            .output()
            .unwrap()
    };
    assert_eq!(verify().status.code(), Some(1));
    let implementation = sandbox.join("sum.sh");
    let fixed = fs::read_to_string(&implementation)
        .unwrap()
        .replace("$1 - $2", "$1 + $2");
    fs::write(&implementation, fixed).unwrap();
    assert!(verify().status.success());
    assert!(!command.output().unwrap().status.success());
    let manifest = keel(&sandbox)
        .args(["watch", "--once", "--config", "fleet.yaml", "--json"])
        .output()
        .unwrap();
    assert!(manifest.status.success());
}

#[cfg(feature = "ui")]
#[test]
fn ui_method_and_quota_cache_without_delaying_the_shell() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    let root = workspace().canonicalize().unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    fs::create_dir(root.join("home/.claude")).unwrap();
    fs::write(
        root.join("home/.claude/CLAUDE.md"),
        "## Local outline\nPRIVATE_BODY",
    )
    .unwrap();
    let quota = root.join("bin/quota-adapter");
    fs::write(&quota, r#"#!/bin/sh
set -eu
[ "$*" = '--json --no-credential-refresh' ]
[ "$XDG_CACHE_HOME" = /dev/null ]
[ "${TMPDIR:-}" != /dev/null ]
printf 'started\n' >> "$HOME/quota-started"
while [ ! -f "$HOME/release-quota" ]; do /bin/sleep 0.01; done
printf '%s\n' '{"providers":[{"provider":"claude","state":{"status":"auth_required","error":"PRIVATE_QUOTA","remedyCommand":"PRIVATE_QUOTA"}}]}'
exit 1
"#).unwrap();
    fs::set_permissions(&quota, fs::Permissions::from_mode(0o700)).unwrap();
    let mut command = keel(&root);
    command
        .env("PATH", root.join("bin"))
        .env("KEEL_QUOTA_PROBE_MODE", "cli_only")
        .env("KEEL_QUOTA_CMD", "quota-adapter");
    let (mut server, addr) = start_server(&mut command, &[]);
    let pending = std::thread::spawn(move || get(addr, "/api/quota"));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !root.join("home/quota-started").is_file() {
        assert!(Instant::now() < deadline, "quota probe did not start");
        std::thread::sleep(Duration::from_millis(5));
    }

    let start = Instant::now();
    assert!(response_json(&get(addr, "/api/shell"))["meta"].is_object());
    assert!(start.elapsed() < Duration::from_millis(50));
    assert_eq!(response_json(&get(addr, "/api/quota"))["status"], "pending");
    let first = get(addr, "/api/method");
    assert!(!first.contains("PRIVATE_BODY"));
    let first = response_json(&first);
    assert_eq!(first["instructions"][0]["headings"][0], "Local outline");
    assert_eq!(first["cached"], false);
    assert_eq!(response_json(&get(addr, "/api/method"))["cached"], true);
    assert_eq!(
        response_json(&get(addr, "/api/method?refresh=1"))["cached"],
        false
    );
    assert!(
        !pending.is_finished(),
        "the shell and method must finish during quota"
    );

    fs::write(root.join("home/release-quota"), "").unwrap();
    let first = pending.join().unwrap();
    assert!(!first.contains("PRIVATE_QUOTA"));
    let result = response_json(&first);
    assert_eq!(result["providers"][0]["status"], "auth_required");
    assert!(result["providers"][0]["recovery_hint"].is_string());
    assert_eq!(result["cached"], false);
    assert_eq!(response_json(&get(addr, "/api/quota"))["cached"], true);
    assert_eq!(
        response_json(&get(addr, "/api/quota?refresh=1"))["cached"],
        false
    );
    assert_eq!(
        fs::read_to_string(root.join("home/quota-started"))
            .unwrap()
            .lines()
            .count(),
        2
    );

    server.stop();
    fs::remove_dir_all(root).unwrap();
}
