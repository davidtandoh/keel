use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "keel-v2-fixture-{}-{}",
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
    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_keel"));
        cmd.env("KEEL_TEST_HOME", &self.0);
        cmd
    }
    fn run(&self, args: &[&str]) -> Value {
        let output = self.command().args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn ui(&self, config: Option<&str>) -> (Child, SocketAddr) {
        let mut command = self.command();
        command.args(["ui", "--bind", "127.0.0.1:0"]);
        if let Some(config) = config {
            command.args(["--config", config]);
        }
        let mut child = command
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
        (child, addr)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn request(addr: SocketAddr, method: &str, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        addr.port()
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    (
        head.split_whitespace().nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(body).unwrap_or(Value::Null),
    )
}
#[test]
fn project_scanner_reports_hubs_members_and_refuses_symlink() {
    let f = Fixture::new();
    for name in ["alpha_meta", "beta", "linked", "org/nested_repo"] {
        fs::create_dir_all(f.0.join("workspace").join(name).join(".git")).unwrap();
    }
    f.write("workspace/beta-worktree/.git", "gitdir: ../beta/.git\n");
    for file in ["vision-and-scope.md", "architecture.md", "repositories.md"] {
        f.write(&format!("workspace/alpha_meta/{file}"), "# Content\n");
    }
    f.write(
        "workspace/beta/CLAUDE.md",
        &format!(
            "Context hub: ../alpha_meta\n[text](missing.md)\n{}",
            "line\n".repeat(101)
        ),
    );
    symlink(
        f.0.join("workspace/beta"),
        f.0.join("workspace/linked/repo-link"),
    )
    .unwrap();
    symlink(f.0.join("workspace/beta"), f.0.join("workspace/symlinked")).unwrap();
    let report = f.run(&["projects", "--json"]);
    assert_eq!(report["total_projects"], 4);
    assert_eq!(report["hubs"], 1);
    let nested = report["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "org/nested_repo")
        .unwrap();
    assert_eq!(nested["kind"], "unlinked");
    // A repository without a hub is a normal state, not a gap to fix.
    let report_text = nested["proposals"].to_string();
    assert!(!report_text.contains("context hub"), "{report_text}");
    assert!(!report_text.contains("suggested_skill"), "{report_text}");
    let beta = report["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "beta")
        .unwrap();
    assert_eq!(beta["kind"], "member_repo");
    assert_eq!(beta["stage_0"]["under_100_lines"], false);
    assert_eq!(beta["stage_0"]["broken_doc_links"], 1);
    let (mut ui, addr) = f.ui(None);
    let (code, body) = request(addr, "GET", "/api/projects");
    assert_eq!(code, 200);
    assert_eq!(body["total_projects"], 4);
    let _ = ui.kill();
    let _ = ui.wait();
}
#[test]
fn session_search_and_read_are_redacted() {
    let f = Fixture::new();
    f.write(".claude/projects/example/one.jsonl",&format!("{}\n{}\n",json!({"type":"user","message":{"role":"user","content":format!("cedar sk-{}", "synthetic")}}),json!({"type":"assistant","message":{"role":"assistant","content":"cedar answer"}})));
    let (mut ui, addr) = f.ui(None);
    let (code, hits) = request(addr, "GET", "/api/sessions/search?q=cedar&limit=2");
    assert_eq!(code, 200);
    assert!(!hits.to_string().contains("synthetic"));
    let (code, turns) = request(addr, "GET", "/api/sessions/claude:one?from=0&to=1");
    assert_eq!(code, 200);
    assert_eq!(turns["turns"].as_array().unwrap().len(), 1);
    assert!(!turns.to_string().contains("synthetic"));
    let _ = ui.kill();
    let _ = ui.wait();
}
#[test]
fn trace_routes_use_basic_auth_and_reject_unsafe_ids() {
    let f = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mock = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut first = String::new();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            reader.read_line(&mut first).unwrap();
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                headers.push_str(&line);
            }
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("authorization: basic ")
            );
            let body = if first.contains("traces/test-1") {
                json!({"spans":[{"name":"tool retry","span_id":"r","start_ms":0,"duration_ms":100,"retry_count":5,"preview":format!("Bearer {}","synthetic")}]})
            } else {
                json!({"traces":[{"info":{"trace_id":"test-1","timestamp_ms":1,"duration_ms":100,"name":"Trace"}}]})
            };
            let bytes = body.to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                bytes.len(),
                bytes
            )
            .unwrap();
        }
    });
    f.write("fleet.yaml",&format!("schema_version: '2'\nrung: 3\nhosts:\n  local: {{profile: laptop, connection: {{kind: local}}}}\ntopology:\n  tracing: {{primary_host: local, retention_max_gb: 1, port: {port}, experiment_id: '1'}}\n"));
    let mut command = f.command();
    command
        .env("KEEL_MLFLOW_USERNAME", "reader")
        .env("KEEL_MLFLOW_PASSWORD", "secret");
    // The UI inherits the same environment as this test process only when set on its child.
    command.args([
        "ui",
        "--bind",
        "127.0.0.1:0",
        "--config",
        f.0.join("fleet.yaml").to_str().unwrap(),
    ]);
    let mut ui = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(ui.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let addr = line
        .trim()
        .strip_prefix("Listening on http://")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(request(addr, "POST", "/api/traces").0, 405);
    assert_eq!(request(addr, "GET", "/api/traces/../etc").0, 400);
    let (code, list) = request(addr, "GET", "/api/traces");
    assert_eq!(code, 200);
    assert_eq!(list["status"], "ok");
    let (code, story) = request(addr, "GET", "/api/traces/test-1");
    assert_eq!(code, 200);
    assert_eq!(story["arize_loop_warning"], true);
    assert!(!story.to_string().contains("secret"));
    let _ = ui.kill();
    let _ = ui.wait();
    mock.join().unwrap();
}

