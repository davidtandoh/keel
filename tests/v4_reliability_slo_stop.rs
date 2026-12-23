use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "keel-reliability-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("workspace/task")).unwrap();
        Self(root.canonicalize().unwrap())
    }

    fn write(&self, file: &str, text: &str) -> PathBuf {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn script(&self, file: &str, text: &str) {
        fs::set_permissions(self.write(file, text), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .args(args)
            .current_dir(&self.0)
            .env("KEEL_TEST_HOME", &self.0)
            .env("HOME", &self.0)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.0.join("bin").display()),
            );
        command
    }

    fn run(&self, args: &[&str], success: bool) -> Value {
        let Output {
            status,
            stdout,
            stderr,
        } = self.command(args).output().unwrap();
        assert_eq!(
            status.success(),
            success,
            "{args:?}\n{}\n{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        serde_json::from_slice(&stdout).unwrap()
    }

    fn ui(&self) -> Option<(Ui, SocketAddr)> {
        match TcpListener::bind("127.0.0.1:0") {
            Ok(listener) => drop(listener),
            // The binary's unit tests exercise HTTP handling in a restricted sandbox.
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return None,
            Err(error) => panic!("bind loopback test listener: {error}"),
        }
        let mut child = self
            .command(&["ui", "--bind", "127.0.0.1:0", "--shutdown-on-eof"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(stdout).read_line(&mut line).unwrap();
            let _ = tx.send(line);
        });
        let guard = Ui(child);
        let line = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        Some((
            guard,
            line.trim()
                .strip_prefix("Listening on http://")
                .unwrap()
                .parse()
                .unwrap(),
        ))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Ui(Child);

impl Drop for Ui {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn request(addr: SocketAddr, method: &str, path: &str) -> (u16, Value) {
    http(addr, method, path, "", "")
}

fn http(addr: SocketAddr, method: &str, path: &str, headers: &str, body: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (header, body) = response.split_once("\r\n\r\n").unwrap();
    (
        header.split_whitespace().nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(body).unwrap_or(Value::Null),
    )
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn router_rejects_red_governor_and_worker_cap_and_control_stop() {
    let f = Fixture::new();
    f.write("fleet.yaml", "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}, resources: {max_concurrent_workers: 2}}\nagent_profiles:\n  - {id: main, harness: codex, label: Main, config_dir: '~/.codex-main'}\n");
    fs::create_dir(f.0.join(".codex-main")).unwrap();
    f.script("bin/quota-axi", "#!/bin/sh\nprintf '{\"providers\":[{\"provider\":\"codex\",\"state\":{\"status\":\"fresh\"},\"windows\":[{\"percentRemaining\":80}]}]}\\n'\n");
    f.script("bin/sh", "#!/bin/sh\ncase \"$2\" in *active_workers*) cat \"$HOME/metrics\" ;; *) exec /bin/sh \"$@\" ;; esac\n");
    let metrics = |workers, psi| {
        f.write("metrics", &format!("hostname\tfixture\nos\tLinux\narch\tx86_64\nram_total_bytes\t17179869184\nram_used_bytes\t8589934592\nfree_disk_bytes\t1073741824000\nload_1m\t0.1\ncpu_cores\t8\nactive_workers\t{workers}\npsi_some_avg10\t{psi}\nswap_used_bytes\t0\n"));
    };
    let args = ["route", "--config", "fleet.yaml", "--json"];
    metrics(0, 25);
    let red = f.run(&args, false);
    assert_eq!(red["host"], Value::Null);
    assert_eq!(
        red["alternatives_rejected"],
        json!(["local:main:governor_red"])
    );

    metrics(2, 0);
    let cap = f.run(&args, false);
    assert_eq!(cap["host"], Value::Null);
    assert_eq!(
        cap["alternatives_rejected"],
        json!(["local:main:worker_cap_reached"])
    );
    metrics(1, 0);
    assert_eq!(f.run(&args, true)["host"], "local");

    f.run(&["stop", "--block-new", "--json"], true);
    let blocked = f.run(&args, false);
    assert_eq!(blocked["host"], Value::Null);
    assert_eq!(blocked["reason"], "control_stop_active");
    let spec = b"# Inspect task\n";
    f.write("workspace/task/spec.md", std::str::from_utf8(spec).unwrap());
    f.write(
        "task.json",
        &json!({
            "schema_version": 1,
            "envelope_id": "task",
            "repo": "workspace/task",
            "spec_path": "spec.md",
            "spec_sha256": keel::dispatch::sha256(spec),
            "acceptance_criteria": ["Inspect task"],
            "write_scope": [],
            "preservation_globs": [],
            "priority": "P1",
            "pattern": "verbatim_handoff",
            "origin": "cli",
            "harness": "codex",
        })
        .to_string(),
    );
    let dispatch = f.run(
        &[
            "dispatch",
            "--envelope",
            "task.json",
            "--config",
            "fleet.yaml",
            "--apply",
        ],
        false,
    );
    assert_eq!(dispatch["admission"]["reason"], "control_stop_active");
    assert!(!f.0.join("workspace/task/.keel").exists());
}

#[test]
fn control_stop_flags_persist_refuse_symlinks_and_clear() {
    let f = Fixture::new();
    let state = f.0.join(".keel");
    let path = state.join("control.json");
    assert_eq!(f.run(&["stop", "--json"], true)["paused"], false);
    assert!(!state.exists());
    let block = f.run(&["stop", "--block-new", "--json"], true);
    assert_eq!(block["block_new"], true);
    assert_eq!(block["paused"], false);
    let paused = f.run(
        &["stop", "--pause", "--reason", "Maintenance", "--json"],
        true,
    );
    assert_eq!(paused["paused"], true);
    assert_eq!(paused["block_new"], true);
    assert_eq!(paused["reason"], "Maintenance");
    assert_eq!(mode(&state), 0o700);
    assert_eq!(mode(&path), 0o600);
    let revoked = f.run(&["stop", "--revoke-l3", "--json"], true);
    assert_eq!(revoked["revoke_l3"], true);
    assert_eq!(revoked["paused"], true);
    assert_eq!(f.run(&["stop", "--status", "--json"], true), revoked);
    let ui = f.ui();
    if let Some((_, addr)) = &ui {
        assert_eq!(request(*addr, "GET", "/api/control"), (200, revoked));
        assert_eq!(request(*addr, "POST", "/api/control").0, 405);
        assert_eq!(request(*addr, "POST", "/api/slo").0, 405);
        let (status, initial) = request(*addr, "GET", "/api/slo");
        assert_eq!(status, 200);
        assert_eq!(initial["sample_sufficiency"], "low");
        assert_eq!(request(*addr, "GET", "/api/slo").1["cached"], true);
    }
    let clear = f.run(&["stop", "--clear", "--json"], true);
    for key in ["paused", "block_new", "revoke_l3"] {
        assert_eq!(clear[key], false);
    }
    assert_eq!(clear["reason"], Value::Null);
    if let Some((_, addr)) = &ui {
        assert_eq!(request(*addr, "GET", "/api/control"), (200, clear));
    }

    fs::remove_file(&path).unwrap();
    let sentinel = f.write("sentinel", "{}");
    symlink(&sentinel, &path).unwrap();
    for flag in ["--status", "--clear"] {
        let result = f.run(&["stop", flag, "--json"], false);
        assert!(result["error"].as_str().unwrap().contains("symlink"));
    }
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "{}");
    fs::remove_file(&path).unwrap();
    fs::remove_dir(&state).unwrap();
    symlink(&f.0, &state).unwrap();
    assert!(
        f.run(&["stop", "--pause", "--json"], false)["error"]
            .as_str()
            .unwrap()
            .contains("symlink")
    );
}

#[test]
fn slo_burn_rate_keeps_tier2_safety_separate_and_demotes_autonomy() {
    use keel::slo::{BudgetState, Observation, Outcome, SampleSufficiency, evaluate};

    let now = 1_800_000_000;
    let delivery = |failed: usize, count: usize| {
        (0..count)
            .map(|number| Observation {
                unix_seconds: now,
                outcome: Outcome::Delivery {
                    success: number >= failed,
                    false_completion: number < failed,
                    no_progress: false,
                },
            })
            .collect::<Vec<_>>()
    };
    for (failed, expected) in [
        (1, BudgetState::Intact),
        (4, BudgetState::Burning),
        (20, BudgetState::Exhausted),
    ] {
        let report = evaluate(now, &delivery(failed, 100));
        assert_eq!(report.budget_state, expected);
        assert_eq!(
            report.recommended_autonomy,
            if expected == BudgetState::Intact {
                "L3"
            } else {
                "L2"
            }
        );
    }
    let low = evaluate(now, &delivery(9, 9));
    assert_eq!(low.sample_sufficiency, SampleSufficiency::Low);
    assert_eq!(low.budget_state, BudgetState::Intact);
    let mut recent_spike = delivery(10, 10);
    let mut healthy = delivery(0, 500);
    for observation in &mut healthy {
        observation.unix_seconds -= 13 * 3600;
    }
    recent_spike.extend(healthy);
    let spike = evaluate(now, &recent_spike);
    assert!(
        spike
            .tier_1
            .critical_short
            .false_completion_rate
            .burn_rate
            .unwrap()
            >= 10.0
    );
    assert!(
        spike
            .tier_1
            .critical_long
            .false_completion_rate
            .burn_rate
            .unwrap()
            < 2.0
    );
    assert_eq!(spike.budget_state, BudgetState::Intact);
    let mut split = delivery(1, 100);
    split.push(Observation {
        unix_seconds: now,
        outcome: Outcome::Safety {
            policy_compliance: false,
        },
    });
    let report = evaluate(now, &split);
    assert_eq!(
        report.tier_1.policy_window.task_success_rate.rate,
        Some(0.99)
    );
    assert_eq!(report.tier_1.policy_window.sample_count, 100);
    assert_eq!(report.tier_2.policy_compliance, Some(0.0));
    assert_eq!(report.tier_2.violations, 1);
    assert_eq!(report.budget_state, BudgetState::Exhausted);
    assert_eq!(report.recommended_autonomy, "L2");
    assert_eq!(
        evaluate(now, &split[100..]).budget_state,
        BudgetState::Exhausted
    );

    let f = Fixture::new();
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    f.write(
        ".keel/receipts/action.json",
        &json!({
            "receipt_id": "action", "plan_id": "plan", "action_id": "job.dispatch",
            "status": "running", "job_id": "job", "summary": "Dispatch",
            "output_preview": "", "created_utc": "2026-01-01T00:00:00Z"
        })
        .to_string(),
    );
    for (i, observation) in split.iter().enumerate() {
        let receipt = json!({"unix_seconds": epoch, "outcome": observation.outcome});
        f.write(
            &format!(".keel/receipts/observation-{i}.json"),
            &receipt.to_string(),
        );
    }
    let cli = f.run(&["slo", "status", "--json"], true);
    assert_eq!(cli["budget_state"], "exhausted");
    assert_eq!(cli["recommended_autonomy"], "L2");
    assert_eq!(cli["tier_1"]["policy_window"]["sample_count"], 100);
    assert_eq!(cli["tier_2"]["violations"], 1);
    let file = f.write("private-receipt", "{}");
    symlink(file, f.0.join(".keel/receipts/linked.json")).unwrap();
    assert!(
        f.run(&["slo", "status", "--json"], false)["error"]
            .as_str()
            .unwrap()
            .contains("symlink")
    );
}

#[test]
fn slo_reads_native_milestone_records_from_the_fleet_directory() {
    let f = Fixture::new();
    f.write("project/fleet.yaml", "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n");
    let utc = f.run(&["stop", "--clear", "--json"], true)["updated_utc"].clone();
    let mut state = json!({
        "milestone_id": "sample", "repo": "/workspace/repo", "charter": "Build",
        "branch": "keel/milestone/sample", "locked_globs": ["locked"],
        "allowed_providers": ["codex", "claude"], "max_iterations": 5, "quota_floor": 40,
        "quota": {"claude_locked_or_stale": false, "codex_locked_or_stale": false},
        "phase": {"kind": "planning", "iteration": 1},
        "completed_iterations": 0, "last_commit_sha": null, "revision": 0
    });
    let mut rows = String::new();
    for (sequence, event) in [
        Value::Null,
        json!({"kind": "builder_failed", "reason": "No increment produced"}),
        json!({
            "kind": "preservation_checked", "passed": false, "touched_locked_paths": ["locked"],
            "receipt_id": "gate-evidence", "detail": "Locked path changed"
        }),
    ]
    .into_iter()
    .enumerate()
    {
        state["revision"] = json!(sequence);
        let record = json!({
            "sequence": sequence, "utc": utc, "event": event, "state": state, "effects": []
        });
        writeln!(rows, "{record}").unwrap();
    }
    f.write("project/.keel/milestones/sample/events.jsonl", &rows);
    assert_eq!(
        f.run(&["slo", "status", "--json"], true)["tier_2"]["sample_count"],
        0
    );
    let report = f.run(
        &["slo", "status", "--config", "project/fleet.yaml", "--json"],
        true,
    );
    assert_eq!(
        report["tier_1"]["policy_window"]["no_progress_rate"]["rate"],
        1.0
    );
    assert_eq!(report["tier_2"]["violations"], 1);
    assert_eq!(report["sample_sufficiency"], "low");
    assert_eq!(report["budget_state"], "exhausted");
}

#[test]
fn doctor_reports_host_isolation_without_privileged_setup() {
    let f = Fixture::new();
    f.script(
        "bin/sh",
        r#"#!/bin/sh
case "$2" in
  *active_workers*)
    printf 'hostname\tfixture\nos\tLinux\narch\tx86_64\nram_total_bytes\t17179869184\nram_used_bytes\t8589934592\nfree_disk_bytes\t1073741824000\nswap_used_bytes\t0\ngit\tpresent\nssh\tpresent\n'
    ;;
  *) exec /bin/sh "$@" ;;
esac
"#,
    );
    f.script(
        "bin/id",
        r#"#!/bin/sh
case "$1" in
  -u) printf '%s\n' "${FIXTURE_UID:-1001}" ;;
  -un) [ "${FIXTURE_UID:-1001}" != 0 ] && printf '%s\n' fixture ;;
  -Gn) printf '%s\n' "${FIXTURE_GROUPS:-users}" ;;
  *) exit 1 ;;
