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

fn run_git(cwd: &Path, args: &[&str]) {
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
}

fn init_repo(repo_dir: &Path) {
    fs::create_dir_all(repo_dir).unwrap();
    run_git(repo_dir, &["init", "-b", "main"]);
    run_git(repo_dir, &["config", "user.name", "Keel Test"]);
    run_git(repo_dir, &["config", "user.email", "keel-test@example.com"]);
    fs::write(repo_dir.join("README.md"), b"keel test repo\n").unwrap();
    run_git(repo_dir, &["add", "README.md"]);
    run_git(repo_dir, &["commit", "-m", "initial commit"]);
}

fn init_repo_and_worktree(repo_dir: &Path, wt_dir: &Path, branch: &str, dirty: bool) {
    init_repo(repo_dir);
    if let Some(parent) = wt_dir.parent() {
        fs::create_dir_all(parent).unwrap();
    }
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
    let scratch_file = fixture.write_bytes("pool/scratch-clone/data.bin", &vec![b'y'; 1024]);
    let clean_wt = fixture.home.join("pool/clean-wt");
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
        "--worktree-root",
        "~/pool",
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
    assert!(report["estimated_reclaimable_bytes"].as_u64().unwrap() >= 2048);
    assert!(report["audit_log_path"].is_null());
    assert_eq!(
        candidate(&report, scratch_file.parent().unwrap()).unwrap()["action"],
        "tier2_propose"
    );
    assert_eq!(
        bucket_paths(&report, "merged_clean"),
        [clean_wt.to_str().unwrap()]
    );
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
    let scratch = fixture.home.join("pool/old-clone");
    fixture.write_bytes("pool/old-clone/file", b"scratch");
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
            "--worktree-root",
            "~/pool",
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
            && c["action"] == "tier2_propose"
            && c["reclaimed"] == false));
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
        assert!(scratch.exists());
        assert_eq!(db.metadata().unwrap().len(), 1 << 30);
    }
}

#[test]
fn tier1_refuses_dirty_worktree_primary_checkout_active_lease_and_symlink() {
    let fixture = Fixture::new("refusals");
    let root_str = fixture.home.to_str().unwrap().to_owned();
    let state_str = fixture.state.to_str().unwrap().to_owned();

    // 1. Primary checkout (.git directory)
    let primary_file = fixture.write_bytes("pool/primary-checkout/src.rs", b"fn main() {}");
    fs::create_dir_all(fixture.home.join("pool/primary-checkout/.git")).unwrap();

    // 2. Dirty Git worktree
    let dirty_wt = fixture.home.join("pool/dirty-wt");
    init_repo_and_worktree(
        &fixture.root.join("origin-dirty"),
        &dirty_wt,
        "wt-dirty",
        true,
    );

    // 3. Active worktree lease protecting scratch dir
    let leased = fixture.home.join("pool/active-leased");
    let leased_file = fixture.write_bytes("pool/active-leased/work.txt", b"active task");
    let leases_dir = fixture.state.join("worktrees/.leases");
    fs::create_dir_all(&leases_dir).unwrap();
    fs::write(
        leases_dir.join("active-1.json"),
        serde_json::to_vec(&json!({ "path": leased })).unwrap(),
    )
    .unwrap();

    // 4. Outside file pointed to by symlinks (inside the pool and inside .npm/_cacache)
    let outside = fixture.root.join("outside-keep.txt");
    fs::write(&outside, b"do-not-delete").unwrap();
    fs::create_dir_all(fixture.home.join(".npm/_cacache")).unwrap();
    symlink(&outside, fixture.home.join("pool/symlink-wt")).unwrap();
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
        "--approve-merged-worktrees",
        "--approve-unmerged-worktrees",
        "--worktree-root",
        "~/pool",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = parsed.unwrap();
    // Only the cache is reclaimed: its internal symlink is unlinked, not followed.
    let reclaimed: Vec<&str> = report["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["reclaimed"] == true)
        .map(|c| c["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        reclaimed,
        [fixture.home.join(".npm/_cacache").to_str().unwrap()]
    );

    let reasons: Vec<&str> = report["refusals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["reason"].as_str().unwrap())
        .collect();
    for expected in ["git_status_uncertain", "active_lease", "symlink_target"] {
        assert!(
            reasons.contains(&expected),
            "missing {expected} in {reasons:?}"
        );
    }

    assert_eq!(
        bucket_paths(&report, "dirty_or_active"),
        [dirty_wt.to_str().unwrap()]
    );

    assert!(primary_file.exists());
    assert!(dirty_wt.join("dirty.txt").exists());
    assert!(leased_file.exists());
    assert_eq!(fs::read(&outside).unwrap(), b"do-not-delete");
    assert!(
        fixture
            .home
            .join("pool/symlink-wt")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!fixture.home.join(".npm/_cacache").exists());
    assert!(fixture.state.join("housekeep-audit.jsonl").is_file());
}

#[test]
fn tier1_apply_removes_only_the_cache_and_each_apply_appends_one_audit_line() {
    let fixture = Fixture::new("safe-apply");
    let cache_dir = fixture.home.join(".npm/_cacache");
    fixture.write_bytes(".npm/_cacache/item.bin", &[b'a'; 4096]);
    let scratch_dir = fixture.home.join("pool/old-scratch");
    fixture.write_bytes("pool/old-scratch/tmp.bin", &[b'b'; 2048]);
    let clean_wt = fixture.home.join("pool/clean-wt");
    init_repo_and_worktree(&fixture.root.join("origin"), &clean_wt, "wt-safe", false);

    let report = fixture.cleanup(&[&POOL_ROOT[..], &SAFE_APPLY].concat());
    assert_eq!(report["mode"], "apply");
    assert_eq!(report["tier"], "safe");
    assert_eq!(report["reclaimed_bytes"], 4096);
    assert!(!cache_dir.exists());
    assert!(scratch_dir.join("tmp.bin").exists() && clean_wt.exists());

    fixture.cleanup(&[&POOL_ROOT[..], &SAFE_APPLY, &["--approve-merged-worktrees"]].concat());
    assert!(!clean_wt.exists());
    assert!(scratch_dir.join("tmp.bin").exists());

    let audit_raw = fs::read_to_string(fixture.state.join("housekeep-audit.jsonl")).unwrap();
    let lines: Vec<Value> = audit_raw
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["tier"], "safe");
    assert_eq!(lines[0]["reclaimed_items"], json!([cache_dir]));
    assert_eq!(lines[1]["reclaimed_items"], json!([clean_wt]));
}

#[test]
fn tier2_findings_never_auto_executed_and_emit_hash_keyed_spec19_proposals() {
    let fixture = Fixture::new("tier2");
    let broken_wt = fixture.home.join("pool/broken-wt");
    fixture.write_bytes(
        "pool/broken-wt/.git",
        b"gitdir: /missing/worktrees/broken-wt\n",
    );
    fixture.write_bytes("pool/broken-wt/draft.txt", b"only copy");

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
        "--worktree-root",
        "~/pool",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = parsed.unwrap();
    assert!(broken_wt.join("draft.txt").exists());
    assert!(mlflow_db.is_file());
    assert_eq!(mlflow_db.metadata().unwrap().len(), 1024 * 1024 * 1024 + 1);

    let proposals = report["tier2_proposals"].as_array().unwrap();
    let categories: Vec<&str> = proposals
        .iter()
        .map(|p| p["category"].as_str().unwrap())
        .collect();
    assert!(categories.contains(&"uncertain_git_status"));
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
        fixture.write_bytes(&format!("pool/scratch-{s}/file.txt"), b"scratch");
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
        "--worktree-root",
        "~/pool",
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
                "--worktree-root",
                "~/pool",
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
    fixture.write_bytes(
        "workspace/fixture-private-secret-token-xyz123/.git",
        b"gitdir: /fixture-private-origin/worktrees/gone\n",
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
            .contains(&json!("uncertain_git_status"))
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
            .contains(&json!("git_status_uncertain"))
    );

    let gov_text = lines[2]["result"]["content"][0]["text"].as_str().unwrap();
    let gov: Value = serde_json::from_str(gov_text).unwrap();
    assert!(gov["soft_yellow_eligible"].is_boolean());
    assert!(gov["housekeeping_nudge_present"].is_boolean());
}

/// Exact `lstat` byte total of a tree, never following symlinks.
fn lstat_total(path: &Path) -> u64 {
    let meta = fs::symlink_metadata(path).unwrap();
    let mut total = if meta.is_dir() { 0 } else { meta.len() };
    if meta.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            total += lstat_total(&entry.unwrap().path());
        }
    }
    total
}

