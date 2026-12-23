use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::Value;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "keel-v3-slicec-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        fs::create_dir(root.join("home")).unwrap();
        let omnigent = root.join("omnigent");
        fs::write(&omnigent, "#!/bin/sh\necho fixture\n").unwrap();
        fs::set_permissions(&omnigent, fs::Permissions::from_mode(0o700)).unwrap();
        Self(root)
    }

    fn fleet(&self, method: bool) {
        let method_line = if method {
            format!("method: {{path: '{}'}}\n", self.0.join("pak").display())
        } else {
            String::new()
        };
        fs::write(
            self.0.join("fleet.yaml"),
            format!(
                "schema_version: '2'\nrung: 3\nhosts:\n  station:\n    profile: station\n    connection: {{kind: local}}\n    resources: {{spotlight_exclude_managed_dirs: true}}\ntopology:\n  control_plane: {{host: station, exposure: localhost}}\nagent_profiles:\n  - {{id: claude-work, harness: claude, label: Work, config_dir: '~/.claude-work', sync_method: true}}\n  - {{id: codex-work, harness: codex, label: Codex Work, config_dir: '~/.codex-work', sync_method: true}}\nfront_door: {{adapter: external-relay, enabled: true}}\n{method_line}"
            ),
        )
        .unwrap();
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .current_dir(&self.0)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.0.display()),
            )
            .env("HOME", self.0.join("home"))
            .env("KEEL_TEST_HOME", self.0.join("home"));
        command
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.command().args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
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

