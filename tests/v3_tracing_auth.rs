use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::thread::{self, JoinHandle};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const ADMIN_PASSWORD: &str = "fixture-admin-secret";

fn basic(user: &str, password: &str) -> String {
    let input = format!("{user}:{password}");
    let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = input.as_bytes();
    let mut result = String::from("Basic ");
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = *chunk.get(1).unwrap_or(&0);
        let c = *chunk.get(2).unwrap_or(&0);
        result.push(table[(a >> 2) as usize] as char);
        result.push(table[(((a & 3) << 4) | (b >> 4)) as usize] as char);
        result.push(if chunk.len() > 1 {
            table[(((b & 15) << 2) | (c >> 6)) as usize] as char
        } else {
            '='
        });
        result.push(if chunk.len() > 2 {
            table[(c & 63) as usize] as char
        } else {
            '='
        });
    }
    result
}

#[derive(Default)]
struct State {
    password: Option<String>,
    create: usize,
    rotate: usize,
    grant: usize,
    reads: usize,
    existing: bool,
    fallback: bool,
}

struct Server {
    address: String,
    state: Arc<Mutex<State>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Server {
    fn new(existing: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let state = Arc::new(Mutex::new(State {
            existing,
            ..State::default()
        }));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shared = Arc::clone(&state);
        let ending = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            for stream in listener.incoming() {
                if ending.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(mut stream) = stream {
                    let _ = respond(&mut stream, &shared);
                }
            }
        });
        Self {
            address,
            state,
            stop,
            handle: Some(handle),
        }
    }
    fn port(&self) -> u16 {
        self.address.rsplit(':').next().unwrap().parse().unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(&self.address);
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
    }
}

fn respond(stream: &mut TcpStream, state: &Arc<Mutex<State>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut words = first.split_whitespace();
    let method = words.next().unwrap_or("");
    let path = words.next().unwrap_or("");
    let mut authorization = String::new();
    let mut content_length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if line == "\r\n" || line.is_empty() {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("authorization:") {
            authorization = line[14..].trim().to_owned();
        }
        if lower.starts_with("content-length:") {
            content_length = line[15..].trim().parse().unwrap_or(0);
        }
    }
    assert!(content_length <= 4096);
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body)?;
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let mut state = state.lock().unwrap();
    let admin = authorization == basic("admin", ADMIN_PASSWORD);
    let code = match (method, path) {
        ("GET", "/api/2.0/mlflow/experiments/get?experiment_id=1") => {
            state.reads += 1;
            if state
                .password
                .as_ref()
                .is_some_and(|p| authorization == basic("keel-reader", p))
            {
                200
            } else {
                401
            }
        }
        ("POST", "/api/2.0/mlflow/users/create") if admin => {
            state.create += 1;
            if state.existing {
                409
            } else {
                state.password = body["password"].as_str().map(str::to_owned);
                201
            }
        }
        ("PATCH", "/api/2.0/mlflow/users/update-password") if admin => {
            state.rotate += 1;
            state.password = body["password"].as_str().map(str::to_owned);
            200
        }
        ("POST", "/api/3.0/mlflow/users/permissions/grant") if admin => {
            assert_eq!(body["permission"], "READ");
            assert_eq!(body["resource_id"], "1");
            if state.fallback {
                404
            } else {
                state.grant += 1;
                200
            }
        }
        ("POST", "/api/2.0/mlflow/experiments/permissions/create") if admin => {
            assert_eq!(body["permission"], "READ");
            assert_eq!(body["experiment_id"], "1");
            state.grant += 1;
            200
        }
        _ => 401,
    };
    let reason = if code == 200 {
        "OK"
    } else if code == 201 {
        "Created"
    } else if code == 404 {
        "Not Found"
    } else if code == 409 {
        "Conflict"
    } else {
        "Unauthorized"
    };
    write!(
        stream,
        "HTTP/1.1 {code} {reason}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    )?;
    Ok(())
}

struct Fixture {
    root: PathBuf,
    server: Server,
}