/// Backdate every entry in a tree (links included) to 2020-01-01.
fn backdate(path: &Path) {
    let status = Command::new("find")
        .arg(path)
        .args(["-exec", "touch", "-h", "-t", "202001010000", "{}", "+"])
        .status()
        .unwrap();
    assert!(status.success());
}

impl Fixture {
    fn cleanup(&self, extra: &[&str]) -> Value {
        let root = self.home.to_str().unwrap().to_owned();
        let state = self.state.to_str().unwrap().to_owned();
        let mut args = vec!["cleanup", "--root", &root, "--state-dir", &state, "--json"];
        args.extend_from_slice(extra);
        let (out, parsed) = self.run_keel(&args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        parsed.expect("valid cleanup JSON")
    }
}

fn candidate<'a>(report: &'a Value, path: &Path) -> Option<&'a Value> {
    report["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["path"] == path.to_str().unwrap())
}

#[test]
fn internal_symlinks_are_sized_with_lstat_and_unlinked_without_following() {
    let fixture = Fixture::new("symlink-safe");
    let cache = fixture.home.join(".cargo/registry/cache");
    fixture.write_bytes(".cargo/registry/cache/index/a.crate", &[b'c'; 3000]);
    let outside_dir = fixture.root.join("outside-dir");
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("keep.bin"), [b'k'; 9000]).unwrap();
    let outside_file = fixture.root.join("outside-file.txt");
    fs::write(&outside_file, b"keep me").unwrap();
    symlink(&outside_dir, cache.join("index/dir-link")).unwrap();
    symlink(&outside_file, cache.join("file-link")).unwrap();
    symlink("index/a.crate", cache.join("relative-link")).unwrap();
    symlink(fixture.root.join("missing"), cache.join("dangling-link")).unwrap();
    let exact = lstat_total(&cache);

    let preview = fixture.cleanup(&["--full"]);
    let row = candidate(&preview, &cache).expect("cache with symlinks is a candidate");
    assert_eq!(
        row["estimated_bytes"], exact,
        "lstat size excludes link targets"
    );
    assert_eq!(row["ecosystem"], "cargo");
    assert!(cache.join("file-link").symlink_metadata().is_ok());

    let applied = fixture.cleanup(&["--full", "--apply", "--tier", "safe"]);
    assert_eq!(candidate(&applied, &cache).unwrap()["reclaimed"], true);
    assert!(!cache.exists());
    assert_eq!(fs::read(&outside_file).unwrap(), b"keep me");
    assert_eq!(fs::read(outside_dir.join("keep.bin")).unwrap().len(), 9000);
}

#[test]
fn full_scan_never_truncates_while_bounded_budgets_report_truncation() {
    let fixture = Fixture::new("full-scan");
    for i in 0..300 {
        fixture.write_bytes(&format!(".cache/uv/wheels/w-{i:03}.whl"), b"wheel");
    }
    let uv = fixture.home.join(".cache/uv");
    let exact = lstat_total(&uv);

    let full = fixture.cleanup(&["--full"]);
    assert_eq!(full["truncated"], false);
    assert_eq!(full["coverage"], "complete");
    assert_eq!(full["scan"]["mode"], "full");
    assert!(full["scan"]["budget_ms"].is_null());
    assert_eq!(candidate(&full, &uv).unwrap()["estimated_bytes"], exact);

    let capped = fixture.cleanup(&["--max-entries", "40"]);
    assert_eq!(capped["truncated"], true);
    assert_eq!(capped["coverage"], "truncated");
    assert!(
        candidate(&capped, &uv).is_none(),
        "truncated caches are never clean"
    );

    let timed = fixture.cleanup(&["--budget-ms", "0"]);
    assert_eq!(timed["truncated"], true);
    assert_eq!(timed["coverage"], "timed_out");
    assert_eq!(timed["scan"]["budget_ms"], 0);

    let (human, _) = fixture.run_keel(&[
        "cleanup",
        "--root",
        fixture.home.to_str().unwrap(),
        "--state-dir",
        fixture.state.to_str().unwrap(),
        "--max-entries",
        "40",
    ]);
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(
        text.contains("truncated=true") && text.contains("--full"),
        "{text}"
    );
    let (conflict, _) = fixture.run_keel(&["cleanup", "--full", "--budget-ms", "10"]);
    assert!(!conflict.status.success());
    assert_eq!(uv.read_dir().unwrap().count(), 1);
}

#[test]
fn ecosystem_caches_are_detected_generically_and_isolated_from_host_env() {
    let fixture = Fixture::new("ecosystems");
    for (rel, ecosystem) in [
        (".npm/_cacache/x", "npm"),
        (".local/share/pnpm/store/v3/x", "pnpm"),
        ("Library/Caches/uv/x", "uv"),
        (".cache/pip/http/x", "pip"),
        (".cargo/git/db/x", "cargo"),
        (".gradle/caches/x", "gradle"),
        ("Library/Caches/Homebrew/x", "homebrew"),
        (".pub-cache/hosted/x", "pub"),
        (".cache/go-build/x", "go"),
    ] {
        fixture.write_bytes(rel, ecosystem.as_bytes());
    }
    fixture.write_bytes(".pub-cache/bin/tool", b"activated binary stays");
    let elsewhere = fixture.root.join("elsewhere-cargo");
    fs::create_dir_all(elsewhere.join("registry/cache")).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["cleanup", "--json", "--root"])
        .arg(&fixture.home)
        .arg("--state-dir")
        .arg(&fixture.state)
        .env("HOME", &fixture.home)
        .env("CARGO_HOME", &elsewhere)
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let mut ecosystems: Vec<&str> = report["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["category"] == "regenerable_caches")
        .map(|c| c["ecosystem"].as_str().unwrap())
        .collect();
    ecosystems.sort_unstable();
    assert_eq!(
        ecosystems,
        [
            "cargo", "go", "gradle", "homebrew", "npm", "pip", "pnpm", "pub", "uv"
        ]
    );
    assert!(
        !report.to_string().contains("elsewhere-cargo"),
        "isolated --root scans ignore CARGO_HOME"
    );
    assert!(!report.to_string().contains(".pub-cache/bin"));
}

