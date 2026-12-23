use std::fs;
#[cfg(feature = "ui")]
use std::io::Read;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
#[cfg(feature = "ui")]
use std::process::{Child, Stdio};
use std::process::{Command, Output};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const TIMEOUT: Duration = Duration::from_secs(5);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "keel-v4-fixture-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn write(&self, name: &str, content: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn config(&self, server: &Mock) {
        let port = server.addr.port();
        self.write(
            "fleet.yaml",
            &format!(
                "schema_version: '2'\nrung: 3\nhosts:\n  local: {{profile: laptop, connection: {{kind: local}}}}\ntopology:\n  tracing: {{primary_host: local, retention_max_gb: 1, port: {port}, experiment_id: '1'}}\n"
            ),
        );
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("NO_PROXY", "*")
            .env("KEEL_MLFLOW_USERNAME", "fixture-reader")
            .env("KEEL_MLFLOW_PASSWORD", "fixture-password")
            .current_dir(&self.0);
        command
    }

    fn run(&self, args: &[&str]) -> Value {
        parse(self.command().args(args).output().unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn parse(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

struct Mock {
    addr: SocketAddr,
    paths: Arc<Mutex<Vec<String>>>,
    worker: Option<JoinHandle<()>>,
}

impl Mock {
    fn new(route: impl Fn(&str) -> (u16, Value) + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let paths = Arc::new(Mutex::new(Vec::new()));
        let requests = Arc::clone(&paths);
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let Some(path) = first.split_whitespace().nth(1) else {
                    break;
                };
                let mut basic_auth = false;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.is_empty() || line == "\r\n" {
                        break;
                    }
                    basic_auth |= line
                        .to_ascii_lowercase()
                        .starts_with("authorization: basic ");
                }
                assert!(basic_auth);
                requests.lock().unwrap().push(path.to_owned());
                let (code, body) = route(path);
                let body = body.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {code} Mock\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        Self {
            addr,
            paths,
            worker: Some(worker),
        }
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = TcpStream::connect(self.addr);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

#[cfg(feature = "ui")]
struct Ui {
    child: Child,
    addr: SocketAddr,
}

#[cfg(feature = "ui")]
impl Ui {
    fn start(mut command: Command, args: &[&str]) -> Self {
        let mut child = command
            .args(["ui", "--bind", "127.0.0.1:0"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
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
        Self { child, addr }
    }

    fn get(&self, path: &str) -> Value {
        let mut stream = TcpStream::connect_timeout(&self.addr, TIMEOUT).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.addr
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}: {body}");
        serde_json::from_str(body).unwrap()
    }
}

#[cfg(feature = "ui")]
impl Drop for Ui {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn traces_prefers_v3_endpoint_and_unpacks_agent_kit_tags() {
    let fixture = Fixture::new();
    let info = json!({
        "trace_id": "trace-v3",
        "execution_time_ms": "158",
        "state": "OK",
        "tags": [
            {"key":"agent.kit.project","value":"product-alpha"},
            {"key":"agent.kit.harness","value":"codex"},
            {"key":"agent.kit.model","value":"gpt-6-sol"},
            {"key":"span_count","value":"8"}
        ],
        "request_metadata": [
            {"key":"agent.kit.origin.host","value":"worker-lab"},
            {"key":"tool_calls","value":"6"},
            {"key":"retry_count","value":"2"}
        ]
    });
    let other = json!({
        "trace_id": "trace-old",
        "execution_duration": "0.158s",
        "state": "OK",
        "tags": {"agent.kit.project":"product-beta","service.name":"claude","gen_ai.request.model":"model-fixture"},
        "request_metadata": {"host.name":"worker-other"},
        "trace_metadata": {"mlflow.trace.sizeStats": "{\"num_spans\":1}"}
    });
    let spans: Vec<_> = (0..5)
        .map(|index| {
            json!({
                "spanId":format!("span-{index}"),
                "name":"read_file",
                "startTimeUnixNano": (1_000_000 + index * 10_000_000).to_string(),
                "endTimeUnixNano": (6_000_000 + index * 10_000_000).to_string(),
                "attributes":[{"key":"gen_ai.tool.name","value":{"stringValue":"read_file"}}]
            })
        })
        .collect();
    let server = Mock::new(move |path| match path {
        "/api/3.0/mlflow/traces/trace-v3" => (
            200,
            json!({"trace":{"trace_info":info,"trace_data":{"spans":spans}}}),
        ),
        "/api/2.0/mlflow/traces/trace-v3" => (403, json!({})),
        "/api/3.0/mlflow/traces/trace-old" => (404, json!({})),
        "/api/2.0/mlflow/traces/trace-old" => (
            200,
            json!({"trace":{"info":other,"data":{"spans":[{"name":"prompt"}]}}}),
        ),
        path if path.starts_with("/api/2.0/mlflow/traces?") => {
            (200, json!({"traces":[{"trace_info":info},other]}))
        }
        _ => (404, json!({})),
    });
    fixture.config(&server);

    let list = fixture.run(&["traces", "list", "--config", "fleet.yaml", "--json"]);
    let row = &list["traces"][0];
    assert_eq!(row["project"], "product-alpha");
    assert_eq!(row["harness"], "codex");
    assert_eq!(row["model"], "gpt-6-sol");
    assert_eq!(row["host"], "worker-lab");
    assert_eq!(row["duration_ms"], 158);
    assert_eq!(row["summary_title"], "product-alpha · codex");
    assert_eq!(row["span_count"], 8);
    assert_eq!(row["tool_calls"], 6);
    assert_eq!(row["retry_count"], 2);
    assert_eq!(list["traces"][1]["duration_ms"], 158);
    assert_eq!(list["traces"][1]["host"], "worker-other");
    assert_eq!(list["traces"][1]["span_count"], 1);

    let filtered = fixture.run(&[
        "traces",
        "list",
        "--config",
        "fleet.yaml",
        "--project",
        "product-alpha",
        "--json",
    ]);
    assert_eq!(filtered["traces"], json!([row]));

    #[cfg(feature = "ui")]
    {
        let ui = Ui::start(fixture.command(), &["--config", "fleet.yaml"]);
        assert_eq!(
            ui.get("/api/traces?project=product%2Dalpha")["traces"],
            json!([row])
        );
        assert_eq!(
            ui.get("/api/traces?project=product-beta")["traces"],
            json!([list["traces"][1]])
        );
        assert_eq!(ui.get("/api/traces")["traces"], list["traces"]);
    }

    let story = fixture.run(&[
        "traces",
        "show",
        "trace-v3",
        "--config",
        "fleet.yaml",
        "--json",
    ]);
    assert_eq!(story["status"], "ok");
    assert_eq!(story["project"], row["project"]);
    assert_eq!(story["harness"], row["harness"]);
    assert_eq!(story["model"], row["model"]);
    assert_eq!(story["duration_ms"], row["duration_ms"]);
    assert_eq!(story["arize_loop_warning"], true);
    assert_eq!(story["max_consecutive_tool_calls"], 5);
    assert_eq!(story["steps"].as_array().unwrap().len(), 5);
    assert_eq!(story["steps"][0]["kind"], "tool");
    assert_eq!(story["steps"][0]["duration_ms"], 5);

    let legacy = fixture.run(&[
        "traces",
        "show",
        "trace-old",
        "--config",
        "fleet.yaml",
        "--json",
    ]);
    assert_eq!(legacy["status"], "ok");
    assert_eq!(legacy["project"], "product-beta");
    assert_eq!(legacy["steps"][0]["kind"], "prompt");
    let paths = server.paths.lock().unwrap();
    assert!(paths.ends_with(&[
        "/api/3.0/mlflow/traces/trace-v3".to_owned(),
        "/api/3.0/mlflow/traces/trace-old".to_owned(),
        "/api/2.0/mlflow/traces/trace-old".to_owned(),
    ]));
    assert!(
        !paths
            .iter()
            .any(|path| path == "/api/2.0/mlflow/traces/trace-v3")
    );
}

#[test]
fn backpass_ingest_traces_dry_run_and_apply_deduplicates() {
    let fixture = Fixture::new();
    let server = Mock::new(|path| {
        assert!(path.ends_with("max_results=50"));
        (
            200,
            json!({"traces":[
                {"trace_id":"trace-failing-fixture","state":"ERROR","name":"private prompt fixture","tags":{
                    "agent.kit.project":"product-alpha","agent.kit.harness":"codex","host.name":"private-host-fixture"
                }},
                {"trace_id":"trace-ok","state":"OK","tags":{"agent.kit.project":"product-alpha"}},
                {"trace_id":"trace-failing-fixture","state":"ERROR","tags":{"agent.kit.project":"product-alpha"}},
                {"trace_id":"trace-other","state":"ERROR","tags":{"agent.kit.project":"product-beta"}}
            ]}),
        )
    });
    fixture.config(&server);
    let run = |options: &[&str]| {
        let mut args = vec![
            "backpass",
            "ingest-traces",
            "--config",
            "fleet.yaml",
            "--project",
            "product-alpha",
            "--limit",
            "100",
            "--json",
        ];
        args.extend_from_slice(options);
        fixture.run(&args)
    };
    let path = fixture.0.join(".keel/frozen-findings.jsonl");
    let planned = run(&[]);
    assert_eq!(planned["dry_run"], true);
    assert_eq!(planned["findings"].as_array().unwrap().len(), 1);
    assert_eq!(run(&["--dry-run"]), planned);
    assert!(!fixture.0.join(".keel").exists());

    let applied = run(&["--apply"]);
    assert_eq!(applied["appended"], 1);
    assert_eq!(applied["ratchet"]["proposals"][0]["kind"], "code_guard");
    let stored = fs::read_to_string(&path).unwrap();
    assert_eq!(stored.lines().count(), 1);
    let finding: Value = serde_json::from_str(stored.trim()).unwrap();
    assert_eq!(finding["id"], planned["findings"][0]["id"]);
    assert_eq!(finding["source"], "mlflow_trace");
    assert_eq!(finding["project"], "product-alpha");
    assert_eq!(finding["harness"], "codex");
    assert_eq!(finding["reason"], "trace_failed");
    assert_eq!(finding["suggested_remediation_tier"], "code_guard");
    for omitted in [
        "trace-failing-fixture",
        "private prompt fixture",
        "private-host-fixture",
        "trace-ok",
    ] {
        assert!(!stored.contains(omitted));
    }

    assert_eq!(run(&["--apply"])["appended"], 0);
    assert_eq!(run(&[])["findings"], json!([]));
    assert_eq!(fs::read_to_string(&path).unwrap(), stored);
    assert_eq!(
        fixture.run(&["backpass", "eval", "--json"])["open_findings"],
        1
    );

    let target = fixture.0.join("findings-target");
    fs::rename(&path, &target).unwrap();
    symlink(&target, &path).unwrap();
    let result = fixture
        .command()
        .args([
            "backpass",
            "ingest-traces",
            "--config",
            "fleet.yaml",
            "--limit",
            "100",
            "--apply",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert_eq!(fs::read_to_string(target).unwrap(), stored);
}

#[cfg(feature = "ui")]
#[test]
fn quota_native_default_and_cli_override_do_not_leak_credentials() {
    let fixture = Fixture::new();
    const CONTENT: &str = r#"{"tokens":{"access_token":"quota-secret-fixture"}}"#;
    fixture.write(".codex/auth.json", CONTENT);
    let credentials = fixture.0.join(".codex/auth.json");
    fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600)).unwrap();
    fixture.write("custom-claude/.credentials.json", "");
    symlink(&credentials, fixture.0.join(".claude.json")).unwrap();

    let quota = |fixture: &Fixture, mode| {
        let mut command = fixture.command();
        fixture.write(
            "fleet.yaml",
            "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n",
        );
        command
            .env("PATH", fixture.0.join("missing-bin"))
            .env("KEEL_TEST_HOME", &fixture.0)
            .env("CLAUDE_CONFIG_DIR", fixture.0.join("custom-claude"));
        if let Some(mode) = mode {
            command
                .env("KEEL_QUOTA_PROBE_MODE", mode)
                .env("KEEL_QUOTA_CMD", "quota-adapter");
        }
        let report = Ui::start(command, &["--config", "fleet.yaml"]).get("/api/quota");
        (report.to_string(), report)
    };
    let (body, report) = quota(&fixture, None);
    let providers = report["providers"].as_array().unwrap();
    let claude = providers
        .iter()
        .find(|row| row["provider"] == "claude")
        .unwrap();
    assert_eq!(claude["status"], "unavailable");
    let codex = providers
        .iter()
        .find(|row| row["provider"] == "codex")
        .unwrap();
    assert_eq!(codex["source"], "native");
    assert_eq!(codex["status"], "unavailable");
    assert!(codex["remaining_percent"].is_null());
    assert!(!body.contains("quota-secret-fixture"));
    assert!(!body.contains("access_token"));

    let empty = quota(&Fixture::new(), None).1;
    assert_eq!(empty["status"], "unavailable");
    assert_eq!(empty["providers"].as_array().unwrap().len(), 4);
    assert!(empty["providers"].as_array().unwrap().iter().all(|row| {
        (row["auth_state"] == "sign_in_required" || row["status"] == "not_configured")
            && row["remaining_percent"].is_null()
    }));

    fixture.write(
        "missing-bin/quota-adapter",
        "#!/bin/sh\n[ \"$1\" = --json ] || exit 2\nprintf '%s\\n' '{\"providers\":[{\"provider\":\"codex\",\"state\":{\"status\":\"fresh\"},\"windows\":[{\"percentRemaining\":42}]}]}'\n",
    );
    fs::set_permissions(
        fixture.0.join("missing-bin/quota-adapter"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let rich = quota(&fixture, Some("cli_only")).1;
    assert_eq!(rich["providers"][0]["source"], "quota_command");
    assert_eq!(rich["providers"][0]["remaining_percent"], 42);
}

#[cfg(feature = "ui")]
#[test]
fn expired_or_linked_credentials_and_optional_providers_have_distinct_states() {
    let fixture = Fixture::new();
    fixture.write(
        ".codex/auth.json",
        r#"{"tokens":{"access_token":"fixture-token","expiresAt":1}}"#,
    );
    symlink(fixture.0.join(".codex"), fixture.0.join(".claude")).unwrap();
    let mut command = fixture.command();
    command
        .env("KEEL_TEST_HOME", &fixture.0)
        .env("PATH", fixture.0.join("missing-bin"))
        .env_remove("KEEL_QUOTA_PROBE_MODE")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env_remove("KEEL_KIRO_QUOTA_STATE")
        .env_remove("KEEL_GEMINI_QUOTA_STATE");
    let report = Ui::start(command, &[]).get("/api/quota");
    let providers = report["providers"].as_array().unwrap();
    for (id, status) in [
        ("agy", "not_configured"),
        ("claude", "auth_required"),
        ("codex", "stale"),
        ("kiro", "not_configured"),
    ] {
        assert!(
            providers
                .iter()
                .any(|row| row["provider"] == id && row["status"] == status),
            "{id}: {providers:?}"
        );
    }
    assert!(!report.to_string().contains("fixture-token"));
}