impl Fixture {
    fn new(existing: bool) -> Self {
        let root = std::env::temp_dir().join(format!(
            "keel-auth-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        fs::create_dir(root.join("home")).unwrap();
        let server = Server::new(existing);
        fs::write(root.join("fleet.yaml"), format!("schema_version: '2'\nrung: 1\nhosts:\n  local: {{profile: laptop, connection: {{kind: local}}}}\ntopology:\n  tracing: {{primary_host: local, bind_mode: loopback, port: {}}}\n", server.port())).unwrap();
        Self { root, server }
    }
    fn credentials(&self) -> PathBuf {
        self.root.join("home/.config/keel/mlflow-reader.json")
    }
    fn run(&self, args: &[&str], stdin: Option<&str>, file: Option<&PathBuf>) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .args(args)
            .current_dir(&self.root)
            .env("HOME", self.root.join("home"))
            .env_remove("KEEL_TEST_HOME")
            .env_remove("KEEL_MLFLOW_USERNAME")
            .env_remove("KEEL_MLFLOW_PASSWORD")
            .env_remove("MLFLOW_TRACKING_USERNAME")
            .env_remove("MLFLOW_TRACKING_PASSWORD")
            .env_remove("KEEL_MLFLOW_ADMIN_PASSWORD")
            .env_remove("KEEL_MLFLOW_INIT_PASSWORD")
            .env("NO_PROXY", "*")
            .env("no_proxy", "*")
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(path) = file {
            command.env("KEEL_MLFLOW_CREDENTIALS_FILE", path);
        } else {
            command.env_remove("KEEL_MLFLOW_CREDENTIALS_FILE");
        }
        let mut child = command.spawn().unwrap();
        if let Some(value) = stdin {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(value.as_bytes())
                .unwrap();
        }
        child.wait_with_output().unwrap()
    }
    fn json(&self, args: &[&str], stdin: Option<&str>, file: Option<&PathBuf>) -> Value {
        let output = self.run(args, stdin, file);
        assert!(
            output.status.success(),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn tracing_auth_status_reports_auth_required_then_authenticated_after_provision() {
    let f = Fixture::new(false);
    let status = f.json(
        &[
            "tracing",
            "auth",
            "status",
            "--config",
            "fleet.yaml",
            "--json",
        ],
        None,
        None,
    );
    assert_eq!(status["probe_status"], "auth_required");
    assert!(
        status["next_command"]
            .as_str()
            .unwrap()
            .contains("keel tracing auth init")
    );
    let before = f.server.state.lock().unwrap().create;
    let plan = f.json(
        &[
            "tracing",
            "auth",
            "init",
            "--config",
            "fleet.yaml",
            "--provision",
            "--dry-run",
            "--json",
        ],
        None,
        None,
    );
    assert_eq!(plan["status"], "planned");
    assert_eq!(f.server.state.lock().unwrap().create, before);
    assert!(!f.credentials().exists());
    let output = f.run(
        &[
            "tracing",
            "auth",
            "init",
            "--config",
            "fleet.yaml",
            "--provision",
            "--apply",
            "--admin-password-stdin",
            "--json",
        ],
        Some(&format!("{ADMIN_PASSWORD}\n")),
        None,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let applied: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(applied["verified"], true);
    assert_eq!(applied["mode"], "provision");
    let stored: Value = serde_json::from_slice(&fs::read(f.credentials()).unwrap()).unwrap();
    let reader = stored["password"].as_str().unwrap();
    assert_eq!(reader.len(), 32);
    for output in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(output);
        assert!(!text.contains(ADMIN_PASSWORD));
        assert!(!text.contains(reader));
    }
    assert_eq!(
        fs::metadata(f.credentials()).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(f.credentials().parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let state = f.server.state.lock().unwrap();
    assert_eq!((state.create, state.rotate, state.grant), (1, 0, 1));
    drop(state);
    let status = f.json(
        &[
            "tracing",
            "auth",
            "status",
            "--config",
            "fleet.yaml",
            "--json",
        ],
        None,
        None,
    );
    assert_eq!(status["probe_status"], "authenticated");
    assert_eq!(status["credential_source"], "file");
    assert_eq!(status["permissions_ok"], true);
    fs::write(
        f.root.join("fleet.yaml"),
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n",
    )
    .unwrap();
    let unconfigured = f.json(
        &[
            "tracing",
            "auth",
            "status",
            "--config",
            "fleet.yaml",
            "--json",
        ],
        None,
        None,
    );
    assert_eq!(unconfigured["configured"], false);
    assert_eq!(unconfigured["probe_status"], "unconfigured");
}

#[test]
fn tracing_auth_provision_rotates_existing_user_and_refuses_symlinks() {
    let f = Fixture::new(true);
    let args = [
        "tracing",
        "auth",
        "init",
        "--config",
        "fleet.yaml",
        "--provision",
        "--apply",
        "--admin-password-stdin",
        "--json",
    ];
    let applied = f.json(&args, Some(&format!("{ADMIN_PASSWORD}\n")), None);
    assert_eq!(applied["verified"], true);
    let state = f.server.state.lock().unwrap();
    assert_eq!((state.create, state.rotate, state.grant), (1, 1, 1));
    drop(state);
    let linked = f.root.join("linked.json");
    fs::write(&linked, "preserve").unwrap();
    let symlink_path = f.root.join("home/linked-credentials.json");
    symlink(&linked, &symlink_path).unwrap();
    let result = f.run(
        &args,
        Some(&format!("{ADMIN_PASSWORD}\n")),
        Some(&symlink_path),
    );
    assert!(!result.status.success());
    assert_eq!(fs::read_to_string(&linked).unwrap(), "preserve");
    let state = f.server.state.lock().unwrap();
    assert_eq!((state.create, state.rotate, state.grant), (1, 1, 1));
    drop(state);
    let parent = f.root.join("home/linked-parent");
    symlink(f.root.join("home/.config/keel"), &parent).unwrap();
    let parent_path = parent.join("reader.json");
    let result = f.run(
        &args,
        Some(&format!("{ADMIN_PASSWORD}\n")),
        Some(&parent_path),
    );
    assert!(!result.status.success());
    assert!(!f.root.join("home/.config/keel/reader.json").exists());
    let state = f.server.state.lock().unwrap();
    assert_eq!((state.create, state.rotate, state.grant), (1, 1, 1));
}

#[test]
fn tracing_auth_store_rejects_bad_password_and_traces_emits_setup_hint() {
    let f = Fixture::new(false);
    let result = f.run(
        &[
            "tracing",
            "auth",
            "init",
            "--config",
            "fleet.yaml",
            "--username",
            "keel-reader",
            "--apply",
            "--password-stdin",
            "--json",
        ],
        Some("incorrect-reader-secret\n"),
        None,
    );
    assert!(!result.status.success());
    assert!(!String::from_utf8_lossy(&result.stdout).contains("incorrect-reader-secret"));
    assert!(!String::from_utf8_lossy(&result.stderr).contains("incorrect-reader-secret"));
    assert!(!f.credentials().exists());
    f.server.state.lock().unwrap().password = Some("known-reader-secret".to_owned());
    let applied = f.json(
        &[
            "tracing",
            "auth",
            "init",
            "--config",
            "fleet.yaml",
            "--username",
            "keel-reader",
            "--apply",
            "--password-stdin",
            "--json",
        ],
        Some("known-reader-secret\n"),
        None,
    );
    assert_eq!(applied["mode"], "store");
    assert_eq!(applied["verified"], true);
    assert_eq!(
        fs::metadata(f.credentials()).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::remove_file(f.credentials()).unwrap();
    let list = f.json(
        &["traces", "list", "--config", "fleet.yaml", "--json"],
        None,
        None,
    );
    assert_eq!(list["status"], "auth_required");
    assert!(
        list["setup_hint"]
            .as_str()
            .unwrap()
            .starts_with("keel tracing auth init")
    );
    // The story endpoint follows the same setup contract.
    let show = f.json(
        &[
            "traces",
            "show",
            "trace-1",
            "--config",
            "fleet.yaml",
            "--json",
        ],
        None,
        None,
    );
    assert_eq!(show["status"], "auth_required");
    assert_eq!(show["setup_hint"], list["setup_hint"]);
    fs::create_dir_all(f.credentials().parent().unwrap()).unwrap();
    fs::set_permissions(
        f.credentials().parent().unwrap(),
        Permissions::from_mode(0o700),
    )
    .unwrap();
    fs::write(
        f.credentials(),
        json!({"username":"keel-reader","password":"incorrect-reader-secret"}).to_string(),
    )
    .unwrap();
    fs::set_permissions(f.credentials(), Permissions::from_mode(0o600)).unwrap();
    let list = f.json(
        &["traces", "list", "--config", "fleet.yaml", "--json"],
        None,
        None,
    );
    assert_eq!(list["status"], "auth_required");
    assert!(list["setup_hint"].is_string());
}

#[test]
fn tracing_auth_provision_falls_back_to_mlflow_2_permissions() {
    let f = Fixture::new(false);
    f.server.state.lock().unwrap().fallback = true;
    let result = f.json(
        &[
            "tracing",
            "auth",
            "init",
            "--config",
            "fleet.yaml",
            "--provision",
            "--apply",
            "--admin-password-stdin",
            "--json",
        ],
        Some(&format!("{ADMIN_PASSWORD}\n")),
        None,
    );
    assert_eq!(result["verified"], true);
    assert_eq!(f.server.state.lock().unwrap().grant, 1);
}