#[test]
fn fleet_sync_previews_then_applies_without_touching_credentials() {
    let fixture = Fixture::new();
    fixture.fleet(true);
    let scripts = fixture.0.join("pak/scripts");
    fs::create_dir_all(&scripts).unwrap();
    fs::write(
        scripts.join("install-global-instructions.sh"),
        "#!/usr/bin/env bash\nexit 42\n",
    )
    .unwrap();
    fs::create_dir_all(fixture.0.join("pak/global-instructions")).unwrap();
    fs::write(
        fixture.0.join("pak/global-instructions/core.md"),
        "# Shared global rules\n",
    )
    .unwrap();
    let home = fixture.0.join("home");
    fs::create_dir(home.join(".npm")).unwrap();
    fs::write(home.join(".claude.json"), "credential sentinel").unwrap();
    fs::write(home.join("credential.bin"), "secret sentinel").unwrap();
    let before = fs::read_dir(&home).unwrap().count();
    let dry = fixture.json(&[
        "fleet",
        "sync",
        "--config",
        "fleet.yaml",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry["status"], "planned");
    assert_eq!(
        fs::read_dir(&home).unwrap().count(),
        before,
        "{:?}",
        fs::read_dir(&home)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>()
    );
    assert!(!home.join(".claude-work").exists());
    assert!(!home.join(".codex-work").exists());
    assert!(!home.join(".npm/.metadata_never_index").exists());
    let applied = fixture.json(&[
        "fleet",
        "sync",
        "--config",
        "fleet.yaml",
        "--apply",
        "--json",
    ]);
    assert_eq!(applied["status"], "applied");
    assert_eq!(
        fs::metadata(home.join(".claude-work"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(
        fs::read_to_string(home.join(".claude-work/CLAUDE.md"))
            .unwrap()
            .contains("# Shared global rules")
    );
    assert!(
        fs::read_to_string(home.join(".codex-work/AGENTS.md"))
            .unwrap()
            .contains("keel:method:codex-global:begin")
    );
    if cfg!(target_os = "macos") {
        assert!(home.join(".npm/.metadata_never_index").is_file());
    }
    assert_eq!(
        fs::read_to_string(home.join(".claude.json")).unwrap(),
        "credential sentinel"
    );
    assert_eq!(
        fs::read_to_string(home.join("credential.bin")).unwrap(),
        "secret sentinel"
    );
    let receipt = Path::new(applied["receipt_path"].as_str().unwrap());
    assert!(receipt.is_file());
    assert_eq!(
        fs::read_dir(home.join(".keel/receipts")).unwrap().count(),
        1
    );
    fs::write(
        fixture.0.join("pak/global-instructions/core.md"),
        "# Updated core\n",
    )
    .unwrap();
    let drift = fixture.json(&["fleet", "sync", "--config", "fleet.yaml", "--json"]);
    assert_eq!(
        drift["hosts"]["station"]["actions"][0]["action"],
        "install_pak"
    );
    assert!(
        !fs::read_to_string(home.join(".claude-work/CLAUDE.md"))
            .unwrap()
            .contains("Updated core")
    );
    fixture.json(&[
        "fleet",
        "sync",
        "--config",
        "fleet.yaml",
        "--apply",
        "--json",
    ]);
    assert!(
        fs::read_to_string(home.join(".claude-work/CLAUDE.md"))
            .unwrap()
            .contains("Updated core")
    );

    let linked = Fixture::new();
    linked.fleet(false);
    symlink(&home, linked.0.join("home/.claude-work")).unwrap();
    let rejected = linked
        .command()
        .args([
            "fleet",
            "sync",
            "--config",
            "fleet.yaml",
            "--apply",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(!linked.0.join("home/.keel").exists());
}

#[test]
fn fleet_sync_uses_native_projection_on_the_ssh_host() {
    let fixture = Fixture::new();
    fixture.fleet(true);
    let manifest = fixture.0.join("fleet.yaml");
    let contents = fs::read_to_string(&manifest).unwrap().replace(
        "connection: {kind: local}",
        "connection: {kind: ssh, identity: worker@example.test}",
    );
    fs::write(&manifest, contents).unwrap();
    let source = fixture.0.join("pak/global-instructions");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("core.md"), "# Remote method\n").unwrap();
    let remote = fixture.0.join("remote home");
    fs::create_dir_all(remote.join(".local/bin")).unwrap();
    symlink(env!("CARGO_BIN_EXE_keel"), remote.join(".local/bin/keel")).unwrap();
    let stub = fixture.0.join("ssh");
    fs::write(
        &stub,
        "#!/bin/sh\nlast=\nfor arg do last=$arg; done\nexport HOME=\"$KEEL_FIXTURE_REMOTE_HOME\" KEEL_TEST_HOME=\"$KEEL_FIXTURE_REMOTE_HOME\"\nexec /bin/sh -c \"$last\"\n",
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();

    for mode in ["--dry-run", "--apply"] {
        let output = fixture
            .command()
            .env("KEEL_FIXTURE_REMOTE_HOME", &remote)
            .args(["fleet", "sync", "--config", "fleet.yaml", mode, "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            remote.join(".claude-work/CLAUDE.md").is_file(),
            mode == "--apply"
        );
    }
    assert!(!fixture.0.join("home/.claude-work").exists());
    let projected = fs::read_to_string(remote.join(".codex-work/AGENTS.md")).unwrap();
    assert!(projected.contains("# Remote method"));
}

fn request(addr: SocketAddr, method: &str, path: &str, headers: &str, body: &str) -> String {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

struct Server(Child);

impl Server {
    fn start(fixture: &Fixture, args: &[&str]) -> (Self, SocketAddr) {
        let mut child = fixture
            .command()
            .args([
                "ui",
                "--config",
                "fleet.yaml",
                "--bind",
                "127.0.0.1:0",
                "--shutdown-on-eof",
            ])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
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
        (Self(child), addr)
    }

    fn stop(&mut self) -> String {
        drop(self.0.stdin.take());
        let mut log = String::new();
        self.0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut log)
            .unwrap();
        assert!(self.0.wait().unwrap().success());
        log
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn front_door_reads_only_aggregate_outbox_and_rejects_post() {
    let fixture = Fixture::new();
    fixture.fleet(false);
    let state = fixture.0.join("home/.local/state/external-relay");
    fs::create_dir_all(&state).unwrap();
    let db = state.join("outbox.db");
    let sql = format!(
        "import sqlite3; c=sqlite3.connect({:?}); c.execute('CREATE TABLE outbox(status TEXT, updated_at TEXT, body TEXT)'); c.executemany('INSERT INTO outbox VALUES(?,?,?)',[('pending','2026-01-01T00:00:00Z','SECRET BODY'),('delivered','2026-01-02T00:00:00Z','SECRET BODY'),('failed','2026-01-03T00:00:00Z','SECRET BODY')]); c.commit()",
        db.to_string_lossy()
    );
    assert!(
        Command::new("python3")
            .args(["-c", &sql])
            .status()
            .unwrap()
            .success()
    );
    let report = fixture.json(&["front-door", "status", "--config", "fleet.yaml", "--json"]);
    assert_eq!(report["adapter"], "external-relay");
    assert_eq!(report["outbox"]["pending"], 1);
    assert_eq!(report["outbox"]["delivered"], 1);
    assert_eq!(report["outbox"]["failed"], 1);
    assert!(!report.to_string().contains("SECRET BODY"));
    let (mut server, addr) = Server::start(&fixture, &[]);
    let get = request(addr, "GET", "/api/front-door", "", "");
    assert!(get.starts_with("HTTP/1.1 200"));
    assert!(get.contains("\"pending\":1"));
    assert!(!get.contains("SECRET BODY"));
    assert!(request(addr, "POST", "/api/front-door", "", "").starts_with("HTTP/1.1 405"));
    server.stop();
    fs::remove_file(&db).unwrap();
    symlink(fixture.0.join("fleet.yaml"), &db).unwrap();
    let linked = fixture.json(&["front-door", "status", "--config", "fleet.yaml", "--json"]);
    assert_eq!(linked["status"], "unavailable");
    fs::remove_file(&db).unwrap();
    let checkpoint = state.join("checkpoint.sqlite3");
    let sql = format!(
        "import sqlite3; c=sqlite3.connect({:?}); c.execute('CREATE TABLE events(id TEXT, packet TEXT, attempts INTEGER, due REAL)'); c.executemany('INSERT INTO events VALUES(?,?,?,0)', [('a','SECRET BODY',0),('b','SECRET BODY',2),('c',None,0)]); c.commit()",
        checkpoint.to_string_lossy()
    );
    assert!(
        Command::new("python3")
            .args(["-c", &sql])
            .status()
            .unwrap()
            .success()
    );
    let actual_schema = fixture.json(&["front-door", "status", "--config", "fleet.yaml", "--json"]);
    assert_eq!(
        actual_schema["outbox"],
        serde_json::json!({"pending":1,"delivered":1,"failed":1})
    );
    assert!(
        actual_schema["last_activity_utc"]
            .as_str()
            .unwrap()
            .ends_with('Z')
    );
    assert!(!actual_schema.to_string().contains("SECRET BODY"));
    // Another state directory works when configured.
    fs::rename(state, fixture.0.join("home/relay-state")).unwrap();
    let report = front_door(&fixture, &[("KEEL_FRONT_DOOR_STATE_DIR", "~/relay-state")]);
    assert_eq!(report["outbox"], actual_schema["outbox"]);
}

fn front_door(fixture: &Fixture, env: &[(&str, &str)]) -> Value {
    let output = fixture
        .command()
        .args(["front-door", "status", "--config", "fleet.yaml", "--json"])
        .envs(env.iter().copied())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn front_door_liveness_needs_published_evidence_not_a_process_name() {
    let fixture = Fixture::new();
    fixture.fleet(false);
    let state = fixture.0.join("home/.local/state/external-relay");
    fs::create_dir_all(&state).unwrap();
    // An unrelated process with a relay-like script name is not evidence.
    let script = fixture.0.join("relay.py");
    fs::write(&script, "input()\n").unwrap();
    let mut process = Command::new("python3")
        .arg(&script)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let live = |env: &[(&str, &str)]| {
        let report = front_door(&fixture, env);
        assert_eq!(report["status"], "available", "{report}");
        report["relay_process_live"] == true
    };
    let status = state.join("status.json");
    let record = format!("{{\"pid\": {}}}", process.id());
    let unpublished = live(&[]);
    fs::write(&status, &record).unwrap();
    let published = live(&[]);
    // The PID started after this record was written, so it was reused.
    fs::File::options()
        .write(true)
        .open(&status)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
    let reused = live(&[]);
    let custom = fixture.0.join("home/custom.json");
    fs::write(&custom, &record).unwrap();
    let configured = live(&[("KEEL_FRONT_DOOR_STATUS_FILE", "~/custom.json")]);
    drop(process.stdin.take());
    process.wait().unwrap();
    let exited = live(&[("KEEL_FRONT_DOOR_STATUS_FILE", "~/custom.json")]);
    fs::write(&custom, "not json").unwrap();
    let malformed = live(&[("KEEL_FRONT_DOOR_STATUS_FILE", "~/custom.json")]);
    assert_eq!(
        [
            unpublished,
            published,
            reused,
            configured,
            exited,
            malformed
        ],
        [false, true, false, true, false, false]
    );
}

#[test]
fn front_door_health_endpoint_is_loopback_only() {
    let fixture = Fixture::new();
    fixture.fleet(false);
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/health", server.local_addr().unwrap());
    let reply = std::thread::spawn(move || {
        let (mut stream, _) = server.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        line
    });
    let up = front_door(&fixture, &[("KEEL_FRONT_DOOR_HEALTH_URL", url.as_str())]);
    assert_eq!(up["relay_process_live"], true, "{up}");
    assert!(reply.join().unwrap().starts_with("GET /health "));
    let down = front_door(&fixture, &[("KEEL_FRONT_DOOR_HEALTH_URL", url.as_str())]);
    assert_eq!(down["relay_process_live"], false);
    let remote = front_door(
        &fixture,
        &[("KEEL_FRONT_DOOR_HEALTH_URL", "https://relay.example/health")],
    );
    assert_eq!(remote["status"], "unavailable");
}

#[test]
fn voice_requires_opt_in_auth_and_visual_confirmation() {
    let fixture = Fixture::new();
    fixture.fleet(false);
    let offer = r#"{"sdp_offer":"v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\n"}"#;
    let (mut disabled, addr) = Server::start(&fixture, &[]);
    let denied = request(addr, "POST", "/api/voice/session", "", offer);
    assert!(denied.starts_with("HTTP/1.1 403"));
    assert!(denied.contains("Voice broker disabled. Start keel ui with --enable-voice."));
    assert!(denied.contains("Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self' ws: wss:; img-src 'self' data:; font-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"));
    disabled.stop();
    let (mut read_only, addr) = Server::start(&fixture, &["--enable-voice", "--read-only"]);
    assert!(request(addr, "POST", "/api/voice/session", "", offer).starts_with("HTTP/1.1 405"));
    read_only.stop();

    let mock = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/calls", mock.local_addr().unwrap());
    let key = "test-voice-key-sentinel";
    let capture = std::thread::spawn(move || {
        let (mut stream, _) = mock.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        let length = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length: ")
                    .and_then(|n| n.parse::<usize>().ok())
            })
            .unwrap();
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/sdp\r\nContent-Length: 5\r\nConnection: close\r\n\r\nv=0\r\n").unwrap();
        format!("{headers}{}", String::from_utf8_lossy(&body))
    });
    let mut command = fixture.command();
    command
        .env("KEEL_VOICE_ENDPOINT", &endpoint)
        .env_remove("KEEL_VOICE_MODEL")
        .env("KEEL_VOICE_API_KEY", key);
    let mut child = command
        .args([
            "ui",
            "--config",
            "fleet.yaml",
            "--bind",
            "127.0.0.1:0",
            "--shutdown-on-eof",
            "--enable-voice",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    let addr: SocketAddr = ready
        .trim()
        .strip_prefix("Listening on http://")
        .unwrap()
        .parse()
        .unwrap();
    assert!(request(addr, "GET", "/api/auth/session", "", "").contains("\"voice_enabled\":true"));
    assert!(request(addr, "POST", "/api/voice/session", "", offer).starts_with("HTTP/1.1 403"));
    let cookie = request(addr, "GET", "/", "", "")
        .lines()
        .find_map(|line| line.strip_prefix("Set-Cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    assert!(
        request(
            addr,
            "POST",
            "/api/voice/session",
            &format!("Cookie: {cookie}\r\nX-Keel-Token: invalid\r\nOrigin: http://{addr}\r\n"),
            offer
        )
        .starts_with("HTTP/1.1 403")
    );
    assert!(
        request(
            addr,
            "POST",
            "/api/voice/session",
            &format!(
                "Cookie: {cookie}\r\nX-Keel-Token: invalid\r\nOrigin: http://invalid.example\r\n"
            ),
            offer
        )
        .starts_with("HTTP/1.1 403")
    );
    let session = request(
        addr,
        "GET",
        "/api/auth/session",
        &format!("Cookie: {cookie}\r\nOrigin: http://{addr}\r\n"),
        "",
    );
    let token = serde_json::from_str::<Value>(session.split_once("\r\n\r\n").unwrap().1).unwrap()["csrf_token"].as_str().unwrap().to_string();
    let accepted = request(
        addr,
        "POST",
        "/api/voice/session",
        &format!(
            "Cookie: {cookie}\r\nOrigin: http://{addr}\r\nX-Keel-Token: {token}\r\nContent-Type: application/json\r\n"
        ),
        offer,
    );
    if !accepted.starts_with("HTTP/1.1 200") {
        drop(child.stdin.take());
        let mut log = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut log)
            .unwrap();
        let _ = child.wait();
        panic!("{accepted}\n{log}");
    }
    let value: Value = serde_json::from_str(accepted.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(value["visual_confirm_required"], true);
    assert_eq!(
        value["tools"],
        serde_json::json!(["fleet_status", "open_decisions", "queue_request"])
    );
    assert_eq!(value["sdp_answer"], "v=0\r\n");
    assert!(!accepted.contains(key));
    let received = capture.join().unwrap();
    assert!(received.contains(&format!("Authorization: Bearer {key}")));
    assert!(received.contains(r#""model":"gpt-realtime-2.1""#));
    assert!(received.contains("fleet_status"));
    assert!(received.contains("open_decisions"));
    assert!(received.contains("queue_request"));
    assert!(!received.contains("actions/confirm\""));
    drop(child.stdin.take());
    let mut log = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut log)
        .unwrap();
    assert!(child.wait().unwrap().success());
    assert!(!log.contains(key));
}

#[test]
fn fleet_sync_ui_plan_lists_paths_and_confirms() {
    let fixture = Fixture::new();
    fixture.fleet(false);
    let (mut server, addr) = Server::start(&fixture, &[]);
    let cookie = request(addr, "GET", "/", "", "")
        .lines()
        .find_map(|line| line.strip_prefix("Set-Cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let session = request(
        addr,
        "GET",
        "/api/auth/session",
        &format!("Cookie: {cookie}\r\nOrigin: http://{addr}\r\n"),
        "",
    );
    let token = serde_json::from_str::<Value>(session.split_once("\r\n\r\n").unwrap().1).unwrap()["csrf_token"].as_str().unwrap().to_string();
    let headers = format!(
        "Cookie: {cookie}\r\nOrigin: http://{addr}\r\nX-Keel-Token: {token}\r\nContent-Type: application/json\r\n"
    );
    let plan = request(
        addr,
        "POST",
        "/api/actions/plan",
        &headers,
        r#"{"action_id":"fleet.sync","params":{}}"#,
    );
    assert!(plan.starts_with("HTTP/1.1 200"), "{plan}");
    let value: Value = serde_json::from_str(plan.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(value["action_id"], "fleet.sync");
    assert!(
        value["affected_paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path.as_str().unwrap().ends_with(".claude-work"))
    );
    let confirm_body = serde_json::json!({"plan_id":value["plan_id"]}).to_string();
    let receipt = request(
        addr,
        "POST",
        "/api/actions/confirm",
        &headers,
        &confirm_body,
    );
    assert!(receipt.starts_with("HTTP/1.1 200"), "{receipt}");
    let value: Value = serde_json::from_str(receipt.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(value["status"], "succeeded");
    assert!(fixture.0.join("home/.claude-work").is_dir());
    assert!(fixture.0.join("home/.keel/receipts").is_dir());
    server.stop();
}
