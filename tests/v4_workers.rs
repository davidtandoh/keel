use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use keel::workers::parse_host_workers;
use serde_json::{Value, json};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "keel-workers-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("bin")).unwrap();
        Self(path)
    }

    fn script(&self, name: &str, script: &str) {
        let path = self.0.join("bin").join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let paths = std::env::var_os("PATH").unwrap_or_default();
        let paths = std::env::join_paths(
            [self.0.join("bin")]
                .into_iter()
                .chain(std::env::split_paths(&paths)),
        )
        .unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("KEEL_TEST_HOME", &self.0)
            .env("PATH", paths);
        command
    }

    fn run(&self, args: &[&str]) -> Value {
        let output = self.command(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parser_caps_workers_and_keeps_only_sanitized_metadata() {
    let mut rows: Vec<_> = (1..=40)
        .map(|pid| {
            json!({
                "pid": pid, "harness": "codex", "elapsed": "02:10",
                "cpu_percent": 0.5, "rss_mb": 50,
                "worktree": "task-roster", "branch": "feature/roster",
                "summary": "codex --api-key fixture-key Bearer fixture-bearer sk-fixture gho_fixture eyJfixture.token.sig",
            })
        })
        .collect();
    rows[0]["cpu_percent"] = json!(0.6);
    rows[1]["recently_active"] = json!(true);
    rows[2]["worktree"] = json!("eyJfixture.token.sig");
    rows[2]["branch"] = json!("feature/sk-fixture");
    rows[3]["worktree"] = json!("gho_fixture");
    rows[3]["branch"] = json!("feature/Bearer/fixture");
    rows[4]["worktree"] = json!("/home/sample/private-project");
    rows[4]["branch"] = json!("--api-key");
    rows.insert(1, rows[0].clone());

    let rows = parse_host_workers("peer", &json!(rows).to_string());
    assert_eq!(rows.len(), 32);
    let output = json!(rows);
    assert_eq!(output[0]["host"], "peer");
    assert_eq!(output[0]["state"], "working");
    assert_eq!(output[1]["pid"], 2);
    assert_eq!(output[1]["state"], "working");
    assert_eq!(output[2]["state"], "idle");
    assert_eq!(output[0]["worktree"], "task-roster");
    assert_eq!(output[0]["branch"], "feature/roster");
    for row in output.as_array().unwrap() {
        assert!(row["summary"].as_str().unwrap().len() <= 96);
    }
    for row in &output.as_array().unwrap()[2..5] {
        assert!(row["worktree"].is_null());
        assert!(row["branch"].is_null());
    }
    let serialized = output.to_string();
    for secret in ["fixture", "--api-key", "Bearer", "/home/"] {
        assert!(!serialized.contains(secret));
    }
    assert!(parse_host_workers("peer", "invalid").is_empty());
}

#[test]
fn day_zero_probes_local_processes_and_writes_no_state() {
    let fixture = Fixture::new();
    fixture.script(
        "ps",
        "#!/bin/sh\nprintf '%s\n' \
        '4000000001 S 00:33 0.5 4096 codex' \
        '4000000002 R 1-00:10:01 0.0 8192 claude' \
        '4000000003 S 00:12 1.0 4096 agy' \
        '4000000004 S 00:12 1.0 4096 kiro-cli' \
        '4000000005 S 00:12 1.0 4096 firstmate' \
        '4000000006 Z 00:12 1.0 4096 claude' \
        '4000000007 S 00:12 1.0 4096 bash codex' \
        \"$PPID R 00:00 1.0 4096 codex\"\n",
    );
    let report = fixture.run(&["workers", "--json"]);
    assert_eq!(report["hosts_probed"], 1);
    assert_eq!(report["hosts_unavailable"], json!([]));
    assert_eq!(report["total_workers"], 5);
    assert_eq!(report["working"], 4);
    assert_eq!(report["idle"], 1);
    let workers = report["workers"].as_array().unwrap();
    assert!(workers.iter().all(|row| row["host"] == "local"));
    assert!(workers.iter().any(|row| row["harness"] == "antigravity"));
    assert!(workers.iter().any(|row| row["harness"] == "kiro"));
    let other = workers
        .iter()
        .find(|row| row["harness"] == "other")
        .unwrap();
    assert_eq!(other["summary"], "Agent worker");
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
}

#[test]
fn configured_roster_uses_fleet_ids_and_reports_unavailable_hosts() {
    let fixture = Fixture::new();
    fs::write(
        fixture.0.join("fleet.yaml"),
        "schema_version: '2'
rung: 3
hosts:
  desk: {profile: laptop, connection: {kind: local}}
  peer: {profile: laptop, connection: {kind: ssh, identity: reachable}}
  offline: {profile: laptop, connection: {kind: ssh, identity: offline}}
",
    )
    .unwrap();
    fixture.script("ps", "#!/bin/sh\nexit 0\n");
    fixture.script(
        "ssh",
        r#"#!/bin/sh
while [ "$#" -gt 0 ] && [ "$1" != -- ]; do shift; done
case "$2" in
  reachable) printf '%s\n' '[{"pid":42,"harness":"codex","elapsed":"00:10","cpu_percent":1,"rss_mb":12}]';;
  *) exit 255;;
esac
"#,
    );
    let report = fixture.run(&["workers", "--config", "fleet.yaml", "--json"]);
    assert_eq!(report["hosts_probed"], 3);
    assert_eq!(report["hosts_unavailable"], json!(["offline"]));
    assert_eq!(report["declared_hosts"], json!(["desk", "offline", "peer"]));
    assert_eq!(report["total_workers"], 1);
    assert_eq!(report["workers"][0]["host"], "peer");

    let one = fixture.run(&[
        "workers",
        "--config",
        "fleet.yaml",
        "--host",
        "peer",
        "--json",
    ]);
    assert_eq!(one["hosts_probed"], 1);
    assert_eq!(one["hosts_unavailable"], json!([]));
    assert_eq!(one["workers"], report["workers"]);

    let unknown = fixture
        .command(&[
            "workers",
            "--config",
            "fleet.yaml",
            "--host",
            "unknown",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!unknown.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&unknown.stdout).unwrap()["error"],
        "unknown host 'unknown' — run keel host list"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_loop_reports_the_linked_worktree_without_reading_command_payload() {
    use std::process::Stdio;

    let fixture = Fixture::new();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(&fixture.0)
            .env("HOME", &fixture.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-q", "-b", "main", "repo"]);
    git(&[
        "-C",
        "repo",
        "-c",
        "user.email=fixture@example.test",
        "-c",
        "user.name=Fixture",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-qm",
        "Initial",
    ]);
    git(&[
        "-C",
        "repo",
        "worktree",
        "add",
        "-qb",
        "feature/roster",
        "../linked",
    ]);
    let worktree = fixture.0.join("linked");
    fs::write(worktree.join("loop"), "input()\n").unwrap();
    // Supply the kernel name through the ps fixture and use a real PID for cwd and argv.
    let mut child = Command::new("python3")
        .args(["loop", "sk-fixture-payload"])
        .current_dir(&worktree)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    fixture.script(
        "ps",
        &format!("#!/bin/sh\nprintf '%s\\n' '{pid} S 00:10 0.0 4096 keel'\n"),
    );
    let output = fixture.command(&["workers", "--json"]).output();
    let _ = child.kill();
    child.wait().unwrap();
    let output = output.unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let worker = &report["workers"][0];
    assert_eq!(worker["pid"], pid);
    assert_eq!(worker["harness"], "keel-loop");
    assert_eq!(worker["worktree"], "linked");
    assert_eq!(worker["branch"], "feature/roster");
    assert!(!report.to_string().contains("sk-fixture"));
}

#[cfg(feature = "ui")]
#[test]
fn http_workers_caches_refreshes_and_rejects_post() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::process::Stdio;
    use std::time::Duration;

    match TcpListener::bind("127.0.0.1:0") {
        Ok(listener) => drop(listener),
        // The UI unit test exercises the HTTP handler when loopback is restricted.
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return,
        Err(error) => panic!("bind loopback: {error}"),
    }
    let fixture = Fixture::new();
    fixture.script("ps", "#!/bin/sh\nexit 0\n");
    let mut child = fixture
        .command(&["ui", "--bind", "127.0.0.1:0", "--shutdown-on-eof"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address: SocketAddr = line
        .trim()
        .strip_prefix("Listening on http://")
        .unwrap()
        .parse()
        .unwrap();
    let request = |method, path| {
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nContent-Length: 0\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (header, body) = response.split_once("\r\n\r\n").unwrap();
        (
            header.split_whitespace().nth(1).unwrap().to_owned(),
            serde_json::from_str::<Value>(body).unwrap_or(Value::Null),
        )
    };
    let (code, first) = request("GET", "/api/workers");
    assert_eq!(code, "200");
    assert_eq!(first["cached"], false);
    assert_eq!(first["hosts_probed"], 1);
    assert_eq!(first["workers"], json!([]));
    assert_eq!(request("GET", "/api/workers").1["cached"], true);
    assert_eq!(request("GET", "/api/workers?refresh=1").1["cached"], false);
    assert_eq!(request("POST", "/api/workers").0, "405");
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}
