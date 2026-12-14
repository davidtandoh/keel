use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "keel-v3-executor-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("bin")).unwrap();
        fs::create_dir_all(path.join("workspace")).unwrap();
        Self(path.canonicalize().unwrap())
    }
    fn write(&self, relative: &str, body: &str) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        path
    }
    fn cmd(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .current_dir(&self.0)
            .env("KEEL_TEST_HOME", &self.0)
            .env("HOME", &self.0)
            .env_remove("KEEL_MLFLOW_USERNAME")
            .env_remove("KEEL_MLFLOW_PASSWORD")
            .env_remove("KEEL_MLFLOW_CREDENTIALS_FILE")
            .env_remove("MLFLOW_TRACKING_USERNAME")
            .env_remove("MLFLOW_TRACKING_PASSWORD")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.0.join("bin").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .output()
            .unwrap()
    }
    fn run(&self, args: &[&str]) -> Value {
        let result = self.cmd(args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&result.stdout).unwrap()
    }
    fn git(&self, repo: &str, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.0.join(repo))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn credentials_file_is_private_and_never_echoed() {
    let f = Fixture::new();
    f.write("fleet.yaml", "schema_version: '2'\nrung: 3\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\ntopology:\n  tracing: {primary_host: local, port: 5000, bind_mode: loopback}\n");
    let stub = f.write("bin/curl", "#!/bin/sh\nconfig=$(cat)\ncase \"$config\" in *'reader:secret-value'*) printf '{\"traces\":[]}\\n200' ;; *) printf '{}\\n401' ;; esac\n");
    fs::set_permissions(stub, fs::Permissions::from_mode(0o755)).unwrap();
    let path = f.write(
        ".config/keel/mlflow-reader.json",
        "{\"username\":\"reader\",\"password\":\"secret-value\"}",
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let good = f.cmd(&["traces", "list", "--config", "fleet.yaml", "--json"]);
    assert!(good.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&good.stdout).unwrap()["status"],
        "ok"
    );
    assert!(!String::from_utf8_lossy(&good.stdout).contains("secret-value"));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let exposed = f.run(&["traces", "list", "--config", "fleet.yaml", "--json"]);
    assert_eq!(exposed["status"], "auth_required");
    assert!(!exposed.to_string().contains("secret-value"));
    fs::remove_file(&path).unwrap();
    symlink(f.0.join("fleet.yaml"), &path).unwrap();
    let linked = f.run(&["traces", "list", "--config", "fleet.yaml", "--json"]);
    assert_eq!(linked["status"], "auth_required");
    let explicit = f.write(
        "reader.json",
        "{\"username\":\"reader\",\"password\":\"secret-value\"}",
    );
    fs::set_permissions(&explicit, fs::Permissions::from_mode(0o600)).unwrap();
    let from_explicit = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["traces", "list", "--config", "fleet.yaml", "--json"])
        .current_dir(&f.0)
        .env("KEEL_TEST_HOME", &f.0)
        .env("HOME", &f.0)
        .env("KEEL_MLFLOW_CREDENTIALS_FILE", &explicit)
        .env_remove("KEEL_MLFLOW_USERNAME")
        .env_remove("KEEL_MLFLOW_PASSWORD")
        .env_remove("MLFLOW_TRACKING_USERNAME")
        .env_remove("MLFLOW_TRACKING_PASSWORD")
        .env(
            "PATH",
            format!(
                "{}:{}",
                f.0.join("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .output()
        .unwrap();
    assert!(from_explicit.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&from_explicit.stdout).unwrap()["status"],
        "ok"
    );
    fs::remove_file(&explicit).unwrap();
    let missing = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["traces", "list", "--config", "fleet.yaml", "--json"])
        .current_dir(&f.0)
        .env("KEEL_TEST_HOME", &f.0)
        .env("HOME", &f.0)
        .env("KEEL_MLFLOW_CREDENTIALS_FILE", &explicit)
        .env_remove("KEEL_MLFLOW_USERNAME")
        .env_remove("KEEL_MLFLOW_PASSWORD")
        .env_remove("MLFLOW_TRACKING_USERNAME")
        .env_remove("MLFLOW_TRACKING_PASSWORD")
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&missing.stdout).unwrap()["status"],
        "auth_required"
    );
}

