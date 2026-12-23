use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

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
        let fixture = Self {
            root: root.canonicalize().unwrap(),
        };
        fixture.probe(50);
        fixture
    }

    fn executable(&self, name: &str, body: &str) {
        let path = self.root.join("bin").join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    // Exercise the real probe parser, independent of the test host's OS and load.
    fn probe(&self, ram_percent: u8) {
        self.executable("uname", "#!/bin/sh\necho Linux\n");
        self.executable("df", "#!/bin/sh\necho header\necho disk 0 0 41943040\n");
        self.executable("awk", &format!(r#"#!/bin/sh
case "$2" in
  /proc/meminfo) printf 'ram_total_bytes\t100\nram_used_bytes\t{ram_percent}\nswap_used_bytes\t0\n' ;;
  /proc/pressure/memory) printf 'psi_some_avg10\t0\n' ;;
  *) exec /usr/bin/awk "$@" ;;
esac
"#));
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
            // Inherited variables such as Cargo's CARGO_HOME relocate caches to the host.
            .env_clear()
            .env("HOME", &self.root)
            .env("KEEL_TEST_HOME", &self.root)
            .env("PATH", path);
        command
    }

    fn ui(&self, args: &[&str], tailnet_token: Option<&str>) -> (Child, SocketAddr) {
        let mut command = self.command();
        if let Some(token) = tailnet_token {
            command.env("KEEL_TAILNET_TOKEN", token);
        }
        Self::start_ui(command, args)
    }

    fn start_ui(mut command: Command, args: &[&str]) -> (Child, SocketAddr) {
        command
            .args(["ui", "--bind", "127.0.0.1:0", "--shutdown-on-eof"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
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
        self.executable("codex", "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo codex-test; exit 0; fi\nprintf '{\"session_id\":\"abc12345-1234\"}\\n'\nprintf 'sk-synthetic-secret\\n'\nexec /bin/cat < \"$PWD/gate\"\n");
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
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end;
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => {
                header_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
                break;
            }
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos);
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {
                header_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
                break;
            }
            Err(error) => {
                let partial = String::from_utf8_lossy(&buf);
                panic!("read {method} {path}: {error}; partial={partial}");
            }
        }
    }
    let pos = header_end.unwrap_or_else(|| {
        panic!(
            "incomplete HTTP response for {method} {path}: {}",
            String::from_utf8_lossy(&buf)
        )
    });
    let headers_raw = String::from_utf8_lossy(&buf[..pos]).into_owned();
    let content_length = headers_raw
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        });
    let body_start = pos + 4;
    if let Some(expected_len) = content_length {
        while buf.len() - body_start < expected_len {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => break,
                Err(error) => {
                    let partial = String::from_utf8_lossy(&buf);
                    panic!("read {method} {path}: {error}; partial={partial}");
                }
            }
        }
    } else {
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => break,
                Err(error) => {
                    let partial = String::from_utf8_lossy(&buf);
                    panic!("read {method} {path}: {error}; partial={partial}");
                }
            }
        }
    }
    let body_bytes = &buf[body_start..];
    let body = String::from_utf8_lossy(body_bytes);
    Response {
        code: headers_raw.split_whitespace().nth(1).unwrap().parse().unwrap(),
        headers: headers_raw,
        body: serde_json::from_str(&body).unwrap_or(Value::Null),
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