#[test]
fn orphaned_keel_temp_entries_require_age_and_no_live_process() {
    let fixture = Fixture::new("orphan-temp");
    let tmp = fixture.root.join("tmp");
    let old = tmp.join("keel-old-run");
    let held = tmp.join("keel-held-run");
    let fresh = tmp.join("keel-fresh-run");
    let unrelated = tmp.join("other-old-run");
    for dir in [&old, &held, &unrelated] {
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/data.bin"), [b'o'; 512]).unwrap();
    }
    fs::write(tmp.join("keel-old-file.log"), b"log").unwrap();
    let outside = fixture.root.join("outside-target");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, tmp.join("keel-link")).unwrap();
    backdate(&tmp);
    fs::create_dir_all(&fresh).unwrap();
    let mut holder = Command::new("sleep")
        .arg("60")
        .current_dir(&held)
        .spawn()
        .unwrap();

    let tmp_arg = tmp.to_str().unwrap().to_owned();
    let preview = fixture.cleanup(&["--tmp-root", &tmp_arg]);
    let orphan_paths: Vec<&str> = preview["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["category"] == "orphan_temp")
        .map(|c| c["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        orphan_paths,
        [
            tmp.join("keel-old-file.log").to_str().unwrap(),
            old.to_str().unwrap()
        ]
    );
    assert_eq!(
        candidate(&preview, &old).unwrap()["estimated_bytes"],
        lstat_total(&old)
    );
    let refusals = preview["refusals"].as_array().unwrap();
    assert!(
        refusals
            .iter()
            .any(|r| r["path"] == held.to_str().unwrap() && r["reason"] == "active_process")
    );
    assert!(
        refusals
            .iter()
            .any(|r| r["path"] == tmp.join("keel-link").to_str().unwrap()
                && r["reason"] == "symlink_target")
    );

    fixture.cleanup(&["--tmp-root", &tmp_arg, "--apply", "--tier", "safe"]);
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert!(!old.exists() && !tmp.join("keel-old-file.log").exists());
    assert!(held.join("sub/data.bin").exists());
    assert!(fresh.exists() && unrelated.exists() && outside.exists());
}

#[test]
fn sizes_count_hardlinked_files_once_and_only_when_reclaimable() {
    let fixture = Fixture::new("hardlinks");
    fixture.write_bytes("workspace/app/Cargo.toml", b"");
    fixture.write_bytes("workspace/app/target/debug/deps/app-1", &[b'a'; 700]);
    fixture.write_bytes("store/shared.rlib", &[b's'; 5000]);
    let target = fixture.home.join("workspace/app/target");
    // Cargo links final artifacts out of deps/; package managers link from a store.
    fs::hard_link(target.join("debug/deps/app-1"), target.join("debug/app")).unwrap();
    fs::hard_link(
        fixture.home.join("store/shared.rlib"),
        target.join("debug/shared.rlib"),
    )
    .unwrap();
    let report = fixture.cleanup(&[]);
    assert_eq!(report["build_outputs"][0]["bytes"], 700);
}

#[test]
fn build_outputs_are_manifest_anchored_and_removed_only_with_approval() {
    let fixture = Fixture::new("build-outputs");
    let ws = "workspace";
    for (rel, bytes) in [
        ("rust-app/Cargo.toml", 10),
        ("rust-app/target/debug/app", 700),
        ("web/package.json", 10),
        ("web/node_modules/dep/package.json", 10),
        ("web/node_modules/dep/node_modules/inner/index.js", 300),
        ("web/.next/cache/page", 200),
        ("flutter/pubspec.yaml", 10),
        ("flutter/.dart_tool/state", 100),
        ("flutter/build/app.apk", 400),
        ("native/CMakeLists.txt", 10),
        ("native/build/obj.o", 100),
        ("py/pyproject.toml", 10),
        ("py/.venv/lib/site.py", 100),
        ("notes/target/keep.txt", 50),
        ("misc/node_modules/keep.js", 50),
        ("misc/build/keep.bin", 50),
    ] {
        fixture.write_bytes(&format!("{ws}/{rel}"), &vec![b'b'; bytes]);
    }
    let w = fixture.home.join(ws).canonicalize().unwrap();
    let expected = [
        ("flutter/.dart_tool", "pubspec.yaml"),
        ("flutter/build", "pubspec.yaml"),
        ("native/build", "CMakeLists.txt"),
        ("py/.venv", "pyproject.toml"),
        ("rust-app/target", "Cargo.toml"),
        ("web/.next", "package.json"),
        ("web/node_modules", "package.json"),
    ];
    let mut holder = Command::new("sleep")
        .arg("60")
        .current_dir(w.join("py"))
        .spawn()
        .unwrap();

    let preview = fixture.cleanup(&["--idle-days", "0"]);
    let outputs = preview["build_outputs"].as_array().unwrap();
    let found: Vec<(String, &str)> = outputs
        .iter()
        .map(|o| {
            let rel = Path::new(o["path"].as_str().unwrap())
                .strip_prefix(&w)
                .unwrap();
            (rel.display().to_string(), o["manifest"].as_str().unwrap())
        })
        .collect();
    let want: Vec<(String, &str)> = expected
        .iter()
        .map(|(p, m)| ((*p).to_owned(), *m))
        .collect();
    assert_eq!(
        found, want,
        "only manifest-anchored dirs, no nested node_modules"
    );
    let node = outputs
        .iter()
        .find(|o| o["path"] == w.join("web/node_modules").to_str().unwrap())
        .unwrap();
    assert_eq!(node["bytes"], lstat_total(&w.join("web/node_modules")));
    assert_eq!(node["project_root"], w.join("web").to_str().unwrap());
    assert!(node["age_s"].is_u64());
    let venv = outputs
        .iter()
        .find(|o| o["path"] == w.join("py/.venv").to_str().unwrap())
        .unwrap();
    assert_eq!(
        (venv["status"].as_str(), venv["tier"].as_str()),
        (Some("active"), Some("protected"))
    );
    assert_eq!(node["tier"], "tier1");
    assert!(
        preview["approval_reclaimable_bytes"].as_u64().unwrap() >= node["bytes"].as_u64().unwrap()
    );

    let recent = fixture.cleanup(&[]);
    assert!(
        recent["build_outputs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o["tier"] != "tier1")
    );

    fixture.cleanup(&["--idle-days", "0", "--apply", "--tier", "safe"]);
    assert!(
        w.join("rust-app/target").exists(),
        "Tier 1 apply alone keeps build outputs"
    );
    let (unapproved, _) = fixture.run_keel(&["cleanup", "--approve-build-outputs"]);
    assert!(
        !unapproved.status.success(),
        "approval flags require --apply"
    );

    let applied = fixture.cleanup(&[
        "--idle-days",
        "0",
        "--apply",
        "--tier",
        "safe",
        "--approve-build-outputs",
    ]);
    holder.kill().unwrap();
    holder.wait().unwrap();
    for (rel, _) in expected {
        assert_eq!(w.join(rel).exists(), rel == "py/.venv", "{rel}");
    }
    for keep in [
        "notes/target/keep.txt",
        "misc/node_modules/keep.js",
        "misc/build/keep.bin",
        "rust-app/Cargo.toml",
    ] {
        assert!(w.join(keep).exists(), "{keep}");
    }
    assert!(
        applied["build_outputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["removed"] == true)
    );
    let audit = fs::read_to_string(fixture.state.join("housekeep-audit.jsonl")).unwrap();
    let last: Value = serde_json::from_str(audit.lines().last().unwrap()).unwrap();
    let target = w.join("rust-app/target");
    assert!(
        last["reclaimed_items"]
            .as_array()
            .unwrap()
            .contains(&json!(target.to_str().unwrap())),
        "audit receipt lists removed build outputs"
    );
}

fn commit_file(dir: &Path, name: &str, body: &str) {
    fs::write(dir.join(name), body).unwrap();
    run_git(dir, &["add", name]);
    run_git(dir, &["commit", "-m", name]);
}

fn add_worktree(repo: &Path, path: &Path, branch: &str) {
    run_git(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            branch,
            path.to_str().unwrap(),
            "main",
        ],
    );
}

fn bucket_paths(report: &Value, bucket: &str) -> Vec<String> {
    let mut paths: Vec<String> = report["worktree_buckets"][bucket]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["path"].as_str().unwrap().to_owned())
        .collect();
    paths.sort();
    paths
}

#[test]
fn approved_worktrees_keep_ignored_files_and_unreferenced_heads() {
    let fixture = Fixture::new("ref-protection");
    let repo = fixture.root.join("repo");
    let ignored = fixture.home.join("pool/ignored");
    let detached = fixture.home.join("pool/detached");
    init_repo_and_worktree(&repo, &ignored, "ignored", false);
    fs::write(repo.join(".git/info/exclude"), "private\n").unwrap();
    fs::write(ignored.join("private"), "fixture").unwrap();
    run_git(
        &repo,
        &["worktree", "add", "--detach", detached.to_str().unwrap()],
    );
    commit_file(&detached, "only-copy", "keep");
    let report = fixture.cleanup(&[&POOL_ROOT[..], &APPROVE_ALL].concat());
    let kept = bucket_paths(&report, "dirty_or_active");
    assert_eq!(
        kept,
        [detached.to_str().unwrap(), ignored.to_str().unwrap()]
    );
    assert!(ignored.join("private").exists());
    assert!(detached.join("only-copy").exists());
}

#[test]
fn gradle_approval_removes_only_cache_outputs_in_selected_roots() {
    let fixture = Fixture::new("gradle-outputs");
    let scratch = fixture.home.join("scratch");
    let cache = fixture.write_bytes("scratch/task/custom/caches/modules-2/artifact", b"cache");
    let properties = fixture.write_bytes("scratch/task/custom/gradle.properties", b"keep");
    let unrelated = fixture.write_bytes("scratch/other/caches/data", b"keep");
    let project = fixture.write_bytes("workspace/app/.gradle/data", b"cache");
    let manifest = fixture.write_bytes("workspace/app/build.gradle", b"keep");
    fixture.cleanup(&[
        "--tmp-root",
        scratch.to_str().unwrap(),
        "--idle-days",
        "0",
        "--tier",
        "safe",
        "--apply",
        "--approve-build-outputs",
    ]);
    assert!(!cache.exists() && !project.exists());
    assert!(properties.exists() && unrelated.exists() && manifest.exists());
}

#[test]
fn live_worktrees_are_bucketed_by_merge_state_and_removed_only_when_approved() {
    let fixture = Fixture::new("worktree-buckets");
    let repo = fixture.home.join("workspace/app");
    init_repo(&repo);
    let wts = fixture.root.join("wts");
    fs::create_dir_all(&wts).unwrap();
    let wt = |name: &str| wts.join(name);

    add_worktree(&repo, &wt("merged"), "merged");
    commit_file(&wt("merged"), "merged.txt", "merged\n");
    run_git(&repo, &["merge", "--no-ff", "-m", "merge merged", "merged"]);

    add_worktree(&repo, &wt("squashed"), "squashed");
    commit_file(&wt("squashed"), "s1.txt", "one\n");
    commit_file(&wt("squashed"), "s2.txt", "two\n");
    run_git(&repo, &["merge", "--squash", "squashed"]);
    run_git(&repo, &["commit", "-m", "squash merge"]);
    commit_file(&repo, "later.txt", "base moved on\n");

    add_worktree(&repo, &wt("unmerged"), "unmerged");
    commit_file(&wt("unmerged"), "wip.txt", "wip\n");
    add_worktree(&repo, &wt("dirty"), "dirty");
    fs::write(wt("dirty").join("untracked.txt"), b"keep").unwrap();
    add_worktree(&repo, &wt("locked"), "locked");
    run_git(&repo, &["worktree", "lock", wt("locked").to_str().unwrap()]);
    add_worktree(&repo, &wt("gone"), "gone");
    fs::remove_dir_all(wt("gone")).unwrap();

    let s = |name: &str| wt(name).to_str().unwrap().to_owned();
    let preview = fixture.cleanup(&[]);
    assert_eq!(
        bucket_paths(&preview, "merged_clean"),
        [s("merged"), s("squashed")]
    );
    assert_eq!(bucket_paths(&preview, "unmerged_clean"), [s("unmerged")]);
    assert_eq!(
        bucket_paths(&preview, "dirty_or_active"),
        [s("dirty"), s("locked")]
    );
    assert_eq!(bucket_paths(&preview, "prunable"), [s("gone")]);
    let merged = &preview["worktree_buckets"]["merged_clean"];
    let by = |name: &str| {
        merged
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["path"] == s(name))
            .unwrap()["merged_by"]
            .clone()
    };
    assert_eq!(by("merged"), "ancestor");
    assert_eq!(by("squashed"), "squash");
    assert_eq!(merged[0]["base"], "main");
    assert!(merged[0]["bytes"].as_u64().unwrap() > 0);
    let dirty = &preview["worktree_buckets"]["dirty_or_active"];
    let reasons = dirty.to_string();
    assert!(
        reasons.contains("\"dirty\"") && reasons.contains("\"locked\""),
        "{reasons}"
    );
    assert!(
        preview["tier2_proposals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["category"] == "merged_worktrees")
    );

    let (inspect, plan) = fixture.run_keel(&["inspect", "--clean", "--json"]);
    assert!(
        inspect.status.success(),
        "{}",
        String::from_utf8_lossy(&inspect.stderr)
    );
    let skipped = plan.unwrap()["skipped"].clone();
    for (kind, name) in [
        ("merged_clean", "merged"),
        ("merged_clean", "squashed"),
        ("unmerged_clean", "unmerged"),
        ("dirty_or_active", "dirty"),
        ("dirty_or_active", "locked"),
        ("prunable_git_worktree", "gone"),
    ] {
        assert!(
            skipped
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["kind"] == kind && f["path"] == s(name)),
            "inspect --clean must report {name} as {kind}: {skipped}"
        );
    }
    assert!(!skipped.to_string().contains("protected_worktree"));

    let applied = fixture.cleanup(&["--apply", "--tier", "safe", "--approve-merged-worktrees"]);
    assert!(!wt("merged").exists() && !wt("squashed").exists());
    for keep in ["unmerged", "dirty", "locked"] {
        assert!(wt(keep).exists(), "{keep} must be preserved");
    }
    assert!(wt("dirty").join("untracked.txt").exists());
    assert!(applied["reclaimed_bytes"].as_u64().unwrap() > 0);

    fixture.cleanup(&["--apply", "--tier", "safe", "--approve-unmerged-worktrees"]);
    assert!(!wt("unmerged").exists());
    assert!(wt("dirty").exists() && wt("locked").exists());
}

