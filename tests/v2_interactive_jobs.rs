#![cfg(feature = "ui")]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "keel-v2-interactive-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("workspace/demo")).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        Self {
            root: root.canonicalize().unwrap(),
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        let path = format!(
            "{}:{}",
            self.root.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        command
            .current_dir(&self.root)
            .env("HOME", &self.root)
            .env("KEEL_TEST_HOME", &self.root)
            .env("PATH", path);
        command
    }

    fn ui(&self, args: &[&str], tailnet_token: Option<&str>) -> (Child, SocketAddr) {
        let mut command = self.command();
        command
            .args(["ui", "--bind", "127.0.0.1:0", "--shutdown-on-eof"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(token) = tailnet_token {
            command.env("KEEL_TAILNET_TOKEN", token);
        }
        let mut child = command.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let addr = line
            .trim()
            .strip_prefix("Listening on http://")
            .unwrap()
            .parse()
            .unwrap();
        (child, addr)
    }

    fn stub_codex(&self) {
        let path = self.root.join("bin/codex");
        fs::write(&path, "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo codex-test; exit 0; fi\nprintf '{\"session_id\":\"abc12345-1234\"}\\n'\nprintf 'sk-synthetic-secret\\n'\nexec /bin/cat < \"$PWD/gate\"\n").unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(path, permissions).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Response {
    code: u16,
    headers: String,
    body: Value,
}

fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    host: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> Response {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let encoded = body
        .map(|value| serde_json::to_string(value).unwrap())
        .unwrap_or_default();
    write!(stream, "{method} {path} HTTP/1.1\r\nHost: {host}\r\n").unwrap();
    for (name, value) in headers {
        write!(stream, "{name}: {value}\r\n").unwrap();
    }
    if method == "POST" {
        write!(stream, "Content-Length: {}\r\n", encoded.len()).unwrap();
    }
    write!(stream, "\r\n{encoded}").unwrap();
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .unwrap_or_else(|error| panic!("read {method} {path}: {error}; partial={response}"));
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    Response {
        code: headers.split_whitespace().nth(1).unwrap().parse().unwrap(),
        headers: headers.into(),
        body: serde_json::from_str(body).unwrap_or(Value::Null),
    }
}

fn local(addr: SocketAddr) -> String {
    format!("127.0.0.1:{}", addr.port())
}

fn token(addr: SocketAddr) -> String {
    let host = local(addr);
    let root = request(addr, "GET", "/", &host, &[], None);
    assert_eq!(root.code, 200);
    let cookie = root
        .headers
        .lines()
        .find_map(|line| line.strip_prefix("Set-Cookie: keel_token="))
        .unwrap();
    cookie.split(';').next().unwrap().into()
}

fn local_post(addr: SocketAddr, path: &str, token: &str, body: &Value) -> Response {
    let host = local(addr);
    let origin = format!("http://{host}");
    let cookie = format!("keel_token={token}");
    request(
        addr,
        "POST",
        path,
        &host,
        &[
            ("Origin", &origin),
            ("Cookie", &cookie),
            ("X-Keel-Token", token),
        ],
        Some(body),
    )
}

#[test]
fn local_csrf_origin_cookie_and_read_only() {
    let fixture = Fixture::new();
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    assert_eq!(secret.len(), 64);
    let host = local(addr);
    let action = json!({"action_id":"component.check_pins"});
    let origin = format!("http://{host}");
    let cookie = format!("keel_token={secret}");
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            &host,
            &[("Origin", &origin), ("Cookie", &cookie)],
            Some(&action)
        )
        .code,
        403
    );
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            &host,
            &[
                ("Origin", "https://evil.example"),
                ("Cookie", &cookie),
                ("X-Keel-Token", &secret)
            ],
            Some(&action)
        )
        .code,
        403
    );
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            &host,
            &[("Origin", &origin), ("X-Keel-Token", &secret)],
            Some(&action)
        )
        .code,
        403
    );
    assert_eq!(
        request(addr, "POST", "/api/health", &host, &[], Some(&action)).code,
        405
    );
    let session = request(
        addr,
        "GET",
        "/api/auth/session",
        &host,
        &[("Cookie", &cookie)],
        None,
    );
    assert_eq!(session.body["interactive"], true);
    assert_eq!(session.body["csrf_token"], secret);
    let _ = ui.kill();
    let _ = ui.wait();

    let (mut ui, addr) = fixture.ui(&["--read-only"], None);
    let host = local(addr);
    assert_eq!(
        request(addr, "GET", "/api/auth/session", &host, &[], None).body["interactive"],
        false
    );
    assert_eq!(
        request(addr, "POST", "/api/actions/plan", &host, &[], Some(&action)).code,
        405
    );
    let _ = ui.kill();
    let _ = ui.wait();
}

