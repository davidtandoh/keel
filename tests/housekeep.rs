use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "keel-housekeep-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(base.join("home")).unwrap();
        let root = base.canonicalize().unwrap();
        let home = root.join("home");
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();
        Self { root, home, state }
    }

    fn write_bytes(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = self.home.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, bytes).unwrap();
        path
    }

    fn run_keel(&self, args: &[&str]) -> (Output, Option<Value>) {
        let output = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .env("HOME", &self.home)
            .output()
            .unwrap();
        let json = serde_json::from_slice::<Value>(&output.stdout).ok();
        (output, json)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn init_repo_and_worktree(repo_dir: &Path, wt_dir: &Path, branch: &str, dirty: bool) {
    fs::create_dir_all(repo_dir).unwrap();
    if let Some(parent) = wt_dir.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let run_git = |cwd: &Path, args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(repo_dir, &["init", "-b", "main"]);
    run_git(repo_dir, &["config", "user.name", "Keel Test"]);
    run_git(repo_dir, &["config", "user.email", "keel-test@example.com"]);
    fs::write(repo_dir.join("README.md"), b"keel test repo\n").unwrap();
    run_git(repo_dir, &["add", "README.md"]);
    run_git(repo_dir, &["commit", "-m", "initial commit"]);
    let wt_str = wt_dir.to_str().unwrap().to_owned();
    run_git(
        repo_dir,
        &["worktree", "add", "-b", branch, &wt_str, "main"],
    );
    if dirty {
        fs::write(wt_dir.join("dirty.txt"), b"uncommitted work\n").unwrap();
    }
}

#[test]
fn tier0_default_dry_run_makes_zero_mutations_and_reports_candidates() {
    let fixture = Fixture::new("tier0");
    let cache_file = fixture.write_bytes(".npm/_cacache/cache.bin", &vec![b'x'; 2048]);
    let scratch_file = fixture.write_bytes(".treehouse/scratch-clone/data.bin", &vec![b'y'; 1024]);
    let clean_wt = fixture.home.join(".treehouse/clean-wt");
    init_repo_and_worktree(
        &fixture.root.join("origin-repo"),
        &clean_wt,
        "wt-clean",
        false,
    );

    let root_str = fixture.home.to_str().unwrap().to_owned();
    let state_str = fixture.state.to_str().unwrap().to_owned();
    let (out, parsed) = fixture.run_keel(&[
        "housekeep",
        "--root",
        &root_str,
        "--state-dir",
        &state_str,
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = parsed.expect("valid housekeep JSON");
    assert_eq!(report["mode"], "dry_run");
    assert_eq!(report["tier"], "observe");
    assert_eq!(report["coverage"], "complete");
    assert_eq!(report["reclaimed_bytes"], 0);
    assert!(report["estimated_reclaimable_bytes"].as_u64().unwrap() >= 3072);
    assert!(report["audit_log_path"].is_null());
    assert!(cache_file.exists());
    assert!(scratch_file.exists());
    assert!(clean_wt.exists());
    assert!(!fixture.state.join("housekeep-audit.jsonl").exists());
}

#[test]
fn tier0_entry_cap_and_deadline_report_truncated_or_timed_out_never_clean() {
    let fixture = Fixture::new("budget");
    for i in 0..20 {
        fixture.write_bytes(&format!(".npm/_cacache/item-{i:02}.bin"), b"payload");
    }
    let root_str = fixture.home.to_str().unwrap().to_owned();
    let state_str = fixture.state.to_str().unwrap().to_owned();

    let (trunc_out, trunc_json) = fixture.run_keel(&[
        "housekeep",
        "--root",
        &root_str,
        "--state-dir",
        &state_str,
        "--max-entries",
        "3",
        "--json",
    ]);
    assert!(trunc_out.status.success());
    let trunc_report = trunc_json.unwrap();
    assert_eq!(trunc_report["coverage"], "truncated");

    let (timeout_out, timeout_json) = fixture.run_keel(&[
        "housekeep",
        "--root",
        &root_str,
        "--state-dir",
        &state_str,
        "--deadline-ms",
        "0",
        "--json",
    ]);
    assert!(timeout_out.status.success());
    let timeout_report = timeout_json.unwrap();
    assert_eq!(timeout_report["coverage"], "timed_out");
    assert!(fixture.home.join(".npm/_cacache/item-00.bin").exists());
}

#[test]
fn oversized_cache_preserves_scratch_and_tracing_coverage() {
    let fixture = Fixture::new("fairness");
    let cache = fixture.home.join(".npm/_npx");
    for i in 0..256 {
        fixture.write_bytes(&format!(".npm/_npx/item-{i}"), b"cache");
    }
    let scratch = fixture.home.join(".treehouse/old-clone");
    fixture.write_bytes(".treehouse/old-clone/file", b"scratch");
    let db = fixture.home.join("mlflow.db");
    File::create(&db).unwrap().set_len(1 << 30).unwrap();

    for apply in [false, true] {
        let mut args = vec![
            "housekeep",
            "--root",
            fixture.home.to_str().unwrap(),
            "--state-dir",
            fixture.state.to_str().unwrap(),
            "--max-entries",
            "64",
            "--json",
        ];
        if apply {
            args.extend(["--apply", "--tier", "safe"]);
        }
        let (out, parsed) = fixture.run_keel(&args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report = parsed.unwrap();
        assert_eq!(report["coverage"], "truncated");
        let categories = report["categories"].as_array().unwrap();
        for (name, coverage, count) in [
            ("regenerable_caches", "truncated", 0),
            ("unowned_worktrees", "complete", 0),
            ("scratch_clones", "complete", 1),
            ("expired_leases", "complete", 0),
            ("tracing_stores", "complete", 1),
        ] {
            let summary = categories.iter().find(|c| c["category"] == name).unwrap();
            assert_eq!(summary["coverage"], coverage, "{name}");
            assert_eq!(summary["candidate_count"], count, "{name}");
        }
        let candidates = report["candidates"].as_array().unwrap();
        assert!(candidates.iter().any(|c| c["category"] == "scratch_clones"
            && c["path"] == scratch.to_str().unwrap()
            && c["action"] == "tier1_safe_reclaim"
            && c["reclaimed"] == apply));
        assert!(candidates.iter().any(|c| c["category"] == "tracing_stores"
            && c["path"] == db.to_str().unwrap()
            && c["action"] == "tier2_propose"));
        assert!(
            report["tier2_proposals"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["category"] == "stateful_db_compaction"
                    && p["automatic_execution_allowed"] == false)
        );
        if apply {
            assert!(
                report["refusals"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["path"] == cache.to_str().unwrap()
                        && r["reason"] == "budget_incomplete")
            );
        }
        assert_eq!(cache.read_dir().unwrap().count(), 256);
        assert_eq!(scratch.exists(), !apply);
        assert_eq!(db.metadata().unwrap().len(), 1 << 30);
    }
}

#[test]
fn tier1_refuses_dirty_worktree_primary_checkout_active_lease_and_symlink() {
    let fixture = Fixture::new("refusals");
    let root_str = fixture.home.to_str().unwrap().to_owned();
    let state_str = fixture.state.to_str().unwrap().to_owned();

    // 1. Primary checkout (.git directory)
    let primary_file = fixture.write_bytes(".treehouse/primary-checkout/src.rs", b"fn main() {}");
    fs::create_dir_all(fixture.home.join(".treehouse/primary-checkout/.git")).unwrap();

    // 2. Dirty Git worktree
    let dirty_wt = fixture.home.join(".treehouse/dirty-wt");
    init_repo_and_worktree(
        &fixture.root.join("origin-dirty"),
        &dirty_wt,
        "wt-dirty",
        true,
    );

    // 3. Active worktree lease protecting scratch dir
    let leased = fixture.home.join(".treehouse/active-leased");
    let leased_file = fixture.write_bytes(".treehouse/active-leased/work.txt", b"active task");
    let leases_dir = fixture.state.join("worktrees/.leases");
    fs::create_dir_all(&leases_dir).unwrap();
    fs::write(
        leases_dir.join("active-1.json"),
        serde_json::to_vec(&json!({ "path": leased })).unwrap(),
    )
    .unwrap();

    // 4. Outside file pointed to by symlinks (inside .treehouse and inside .npm/_cacache)
    let outside = fixture.root.join("outside-keep.txt");
    fs::write(&outside, b"do-not-delete").unwrap();
    fs::create_dir_all(fixture.home.join(".npm/_cacache")).unwrap();
    symlink(&outside, fixture.home.join(".treehouse/symlink-wt")).unwrap();
    symlink(&outside, fixture.home.join(".npm/_cacache/symlink-cache")).unwrap();

    // --apply without --tier safe must fail cleanly and mutate nothing
    let (bad_out, _) = fixture.run_keel(&[
        "housekeep",
        "--root",
        &root_str,
        "--state-dir",
        &state_str,
        "--apply",
        "--json",
    ]);
    assert!(!bad_out.status.success());

    // Apply --tier safe: all unsafe targets must be refused & preserved
    let (out, parsed) = fixture.run_keel(&[
        "housekeep",
        "--root",
        &root_str,
        "--state-dir",
        &state_str,
        "--apply",
        "--tier",
        "safe",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = parsed.unwrap();
    assert_eq!(report["reclaimed_bytes"], 0);

    let reasons: Vec<&str> = report["refusals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["reason"].as_str().unwrap())
        .collect();
    for expected in [
        "primary_checkout",
        "dirty_worktree",
        "active_lease",
        "symlink_target",
    ] {
        assert!(
            reasons.contains(&expected),
            "missing {expected} in {reasons:?}"
        );
    }

    assert!(primary_file.exists());
    assert!(dirty_wt.join("dirty.txt").exists());
    assert!(leased_file.exists());
    assert_eq!(fs::read(&outside).unwrap(), b"do-not-delete");
    assert!(
        fixture
            .home
            .join(".treehouse/symlink-wt")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        fixture
            .home
            .join(".npm/_cacache/symlink-cache")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(fixture.state.join("housekeep-audit.jsonl").is_file());
}

#[test]
fn tier1_safe_reclaim_removes_allowlisted_cache_and_clean_worktree_and_appends_jsonl_audit() {
    let fixture = Fixture::new("safe-apply");
    let cache_dir = fixture.home.join(".npm/_cacache");
    fixture.write_bytes(".npm/_cacache/item.bin", &vec![b'a'; 4096]);
    let scratch_dir = fixture.home.join(".treehouse/old-scratch");
    fixture.write_bytes(".treehouse/old-scratch/tmp.bin", &vec![b'b'; 2048]);
    let clean_wt = fixture.home.join(".treehouse/clean-wt");
    init_repo_and_worktree(
        &fixture.root.join("origin-safe"),
        &clean_wt,
        "wt-safe",
        false,
    );

    let root_str = fixture.home.to_str().unwrap().to_owned();
    let state_str = fixture.state.to_str().unwrap().to_owned();
    let (out, parsed) = fixture.run_keel(&[
        "housekeep",
        "--root",
        &root_str,
        "--state-dir",
        &state_str,
        "--apply",
        "--tier",
        "safe",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = parsed.unwrap();
    assert_eq!(report["mode"], "apply");
    assert_eq!(report["tier"], "safe");
    assert!(report["reclaimed_bytes"].as_u64().unwrap() >= 6144);
    assert!(!cache_dir.exists());
    assert!(!scratch_dir.exists());
    assert!(!clean_wt.exists());

    let audit_raw = fs::read_to_string(fixture.state.join("housekeep-audit.jsonl")).unwrap();
    let lines: Vec<Value> = audit_raw
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["tier"], "safe");
    assert!(lines[0]["reclaimed_bytes"].as_u64().unwrap() >= 6144);
    assert!(lines[0]["reclaimed_items"].as_array().unwrap().len() >= 3);
}

#[test]
fn tier2_findings_never_auto_executed_and_emit_hash_keyed_spec19_proposals() {
    let fixture = Fixture::new("tier2");
    let dirty_wt = fixture.home.join(".treehouse/dirty-wt");
    init_repo_and_worktree(&fixture.root.join("origin-t2"), &dirty_wt, "wt-t2", true);

    let mlflow_db = fixture
        .home
        .join(".agents/state/observation/serve/mlflow.db");
    fs::create_dir_all(mlflow_db.parent().unwrap()).unwrap();
    let f = File::create(&mlflow_db).unwrap();
    f.set_len(1024 * 1024 * 1024 + 1).unwrap();
    drop(f);

    let root_str = fixture.home.to_str().unwrap().to_owned();
    let state_str = fixture.state.to_str().unwrap().to_owned();
    let (out, parsed) = fixture.run_keel(&[
        "housekeep",
        "--root",
        &root_str,
        "--state-dir",
        &state_str,
        "--apply",
        "--tier",
        "safe",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = parsed.unwrap();
    assert!(dirty_wt.join("dirty.txt").exists());
    assert!(mlflow_db.is_file());
    assert_eq!(mlflow_db.metadata().unwrap().len(), 1024 * 1024 * 1024 + 1);

    let proposals = report["tier2_proposals"].as_array().unwrap();
    let categories: Vec<&str> = proposals
        .iter()
        .map(|p| p["category"].as_str().unwrap())
        .collect();
    assert!(categories.contains(&"dirty_worktree"));
    assert!(categories.contains(&"stateful_db_compaction"));
    for p in proposals {
        let id = p["proposal_id"].as_str().unwrap();
        let prior = p["prior_state_sha256"].as_str().unwrap();
        assert_eq!(id.len(), 64);
        assert_eq!(prior.len(), 64);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(prior.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(p["requires_owner_approval"], true);
        assert_eq!(p["automatic_execution_allowed"], false);
    }
}

#[test]
fn housekeep_stays_within_2s_wall_time_and_32_mib_rss_budget() {
    let fixture = Fixture::new("perf");
    for d in 0..10 {
        for f in 0..10 {
            fixture.write_bytes(
                &format!(".npm/_cacache/bucket-{d:02}/obj-{f:02}.bin"),
                b"budget-test",
            );
        }
    }
    for s in 0..5 {
        fixture.write_bytes(&format!(".treehouse/scratch-{s}/file.txt"), b"scratch");
    }

    let root_str = fixture.home.to_str().unwrap().to_owned();
    let state_str = fixture.state.to_str().unwrap().to_owned();
    let started = Instant::now();
    let (out, parsed) = fixture.run_keel(&[
        "housekeep",
        "--root",
        &root_str,
        "--state-dir",
        &state_str,
        "--json",
    ]);
    let wall = started.elapsed();
    assert!(out.status.success());
    let report = parsed.unwrap();
    assert!(
        wall <= Duration::from_secs(2),
        "wall time exceeded 2s budget: {wall:?}"
    );
    assert!(report["elapsed_ms"].as_u64().unwrap() <= 2000);

    // Measure peak RSS via /usr/bin/time if available on the host OS.
    if Path::new("/usr/bin/time").is_file() {
        let flag = if cfg!(target_os = "macos") {
            "-l"
        } else {
            "-v"
        };
        let timed = Command::new("/usr/bin/time")
            .args([
                flag,
                env!("CARGO_BIN_EXE_keel"),
                "housekeep",
                "--root",
                &root_str,
                "--state-dir",
                &state_str,
                "--json",
            ])
            .env("HOME", &fixture.home)
            .output()
            .unwrap();
        assert!(timed.status.success());
        let stats = String::from_utf8_lossy(&timed.stderr);
        if cfg!(target_os = "macos") {
            if let Some(bytes) = stats.lines().find_map(|line| {
                line.contains("maximum resident set size")
                    .then(|| line.split_whitespace().next()?.parse::<u64>().ok())
                    .flatten()
            }) {
                assert!(bytes <= 32 * 1024 * 1024, "peak RSS {bytes} exceeds 32 MiB");
            }
        } else if let Some(kib) = stats.lines().find_map(|line| {
            line.contains("Maximum resident set size")
                .then(|| line.split(':').nth(1)?.trim().parse::<u64>().ok())
                .flatten()
        }) {
            assert!(kib <= 32 * 1024, "peak RSS {kib} KiB exceeds 32 MiB");
        }
    }
}

#[test]
fn mcp_keel_housekeep_and_governor_enforce_cr002_allowlist_redaction() {
    let fixture = Fixture::new("mcp-cr002");
    let dirty_wt = fixture
        .home
        .join(".treehouse/fixture-private-dirty-secret-token-xyz123");
    init_repo_and_worktree(
        &fixture.root.join("fixture-private-origin"),
        &dirty_wt,
        "wt-private",
        true,
    );
    let mlflow_db = fixture.home.join("mlflow.db");
    let f = File::create(&mlflow_db).unwrap();
    f.set_len(1024 * 1024 * 1024 + 1).unwrap();
    drop(f);

    let mut child = Command::new(env!("CARGO_BIN_EXE_keel"))
        .arg("mcp")
        .env("HOME", &fixture.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for msg in [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"keel_housekeep","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"keel_governor_status","arguments":{}}}),
        ] {
            writeln!(stdin, "{msg}").unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    for sensitive in [
        "fixture-private-",
        "secret-token-xyz123",
        fixture.root.to_str().unwrap(),
        "proposal_id",
        "prior_state_sha256",
        "audit_log_path",
    ] {
        assert!(
            !stdout.contains(sensitive),
            "MCP stdout leaked {sensitive}: {stdout}"
        );
        assert!(
            !stderr.contains(sensitive),
            "MCP stderr leaked {sensitive}: {stderr}"
        );
    }

    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);

    let hk_text = lines[1]["result"]["content"][0]["text"].as_str().unwrap();
    let hk: Value = serde_json::from_str(hk_text).unwrap();
    assert_eq!(hk["mode"], "dry_run");
    assert_eq!(hk["tier"], "observe");
    assert!(hk["tier2_proposal_count"].as_u64().unwrap() >= 2);
    assert!(
        hk["tier2_categories"]
            .as_array()
            .unwrap()
            .contains(&json!("dirty_worktree"))
    );
    assert!(
        hk["tier2_categories"]
            .as_array()
            .unwrap()
            .contains(&json!("stateful_db_compaction"))
    );
    assert!(
        hk["refusal_reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("dirty_worktree"))
    );

    let gov_text = lines[2]["result"]["content"][0]["text"].as_str().unwrap();
    let gov: Value = serde_json::from_str(gov_text).unwrap();
    assert!(gov["soft_yellow_eligible"].is_boolean());
    assert!(gov["housekeeping_nudge_present"].is_boolean());
}