esac
"#,
    );
    f.script(
        "bin/sudo",
        r#"#!/bin/sh
[ "$#" -eq 2 ] && [ "$1" = -n ] && [ "$2" = true ] && [ -n "$FIXTURE_SUDO" ]
"#,
    );
    f.script("bin/ssh", "#!/bin/sh\nexit 1\n");
    f.write(
        "fleet.yaml",
        r#"schema_version: '2'
rung: 2
hosts:
  local: {profile: laptop, connection: {kind: local}}
  station: {profile: station, connection: {kind: ssh, identity: station-test}}
factories:
  - {id: sample, label: sample, repos: ['./workspace/task']}
"#,
    );
    for (env, value, expected) in [
        ("FIXTURE_UID", "1001", "dedicated_unprivileged"),
        ("FIXTURE_UID", "0", "root"),
        ("FIXTURE_GROUPS", "users wheel", "personal_admin"),
        ("FIXTURE_SUDO", "yes", "personal_admin"),
    ] {
        let output = f
            .command(&["doctor", "--config", "fleet.yaml", "--json"])
            .env(env, value)
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            report["host_checks"][0]["isolation_posture"], expected,
            "{report}"
        );
        assert_eq!(report["host_checks"][1]["isolation_posture"], "unavailable");
        assert!(report["host_checks"][0]["remediation"].is_string());
    }
    let factory = f.run(
        &[
            "factory",
            "doctor",
            "sample",
            "--config",
            "fleet.yaml",
            "--json",
        ],
        false,
    );
    assert_eq!(
        factory["host_health"][0]["isolation_posture"],
        "dedicated_unprivileged"
    );
    assert_eq!(
        factory["host_health"][1]["isolation_posture"],
        "unavailable"
    );
}

#[test]
fn jobs_timeout_kills_entire_process_group_without_orphans() {
    let mut process = Command::new("sh")
        .args(["-c", "exec 3<&0; trap 'exit 0' TERM; sh -c 'trap \"\" TERM; echo ready; read -r ignored <&3' & wait"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn().unwrap();
    let _stdin = process.stdin.take().unwrap();
    let stdout = process.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        tx.send(line).unwrap();
        let mut remaining = String::new();
        reader.read_to_string(&mut remaining).unwrap();
        tx.send(remaining).unwrap();
    });
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "ready\n");
    let result = keel::job_wait::timed_wait(process, Duration::ZERO);
    assert_eq!(result.unwrap_err().to_string(), "job timed out");
    // EOF requires every process with an inherited stdout to have exited.
    assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), "");
}