#[test]
fn tailnet_requires_opt_in_and_a_long_matching_bearer() {
    let fixture = Fixture::new();
    let action = json!({"action_id":"component.check_pins"});
    let host = "host.tail1234.ts.net";
    let (mut ui, addr) = fixture.ui(&[], None);
    assert_eq!(
        request(addr, "POST", "/api/actions/plan", host, &[], Some(&action)).code,
        403
    );
    assert_eq!(
        request(addr, "GET", "/api/auth/session", host, &[], None).body["mode"],
        "tailnet_read_only"
    );
    let _ = ui.kill();
    let _ = ui.wait();

    let bearer = "synthetic-long-tailnet-token-12345";
    let (mut ui, addr) = fixture.ui(&["--allow-tailnet-actions"], Some(bearer));
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            host,
            &[("Authorization", "Bearer wrong")],
            Some(&action)
        )
        .code,
        403
    );
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            &local(addr),
            &[("X-Forwarded-For", "192.0.2.1")],
            Some(&action)
        )
        .code,
        403
    );
    let auth = format!("Bearer {bearer}");
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            host,
            &[("Authorization", &auth)],
            Some(&action)
        )
        .code,
        200
    );
    let _ = ui.kill();
    let _ = ui.wait();
}

#[test]
fn plan_confirm_is_single_use_and_writes_receipt() {
    let fixture = Fixture::new();
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    assert!(matches!(
        local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":"bad-id"})
        )
        .code,
        400 | 404
    ));
    let plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({"action_id":"component.check_pins"}),
    );
    assert_eq!(plan.code, 200);
    assert_eq!(plan.body["requires_confirm"], true);
    let id = plan.body["plan_id"].as_str().unwrap();
    let receipt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id":id}),
    );
    assert_eq!(receipt.code, 200);
    let receipt_id = receipt.body["receipt_id"].as_str().unwrap();
    let receipt_path = fixture
        .root
        .join(".keel/receipts")
        .join(format!("{receipt_id}.json"));
    let original = fs::read(&receipt_path).unwrap();
    assert!(matches!(
        local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":id})
        )
        .code,
        400 | 409
    ));
    assert_eq!(fs::read(receipt_path).unwrap(), original);
    let _ = ui.kill();
    let _ = ui.wait();
}

#[test]
fn detached_job_survives_launcher_redacts_logs_and_cancels_group() {
    let fixture = Fixture::new();
    fixture.stub_codex();
    let gate = fixture.root.join("workspace/demo/gate");
    assert!(
        Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    let plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({"action_id":"job.dispatch","params":{
            "agent":"codex",
            "cwd":fixture.root.join("workspace/demo"),
            "prompt":"Synthetic offline task",
        }}),
    );
    assert_eq!(plan.code, 200, "{}", plan.body);
    let confirmed = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id":plan.body["plan_id"]}),
    );
    assert_eq!(confirmed.code, 200, "{}", confirmed.body);
    let id = confirmed.body["job_id"].as_str().unwrap();
    let dir = fixture.root.join(".keel/jobs").join(id);
    assert!(dir.join("job.json").is_file());
    assert!(dir.join("output.log").is_file());
    let _ = ui.kill();
    let _ = ui.wait();
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let log = request(
            addr,
            "GET",
            &format!("/api/jobs/{id}/logs"),
            &local(addr),
            &[],
            None,
        );
        assert_eq!(log.code, 200);
        if log.body["log"]
            .as_str()
            .unwrap_or("")
            .contains("[REDACTED]")
        {
            assert!(!log.body.to_string().contains("synthetic-secret"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "detached job did not write its log"
        );
        std::thread::yield_now();
    }
    let running = request(
        addr,
        "GET",
        &format!("/api/jobs/{id}"),
        &local(addr),
        &[],
        None,
    );
    assert_eq!(running.body["job"]["status"], "running");
    assert!(running.body["job"]["pgid"].is_u64());
    assert_ne!(running.body["job"]["pid"], running.body["job"]["pgid"]);
    let cancelled = local_post(addr, &format!("/api/jobs/{id}/cancel"), &secret, &json!({}));
    assert_eq!(cancelled.code, 200);
    assert_eq!(cancelled.body["status"], "cancelled");
    let receipt: Value =
        serde_json::from_slice(&fs::read(dir.join("receipt.json")).unwrap()).unwrap();
    assert_eq!(receipt["status"], "cancelled");
    let _ = ui.kill();
    let _ = ui.wait();
}