#[test]
fn route_and_auto_dispatch_fail_closed_on_account_health() {
    let f = Fixture::new();
    f.write("fleet.yaml", "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\nagent_profiles:\n  - {id: main, harness: codex, label: Main, config_dir: '~/.codex-main'}\n");
    fs::create_dir(f.0.join(".codex-main")).unwrap();
    let probe = f.write(
        "bin/sh",
        r#"#!/bin/sh
case "$2" in
  *active_workers*)
    printf 'hostname\tfixture\nos\tLinux\narch\tx86_64\nram_total_bytes\t17179869184\nram_used_bytes\t8589934592\nfree_disk_bytes\t1073741824000\nswap_used_bytes\t0\nactive_workers\t0\n'
    ;;
  *) exec /bin/sh "$@" ;;
esac
"#,
    );
    fs::set_permissions(probe, fs::Permissions::from_mode(0o755)).unwrap();
    let stub = f.write("bin/quota-axi", "#!/bin/sh\nprintf '{\"providers\":[{\"provider\":\"codex\",\"state\":{\"status\":\"fresh\"},\"windows\":[{\"percentRemaining\":80}]}]}\\n'\n");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let selected = f.run(&[
        "route",
        "--config",
        "fleet.yaml",
        "--provider",
        "codex",
        "--json",
    ]);
    assert_eq!(selected["decision"], "selected");
    assert_eq!(selected["host"], "local");
    let spec = "# Inspect\n";
    f.write(
        "task.md",
        &format!(
            "---\nschema_version: 1\nenvelope_id: inspect\nrepo: .\nspec_sha256: {}\nacceptance_criteria: [Inspect]\nwrite_scope: []\npreservation_globs: []\npriority: P1\npattern: verbatim_handoff\norigin: cli\nharness: codex\n---\n{spec}",
            keel::dispatch::sha256(spec.as_bytes())
        ),
    );
    let dispatch = ["dispatch", "task.md", "--config", "fleet.yaml"];
    let preview = f.run(&dispatch);
    assert_eq!(preview["admission"]["host"], "local");
    assert_eq!(preview["dry_run"], true);
    f.write("bin/quota-axi", "#!/bin/sh\nprintf '{\"providers\":[{\"provider\":\"codex\",\"state\":{\"status\":\"fresh\",\"stale\":true},\"windows\":[{\"percentRemaining\":90}]}]}\\n'\n");
    let blocked = f.cmd(&[
        "route",
        "--config",
        "fleet.yaml",
        "--provider",
        "codex",
        "--json",
    ]);
    assert!(!blocked.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&blocked.stdout).unwrap()["decision"],
        "blocked"
    );
    let blocked = f.cmd(&dispatch);
    assert!(!blocked.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&blocked.stdout).unwrap()["decision"],
        "blocked"
    );
}