#[test]
fn declared_caches_and_custom_rules_wait_for_approval() {
    let fixture = Fixture::new("declared");
    fixture.write_bytes(
        ".config/keel/workspace.toml",
        b"roots = ['~/checkouts']\n\
          [[caches]]\nname = 'example'\npath = '~/.example-cache'\n\
          [[caches]]\nname = 'checkout'\npath = '~/checkouts/app'\n\
          [[build_rules]]\nname = 'example'\ndirs = ['out']\nmanifests = ['example.toml']\n",
    );
    let cached = fixture.write_bytes(".example-cache/blob", &[b'x'; 512]);
    fixture.write_bytes("checkouts/app/.git/HEAD", b"");
    fixture.write_bytes("checkouts/app/example.toml", b"");
    let built = fixture.write_bytes("checkouts/app/out/bin", &[b'y'; 256]);
    let root = fixture.home.to_str().unwrap().to_owned();
    let base = ["cleanup", "--root", &root, "--idle-days", "0", "--json"];
    let run = |extra: &[&str]| -> Value {
        let (output, json) = fixture.run_keel(&[&base[..], extra].concat());
        assert!(output.status.success(), "{output:?}");
        json.unwrap()
    };

    let preview = run(&["--apply", "--tier", "safe"]);
    let declared = preview["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["ecosystem"] == "example")
        .unwrap();
    assert_eq!(declared["action"], "tier2_approve");
    assert_eq!(declared["reclaimed"], false);
    assert_eq!(preview["build_outputs"][0]["manifest"], "example.toml");
    assert!(preview["refusals"].as_array().unwrap().iter().any(|row| {
        row["reason"] == "protected_path" && row["path"].as_str().unwrap().ends_with("/app")
    }));
    assert!(cached.is_file() && built.is_file());

    run(&["--apply", "--tier", "safe", "--approve-declared-caches"]);
    assert!(!cached.exists());
    assert!(built.is_file());
    run(&["--apply", "--tier", "safe", "--approve-build-outputs"]);
    assert!(!built.exists());
    assert!(fixture.home.join("checkouts/app/.git").is_dir());
}

#[test]
fn settings_example_is_previewed_then_created_once() {
    let fixture = Fixture::new("settings");
    let path = fixture.home.join(".config/keel/workspace.toml");
    let root = fixture.home.to_str().unwrap().to_owned();
    let args = ["cleanup", "--init-settings", "--root", &root, "--json"];
    let (_, preview) = fixture.run_keel(&args);
    assert_eq!(preview.unwrap()["status"], "planned");
    assert!(!path.exists());
    let apply = [&args[..], &["--apply"]].concat();
    let (output, receipt) = fixture.run_keel(&apply);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(receipt.unwrap()["status"], "applied");
    assert!(path.is_file());
    assert!(!fixture.run_keel(&apply).0.status.success());
}

#[test]
fn relocated_state_still_honours_leases_in_the_default_directory() {
    let fixture = Fixture::new("relocated-state");
    let repo = fixture.home.join("workspace/repo");
    let leased = fixture.home.join("workspace/leased");
    init_repo_and_worktree(&repo, &leased, "leased", false);
    let report = fixture.cleanup(&[]);
    assert_eq!(
        bucket_paths(&report, "merged_clean"),
        [leased.to_str().unwrap()]
    );
    fixture.write_bytes(
        ".keel/worktrees/.leases/task.json",
        json!({ "path": leased }).to_string().as_bytes(),
    );
    let report = fixture.cleanup(&["--apply", "--tier", "safe", "--approve-merged-worktrees"]);
    assert!(leased.is_dir());
    assert_eq!(
        bucket_paths(&report, "dirty_or_active"),
        [leased.to_str().unwrap()]
    );
}

/// `~/` means the scanned home, so this names the fixture's own folder.
const POOL_ROOT: [&str; 2] = ["--worktree-root", "~/pool"];
const SAFE_APPLY: [&str; 3] = ["--apply", "--tier", "safe"];
const APPROVE_ALL: [&str; 5] = [
    "--apply",
    "--tier",
    "safe",
    "--approve-merged-worktrees",
    "--approve-unmerged-worktrees",
];

fn refused(report: &Value, path: &Path, reason: &str) -> bool {
    report["refusals"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["path"] == path.to_str().unwrap() && r["reason"] == reason)
}

/// One worktree of each kind below `dir`, all linked to `repo`.
fn worktree_set(repo: &Path, dir: &Path) {
    init_repo(repo);
    fs::create_dir_all(dir).unwrap();
    for name in ["merged", "unmerged", "dirty", "locked"] {
        add_worktree(repo, &dir.join(name), name);
    }
    commit_file(&dir.join("unmerged"), "wip.txt", "wip");
    fs::write(dir.join("dirty/draft.txt"), b"keep").unwrap();
    run_git(
        repo,
        &["worktree", "lock", dir.join("locked").to_str().unwrap()],
    );
}

fn existing(dir: &Path) -> Vec<&'static str> {
    ["merged", "unmerged", "dirty", "locked"]
        .into_iter()
        .filter(|name| dir.join(name).exists())
        .collect()
}