#[test]
fn project_evaluation_caches_redacted_report_and_resume_id() {
    let fixture = Fixture::new();
    fixture.stub_codex();
    fs::write(fixture.root.join("workspace/demo/gate"), "").unwrap();
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    let plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({"action_id":"project.evaluate","params":{"project":"demo","agent":"codex"}}),
    );
    assert_eq!(plan.code, 200);
    let confirmed = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id":plan.body["plan_id"]}),
    );
    assert_eq!(confirmed.code, 200);
    let id = confirmed.body["job_id"].as_str().unwrap();
    let receipt = fixture
        .root
        .join(".keel/jobs")
        .join(id)
        .join("receipt.json");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !receipt.is_file() {
        assert!(
            Instant::now() < deadline,
            "project evaluation did not finish"
        );
        std::thread::yield_now();
    }
    let job: Value = serde_json::from_slice(&fs::read(receipt).unwrap()).unwrap();
    assert_eq!(job["status"], "succeeded");
    assert_eq!(job["session_id"], "abc12345-1234");
    assert_eq!(job["resume_command"], "codex resume abc12345-1234");
    let eval: Value = serde_json::from_slice(
        &fs::read(fixture.root.join(".keel/projects/demo/eval.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(eval["status"], "succeeded");
    assert!(!eval.to_string().contains("synthetic-secret"));
    let _ = ui.kill();
    let _ = ui.wait();
}

#[test]
fn stale_running_job_is_reconciled_to_failed() {
    let fixture = Fixture::new();
    let id = "abcdef0123456789";
    let dir = fixture.root.join(".keel/jobs").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("output.log"), "").unwrap();
    fs::write(
        dir.join("job.json"),
        serde_json::to_vec(&json!({
            "job_id":id,"kind":"worker_dispatch","status":"running",
            "pid":99999999,"pgid":99999999,"command_preview":"synthetic",
            "cwd":null,"worktree":null,"started_utc":"2026-01-01T00:00:00Z",
            "finished_utc":null,"exit_code":null,"session_id":null,
            "resume_command":null,"log_path":dir.join("output.log")
        }))
        .unwrap(),
    )
    .unwrap();
    let output = fixture
        .command()
        .args(["jobs", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let listed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(listed["jobs"][0]["job"]["status"], "failed");
    let receipt: Value =
        serde_json::from_slice(&fs::read(dir.join("receipt.json")).unwrap()).unwrap();
    assert_eq!(receipt["status"], "failed");
}

#[test]
fn traversal_and_linked_state_are_refused() {
    let fixture = Fixture::new();
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    assert_eq!(
        request(addr, "GET", "/api/jobs/../etc", &local(addr), &[], None).code,
        400
    );
    assert_eq!(
        local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":"../etc/xx"})
        )
        .code,
        400
    );
    let _ = ui.kill();
    let _ = ui.wait();
    fs::create_dir(fixture.root.join(".keel")).unwrap();
    symlink(
        fixture.root.join("workspace"),
        fixture.root.join(".keel/jobs"),
    )
    .unwrap();
    let output = fixture
        .command()
        .args(["jobs", "list", "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
}