#[test]
fn loop_executes_verified_commit_and_blocks_locked_edit() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("repo")).unwrap();
    f.git("repo", &["init", "-q"]);
    f.git("repo", &["config", "user.name", "Fixture"]);
    f.git("repo", &["config", "user.email", "fixture@example.invalid"]);
    f.write("repo/README.md", "base\n");
    f.git("repo", &["add", "README.md"]);
    f.git("repo", &["commit", "-qm", "base"]);
    let repo = f.0.join("repo");
    let repo = repo.to_str().unwrap();
    f.run(&[
        "loop",
        "init",
        "sample",
        "--repo",
        repo,
        "--charter",
        "Finish",
        "--max-iterations",
        "2",
        "--locked-glob",
        "LOCKED.md",
        "--json",
    ]);
    f.run(&["loop", "feed", "sample", "--event-json", r#"{"kind":"quota_evaluated","claude_fresh_pct":80,"codex_fresh_pct":80,"claude_locked_or_stale":false,"codex_locked_or_stale":false}"#, "--json"]);
    f.run(&[
        "loop",
        "feed",
        "sample",
        "--event-json",
        r#"{"kind":"plan_ready","increment_id":"one","summary":"planned"}"#,
        "--json",
    ]);
    f.run(&["loop", "tick", "sample", "--apply", "--json"]);
    let tree = f.0.join(".keel/milestones/sample/worktree");
    let milestone_tree = f.0.join(".keel/milestones/sample/milestone-worktree");
    assert_eq!(
        f.git(
            "repo",
            &[
                "-C",
                milestone_tree.to_str().unwrap(),
                "branch",
                "--show-current"
            ]
        ),
        "keel/milestone/sample"
    );
    fs::write(tree.join("change.txt"), "safe\n").unwrap();
    let tree_arg = tree.to_str().unwrap();
    f.git("repo", &["-C", tree_arg, "add", "change.txt"]);
    f.git("repo", &["-C", tree_arg, "commit", "-qm", "safe"]);
    let good = f.git("repo", &["-C", tree_arg, "rev-parse", "HEAD"]);
    let event = json!({"kind":"builder_finished","commit_sha":good}).to_string();
    f.run(&["loop", "feed", "sample", "--event-json", &event, "--json"]);
    let checked = f.run(&["loop", "tick", "sample", "--apply", "--json"]);
    assert_eq!(
        checked["applied"]["state"]["phase"]["kind"],
        "cross_model_q_a"
    );
    assert!(
        f.0.join(".keel/milestones/sample/evidence/iter_1/gate.json")
            .exists()
    );
    f.run(&[
        "loop",
        "feed",
        "sample",
        "--event-json",
        r#"{"kind":"evaluator_verdict","verdict":"accept","summary":"Bearer synthetic-secret"}"#,
        "--json",
    ]);
    assert_eq!(f.git("repo", &["rev-parse", "keel/milestone/sample"]), good);
    assert!(f.0.join(".keel/evals/frozen-findings.jsonl").exists());
    assert!(
        !fs::read_to_string(f.0.join(".keel/evals/frozen-findings.jsonl"))
            .unwrap()
            .contains("synthetic-secret")
    );
    f.run(&[
        "loop",
        "feed",
        "sample",
        "--event-json",
        r#"{"kind":"plan_ready","increment_id":"two","summary":"planned"}"#,
        "--json",
    ]);
    fs::write(tree.join("LOCKED.md"), "tampered\n").unwrap();
    f.git("repo", &["-C", tree_arg, "add", "LOCKED.md"]);
    f.git("repo", &["-C", tree_arg, "commit", "-qm", "locked"]);
    let bad = f.git("repo", &["-C", tree_arg, "rev-parse", "HEAD"]);
    let event = json!({"kind":"builder_finished","commit_sha":bad}).to_string();
    f.run(&["loop", "feed", "sample", "--event-json", &event, "--json"]);
    let blocked = f.run(&["loop", "tick", "sample", "--apply", "--json"]);
    assert_eq!(
        blocked["applied"]["state"]["phase"]["kind"],
        "awaiting_human"
    );
    assert_eq!(f.git("repo", &["rev-parse", "keel/milestone/sample"]), good);
}

#[test]
fn configured_repo_gate_blocks_unverified_commit() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("repo")).unwrap();
    f.git("repo", &["init", "-q"]);
    f.git("repo", &["config", "user.name", "Fixture"]);
    f.git("repo", &["config", "user.email", "fixture@example.invalid"]);
    f.write("repo/base.txt", "base\n");
    f.git("repo", &["add", "base.txt"]);
    f.git("repo", &["commit", "-qm", "base"]);
    let base = f.git("repo", &["rev-parse", "HEAD"]);
    let repo = f.0.join("repo");
    f.run(&[
        "loop",
        "init",
        "sample",
        "--repo",
        repo.to_str().unwrap(),
        "--charter",
        "Finish",
        "--gate-command",
        "false",
        "--json",
    ]);
    f.run(&["loop", "feed", "sample", "--event-json", r#"{"kind":"quota_evaluated","claude_fresh_pct":80,"codex_fresh_pct":80,"claude_locked_or_stale":false,"codex_locked_or_stale":false}"#, "--json"]);
    f.run(&[
        "loop",
        "feed",
        "sample",
        "--event-json",
        r#"{"kind":"plan_ready","increment_id":"one","summary":"planned"}"#,
        "--json",
    ]);
    f.run(&["loop", "tick", "sample", "--apply", "--json"]);
    let tree = f.0.join(".keel/milestones/sample/worktree");
    let tree = tree.to_str().unwrap();
    f.write(".keel/milestones/sample/worktree/change.txt", "candidate\n");
    f.git("repo", &["-C", tree, "add", "change.txt"]);
    f.git("repo", &["-C", tree, "commit", "-qm", "candidate"]);
    let candidate = f.git("repo", &["-C", tree, "rev-parse", "HEAD"]);
    let event = json!({"kind":"builder_finished","commit_sha":candidate}).to_string();
    f.run(&["loop", "feed", "sample", "--event-json", &event, "--json"]);
    let blocked = f.run(&["loop", "tick", "sample", "--apply", "--json"]);
    assert_eq!(blocked["applied"]["state"]["phase"]["kind"], "repairing");
    assert_eq!(f.git("repo", &["rev-parse", "keel/milestone/sample"]), base);
    let gate: Value = serde_json::from_slice(
        &fs::read(f.0.join(".keel/milestones/sample/evidence/iter_1/gate.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(gate["gate_passed"], false);
}

#[test]
fn ratchet_orders_guards_and_eval_scores_offline() {
    let f = Fixture::new();
    fs::create_dir_all(f.0.join("workspace/project/.git")).unwrap();
    f.write("workspace/project/AGENTS.md", &"line\n".repeat(101));
    let lines = [
        json!({"repo":"project","guard_kind":"prose","summary":"too large","verified":false}),
        json!({"repo":"project","guard_kind":"conformance_test","summary":"test","verified":true}),
        json!({"repo":"project","guard_kind":"code_guard","summary":"guard","verified":false}),
        json!({"repo":"project","guard_kind":"lint_rule","summary":"lint","verified":true}),
    ];
    f.write(
        ".keel/evals/frozen-findings.jsonl",
        &format!(
            "{}\n",
            lines
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        ),
    );
    let report = f.run(&["backpass", "ratchet", "--json"]);
    let kinds: Vec<_> = report["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["code_guard", "lint_rule", "conformance_test"]);
    let eval = f.run(&["backpass", "eval", "--json"]);
    assert_eq!(eval["total_cases"], 4);
    assert_eq!(eval["verified_fixes"], 2);
    assert_eq!(eval["open_findings"], 2);
    assert_eq!(eval["pass_rate_pct"], 50.0);
}

#[test]
fn prose_respects_byte_cap_and_projects_report_features_map() {
    let f = Fixture::new();
    fs::create_dir_all(f.0.join("workspace/large/.git")).unwrap();
    fs::create_dir_all(f.0.join("workspace/small/.git")).unwrap();
    f.write("workspace/large/AGENTS.md", &"x".repeat(12_289));
    f.write("workspace/small/AGENTS.md", "Context hub: workshop\n");
    f.write("workspace/small/FEATURES.md", "# Features\n");
    f.write(
        ".keel/evals/frozen-findings.jsonl",
        &format!(
            "{}\n{}\n",
            json!({"repo":"large","guard_kind":"prose","summary":"oversized"}),
            json!({"repo":"small","guard_kind":"prose","summary":"allowed"})
        ),
    );
    let report = f.run(&["backpass", "ratchet", "--json"]);
    assert_eq!(report["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(report["proposals"][0]["project"], "small");
    let workspace = f.0.join("workspace");
    let projects = f.run(&[
        "projects",
        "--workspace",
        workspace.to_str().unwrap(),
        "--json",
    ]);
    let small = projects["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "small")
        .unwrap();
    assert_eq!(small["stage_0"]["has_features_map"], true);
}

#[test]
fn verify_deploy_requires_matching_real_body_and_safe_scheme() {
    let f = Fixture::new();
    f.write(".curlrc", "request = POST\n");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).unwrap();
            assert!(request.starts_with(b"GET "));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\nhello abc1234").unwrap();
        }
    });
    let url = format!("http://{address}/");
    let ok = f.run(&[
        "projects",
        "verify-deploy",
        "--url",
        &url,
        "--expect-text",
        "hello",
        "--expect-commit",
        "abc1234",
        "--json",
    ]);
    assert_eq!(ok["verified"], true);
    let wrong_commit = f.cmd(&[
        "projects",
        "verify-deploy",
        "--url",
        &url,
        "--expect-text",
        "hello",
        "--expect-commit",
        "deadbee",
        "--json",
    ]);
    assert!(!wrong_commit.status.success());
    let catchall = f.cmd(&[
        "projects",
        "verify-deploy",
        "--url",
        &url,
        "--expect-text",
        "missing",
        "--json",
    ]);
    assert!(!catchall.status.success());
    let unsafe_url = f.cmd(&[
        "projects",
        "verify-deploy",
        "--url",
        "file:///etc/passwd",
        "--expect-text",
        "root",
        "--json",
    ]);
    assert!(!unsafe_url.status.success());
    server.join().unwrap();
}

fn ui(f: &Fixture) -> (Child, SocketAddr) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args([
            "ui",
            "--config",
            "fleet.yaml",
            "--bind",
            "127.0.0.1:0",
            "--shutdown-on-eof",
        ])
        .current_dir(&f.0)
        .env("KEEL_TEST_HOME", &f.0)
        .env("HOME", &f.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address = line
        .trim()
        .strip_prefix("Listening on http://")
        .unwrap_or_else(|| {
            let mut error = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut error)
                .unwrap();
            panic!("UI startup: {error}")
        })
        .parse()
        .unwrap();
    (child, address)
}
fn request(address: SocketAddr, method: &str, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 0\r\n\r\n",
        address.port()
    )
    .unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    (
        head.split_whitespace().nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(body).unwrap_or(Value::Null),
    )
}

#[test]
fn loops_and_decisions_are_read_only_and_share_six_categories() {
    let f = Fixture::new();
    f.write("fleet.yaml", "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n");
    fs::create_dir(f.0.join("repo")).unwrap();
    f.git("repo", &["init", "-q"]);
    let repo = f.0.join("repo");
    f.run(&[
        "loop",
        "init",
        "sample",
        "--repo",
        repo.to_str().unwrap(),
        "--charter",
        "Finish",
        "--json",
    ]);
    f.run(&[
        "loop",
        "feed",
        "sample",
        "--event-json",
        r#"{"kind":"ambiguous_charter","reason":"Choose scope"}"#,
        "--json",
    ]);
    let (mut child, address) = ui(&f);
    let (status, loops) = request(address, "GET", "/api/loops");
    assert_eq!(status, 200);
    assert_eq!(loops["milestones"][0]["phase"]["kind"], "awaiting_human");
    assert_eq!(request(address, "POST", "/api/loops").0, 405);
    let (status, decisions) = request(address, "GET", "/api/decisions");
    assert_eq!(status, 200);
    assert!(
        decisions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["source"] == "keel_loop" && item["category"] == "product_ambiguity")
    );
    for category in [
        "credentials",
        "quota_spend",
        "merge_infra",
        "irreversible",
        "product_ambiguity",
        "circuit_breaker",
    ] {
        assert!(decisions["attention_budget"]["urgent_by_category"][category].is_number());
    }
    assert!(
        decisions["attention_budget"]["total_interruptions"]
            .as_u64()
            .unwrap()
            >= 1
    );
    drop(child.stdin.take());
    let _ = child.wait();
}