#[test]
fn every_location_needs_the_same_approval_for_the_same_worktree() {
    // The repository is inside or outside the workspace; the pool is plain,
    // hidden, nested, inside the repository, or outside the scanned home.
    for (index, (repo, dir, extra)) in [
        ("home/workspace/app", "home/pool", None),
        ("home/workspace/app", "home/.hidden-pool/slots", None),
        ("home/workspace/app", "home/workspace/app/.slots", None),
        ("home/workspace/app", "elsewhere/worktrees-dir", None),
        ("outside/app", "home/workspace/slots", None),
        (
            "outside/app",
            "home/.hidden-pool/slots",
            Some("~/.hidden-pool"),
        ),
        (
            "outside/app",
            "elsewhere/pool/slots",
            Some("elsewhere/pool"),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let fixture = Fixture::new(&format!("uniform-{index}"));
        let dir = fixture.root.join(dir);
        worktree_set(&fixture.root.join(repo), &dir);
        let extra = extra.map(|root| {
            if root.starts_with("~/") {
                root.to_owned()
            } else {
                fixture.root.join(root).to_str().unwrap().to_owned()
            }
        });
        let run = |flags: &[&str]| {
            let mut args = flags.to_vec();
            if let Some(root) = &extra {
                args.extend(["--worktree-root", root]);
            }
            fixture.cleanup(&args)
        };
        let path = |name: &str| dir.join(name).to_str().unwrap().to_owned();

        let report = run(&SAFE_APPLY);
        assert_eq!(bucket_paths(&report, "merged_clean"), [path("merged")]);
        assert_eq!(bucket_paths(&report, "unmerged_clean"), [path("unmerged")]);
        assert_eq!(
            bucket_paths(&report, "dirty_or_active"),
            [path("dirty"), path("locked")]
        );
        assert!(
            !report["candidates"]
                .to_string()
                .contains("tier1_safe_reclaim"),
            "case {index}"
        );
        assert_eq!(report["reclaimed_bytes"], 0);
        assert_eq!(existing(&dir), ["merged", "unmerged", "dirty", "locked"]);

        run(&[&SAFE_APPLY[..], &["--approve-merged-worktrees"]].concat());
        assert_eq!(existing(&dir), ["unmerged", "dirty", "locked"]);
        run(&[&SAFE_APPLY[..], &["--approve-unmerged-worktrees"]].concat());
        assert_eq!(existing(&dir), ["dirty", "locked"]);
        assert!(dir.join("dirty/draft.txt").exists());
    }
}

#[test]
fn configured_worktree_roots_widen_discovery_without_weakening_approval() {
    let fixture = Fixture::new("configured-roots");
    let pool = fixture.home.join("pool");
    worktree_set(&fixture.root.join("outside/app"), &pool);
    fixture.write_bytes("pool/plain/data.bin", b"not a checkout");
    let config = fixture.root.join("fleet.yaml");
    let write_config = |roots: Value| {
        let fleet = json!({
            "schema_version": "2",
            "rung": 1,
            "hosts": {"local": {"profile": "laptop", "connection": {"kind": "local"}}},
            "cleanup": {"worktree_roots": roots},
        });
        fs::write(&config, fleet.to_string()).unwrap();
    };
    let config_arg = ["--config", config.to_str().unwrap()];

    write_config(json!([]));
    let report = fixture.cleanup(&[&config_arg[..], &APPROVE_ALL].concat());
    assert_eq!(report["worktree_buckets"]["merged_clean"], json!([]));
    assert_eq!(existing(&pool).len(), 4, "undiscovered worktrees are kept");

    // A root missing on this host is skipped.
    write_config(json!(["~/pool", "~/missing"]));
    let report = fixture.cleanup(&[&config_arg[..], &SAFE_APPLY].concat());
    assert_eq!(report["scan"]["worktree_roots"], json!([pool]));
    assert_eq!(report["coverage"], "complete");
    assert_eq!(bucket_paths(&report, "merged_clean").len(), 1);
    assert_eq!(existing(&pool).len(), 4, "discovery is not approval");

    let (out, fleet) = fixture.run_keel(&[
        "cleanup",
        "--config",
        config_arg[1],
        "--host",
        "local",
        "--json",
    ]);
    assert!(out.status.success());
    let host = &fleet.unwrap()["hosts"][0]["report"];
    assert_eq!(bucket_paths(host, "unmerged_clean").len(), 1);
    let (_, plan) = fixture.run_keel(&["inspect", "--config", config_arg[1], "--clean", "--json"]);
    let skipped = plan.unwrap()["skipped"].to_string();
    assert!(skipped.contains("merged_clean"), "{skipped}");

    fixture.cleanup(&[&config_arg[..], &APPROVE_ALL].concat());
    assert_eq!(existing(&pool), ["dirty", "locked"]);
    assert!(pool.join("plain/data.bin").exists());

    for bad in ["../pool", "pool", "~/a/../pool", "/", ""] {
        let root = json!([bad]);
        write_config(root);
        let (out, _) = fixture.run_keel(&[
            "cleanup",
            "--root",
            fixture.home.to_str().unwrap(),
            "--config",
            config_arg[1],
            "--json",
        ]);
        if bad == "/" {
            let report: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert!(refused(&report, Path::new("/"), "unusable_worktree_root"));
            assert_eq!(report["scan"]["worktree_roots"], json!([]));
        } else {
            assert!(!out.status.success(), "{bad:?} must be rejected");
        }
    }
}

#[test]
fn symlinked_or_invalid_worktree_roots_are_refused() {
    let fixture = Fixture::new("root-links");
    let real = fixture.root.join("real");
    worktree_set(&fixture.root.join("outside/app"), &real.join("pool"));
    symlink(&real, fixture.home.join("link")).unwrap();
    fixture.write_bytes("file", b"");
    let (link, below) = (fixture.home.join("link"), fixture.home.join("link/pool"));
    let file = fixture.home.join("file");
    let mut args = APPROVE_ALL.to_vec();
    for path in [&link, &below, &file] {
        args.extend(["--worktree-root", path.to_str().unwrap()]);
    }
    let report = fixture.cleanup(&args);
    assert!(refused(&report, &link, "symlink_target"));
    assert!(refused(&report, &below, "symlink_target"));
    assert!(refused(&report, &file, "unusable_worktree_root"));
    assert_eq!(report["scan"]["worktree_roots"], json!([]));
    assert_eq!(existing(&real.join("pool")).len(), 4);
}

#[test]
fn container_with_nested_repositories_is_kept_and_its_slots_are_checked_one_by_one() {
    let fixture = Fixture::new("container");
    let pool = fixture.home.join("pool/project-a");
    let origin = fixture.root.join("origin");
    let (clean, dirty) = (pool.join("slot-a/checkout"), pool.join("slot-b"));
    init_repo_and_worktree(&origin, &clean, "slot-a", false);
    add_worktree(&origin, &dirty, "slot-b");
    fs::write(dirty.join("work.txt"), b"uncommitted").unwrap();
    let primary = pool.join("slot-c");
    init_repo(&primary);
    fs::write(pool.join("notes.txt"), b"plain file").unwrap();

    let report = fixture.cleanup(&[&POOL_ROOT[..], &SAFE_APPLY].concat());
    assert!(candidate(&report, &pool).is_none());
    assert!(refused(&report, &pool, "container_with_nested_repos"));
    assert_eq!(
        bucket_paths(&report, "merged_clean"),
        [clean.to_str().unwrap()]
    );
    assert_eq!(
        bucket_paths(&report, "dirty_or_active"),
        [dirty.to_str().unwrap()]
    );
    assert!(clean.exists());

    fixture.cleanup(&[&POOL_ROOT[..], &APPROVE_ALL].concat());
    assert!(!clean.exists());
    assert!(dirty.join("work.txt").exists());
    assert!(primary.join("README.md").exists());
    assert!(pool.join("notes.txt").exists());
}

#[test]
fn unrecognised_state_protects_the_container_and_its_clean_slots() {
    // The state file sits above the slot, beside it, in the named root itself,
    // or in a workspace root. Approval never overrides it.
    for (index, (slot, state, flags)) in [
        (
            "pool/a/slot-1/checkout",
            "pool/a/pool-state.json",
            &POOL_ROOT[..],
        ),
        ("pool/a/slot-1", "pool/a/locks/slot-1.lock", &POOL_ROOT),
        ("pool/slot-1", "pool/pool-state.json", &POOL_ROOT),
        ("pool/slot-1", "pool/.leases/slot-1.json", &POOL_ROOT),
        ("workspace/team/slot-1", "workspace/team/slot.lock", &[]),
        ("workspace/slot-1", "workspace/pool-state.json", &[]),
    ]
    .into_iter()
    .enumerate()
    {
        let fixture = Fixture::new(&format!("container-state-{index}"));
        let slot = fixture.home.join(slot);
        init_repo_and_worktree(&fixture.root.join("origin"), &slot, "slot", false);
        let state = fixture.write_bytes(state, b"{\"slot-1\":\"busy\"}");
        let args = [flags, &APPROVE_ALL].concat();
        let report = fixture.cleanup(&args);
        assert!(
            refused(&report, &slot, "container_not_understood"),
            "case {index}: {report}"
        );
        assert_eq!(
            bucket_paths(&report, "dirty_or_active"),
            [slot.to_str().unwrap()]
        );
        assert!(
            report["tier2_proposals"]
                .to_string()
                .contains("container_worktree")
        );
        assert!(slot.join("README.md").exists() && state.exists());

        fs::remove_file(&state).unwrap();
        if state.parent().unwrap().ends_with(".leases") {
            fs::remove_dir(state.parent().unwrap()).unwrap();
        }
        fixture.cleanup(&args);
        assert!(!slot.exists(), "case {index}: only the state protected it");
    }
}

#[test]
fn folders_without_git_are_proposed_for_review_and_never_removed() {
    let fixture = Fixture::new("scratch-review");
    let pool = fixture.home.join("pool");
    fixture.write_bytes("pool/plain/data.bin", b"scratch");
    fixture.write_bytes("pool/plain/Cargo.lock", b"");
    fixture.write_bytes("pool/state-only/slot.lock", b"");
    fs::create_dir_all(pool.join("busy")).unwrap();
    let mut holder = Command::new("sleep")
        .arg("60")
        .current_dir(pool.join("busy"))
        .spawn()
        .unwrap();
    let args = [&POOL_ROOT[..], &APPROVE_ALL].concat();
    let report = fixture.cleanup(&args);
    holder.kill().unwrap();
    holder.wait().unwrap();
    let plain = candidate(&report, &pool.join("plain")).unwrap();
    assert_eq!(plain["category"], "scratch_clones");
    assert_eq!(plain["action"], "tier2_propose");
    assert_eq!(plain["reclaimed"], false);
    for (name, reason) in [
        ("state-only", "container_with_state_files"),
        ("busy", "active_process"),
    ] {
        assert!(refused(&report, &pool.join(name), reason), "{name}");
        assert!(candidate(&report, &pool.join(name)).is_none());
    }

    fs::create_dir_all(pool.join("deep/one/two/three/.git")).unwrap();
    let report = fixture.cleanup(&[&args[..], &["--max-depth", "1"]].concat());
    assert!(refused(
        &report,
        &pool.join("deep"),
        "nested_scan_incomplete"
    ));
    for name in ["plain", "state-only", "busy", "deep"] {
        assert!(pool.join(name).exists(), "{name}");
    }
}

#[test]
fn unusual_git_pointers_never_lead_to_removal() {
    let fixture = Fixture::new("pointers");
    let pool = fixture.home.join("pool");
    let origin = fixture.root.join("origin");
    init_repo_and_worktree(&origin, &pool.join("moved"), "moved", false);
    // Moved without `git worktree repair`: Git still registers the old path.
    fs::rename(pool.join("moved"), pool.join("moved-away")).unwrap();
    run_git(
        &fixture.root,
        &[
            "init",
            "--separate-git-dir",
            fixture.root.join("separate").to_str().unwrap(),
            pool.join("standalone").to_str().unwrap(),
        ],
    );
    fixture.write_bytes("pool/garbage/.git", b"not a pointer");
    fixture.write_bytes("pool/empty-marker/.git", b"");
    fixture.write_bytes("pool/broken/.git", b"gitdir: /missing/worktrees/x\n");
    let report = fixture.cleanup(&[&POOL_ROOT[..], &APPROVE_ALL].concat());
    for name in ["moved-away", "garbage", "broken"] {
        assert!(
            refused(&report, &pool.join(name), "git_status_uncertain"),
            "{name}"
        );
    }
    assert!(!refused(
        &report,
        &pool.join("empty-marker"),
        "git_status_uncertain"
    ));
    let broken = candidate(&report, &pool.join("broken")).unwrap();
    assert_eq!(broken["action"], "tier2_propose");
    for name in [
        "moved-away",
        "garbage",
        "broken",
        "standalone",
        "empty-marker",
    ] {
        assert!(pool.join(name).exists(), "{name}");
    }
}

#[test]
fn worktrees_of_a_bare_repository_need_approval_too() {
    let fixture = Fixture::new("bare");
    let (seed, bare) = (fixture.root.join("seed"), fixture.root.join("app.git"));
    init_repo(&seed);
    run_git(
        &fixture.root,
        &[
            "clone",
            "--bare",
            seed.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let slot = fixture.home.join("workspace/slots/one");
    add_worktree(&bare, &slot, "one");
    fixture.cleanup(&SAFE_APPLY);
    assert!(slot.exists());
    fixture.cleanup(&APPROVE_ALL);
    assert!(!slot.exists());
}

#[test]
fn temp_entry_names_do_not_bypass_worktree_approval() {
    let fixture = Fixture::new("temp-worktree");
    let tmp = fixture.root.join("tmp");
    let (direct, holder) = (tmp.join("keel-review"), tmp.join("keel-run"));
    let nested = holder.join("checkout");
    let origin = fixture.root.join("origin");
    init_repo_and_worktree(&origin, &direct, "direct", false);
    fs::create_dir_all(&holder).unwrap();
    add_worktree(&origin, &nested, "nested");
    backdate(&tmp);
    let args = ["--tmp-root", tmp.to_str().unwrap()];
    let report = fixture.cleanup(&[&args[..], &APPROVE_ALL].concat());
    for path in [&direct, &holder] {
        assert!(refused(&report, path, "container_with_nested_repos"));
        assert!(candidate(&report, path).is_none());
    }
    assert!(direct.join("README.md").exists() && nested.join("README.md").exists());
}

const CARGO_TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55\n\
# This file is a cache directory tag created by cargo.\n";
const OTHER_TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55\n\
# This file is a cache directory tag created by another tool.\n";

fn output<'a>(report: &'a Value, path: &Path) -> Option<&'a Value> {
    report["build_outputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["path"] == path.to_str().unwrap())
}

#[test]
fn custom_cargo_targets_are_recognised_by_cargo_evidence() {
    let fixture = Fixture::new("cargo-tag");
    for (rel, bytes) in [
        ("jobs/out-a/CACHEDIR.TAG", CARGO_TAG),
        ("jobs/out-a/debug/app", b"binary"),
        ("jobs/out-b/CACHEDIR.TAG", OTHER_TAG),
        ("jobs/out-b/.rustc_info.json", b"{}"),
        ("jobs/.hidden-out/CACHEDIR.TAG", CARGO_TAG),
        ("jobs/.hidden-out/release/app", b"binary"),
        ("jobs/holds-repo/CACHEDIR.TAG", CARGO_TAG),
        ("jobs/holds-repo/debug/checkout/.git", b"gitdir: elsewhere"),
        ("jobs/recent/CACHEDIR.TAG", CARGO_TAG),
        ("jobs/recent/debug/app", b"binary"),
        ("busy/out/CACHEDIR.TAG", CARGO_TAG),
        ("busy/out/debug/app", b"binary"),
        ("out-top/CACHEDIR.TAG", CARGO_TAG),
        ("out-top/debug/app", b"binary"),
        // Not Cargo targets.
        ("jobs/lint-cache/CACHEDIR.TAG", OTHER_TAG),
        ("jobs/lint-cache/debug/data", b"keep"),
        ("jobs/tag-only/CACHEDIR.TAG", CARGO_TAG),
        ("jobs/no-signature/CACHEDIR.TAG", b"created by cargo"),
        ("jobs/no-signature/debug/data", b"keep"),
    ] {
        fixture.write_bytes(&format!("workspace/{rel}"), bytes);
    }
    let ws = fixture.home.join("workspace").canonicalize().unwrap();
    symlink(ws.join("jobs/out-a"), ws.join("jobs/linked")).unwrap();
    backdate(&ws);
    fs::write(ws.join("jobs/recent/debug/app"), b"rebuilt").unwrap();
    let mut holder = Command::new("sleep")
        .arg("60")
        .current_dir(ws.join("busy"))
        .spawn()
        .unwrap();

    let report = fixture.cleanup(&[]);
    for (rel, status, tier) in [
        ("jobs/out-a", "idle", "tier1"),
        ("jobs/out-b", "idle", "tier1"),
        ("jobs/.hidden-out", "idle", "tier1"),
        ("jobs/holds-repo", "idle", "protected"),
        ("jobs/recent", "recent", "tier2"),
        ("busy/out", "active", "protected"),
        // A process elsewhere in the workspace says nothing about this one.
        ("out-top", "idle", "tier1"),
    ] {
        let found = output(&report, &ws.join(rel)).unwrap_or_else(|| panic!("missing {rel}"));
        assert_eq!(found["manifest"], "CACHEDIR.TAG", "{rel}");
        assert_eq!(found["status"], status, "{rel}");
        assert_eq!(found["tier"], tier, "{rel}");
    }
    // Other tagged directories are only listed for review.
    for rel in ["jobs/lint-cache", "jobs/tag-only"] {
        let found = output(&report, &ws.join(rel)).unwrap_or_else(|| panic!("missing {rel}"));
        assert_eq!(found["tier"], "tier2", "{rel}");
    }
    assert_eq!(report["build_outputs"].as_array().unwrap().len(), 9);

    fixture.cleanup(&SAFE_APPLY);
    assert!(ws.join("jobs/out-a").exists(), "removal needs approval");
    let mut args = SAFE_APPLY.to_vec();
    args.push("--approve-build-outputs");
    let report = fixture.cleanup(&args);
    holder.kill().unwrap();
    holder.wait().unwrap();
    for rel in ["jobs/out-a", "jobs/out-b", "jobs/.hidden-out", "out-top"] {
        assert!(!ws.join(rel).exists(), "{rel}");
    }
    let nested = ws.join("jobs/holds-repo");
    assert!(refused(&report, &nested, "container_with_nested_repos"));
    for rel in [
        "jobs/holds-repo",
        "jobs/recent",
        "busy/out",
        "jobs/lint-cache",
        "jobs/tag-only",
    ] {
        assert!(ws.join(rel).exists(), "{rel}");
    }
}

#[test]
fn build_outputs_are_found_in_folders_without_git() {
    let fixture = Fixture::new("non-git-outputs");
    init_repo(&fixture.home.join("workspace/repo"));
    for rel in [
        "job-1/Cargo.toml",
        "job-1/target/debug/app",
        "job-2/copy/venv/pyvenv.cfg",
        "job-2/copy/.venv/pyvenv.cfg",
        "job-3/node_modules/.package-lock.json",
        "job-4/venv/module.py",
        "job-4/node_modules/keep.js",
    ] {
        fixture.write_bytes(&format!("workspace/scratch/{rel}"), b"x");
    }
    let scratch = fixture
        .home
        .join("workspace/scratch")
        .canonicalize()
        .unwrap();
    backdate(&scratch);
    let report = fixture.cleanup(&[]);
    let expected = [
        ("job-1/target", "Cargo.toml"),
        ("job-2/copy/.venv", "pyvenv.cfg"),
        ("job-2/copy/venv", "pyvenv.cfg"),
        ("job-3/node_modules", ".package-lock.json"),
    ];
    for (rel, manifest) in expected {
        let found = output(&report, &scratch.join(rel)).unwrap_or_else(|| panic!("missing {rel}"));
        assert_eq!(found["manifest"], manifest);
        assert_eq!(found["tier"], "tier1");
    }
    assert_eq!(
        report["build_outputs"].as_array().unwrap().len(),
        expected.len(),
        "a name without tool evidence is not a build output"
    );
}

#[test]
fn nested_repositories_protect_maven_custom_and_declared_directories() {
    let fixture = Fixture::new("nested-rules");
    // The second rule copies the name and shape of the built-in Gradle rule,
    // the only one whose tool may own checkouts.
    fixture.write_bytes(
        ".config/keel/workspace.toml",
        b"[[caches]]\nname = 'example'\npath = '~/.example-cache'\n\
          [[build_rules]]\nname = 'example'\ndirs = ['out']\nmanifests = ['example.toml']\n\
          [[build_rules]]\nname = 'gradle-home'\ndirs = ['caches']\nmarkers = ['modules-2']\n",
    );
    for rel in [
        "maven/pom.xml",
        "custom/example.toml",
        // A file is not the Gradle layout, so only the custom rule matches.
        "named/caches/modules-2",
    ] {
        fixture.write_bytes(&format!("workspace/{rel}"), b"");
    }
    let targets = [
        "workspace/maven/target",
        "workspace/custom/out",
        "workspace/named/caches",
        ".example-cache",
    ]
    .map(|rel| fixture.home.join(rel));
    let origin = fixture.root.join("origin");
    init_repo(&origin);
    for (index, target) in targets.iter().enumerate() {
        fs::create_dir_all(target.join("deep")).unwrap();
        fs::write(target.join("blob"), b"data").unwrap();
        add_worktree(&origin, &target.join("deep/slot"), &format!("slot-{index}"));
    }
    let args = [
        &SAFE_APPLY[..],
        &[
            "--idle-days",
            "0",
            "--approve-build-outputs",
            "--approve-declared-caches",
        ],
    ]
    .concat();
    let report = fixture.cleanup(&args);
    for target in &targets {
        assert!(
            refused(&report, target, "container_with_nested_repos"),
            "{}: {report}",
            target.display()
        );
        assert!(target.join("deep/slot/README.md").exists());
    }
    for target in &targets {
        let slot = target.join("deep/slot");
        run_git(&origin, &["worktree", "remove", slot.to_str().unwrap()]);
    }
    fixture.cleanup(&args);
    for target in &targets {
        assert!(
            !target.exists(),
            "only the worktree protected {}",
            target.display()
        );
    }
}
