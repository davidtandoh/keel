use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "keel-v13-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("home")).unwrap();
        fs::create_dir_all(path.join("bin")).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env("KEEL_TEST_HOME", self.0.join("home"));
        command
    }

    fn run(&self, args: &[&str]) -> (bool, Value) {
        let output = self.command().args(args).output().unwrap();
        (
            output.status.success(),
            serde_json::from_slice(&output.stdout)
                .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr))),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[cfg(feature = "ui")]
fn request(addr: SocketAddr, method: &str, path: &str) -> String {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        headers.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let len = headers
        .lines()
        .find_map(|line| line.strip_prefix("Content-Length: "))
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let mut body = vec![0; len];
    reader.read_exact(&mut body).unwrap();
    headers + &String::from_utf8(body).unwrap()
}

#[cfg(feature = "ui")]
fn serve(f: &Fixture) -> (std::process::Child, SocketAddr) {
    let mut child = f
        .command()
        .args(["ui", "--bind", "127.0.0.1:0", "--shutdown-on-eof"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    let addr = ready
        .trim()
        .strip_prefix("Listening on http://")
        .unwrap()
        .parse()
        .unwrap();
    (child, addr)
}

#[cfg(feature = "ui")]
fn body(response: &str) -> Value {
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[cfg(feature = "ui")]
#[test]
fn sessions_endpoint_is_bounded_redacted_and_config_independent() {
    let f = Fixture::new();
    let path = f.0.join("home/.claude/projects/project/session-one.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("{}\n", json!({"type":"user","message":{"role":"user","content":"hello sk-synthetic-secret"},"timestamp":"2026-01-01T00:00:00Z"}))).unwrap();
    let (mut server, addr) = serve(&f);
    let response = request(addr, "GET", "/api/sessions");
    assert!(!response.contains("synthetic-secret"));
    let result = body(&response);
    assert_eq!(result["total_sessions"], 1);
    assert_eq!(result["by_harness"]["claude"]["count"], 1);
    assert_eq!(result["by_harness"]["codex"]["count"], 0);
    assert_eq!(result["recent"][0]["session_id"], "claude:session-one");
    assert_eq!(result["recent"][0]["preview"], "hello [REDACTED]");
    assert!(result["recent"].as_array().unwrap().len() <= 8);
    assert_eq!(body(&request(addr, "GET", "/api/sessions"))["cached"], true);
    assert_eq!(
        body(&request(addr, "GET", "/api/sessions?refresh=1"))["cached"],
        false
    );
    assert!(request(addr, "POST", "/api/sessions").starts_with("HTTP/1.1 405"));
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
}

#[cfg(feature = "ui")]
#[test]
fn quota_endpoint_only_exposes_sanitized_percentages() {
    let f = Fixture::new();
    fs::write(
        f.0.join("fleet.yaml"),
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\nquota: {probe_mode: cli_only}\n",
    ).unwrap();
    let script = f.0.join("bin/quota-adapter");
    fs::write(&script, "#!/bin/sh\nprintf '%s\\n' '{\"providers\":[{\"provider\":\"codex\",\"state\":{\"status\":\"fresh\",\"error\":\"PRIVATE_MARKER\"},\"windows\":[{\"percentRemaining\":99.7},{\"percentUsed\":87.6},{\"percentRemaining\":2,\"shareOf\":\"other\"}]}]}'\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let mut child = f
        .command()
        .env("PATH", f.0.join("bin"))
        .env("KEEL_QUOTA_CMD", "quota-adapter")
        .args([
            "ui",
            "--config",
            "fleet.yaml",
            "--bind",
            "127.0.0.1:0",
            "--shutdown-on-eof",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    let addr = ready
        .trim()
        .strip_prefix("Listening on http://")
        .unwrap()
        .parse()
        .unwrap();
    let response = request(addr, "GET", "/api/quota");
    assert!(!response.contains("PRIVATE_MARKER"));
    let result = body(&response);
    assert_eq!(result["providers"][0]["remaining_percent"], 12);
    assert_eq!(result["providers"][0]["window_count"], 2);
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

fn tracing_config(path: &Path, local: bool) {
    let connection = if local {
        "local"
    } else {
        "ssh, identity: relay"
    };
    fs::write(path, format!("schema_version: '2'\nrung: 3\nhosts:\n  relay: {{profile: linux-worker, connection: {{kind: {connection}}}}}\ntopology:\n  tracing: {{primary_host: relay, export_from: [], retention_max_gb: 15}}\n")).unwrap();
}

#[test]
fn tracing_storage_classifies_local_remote_and_refuses_symlinks() {
    let f = Fixture::new();
    tracing_config(&f.0.join("fleet.yaml"), true);
    fs::create_dir(f.0.join("state")).unwrap();
    let db = f.0.join("state/mlflow.db");
    File::create(&db).unwrap().set_len(1024).unwrap();
    let status = || {
        f.run(&[
            "tracing",
            "status",
            "--config",
            "fleet.yaml",
            "--state-dir",
            "state",
            "--json",
        ])
        .1
    };
    let first = status();
    assert_eq!(first["storage_diagnostics"]["status"], "healthy", "{first}");
    File::options()
        .write(true)
        .open(&db)
        .unwrap()
        .set_len(53_687_091_200)
        .unwrap();
    assert_eq!(status()["storage_diagnostics"]["status"], "oversized");
    fs::remove_file(&db).unwrap();
    let outside = f.0.join("outside.db");
    File::create(&outside)
        .unwrap()
        .set_len(53_687_091_200)
        .unwrap();
    symlink(&outside, &db).unwrap();
    assert_eq!(
        status()["storage_diagnostics"]["status"],
        "remote_or_unmeasured"
    );
    fs::remove_file(&db).unwrap();
    tracing_config(&f.0.join("fleet.yaml"), false);
    assert_eq!(
        status()["storage_diagnostics"]["status"],
        "remote_or_unmeasured"
    );
}

#[test]
fn doctor_lock_check_reports_clean_invalid_and_drifted() {
    let f = Fixture::new();
    let lock = json!({"schema_version":"1","components":{"example-tool":{"version":"1.0.0","sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad","source":"https://example.org/releases/example-tool/1.0.0","binary_name":"example-tool","optional":true}}});
    fs::write(f.0.join("lock.json"), lock.to_string()).unwrap();
    let run = || f.run(&["doctor", "--lock", "lock.json", "--json"]);
    let (ok, result) = run();
    let _ = ok; // Other host checks depend on the machine running the test.
    let check = result["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "component_pins")
        .unwrap();
    assert_eq!(check["outcome"], "pass");
    fs::write(f.0.join("lock.json"), "{}").unwrap();
    let (ok, result) = run();
    assert!(!ok);
    assert_eq!(result["outcome"], "fail");
    let check = result["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "component_pins")
        .unwrap();
    assert_eq!(check["outcome"], "fail");
    assert!(
        check["fix_hint"]
            .as_str()
            .unwrap()
            .contains("keel component check-pins")
    );
    fs::write(f.0.join("lock.json"), lock.to_string()).unwrap();
    fs::write(f.0.join("fleet.yaml"), "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n").unwrap();
    let (_, drifted) = f.run(&[
        "doctor",
        "--lock",
        "lock.json",
        "--config",
        "fleet.yaml",
        "--json",
    ]);
    let check = drifted["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "component_pins")
        .unwrap();
    assert_eq!(check["outcome"], "fail");
}