#[test]
fn context_audit_uses_local_records_and_reports_drift() {
    let f = Fixture::new();
    let audit = || {
        let result = f
            .command()
            .args(["context", "audit", "--repo"])
            .arg(&f.0)
            .arg("--json")
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&result.stdout).unwrap();
        (result.status.code(), report)
    };
    assert_eq!(audit().0, Some(2));
    f.write("AGENTS.md", "Context hub: ../hub\nContext hub: another\n");
    f.write(
        "docs/adr/README.md",
        "[old](ADR-0002-old.md)\n```md\n[example](ADR-0001-choice.md)\n```\n",
    );
    f.write(
        "docs/adr/ADR-0001-choice.md",
        "## Status\nAccepted\n## Decision Outcome\nSECRET_TEXT",
    );
    let (code, report) = audit();
    assert_eq!(code, Some(2));
    for finding in [
        "duplicate_hub_pointer",
        "missing_record",
        "unindexed_record",
        "missing_rationale",
    ] {
        assert!(
            report["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["kind"] == finding),
            "{report}"
        );
    }
    assert!(!report.to_string().contains("SECRET_TEXT"));
    f.write("AGENTS.md", "Context hub: ../hub\n");
    f.write("docs/adr/README.md", "[decision](ADR-0001-choice.md)\n");
    f.write("docs/adr/ADR-0001-choice.md", "## Status\nAccepted\n## Decision Outcome\nUse a registry\n## Context and Problem Statement\nAvoid copies\n");
    let (code, report) = audit();
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["records"], 1);
    f.write("docs/adr/ADR-0001-choice.md", &"a".repeat(128 * 1024 + 1));
    assert_eq!(audit().0, Some(2));
    symlink(f.0.join("AGENTS.md"), f.0.join("docs/adr/ADR-0003-link.md")).unwrap();
    assert_ne!(audit().0, Some(0));
}

#[test]
fn context_audit_bounds_input_and_recognizes_infra_style_records() {
    let f = Fixture::new();
    let run = || {
        let output = f
            .command()
            .current_dir(&f.0)
            .args(["context", "audit", "--repo", ".", "--json"])
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output.status.code(), report)
    };
    f.write("adr/README.md", "[decision](./0001-design.md#decision)\n");
    f.write(
        "adr/0001-design.md",
        "## Status\nProposed\n## Decision\nShared governor\n## Rationale\nShared hardware\n",
    );
    assert_eq!(run().0, Some(0));
    f.write("adr/0001-copy.md", "## Status\n## Decision\n## Context\n");
    let (code, report) = run();
    assert_eq!(code, Some(2));
    for kind in [
        "duplicate_id",
        "missing_status",
        "missing_decision",
        "missing_rationale",
    ] {
        assert!(
            report["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["kind"] == kind)
        );
    }
    for n in 0..126 {
        f.write(&format!("adr/extra-{n}"), "");
    }
    assert_eq!(run().1["findings"][0]["kind"], "directory_limit");
}

#[test]
fn project_discovery_merges_roots_and_disambiguates_names() {
    let f = Fixture::new();
    for repo in ["code/demo", "code/solo", "dev/demo"] {
        fs::create_dir_all(f.0.join(repo).join(".git")).unwrap();
    }
    let names = |report: &Value| -> Vec<String> {
        report["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let report = f.run(&["projects", "--json"]);
    assert_eq!(names(&report), ["demo", "solo", "dev/demo"]);
    assert_eq!(report["workspace_root"], json!(f.0.join("code")));
    assert_eq!(
        report["workspace_roots"],
        json!([f.0.join("code"), f.0.join("dev")])
    );
    // Linked worktrees in a later root stay classified, named and uncounted.
    let metadata = f.0.join("code/demo/.git/worktrees/solo");
    fs::create_dir_all(&metadata).unwrap();
    fs::write(metadata.join("commondir"), "../..\n").unwrap();
    fs::create_dir_all(f.0.join("dev/solo")).unwrap();
    f.write(
        "dev/solo/.git",
        &format!("gitdir: {}\n", metadata.display()),
    );
    let report = f.run(&["projects", "--json"]);
    assert_eq!(names(&report), ["demo", "solo", "dev/demo", "dev/solo"]);
    assert_eq!(report["projects"][3]["is_linked_worktree"], true);
    assert_eq!(report["total_projects"], 3);
    fs::remove_dir_all(f.0.join("dev/solo")).unwrap();
    let output = f
        .command()
        .env("KEEL_WORKSPACE_ROOTS", "~/dev")
        .args(["projects", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(names(&report), ["demo"]);
    assert_eq!(report["workspace_root"], json!(f.0.join("dev")));
}
