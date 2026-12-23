//! Stage 1 (task curation/checking) and Stage 2 (paired execution) runner for Spec 55.
//!
//! Safety invariants:
//! - Stage 1 makes zero model calls and checks tasks in isolated sealed checkouts.
//! - Stage 2 enforces sealed checkouts, `current_setup_env`, credential-free verifier env,
//!   hidden-check restoration after agent exit, `verifier_changed` detection, structural
//!   `rate_limit_event` parsing, cost-cap grading, deadlines, and process-group tracking.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::benchmark::curate::{
    self, CandidateSource, CandidateTask, FilterOutcome, SealedCheck, TestKind,
};
use crate::benchmark::fingerprint;
use crate::benchmark::harness::{
    HarnessKind, ParsedStream, build_argv, current_setup_env, parse_stream, safe_cargo_cache_dir,
};
use crate::benchmark::verdict::{Profile, ProfileLimits, VerdictOutput, evaluate};
use crate::dispatch::sha256;
use crate::job_wait::terminate_group;
use crate::local_file::{read_text, reject_secrets};
use crate::managed_fs;

pub const CHECK_WALL_CAP_SECONDS: u64 = 120;
pub const CHECK_RUN_CAP_SECONDS: u64 = 12;
pub const MAX_CHECK_CANDIDATES: usize = 12;
pub const MAX_CHECKED_TASKS: usize = 5;
pub const SLOW_RUST_STREAK: usize = 2;
pub const HISTORY_SCAN_DEPTH: usize = 200;
const MAX_CANDIDATE_LIST_BYTES: usize = 2 * 1024 * 1024;
const MAX_DIFF_BYTES: usize = 512 * 1024;
const MAX_PARENT_CORPUS_BYTES: usize = 512 * 1024;
const MAX_FILE_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_PROMPT_CHARS: usize = 4000;
const MAX_SUITE_BYTES: usize = 256 * 1024;
const GIT_TIMEOUT_SECONDS: u64 = 45;
const POLL_INTERVAL: Duration = Duration::from_millis(50);

const SCRATCH_CLEANER: &str = include_str!("../experiment_scratch.py");
const UNLINK_FILE_PY: &str = r#"import os, stat, sys
p = sys.argv[1]
try:
    st = os.lstat(p)
except FileNotFoundError:
    sys.exit(0)
if not stat.S_ISREG(st.st_mode):
    sys.exit(2)
os.unlink(p)
"#;

const EXCLUDED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    ".git",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    "venv",
];

const TEST_RUNNER_CONFIG_NAMES: &[&str] = &[
    "pytest.ini",
    "pyproject.toml",
    "setup.cfg",
    "tox.ini",
    "conftest.py",
    "package.json",
    "tsconfig.json",
    "tsconfig.base.json",
    "Cargo.toml",
    "Cargo.lock",
    "go.mod",
    "go.sum",
];

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct PrepareConfig {
    pub state_dir: PathBuf,
    pub home_dir: PathBuf,
    pub workspace_roots: Vec<PathBuf>,
    pub explicit_repos: Vec<PathBuf>,
    pub model: String,
    pub baseline: String,
    pub harness: HarnessKind,
    pub baseline_harness: HarnessKind,
    pub profile: Profile,
    pub suite_id: Option<String>,
    pub history_depth: usize,
    pub check_wall_cap: Duration,
    pub check_run_cap: Duration,
    pub max_check_candidates: usize,
    pub cargo_home: Option<PathBuf>,
    pub source_env: BTreeMap<String, String>,
}

impl PrepareConfig {
    pub fn for_model(
        state_dir: PathBuf,
        home_dir: PathBuf,
        workspace_roots: Vec<PathBuf>,
        model: String,
        baseline: String,
        harness: HarnessKind,
        profile: Profile,
    ) -> Self {
        Self {
            state_dir,
            home_dir,
            workspace_roots,
            explicit_repos: Vec::new(),
            model,
            baseline,
            harness,
            baseline_harness: harness,
            profile,
            suite_id: None,
            history_depth: HISTORY_SCAN_DEPTH,
            check_wall_cap: Duration::from_secs(CHECK_WALL_CAP_SECONDS),
            check_run_cap: Duration::from_secs(CHECK_RUN_CAP_SECONDS),
            max_check_candidates: MAX_CHECK_CANDIDATES,
            cargo_home: None,
            source_env: std::env::vars().collect(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PreparedTask {
    pub id: String,
    pub sha256: String,
    pub repo_name: String,
    pub repo_path: PathBuf,
    pub orig_commit: String,
    pub parent_commit: String,
    pub title: String,
    pub prompt: String,
    pub source: CandidateSource,
    pub test_kind: TestKind,
    pub test_paths: Vec<String>,
    pub verifier: Vec<String>,
    pub check_elapsed_ms: [u64; 2],
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RejectionRecord {
    pub task_id: String,
    pub repo_name: String,
    pub orig_commit: String,
    pub reason: String,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PreparedSuite {
    pub version: u8,
    pub suite_id: String,
    pub profile: Profile,
    pub plan_sha256: String,
    pub created_utc: String,
    pub baseline: String,
    pub challenger: String,
    pub baseline_harness: HarnessKind,
    pub challenger_harness: HarnessKind,
    pub comparison: String,
    pub concurrency: u8,
    pub pairs_per_task: u8,
    pub setup_sha256: String,
    pub limits: ProfileLimitsSerialized,
    pub tasks: Vec<PreparedTask>,
    pub rejected: Vec<RejectionRecord>,
    pub candidate_listing_ms: u64,
    pub checking_elapsed_ms: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ProfileLimitsSerialized {
    pub max_tasks: usize,
    pub pairs_per_task: u8,
    pub max_files: usize,
    pub min_non_test_lines: usize,
    pub max_non_test_lines: usize,
    pub agent_timeout_seconds: u64,
    pub verifier_timeout_seconds: u64,
    pub cost_cap_microdollars: u64,
    pub run_ceiling_microdollars: u64,
    pub deadline_seconds: u64,
    pub can_propose: bool,
}

impl From<ProfileLimits> for ProfileLimitsSerialized {
    fn from(l: ProfileLimits) -> Self {
        Self {
            max_tasks: l.max_tasks,
            pairs_per_task: l.pairs_per_task,
            max_files: l.max_files,
            min_non_test_lines: l.min_non_test_lines,
            max_non_test_lines: l.max_non_test_lines,
            agent_timeout_seconds: l.agent_timeout_seconds,
            verifier_timeout_seconds: l.verifier_timeout_seconds,
            cost_cap_microdollars: l.cost_cap_microdollars,
            run_ceiling_microdollars: l.run_ceiling_microdollars,
            deadline_seconds: l.deadline_seconds,
            can_propose: l.can_propose,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CellState {
    Waiting,
    Working,
    Passed,
    Failed,
    CostLimit,
    TimedOut,
    Error,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ProgressTaskRow {
    pub id: String,
    pub title: String,
    pub repo: String,
    pub pair: u8,
    pub baseline: CellState,
    pub challenger: CellState,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ProgressSnapshot {
    pub version: u8,
    pub run_id: String,
    pub suite_id: String,
    pub status: String,
    pub elapsed_ms: u64,
    pub deadline_seconds: u64,
    pub completed_attempts: usize,
    pub total_attempts: usize,
    pub spent_microdollars: u64,
    pub ceiling_microdollars: u64,
    pub stopped_reason: Option<String>,
    pub rows: Vec<ProgressTaskRow>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AttemptRecord {
    pub task_id: String,
    pub repo_name: String,
    pub pair: u8,
    pub side: String,
    pub requested_model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_model: Option<String>,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub graded: bool,
    pub cell: CellState,
    pub agent_elapsed_ms: u64,
    pub verifier_elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_microdollars: Option<u64>,
    pub charged_microdollars: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
    pub refused_commands: u32,
    pub sealed_ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_reset_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limit_type: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RunSummary {
    pub baseline_passed: usize,
    pub challenger_passed: usize,
    pub valid_pairs: usize,
    pub informative_tasks: usize,
    pub tasks_won: usize,
    pub tasks_lost: usize,
    pub tasks_improved: usize,
    pub tasks_regressed: usize,
    pub pairs_won: usize,
    pub pairs_lost: usize,
    pub timeouts: usize,
    pub cost_cap_stops: usize,
    pub refused_commands: u32,
    pub spent_microdollars: u64,
    pub ceiling_microdollars: u64,
    pub elapsed_ms: u64,
    pub deadline_seconds: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct CompletedRun {
    pub version: u8,
    pub provenance: String,
    pub run_id: String,
    pub suite_id: String,
    pub plan_sha256: String,
    pub profile: Profile,
    pub baseline: String,
    pub challenger: String,
    pub baseline_harness: HarnessKind,
    pub challenger_harness: HarnessKind,
    pub comparison: String,
    pub setup_changed: bool,
    pub identity_mismatch: bool,
    pub stopped_reason: Option<String>,
    pub quota_reset_at: Option<String>,
    pub rate_limit_type: Option<String>,
    pub finished_utc: String,
    pub verdict: VerdictOutput,
    pub summary: RunSummary,
    pub attempts: Vec<AttemptRecord>,
    pub rows: Vec<ProgressTaskRow>,
}

pub type ProgressCallback<'a> = &'a (dyn Fn(&ProgressSnapshot) + Sync);
pub type ActiveGroupsCallback<'a> = &'a (dyn Fn(&[u32]) + Sync);
pub type ReadinessCallback<'a> = &'a (dyn Fn() -> Result<bool> + Sync);
type PairAttemptMap<'a> =
    BTreeMap<(&'a str, u8), (Option<&'a AttemptRecord>, Option<&'a AttemptRecord>)>;

pub struct RunConfig<'a> {
    pub state_dir: PathBuf,
    pub suite: PreparedSuite,
    pub run_id: Option<String>,
    pub harness_bin: Option<PathBuf>,
    pub baseline_harness_bin: Option<PathBuf>,
    pub challenger_harness_bin: Option<PathBuf>,
    pub source_env: BTreeMap<String, String>,
    pub cargo_home: Option<PathBuf>,
    pub cancel: Option<&'a AtomicBool>,
    pub on_progress: Option<ProgressCallback<'a>>,
    pub on_active_groups: Option<ActiveGroupsCallback<'a>>,
    pub readiness_check: Option<ReadinessCallback<'a>>,
}

struct CommandOutcome {
    exit_code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    timed_out: bool,
    cancelled: bool,
    elapsed_ms: u64,
}

struct ScratchDir {
    root: PathBuf,
    task: String,
}

impl ScratchDir {
    fn new(state_dir: &Path, prefix: &str) -> Result<Self> {
        let root = managed_fs::absolute(&state_dir.join("benchmark-tmp"))?;
        managed_fs::create_private_directory(&root)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let safe_prefix: String = prefix
            .bytes()
            .filter(u8::is_ascii_alphanumeric)
            .take(16)
            .map(char::from)
            .collect();
        let task = format!("{safe_prefix}-{}-{nanos}-{seq}", std::process::id());
        let dir = root.join(&task);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .with_context(|| format!("create scratch dir {}", dir.display()))?;
        Ok(Self { root, task })
    }

    fn dir(&self) -> PathBuf {
        self.root.join(&self.task)
    }

    fn clean(&self) {
        let _ = Command::new("/usr/bin/python3")
            .env_clear()
            .args(["-IBS", "-c", SCRATCH_CLEANER])
            .arg(&self.root)
            .arg(&self.task)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        self.clean();
    }
}

fn unlink_regular_file(path: &Path) -> Result<()> {
    let status = Command::new("/usr/bin/python3")
        .env_clear()
        .args(["-IBS", "-c", UNLINK_FILE_PY])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("run unlink helper")?;
    ensure!(status.success(), "failed to remove {}", path.display());
    Ok(())
}

fn unix_now_id(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
    let digest = sha256(format!("{prefix}-{}-{nanos}-{seq}", std::process::id()).as_bytes());
    format!("{prefix}-{}", &digest[..12])
}

fn utc_now_string() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // Use existing crate::utc helper when available via chrono-free formatting.
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let h = rem / 3_600;
    let m = (rem % 3_600) / 60;
    let s = rem % 60;
    let (y, mo, d) = civil_from_days(days as i64);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    // Howard Hinnant's civil-from-days algorithm (UTC, zero deps).
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

fn read_bounded(mut stream: impl Read, limit: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() < limit {
                    let take = n.min(limit - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    buf
}

const PARENT_WATCHDOG_PY: &str = r#"import os, select, signal, sys
pgid = int(sys.argv[1])
if sys.stdin.buffer.read(2) == b"ok":
    raise SystemExit(0)
try:
    os.killpg(pgid, signal.SIGTERM)
except ProcessLookupError:
    raise SystemExit(0)
select.select([], [], [], 0.5)
try:
    os.killpg(pgid, signal.SIGKILL)
except ProcessLookupError:
    pass
"#;

fn spawn_parent_watchdog(pgid: u32) -> Option<(std::process::Child, std::process::ChildStdin)> {
    let mut wd = Command::new("python3")
        .args(["-IBS", "-c", PARENT_WATCHDOG_PY, &pgid.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let stdin = wd.stdin.take()?;
    Some((wd, stdin))
}

fn disarm_parent_watchdog(wd: Option<(std::process::Child, std::process::ChildStdin)>) {
    if let Some((mut child, mut stdin)) = wd {
        let _ = stdin.write_all(b"ok");
        drop(stdin);
        let _ = child.wait();
    }
}

fn run_command_bounded(
    command: &mut Command,
    timeout: Duration,
    output_limit: usize,
    cancel: Option<&AtomicBool>,
    on_pgid_start: Option<&(dyn Fn(u32) + Sync)>,
    on_pgid_end: Option<&(dyn Fn(u32) + Sync)>,
) -> Result<CommandOutcome> {
    let started = Instant::now();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = command.spawn().context("spawn subprocess")?;
    let pgid = child.id();
    let watchdog = on_pgid_start.and_then(|_| spawn_parent_watchdog(pgid));
    if let Some(cb) = on_pgid_start {
        cb(pgid);
    }

    let stdout_handle = child
        .stdout
        .take()
        .map(|s| std::thread::spawn(move || read_bounded(s, output_limit)));
    let stderr_handle = child
        .stderr
        .take()
        .map(|s| std::thread::spawn(move || read_bounded(s, output_limit)));

    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });

    let deadline = started + timeout;
    let mut timed_out = false;
    let mut cancelled = false;
    let exit_code = loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            cancelled = true;
            let _ = terminate_group(pgid, |grace| {
                let _ = rx.recv_timeout(grace);
            });
            break None;
        }
        let now = Instant::now();
        if now >= deadline {
            timed_out = true;
            let _ = terminate_group(pgid, |grace| {
                let _ = rx.recv_timeout(grace);
            });
            break None;
        }
        let wait = (deadline - now).min(POLL_INTERVAL);
        match rx.recv_timeout(wait) {
            Ok(Ok(status)) => break status.code(),
            Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
        }
    };

    disarm_parent_watchdog(watchdog);
    if let Some(cb) = on_pgid_end {
        cb(pgid);
    }

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    Ok(CommandOutcome {
        exit_code,
        stdout,
        stderr,
        timed_out,
        cancelled,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn git_cmd(repo: &Path, args: &[&str], timeout: Duration, limit: usize) -> Result<CommandOutcome> {
    let mut cmd = Command::new("git");
    cmd.arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("core.untrackedCache=false")
        .arg("-C")
        .arg(repo)
        .args(args);
    run_command_bounded(&mut cmd, timeout, limit, None, None, None)
}

fn is_safe_rel_path(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') || raw.starts_with('/') {
        return false;
    }
    Path::new(raw).components().all(|c| {
        !matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

fn is_test_path(raw: &str) -> bool {
    let p = raw.replace('\\', "/");
    (p.starts_with("tests/") || p.contains("/tests/")) && (p.ends_with(".rs") || p.ends_with(".py"))
        || p.ends_with(".py") && p.rsplit('/').next().is_some_and(|n| n.starts_with("test_"))
        || p.ends_with("_test.go")
        || p.ends_with(".test.ts")
        || p.ends_with(".test.tsx")
        || p.ends_with(".spec.ts")
        || p.ends_with(".spec.tsx")
        || p.ends_with(".test.js")
        || p.ends_with(".spec.js")
}

fn is_yaml_path(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.ends_with(".yml") || lower.ends_with(".yaml")
}

fn is_test_runner_config(raw: &str) -> bool {
    let name = raw.rsplit('/').next().unwrap_or(raw);
    if TEST_RUNNER_CONFIG_NAMES.contains(&name) {
        return true;
    }
    let is_cfg = name.starts_with("vitest.config.") || name.starts_with("jest.config.");
    is_cfg
        && [".ts", ".js", ".mjs", ".cjs", ".mts", ".cts"]
            .iter()
            .any(|ext| name.ends_with(ext))
}

fn is_excluded_path(raw: &str) -> bool {
    raw.split('/').any(|part| EXCLUDED_DIRS.contains(&part))
}

/// Compute a metadata-only digest of the user's harness setup without reading secrets.
pub fn compute_setup_sha256(harness: HarnessKind, source_env: &BTreeMap<String, String>) -> String {
    let mut entries = Vec::new();
    let home = source_env.get("HOME").map(PathBuf::from);
    let config_dir = source_env
        .get(harness.config_dir_env())
        .map(PathBuf::from)
        .or_else(|| {
            home.as_ref().map(|h| match harness {
                HarnessKind::Claude => h.join(".claude"),
                HarnessKind::Codex => h.join(".codex"),
            })
        });
    if let Some(dir) = config_dir {
        for name in ["CLAUDE.md", "AGENTS.md", "settings.json", "config.toml"] {
            let p = dir.join(name);
            if let Ok(meta) = fs::symlink_metadata(&p)
                && meta.is_file()
            {
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                entries.push(format!("{name}:{}:{modified}", meta.len()));
            }
        }
        let skills_dir = dir.join("skills");
        if let Ok(read) = fs::read_dir(&skills_dir) {
            let mut skill_names: Vec<String> = read
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            skill_names.sort();
            skill_names.truncate(128);
            entries.push(format!("skills:{}", skill_names.join(",")));
        }
    }
    sha256(format!("{}:{}", harness.as_str(), entries.join("|")).as_bytes())
}

fn init_sealed_checkout(
    dst: &Path,
    src_repo: &Path,
    parent_commit: &str,
    orig_commit: &str,
) -> Result<SealedCheck> {
    let mut init_cmd = Command::new("git");
    init_cmd.args(["init", "-q"]).arg(dst);
    let init = run_command_bounded(
        &mut init_cmd,
        Duration::from_secs(15),
        MAX_OUTPUT_BYTES,
        None,
        None,
        None,
    )?;
    ensure!(
        init.exit_code == Some(0),
        "git init failed for sealed checkout"
    );

    let src_str = src_repo.to_string_lossy().into_owned();
    let fetch = git_cmd(
        dst,
        &["fetch", "-q", "--depth", "1", &src_str, parent_commit],
        Duration::from_secs(GIT_TIMEOUT_SECONDS),
        MAX_OUTPUT_BYTES,
    )?;
    ensure!(
        fetch.exit_code == Some(0),
        "git fetch --depth 1 failed for sealed checkout"
    );

    let checkout = git_cmd(
        dst,
        &["checkout", "-q", "--detach", "FETCH_HEAD"],
        Duration::from_secs(GIT_TIMEOUT_SECONDS),
        MAX_OUTPUT_BYTES,
    )?;
    ensure!(
        checkout.exit_code == Some(0),
        "git checkout FETCH_HEAD failed"
    );

    let fetch_head = dst.join(".git").join("FETCH_HEAD");
    if fetch_head.exists() {
        unlink_regular_file(&fetch_head)?;
    }

    let orig_check = git_cmd(
        dst,
        &["cat-file", "-e", orig_commit],
        Duration::from_secs(10),
        4096,
    )?;
    let log_out = git_cmd(
        dst,
        &["log", "--all", "--format=%H"],
        Duration::from_secs(10),
        16 * 1024,
    )?;
    let log_lines: Vec<&str> = std::str::from_utf8(&log_out.stdout)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .collect();
    let remotes_out = git_cmd(dst, &["remote"], Duration::from_secs(10), 4096)?;
    let remotes = std::str::from_utf8(&remotes_out.stdout)
        .unwrap_or_default()
        .trim();

    let canonical_src = src_repo.canonicalize().ok();
    let mut meta_leak = false;
    for name in ["config", "packed-refs", "description"] {
        let mf = dst.join(".git").join(name);
        if let Ok(bytes) = fs::read(&mf) {
            let text = String::from_utf8_lossy(&bytes);
            if text.contains(&src_str)
                || canonical_src
                    .as_ref()
                    .is_some_and(|c| text.contains(c.to_string_lossy().as_ref()))
            {
                meta_leak = true;
            }
        }
    }

    Ok(SealedCheck {
        fetch_head_deleted: !fetch_head.exists(),
        original_commit_absent: orig_check.exit_code != Some(0),
        log_only_parent: log_lines == [parent_commit],
        no_remote: remotes.is_empty(),
        no_source_path_in_git_meta: !meta_leak,
    })
}

fn write_files_from_commit(
    checkout_dir: &Path,
    src_repo: &Path,
    commit: &str,
    paths: &[String],
) -> Result<()> {
    for rel in paths {
        if !is_safe_rel_path(rel) {
            continue;
        }
        let spec = format!("{commit}:{rel}");
        let res = git_cmd(
            src_repo,
            &["show", &spec],
            Duration::from_secs(15),
            MAX_FILE_BYTES,
        )?;
        if res.exit_code != Some(0) {
            continue;
        }
        let target = checkout_dir.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&target)
            .with_context(|| format!("write file {}", target.display()))?;
        f.write_all(&res.stdout)?;
    }
    Ok(())
}

fn build_verifier_env(scratch_home: &Path, cargo_home: Option<&Path>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    env.insert("PATH".into(), path);
    env.insert("HOME".into(), scratch_home.to_string_lossy().into_owned());
    env.insert("TMPDIR".into(), scratch_home.to_string_lossy().into_owned());
    env.insert("LC_ALL".into(), "C".into());
    env.insert("PYTHONDONTWRITEBYTECODE".into(), "1".into());
    if let Some(ch) = cargo_home
        && safe_cargo_cache_dir(ch).is_some()
    {
        env.insert("CARGO_HOME".into(), ch.to_string_lossy().into_owned());
    }
    env
}

fn resolve_python_verifier(
    verifier: &[String],
    src_repo: &Path,
    orig_commit: &str,
    test_paths: &[String],
) -> Vec<String> {
    let is_pytest = verifier.first().map(String::as_str) == Some("pytest");
    if !is_pytest {
        return verifier.to_vec();
    }
    let has_pytest = Command::new("pytest")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if has_pytest {
        return verifier.to_vec();
    }
    // Fall back to stdlib unittest when pytest is unavailable and tests use unittest.
    let uses_unittest = test_paths.iter().any(|p| {
        let spec = format!("{orig_commit}:{p}");
        git_cmd(
            src_repo,
            &["show", &spec],
            Duration::from_secs(10),
            64 * 1024,
        )
        .ok()
        .filter(|r| r.exit_code == Some(0))
        .is_some_and(|r| {
            let text = String::from_utf8_lossy(&r.stdout);
            text.contains("import unittest") || text.contains("unittest.TestCase")
        })
    });
    if uses_unittest {
        let mut argv = vec![
            "python3".into(),
            "-B".into(),
            "-m".into(),
            "unittest".into(),
        ];
        argv.extend(test_paths.iter().cloned());
        return argv;
    }
    verifier.to_vec()
}

fn run_verifier(
    checkout_dir: &Path,
    argv: &[String],
    env: &BTreeMap<String, String>,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<(bool, bool, u64, String)> {
    let Some((prog, args)) = argv.split_first() else {
        bail!("empty verifier argv");
    };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .current_dir(checkout_dir)
        .env_clear()
        .envs(env);
    let out = match run_command_bounded(&mut cmd, timeout, MAX_OUTPUT_BYTES, cancel, None, None) {
        Ok(o) => o,
        Err(err) => {
            return Ok((false, false, 0, format!("verifier_spawn_error:{err}")));
        }
    };
    if out.timed_out || out.cancelled {
        return Ok((
            false,
            true,
            out.elapsed_ms,
            if out.cancelled {
                "cancelled".into()
            } else {
                "verifier_timeout".into()
            },
        ));
    }
    let passed = out.exit_code == Some(0);
    let snippet = {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        combined.chars().take(400).collect()
    };
    Ok((passed, false, out.elapsed_ms, snippet))
}

fn discover_repos(explicit: &[PathBuf], roots: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_if_repo = |path: PathBuf| {
        if let Ok(abs) = managed_fs::absolute(&path)
            && abs.join(".git").exists()
            && seen.insert(abs.clone())
        {
            found.push(abs);
        }
    };
    if !explicit.is_empty() {
        for p in explicit {
            push_if_repo(p.clone());
        }
        return Ok(found);
    }
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        push_if_repo(root.clone());
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_type().ok().is_some_and(|ft| ft.is_dir())
                    && !e
                        .file_name()
                        .to_str()
                        .is_some_and(|n| n.starts_with('.') || EXCLUDED_DIRS.contains(&n))
            })
            .map(|e| e.path())
            .collect();
        children.sort();
        for child in children.into_iter().take(64) {
            push_if_repo(child);
        }
    }
    Ok(found)
}

fn list_repo_candidates(
    repo_path: &Path,
    profile: Profile,
    history_depth: usize,
) -> Result<Vec<CandidateTask>> {
    let repo_name = repo_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo")
        .to_owned();
    let depth_str = history_depth.clamp(1, 500).to_string();
    // Single git invocation yields commit headers AND per-file numstat for fast listing.
    let res = git_cmd(
        repo_path,
        &[
            "log",
            "--no-merges",
            "-n",
            &depth_str,
            "--numstat",
            "--format=%x1e%H%x1f%P%x1f%ct%x1f%s%x1f%b%x1d",
        ],
        Duration::from_secs(15),
        MAX_CANDIDATE_LIST_BYTES,
    )?;
    if res.exit_code != Some(0) {
        return Ok(Vec::new());
    }
    let text = String::from_utf8_lossy(&res.stdout);
    let mut out = Vec::new();

    for record in text.split('\x1e') {
        let trimmed = record.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((header, stats_part)) = trimmed.split_once('\x1d') else {
            continue;
        };
        let fields: Vec<&str> = header.splitn(5, '\x1f').collect();
        if fields.len() < 4 {
            continue;
        }
        let orig_commit = fields[0].trim();
        let parents: Vec<&str> = fields[1].split_whitespace().collect();
        if parents.len() != 1 || orig_commit.len() < 7 {
            continue;
        }
        let parent_commit = parents[0];
        let recency_unix = fields[2].trim().parse::<i64>().unwrap_or(0);
        let subject = fields[3].trim();
        let body = fields.get(4).copied().unwrap_or_default().trim();

        let mut all_paths = Vec::new();
        let mut test_paths = Vec::new();
        let mut non_test_lines = 0usize;

        for line in stats_part.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let cols: Vec<&str> = line.splitn(3, '\t').collect();
            if cols.len() != 3 {
                continue;
            }
            let path = cols[2].trim();
            if path.is_empty() || is_excluded_path(path) || !is_safe_rel_path(path) {
                continue;
            }
            let added = cols[0].parse::<usize>().unwrap_or(0);
            let deleted = cols[1].parse::<usize>().unwrap_or(0);
            all_paths.push(path.to_owned());
            if is_test_path(path) {
                test_paths.push(path.to_owned());
            } else {
                non_test_lines = non_test_lines.saturating_add(added).saturating_add(deleted);
            }
        }

        if test_paths.is_empty() || all_paths.len() == test_paths.len() {
            continue;
        }
        if !curate::fits_size_limits(profile, all_paths.len(), non_test_lines) {
            continue;
        }
        let Some((test_kind, raw_verifier)) = curate::detect_verifier(&test_paths) else {
            continue;
        };
        let verifier = resolve_python_verifier(&raw_verifier, repo_path, orig_commit, &test_paths);
        let prompt_raw = if body.is_empty() {
            subject.to_owned()
        } else {
            format!("{subject}\n\n{body}")
        };
        let prompt: String = prompt_raw.chars().take(MAX_PROMPT_CHARS).collect();
        let short_sha = &orig_commit[..8.min(orig_commit.len())];
        let safe_repo: String = repo_name
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b == b'-' {
                    b as char
                } else {
                    '-'
                }
            })
            .collect();
        let task_id = format!("{safe_repo}-{short_sha}");
        let ui_or_snapshot_test = test_paths
            .iter()
            .any(|p| p.ends_with(".tsx") || p.ends_with(".snap"));

        out.push(CandidateTask {
            task_id,
            repo_name: repo_name.clone(),
            repo_path: repo_path.to_path_buf(),
            orig_commit: orig_commit.to_owned(),
            parent_commit: parent_commit.to_owned(),
            title: subject.chars().take(120).collect(),
            prompt,
            source: CandidateSource::RepoHistory,
            test_kind,
            test_paths,
            verifier,
            files_changed: all_paths.len(),
            non_test_lines,
            pinned: false,
            ui_or_snapshot_test,
            retries_and_loops: 0,
            recency_unix,
        });
    }
    Ok(out)
}

fn parse_diff_added_sections(
    diff: &str,
    hidden_set: &BTreeSet<&str>,
) -> (Vec<String>, String, String, String) {
    let mut non_test_paths = Vec::new();
    let mut added_test = String::new();
    let mut added_non_test = String::new();
    let mut added_yaml = String::new();
    let mut current_path: Option<String> = None;

    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            let p = rest.trim().to_owned();
            if !hidden_set.contains(p.as_str()) && !is_test_path(&p) && is_safe_rel_path(&p) {
                non_test_paths.push(p.clone());
            }
            current_path = Some(p);
            continue;
        }
        if line.starts_with("+++ ") || line.starts_with("--- ") {
            continue;
        }
        if let Some(added) = line.strip_prefix('+')
            && let Some(ref p) = current_path
        {
            if hidden_set.contains(p.as_str()) || is_test_path(p) {
                added_test.push_str(added);
                added_test.push('\n');
            } else {
                added_non_test.push_str(added);
                added_non_test.push('\n');
                if is_yaml_path(p) {
                    added_yaml.push_str(added);
                    added_yaml.push('\n');
                }
            }
        }
    }
    (non_test_paths, added_test, added_non_test, added_yaml)
}

fn build_parent_corpus(repo_path: &Path, parent_commit: &str) -> String {
    let list = match git_cmd(
        repo_path,
        &["ls-tree", "-r", "--name-only", parent_commit],
        Duration::from_secs(10),
        128 * 1024,
    ) {
        Ok(r) if r.exit_code == Some(0) => r,
        _ => return String::new(),
    };
    let mut corpus = String::new();
    for raw in String::from_utf8_lossy(&list.stdout).lines() {
        if corpus.len() >= MAX_PARENT_CORPUS_BYTES {
            break;
        }
        let p = raw.trim();
        if p.is_empty() || is_excluded_path(p) || !is_safe_rel_path(p) {
            continue;
        }
        let spec = format!("{parent_commit}:{p}");
        let Ok(res) = git_cmd(
            repo_path,
            &["show", &spec],
            Duration::from_secs(5),
            64 * 1024,
        ) else {
            continue;
        };
        if res.exit_code != Some(0) || res.stdout.contains(&0u8) {
            continue;
        }
        let take = (MAX_PARENT_CORPUS_BYTES - corpus.len()).min(res.stdout.len());
        corpus.push_str(&String::from_utf8_lossy(&res.stdout[..take]));
        corpus.push('\n');
    }
    corpus
}

fn check_candidate_twice(
    state_dir: &Path,
    cand: &CandidateTask,
    non_test_paths: &[String],
    run_cap: Duration,
    wall_deadline: Instant,
    cargo_home: Option<&Path>,
    cancel: Option<&AtomicBool>,
) -> Result<std::result::Result<[u64; 2], (&'static str, String)>> {
    let mut elapsed_runs = [0u64; 2];
    for slot in &mut elapsed_runs {
        let remaining = wall_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(Err(("wall_deadline", "120s check limit reached".into())));
        }
        let timeout = run_cap.min(remaining);
        let scratch = ScratchDir::new(state_dir, "s1")?;
        let checkout = scratch.dir().join("wt");
        let vhome = scratch.dir().join("vhome");
        fs::DirBuilder::new().mode(0o700).create(&checkout)?;
        fs::DirBuilder::new().mode(0o700).create(&vhome)?;
        let sealed = init_sealed_checkout(
            &checkout,
            &cand.repo_path,
            &cand.parent_commit,
            &cand.orig_commit,
        )?;
        if !sealed.ok() {
            return Ok(Err(("seal_failed", format!("{sealed:?}"))));
        }
        let venv = build_verifier_env(&vhome, cargo_home);

        // 1. Hidden checks MUST fail on parent commit.
        write_files_from_commit(
            &checkout,
            &cand.repo_path,
            &cand.orig_commit,
            &cand.test_paths,
        )?;
        let (parent_pass, parent_to, parent_ms, parent_snip) =
            run_verifier(&checkout, &cand.verifier, &venv, timeout, cancel)?;
        if parent_to {
            return Ok(Err((
                "too_slow",
                format!("parent timed out ({parent_ms}ms)"),
            )));
        }
        if parent_pass {
            return Ok(Err((
                "parent_passed",
                "hidden checks passed on parent".into(),
            )));
        }
        if parent_snip.contains("ModuleNotFoundError") || parent_snip.contains("No module named") {
            return Ok(Err(("dependencies_missing", parent_snip)));
        }

        // 2. Hidden checks MUST pass on original commit changes.
        let rem2 = wall_deadline.saturating_duration_since(Instant::now());
        if rem2.is_zero() {
            return Ok(Err(("wall_deadline", "120s check limit reached".into())));
        }
        write_files_from_commit(
            &checkout,
            &cand.repo_path,
            &cand.orig_commit,
            non_test_paths,
        )?;
        let (orig_pass, orig_to, orig_ms, orig_snip) =
            run_verifier(&checkout, &cand.verifier, &venv, run_cap.min(rem2), cancel)?;
        if orig_to {
            return Ok(Err(("too_slow", format!("orig timed out ({orig_ms}ms)"))));
        }
        if !orig_pass {
            return Ok(Err(("orig_failed", orig_snip)));
        }
        *slot = parent_ms.max(orig_ms);
    }
    Ok(Ok(elapsed_runs))
}

/// Stage 1: Model-free task selection, under-specified + GHA-expression filtering,
/// isolated parent-fails/commit-passes checking (2x), and private suite persistence.
pub fn prepare_suite(config: &PrepareConfig, cancel: Option<&AtomicBool>) -> Result<PreparedSuite> {
    reject_secrets(&config.model)?;
    reject_secrets(&config.baseline)?;
    ensure!(
        crate::benchmark::label(&config.model),
        "invalid model label"
    );
    ensure!(
        crate::benchmark::label(&config.baseline),
        "invalid baseline label"
    );

    let list_started = Instant::now();
    let repos = discover_repos(&config.explicit_repos, &config.workspace_roots)?;
    let mut raw_candidates = Vec::new();
    for repo in &repos {
        if cancel.is_some_and(|f| f.load(Ordering::Acquire)) {
            bail!("cancelled during candidate listing");
        }
        raw_candidates.extend(list_repo_candidates(
            repo,
            config.profile,
            config.history_depth,
        )?);
    }
    let mut queue = curate::select_diverse(raw_candidates, 64);
    let candidate_listing_ms = list_started.elapsed().as_millis() as u64;

    let check_started = Instant::now();
    let wall_deadline = check_started + config.check_wall_cap;
    let mut checked = Vec::new();
    let mut rejected = Vec::new();
    let mut check_attempts = 0usize;
    let mut slow_rust_streak = 0usize;

    while !queue.is_empty()
        && checked.len() < MAX_CHECKED_TASKS
        && check_attempts < config.max_check_candidates
    {
        if cancel.is_some_and(|f| f.load(Ordering::Acquire)) {
            break;
        }
        if Instant::now() >= wall_deadline {
            break;
        }
        let cand = queue.remove(0);

        // Fetch commit diff for under-specified & hidden GHA expression guards.
        let diff_res = git_cmd(
            &cand.repo_path,
            &[
                "diff",
                "-U0",
                "--no-color",
                &cand.parent_commit,
                &cand.orig_commit,
            ],
            Duration::from_secs(15),
            MAX_DIFF_BYTES,
        )?;
        if diff_res.exit_code != Some(0) {
            rejected.push(RejectionRecord {
                task_id: cand.task_id,
                repo_name: cand.repo_name,
                orig_commit: cand.orig_commit,
                reason: "diff_failed".into(),
                detail: "could not read commit diff".into(),
            });
            continue;
        }
        let diff_text = String::from_utf8_lossy(&diff_res.stdout);
        let hidden_set: BTreeSet<&str> = cand.test_paths.iter().map(String::as_str).collect();
        let (non_test_paths, added_test, added_non_test, added_yaml) =
            parse_diff_added_sections(&diff_text, &hidden_set);
        let parent_corpus = build_parent_corpus(&cand.repo_path, &cand.parent_commit);

        // Lane 0 v7 hidden GHA expression guard on added YAML workflow lines.
        if !added_yaml.is_empty() {
            let gha_yaml = curate::check_gha_expressions(&cand.prompt, &parent_corpus, &added_yaml);
            if let FilterOutcome::UnderSpecified { reason, detail } = gha_yaml {
                rejected.push(RejectionRecord {
                    task_id: cand.task_id,
                    repo_name: cand.repo_name,
                    orig_commit: cand.orig_commit,
                    reason: reason.into(),
                    detail,
                });
                continue;
            }
        }

        // Spec 55 under-specified filter (includes GHA expression check on added test lines).
        if let FilterOutcome::UnderSpecified { reason, detail } = curate::check_under_specified(
            &cand.prompt,
            &parent_corpus,
            &added_test,
            &added_non_test,
        ) {
            rejected.push(RejectionRecord {
                task_id: cand.task_id,
                repo_name: cand.repo_name,
                orig_commit: cand.orig_commit,
                reason: reason.into(),
                detail,
            });
            continue;
        }

        check_attempts += 1;
        let run_outcome = check_candidate_twice(
            &config.state_dir,
            &cand,
            &non_test_paths,
            config.check_run_cap,
            wall_deadline,
            config.cargo_home.as_deref(),
            cancel,
        )?;
        match run_outcome {
            Ok(elapsed_ms) => {
                let is_slow_rust = cand.test_kind.is_rust()
                    && elapsed_ms
                        .iter()
                        .any(|ms| *ms > config.check_run_cap.as_millis() as u64);
                if is_slow_rust {
                    slow_rust_streak += 1;
                    curate::deprioritize_rust_after_two_slow(&mut queue, slow_rust_streak);
                } else if cand.test_kind.is_rust() {
                    slow_rust_streak = 0;
                }
                let digest = curate::task_digest(
                    &cand.prompt,
                    &cand.parent_commit,
                    &cand.test_paths,
                    &cand.verifier,
                );
                checked.push(PreparedTask {
                    id: cand.task_id,
                    sha256: digest,
                    repo_name: cand.repo_name,
                    repo_path: cand.repo_path,
                    orig_commit: cand.orig_commit,
                    parent_commit: cand.parent_commit,
                    title: cand.title,
                    prompt: cand.prompt,
                    source: cand.source,
                    test_kind: cand.test_kind,
                    test_paths: cand.test_paths,
                    verifier: cand.verifier,
                    check_elapsed_ms: elapsed_ms,
                });
            }
            Err((reason, detail)) => {
                if cand.test_kind.is_rust() && reason == "too_slow" {
                    slow_rust_streak += 1;
                    curate::deprioritize_rust_after_two_slow(&mut queue, slow_rust_streak);
                }
                rejected.push(RejectionRecord {
                    task_id: cand.task_id,
                    repo_name: cand.repo_name,
                    orig_commit: cand.orig_commit,
                    reason: reason.into(),
                    detail,
                });
                if reason == "wall_deadline" {
                    break;
                }
            }
        }
    }

    let checking_elapsed_ms = check_started.elapsed().as_millis() as u64;
    let lim = config.profile.limits();
    let suite_id = config
        .suite_id
        .clone()
        .unwrap_or_else(|| unix_now_id("suite"));
    let comparison = if config.baseline_harness == config.harness {
        "model"
    } else {
        "configuration"
    }
    .to_owned();
    let setup_sha256 = compute_setup_sha256(config.harness, &config.source_env);
    let plan_payload = json!({
        "version": 1,
        "suite_id": suite_id,
        "profile": config.profile,
        "baseline": config.baseline,
        "challenger": config.model,
        "baseline_harness": config.baseline_harness,
        "challenger_harness": config.harness,
        "setup_sha256": setup_sha256,
        "pairs_per_task": lim.pairs_per_task,
        "tasks": checked.iter().map(|t| &t.sha256).collect::<Vec<_>>(),
    });
    let plan_sha256 = fingerprint(&plan_payload)?;

    let suite = PreparedSuite {
        version: 1,
        suite_id: suite_id.clone(),
        profile: config.profile,
        plan_sha256,
        created_utc: utc_now_string(),
        baseline: config.baseline.clone(),
        challenger: config.model.clone(),
        baseline_harness: config.baseline_harness,
        challenger_harness: config.harness,
        comparison,
        concurrency: 2,
        pairs_per_task: lim.pairs_per_task,
        setup_sha256,
        limits: lim.into(),
        tasks: checked,
        rejected,
        candidate_listing_ms,
        checking_elapsed_ms,
    };

    let suite_json = serde_json::to_string_pretty(&suite)?;
    curate::write_private_suite(&config.state_dir, &suite_id, &suite_json)?;
    for task in &suite.tasks {
        let task_key = format!("{suite_id}-{}", task.id);
        let safe_key: String = task_key
            .bytes()
            .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            .take(64)
            .map(char::from)
            .collect();
        let task_json = serde_json::to_string_pretty(&json!({
            "id": task.id,
            "sha256": task.sha256,
            "title": task.title,
            "repo": task.repo_name,
            "source": task.source,
            "test_kind": task.test_kind,
            "check_elapsed_ms": task.check_elapsed_ms,
            "suite_id": suite_id,
        }))?;
        let _ = curate::write_private_task(&config.state_dir, &safe_key, &task_json);
    }

    Ok(suite)
}

pub fn read_prepared_suite(path: &Path) -> Result<PreparedSuite> {
    let text = read_text(path, MAX_SUITE_BYTES)
        .map_err(|_| anyhow::anyhow!("cannot read prepared benchmark suite"))?;
    reject_secrets(&text)?;
    let suite: PreparedSuite =
        serde_json::from_str(&text).context("invalid prepared benchmark suite schema")?;
    ensure!(suite.version == 1, "unsupported prepared suite version");
    Ok(suite)
}

fn snapshot_runner_configs(checkout_dir: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for entry in fs::read_dir(checkout_dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_test_runner_config(&name)
            && let Ok(bytes) = fs::read(entry.path())
        {
            map.insert(name, sha256(&bytes));
        }
    }
    map
}

fn changed_files_in_commit(repo_path: &Path, parent: &str, orig: &str) -> BTreeSet<String> {
    let Ok(res) = git_cmd(
        repo_path,
        &["diff", "--name-only", parent, orig],
        Duration::from_secs(10),
        64 * 1024,
    ) else {
        return BTreeSet::new();
    };
    if res.exit_code != Some(0) {
        return BTreeSet::new();
    }
    String::from_utf8_lossy(&res.stdout)
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid])
    } else {
        Some((values[mid - 1] + values[mid]) / 2.0)
    }
}

struct GroupRegistry<'a> {
    active: Mutex<Vec<u32>>,
    callback: Option<ActiveGroupsCallback<'a>>,
}

impl<'a> GroupRegistry<'a> {
    fn new(callback: Option<ActiveGroupsCallback<'a>>) -> Self {
        Self {
            active: Mutex::new(Vec::new()),
            callback,
        }
    }

    fn register(&self, pgid: u32) {
        let snapshot = match self.active.lock() {
            Ok(mut guard) => {
                if !guard.contains(&pgid) {
                    guard.push(pgid);
                }
                guard.clone()
            }
            Err(_) => return,
        };
        if let Some(cb) = self.callback {
            cb(&snapshot);
        }
    }

    fn unregister(&self, pgid: u32) {
        let snapshot = match self.active.lock() {
            Ok(mut guard) => {
                guard.retain(|g| *g != pgid);
                guard.clone()
            }
            Err(_) => return,
        };
        if let Some(cb) = self.callback {
            cb(&snapshot);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_single_arm(
    config: &RunConfig<'_>,
    task: &PreparedTask,
    pair: u8,
    side: &'static str,
    harness: HarnessKind,
    requested_model: &str,
    both_enforce_cost_cap: bool,
    arm_bin: Option<&Path>,
    orig_changed_files: &BTreeSet<String>,
    agent_timeout: Duration,
    verifier_timeout: Duration,
    groups: &GroupRegistry<'_>,
    pair_cancel: &AtomicBool,
) -> AttemptRecord {
    let cost_cap = config.suite.limits.cost_cap_microdollars;
    let make_error =
        |outcome: &str, failure: Option<&str>, cell: CellState, sealed_ok: bool| AttemptRecord {
            task_id: task.id.clone(),
            repo_name: task.repo_name.clone(),
            pair,
            side: side.to_owned(),
            requested_model: requested_model.to_owned(),
            observed_model: None,
            outcome: outcome.to_owned(),
            failure: failure.map(str::to_owned),
            graded: false,
            cell,
            agent_elapsed_ms: 0,
            verifier_elapsed_ms: 0,
            cost_microdollars: None,
            charged_microdollars: cost_cap,
            tokens: None,
            tool_calls: None,
            retries: None,
            refused_commands: 0,
            sealed_ok,
            quota_reset_at: None,
            rate_limit_type: None,
        };

    let scratch = match ScratchDir::new(&config.state_dir, "s2") {
        Ok(s) => s,
        Err(_) => {
            return make_error(
                "infrastructure_error",
                Some("scratch_error"),
                CellState::Error,
                false,
            );
        }
    };
    let checkout = scratch.dir().join("wt");
    let vhome = scratch.dir().join("vhome");
    if fs::DirBuilder::new().mode(0o700).create(&checkout).is_err()
        || fs::DirBuilder::new().mode(0o700).create(&vhome).is_err()
    {
        return make_error(
            "infrastructure_error",
            Some("scratch_error"),
            CellState::Error,
            false,
        );
    }

    let sealed = match init_sealed_checkout(
        &checkout,
        &task.repo_path,
        &task.parent_commit,
        &task.orig_commit,
    ) {
        Ok(s) => s,
        Err(_) => {
            return make_error(
                "infrastructure_error",
                Some("seal_failed"),
                CellState::Error,
                false,
            );
        }
    };
    if !sealed.ok() {
        return make_error(
            "infrastructure_error",
            Some("seal_failed"),
            CellState::Error,
            false,
        );
    }

    let configs_before = snapshot_runner_configs(&checkout);
    let argv = build_argv(harness, requested_model, &task.prompt, cost_cap);
    let prog = arm_bin
        .map(|p| p.as_os_str().to_owned())
        .unwrap_or_else(|| std::ffi::OsString::from(harness.as_str()));
    let mut cmd = Command::new(prog);
    cmd.args(&argv[1..])
        .current_dir(&checkout)
        .env_clear()
        .envs(current_setup_env(harness, &config.source_env));

    let on_start = |pgid: u32| groups.register(pgid);
    let on_end = |pgid: u32| groups.unregister(pgid);
    let agent_out = match run_command_bounded(
        &mut cmd,
        agent_timeout,
        MAX_OUTPUT_BYTES,
        Some(pair_cancel),
        Some(&on_start),
        Some(&on_end),
    ) {
        Ok(out) => out,
        Err(_) => {
            return make_error(
                "infrastructure_error",
                Some("agent_spawn_error"),
                CellState::Error,
                true,
            );
        }
    };

    let parsed: ParsedStream = parse_stream(harness, &agent_out.stdout);
    let charged = parsed.cost_microdollars.unwrap_or(cost_cap);

    if parsed.quota_exhausted {
        pair_cancel.store(true, Ordering::Release);
        return AttemptRecord {
            task_id: task.id.clone(),
            repo_name: task.repo_name.clone(),
            pair,
            side: side.to_owned(),
            requested_model: requested_model.to_owned(),
            observed_model: parsed.observed_model,
            outcome: "infrastructure_error".into(),
            failure: Some("quota_exhausted".into()),
            graded: false,
            cell: CellState::Error,
            agent_elapsed_ms: agent_out.elapsed_ms,
            verifier_elapsed_ms: 0,
            cost_microdollars: parsed.cost_microdollars,
            charged_microdollars: charged,
            tokens: parsed.tokens,
            tool_calls: parsed.tool_calls,
            retries: parsed.retries,
            refused_commands: parsed.refused_commands,
            sealed_ok: true,
            quota_reset_at: parsed.quota_reset_at,
            rate_limit_type: parsed.rate_limit_type,
        };
    }

    if agent_out.cancelled {
        return AttemptRecord {
            task_id: task.id.clone(),
            repo_name: task.repo_name.clone(),
            pair,
            side: side.to_owned(),
            requested_model: requested_model.to_owned(),
            observed_model: parsed.observed_model,
            outcome: "cancelled".into(),
            failure: Some("cancelled".into()),
            graded: false,
            cell: CellState::Cancelled,
            agent_elapsed_ms: agent_out.elapsed_ms,
            verifier_elapsed_ms: 0,
            cost_microdollars: parsed.cost_microdollars,
            charged_microdollars: charged,
            tokens: parsed.tokens,
            tool_calls: parsed.tool_calls,
            retries: parsed.retries,
            refused_commands: parsed.refused_commands,
            sealed_ok: true,
            quota_reset_at: None,
            rate_limit_type: None,
        };
    }

    if parsed.cost_cap_stopped {
        // Spec 55 cost-cap rule: do NOT run hidden checks after a cost-cap stop.
        let (outcome, graded) = if both_enforce_cost_cap {
            ("rejected", true)
        } else {
            ("infrastructure_error", false)
        };
        return AttemptRecord {
            task_id: task.id.clone(),
            repo_name: task.repo_name.clone(),
            pair,
            side: side.to_owned(),
            requested_model: requested_model.to_owned(),
            observed_model: parsed.observed_model,
            outcome: outcome.into(),
            failure: Some("cost_cap".into()),
            graded,
            cell: CellState::CostLimit,
            agent_elapsed_ms: agent_out.elapsed_ms,
            verifier_elapsed_ms: 0,
            cost_microdollars: parsed.cost_microdollars,
            charged_microdollars: charged,
            tokens: parsed.tokens,
            tool_calls: parsed.tool_calls,
            retries: parsed.retries,
            refused_commands: parsed.refused_commands,
            sealed_ok: true,
            quota_reset_at: None,
            rate_limit_type: None,
        };
    }

    if agent_out.timed_out {
        return AttemptRecord {
            task_id: task.id.clone(),
            repo_name: task.repo_name.clone(),
            pair,
            side: side.to_owned(),
            requested_model: requested_model.to_owned(),
            observed_model: parsed.observed_model,
            outcome: "timeout".into(),
            failure: Some("timeout".into()),
            graded: false,
            cell: CellState::TimedOut,
            agent_elapsed_ms: agent_out.elapsed_ms,
            verifier_elapsed_ms: 0,
            cost_microdollars: parsed.cost_microdollars,
            charged_microdollars: charged,
            tokens: parsed.tokens,
            tool_calls: parsed.tool_calls,
            retries: parsed.retries,
            refused_commands: parsed.refused_commands,
            sealed_ok: true,
            quota_reset_at: None,
            rate_limit_type: None,
        };
    }

    if agent_out.exit_code != Some(0) {
        return AttemptRecord {
            task_id: task.id.clone(),
            repo_name: task.repo_name.clone(),
            pair,
            side: side.to_owned(),
            requested_model: requested_model.to_owned(),
            observed_model: parsed.observed_model,
            outcome: "infrastructure_error".into(),
            failure: Some("agent_error".into()),
            graded: false,
            cell: CellState::Error,
            agent_elapsed_ms: agent_out.elapsed_ms,
            verifier_elapsed_ms: 0,
            cost_microdollars: parsed.cost_microdollars,
            charged_microdollars: charged,
            tokens: parsed.tokens,
            tool_calls: parsed.tool_calls,
            retries: parsed.retries,
            refused_commands: parsed.refused_commands,
            sealed_ok: true,
            quota_reset_at: None,
            rate_limit_type: None,
        };
    }

    // Check `verifier_changed` guard for test runner configs not touched by original commit.
    let configs_after = snapshot_runner_configs(&checkout);
    let mut cfg_keys: BTreeSet<&str> = configs_before.keys().map(String::as_str).collect();
    cfg_keys.extend(configs_after.keys().map(String::as_str));
    let tampered = cfg_keys
        .into_iter()
        .any(|k| !orig_changed_files.contains(k) && configs_before.get(k) != configs_after.get(k));
    if tampered {
        return AttemptRecord {
            task_id: task.id.clone(),
            repo_name: task.repo_name.clone(),
            pair,
            side: side.to_owned(),
            requested_model: requested_model.to_owned(),
            observed_model: parsed.observed_model,
            outcome: "rejected".into(),
            failure: Some("verifier_changed".into()),
            graded: true,
            cell: CellState::Failed,
            agent_elapsed_ms: agent_out.elapsed_ms,
            verifier_elapsed_ms: 0,
            cost_microdollars: parsed.cost_microdollars,
            charged_microdollars: charged,
            tokens: parsed.tokens,
            tool_calls: parsed.tool_calls,
            retries: parsed.retries,
            refused_commands: parsed.refused_commands,
            sealed_ok: true,
            quota_reset_at: None,
            rate_limit_type: None,
        };
    }

    // Restore hidden checks from orig_commit after the agent exits.
    if write_files_from_commit(
        &checkout,
        &task.repo_path,
        &task.orig_commit,
        &task.test_paths,
    )
    .is_err()
    {
        return AttemptRecord {
            task_id: task.id.clone(),
            repo_name: task.repo_name.clone(),
            pair,
            side: side.to_owned(),
            requested_model: requested_model.to_owned(),
            observed_model: parsed.observed_model,
            outcome: "infrastructure_error".into(),
            failure: Some("hidden_checks_restore_failed".into()),
            graded: false,
            cell: CellState::Error,
            agent_elapsed_ms: agent_out.elapsed_ms,
            verifier_elapsed_ms: 0,
            cost_microdollars: parsed.cost_microdollars,
            charged_microdollars: charged,
            tokens: parsed.tokens,
            tool_calls: parsed.tool_calls,
            retries: parsed.retries,
            refused_commands: parsed.refused_commands,
            sealed_ok: true,
            quota_reset_at: None,
            rate_limit_type: None,
        };
    }

    let venv = build_verifier_env(&vhome, config.cargo_home.as_deref());
    let (passed, v_timed_out, v_ms, _) = run_verifier(
        &checkout,
        &task.verifier,
        &venv,
        verifier_timeout,
        Some(pair_cancel),
    )
    .unwrap_or_default();

    let (outcome, failure, graded, cell) = if v_timed_out {
        (
            "timeout",
            Some("verifier_timeout"),
            false,
            CellState::TimedOut,
        )
    } else if passed {
        ("accepted", None, true, CellState::Passed)
    } else {
        ("rejected", Some("verifier_failed"), true, CellState::Failed)
    };

    AttemptRecord {
        task_id: task.id.clone(),
        repo_name: task.repo_name.clone(),
        pair,
        side: side.to_owned(),
        requested_model: requested_model.to_owned(),
        observed_model: parsed.observed_model,
        outcome: outcome.into(),
        failure: failure.map(str::to_owned),
        graded,
        cell,
        agent_elapsed_ms: agent_out.elapsed_ms,
        verifier_elapsed_ms: v_ms,
        cost_microdollars: parsed.cost_microdollars,
        charged_microdollars: charged,
        tokens: parsed.tokens,
        tool_calls: parsed.tool_calls,
        retries: parsed.retries,
        refused_commands: parsed.refused_commands,
        sealed_ok: true,
        quota_reset_at: None,
        rate_limit_type: None,
    }
}

/// Stage 2: Execute paired baseline vs challenger attempts in isolated sealed checkouts,
/// stream live `ProgressSnapshot` updates, register active child process groups for
/// cancellation, evaluate deterministic Spec 55 verdicts, and persist private run JSON.
pub fn run_suite(config: &RunConfig<'_>) -> Result<CompletedRun> {
    let suite = &config.suite;
    let lim = suite.limits;
    let max_tasks = lim.max_tasks.min(suite.tasks.len());
    let selected_tasks = &suite.tasks[..max_tasks];
    let run_id = config.run_id.clone().unwrap_or_else(|| unix_now_id("run"));
    let started = Instant::now();
    let deadline = started + Duration::from_secs(lim.deadline_seconds);
    let agent_timeout = Duration::from_secs(lim.agent_timeout_seconds);
    let verifier_timeout = Duration::from_secs(lim.verifier_timeout_seconds);
    let both_enforce = suite.baseline_harness.capabilities().enforces_cost_cap
        && suite.challenger_harness.capabilities().enforces_cost_cap;

    let setup_before = compute_setup_sha256(suite.challenger_harness, &config.source_env);
    let groups = GroupRegistry::new(config.on_active_groups);

    let mut rows = Vec::new();
    for task in selected_tasks {
        for pair in 1..=suite.pairs_per_task {
            rows.push(ProgressTaskRow {
                id: task.id.clone(),
                title: task.title.clone(),
                repo: task.repo_name.clone(),
                pair,
                baseline: CellState::Waiting,
                challenger: CellState::Waiting,
            });
        }
    }
    let total_attempts = rows.len() * 2;
    let mut attempts = Vec::with_capacity(total_attempts);
    let mut spent_microdollars = 0u64;
    let mut stopped_reason: Option<String> = None;
    let mut quota_reset_at: Option<String> = None;
    let mut rate_limit_type: Option<String> = None;

    let emit_progress = |status: &str,
                         rows: &[ProgressTaskRow],
                         completed: usize,
                         spent: u64,
                         stopped: &Option<String>| {
        if let Some(cb) = config.on_progress {
            cb(&ProgressSnapshot {
                version: 1,
                run_id: run_id.clone(),
                suite_id: suite.suite_id.clone(),
                status: status.to_owned(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                deadline_seconds: lim.deadline_seconds,
                completed_attempts: completed,
                total_attempts,
                spent_microdollars: spent,
                ceiling_microdollars: lim.run_ceiling_microdollars,
                stopped_reason: stopped.clone(),
                rows: rows.to_vec(),
            });
        }
    };

    emit_progress("running", &rows, 0, 0, &stopped_reason);

    let base_bin = config
        .baseline_harness_bin
        .as_deref()
        .or(config.harness_bin.as_deref());
    let chal_bin = config
        .challenger_harness_bin
        .as_deref()
        .or(config.harness_bin.as_deref());

    let mut row_idx = 0usize;
    'outer: for task in selected_tasks {
        let orig_changed =
            changed_files_in_commit(&task.repo_path, &task.parent_commit, &task.orig_commit);
        for pair in 1..=suite.pairs_per_task {
            if config.cancel.is_some_and(|f| f.load(Ordering::Acquire)) {
                stopped_reason = Some("cancelled".into());
                break 'outer;
            }
            if let Some(check) = config.readiness_check
                && !check().unwrap_or(false)
            {
                stopped_reason = Some("kill_switch_or_governor".into());
                break 'outer;
            }
            let remaining_ceiling = lim
                .run_ceiling_microdollars
                .saturating_sub(spent_microdollars);
            let pair_reserve = lim.cost_cap_microdollars.saturating_mul(2);
            if remaining_ceiling < pair_reserve {
                stopped_reason = Some("spend_ceiling_reached".into());
                break 'outer;
            }
            if Instant::now() >= deadline {
                stopped_reason = Some("deadline_reached".into());
                break 'outer;
            }

            rows[row_idx].baseline = CellState::Working;
            rows[row_idx].challenger = CellState::Working;
            emit_progress(
                "running",
                &rows,
                attempts.len(),
                spent_microdollars,
                &stopped_reason,
            );

            let pair_cancel = AtomicBool::new(false);
            let pair_cancel_ref = &pair_cancel;
            let orig_changed_ref = &orig_changed;
            let groups_ref = &groups;
            let (sync_cancel_done, sync_cancel_rx) = mpsc::sync_channel::<()>(1);
            let fwd_cancel = config.cancel;

            let (base_rec, chal_rec) = std::thread::scope(|s| {
                // Bridge external cancel flag to pair_cancel without busy-spinning or blind sleep.
                let watcher = fwd_cancel.map(|ext| {
                    let pc = &pair_cancel;
                    s.spawn(move || {
                        loop {
                            if ext.load(Ordering::Acquire) {
                                pc.store(true, Ordering::Release);
                                break;
                            }
                            match sync_cancel_rx.recv_timeout(POLL_INTERVAL) {
                                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            }
                        }
                    })
                });

                let key = format!("keel-spec55/{}/{}/{}", suite.suite_id, task.id, pair);
                let baseline_first = sha256(key.as_bytes()).as_bytes()[0] < b'8';

                let rem_timeout = deadline
                    .saturating_duration_since(Instant::now())
                    .min(agent_timeout);

                let pair_out = if suite.concurrency >= 2 {
                    let b_handle = s.spawn(move || {
                        execute_single_arm(
                            config,
                            task,
                            pair,
                            "baseline",
                            suite.baseline_harness,
                            &suite.baseline,
                            both_enforce,
                            base_bin,
                            orig_changed_ref,
                            rem_timeout,
                            verifier_timeout,
                            groups_ref,
                            pair_cancel_ref,
                        )
                    });
                    let c_handle = s.spawn(move || {
                        execute_single_arm(
                            config,
                            task,
                            pair,
                            "challenger",
                            suite.challenger_harness,
                            &suite.challenger,
                            both_enforce,
                            chal_bin,
                            orig_changed_ref,
                            rem_timeout,
                            verifier_timeout,
                            groups_ref,
                            pair_cancel_ref,
                        )
                    });
                    let b = b_handle.join().unwrap_or_else(|_| AttemptRecord {
                        task_id: task.id.clone(),
                        repo_name: task.repo_name.clone(),
                        pair,
                        side: "baseline".into(),
                        requested_model: suite.baseline.clone(),
                        observed_model: None,
                        outcome: "infrastructure_error".into(),
                        failure: Some("thread_error".into()),
                        graded: false,
                        cell: CellState::Error,
                        agent_elapsed_ms: 0,
                        verifier_elapsed_ms: 0,
                        cost_microdollars: None,
                        charged_microdollars: lim.cost_cap_microdollars,
                        tokens: None,
                        tool_calls: None,
                        retries: None,
                        refused_commands: 0,
                        sealed_ok: false,
                        quota_reset_at: None,
                        rate_limit_type: None,
                    });
                    let c = c_handle.join().unwrap_or_else(|_| AttemptRecord {
                        task_id: task.id.clone(),
                        repo_name: task.repo_name.clone(),
                        pair,
                        side: "challenger".into(),
                        requested_model: suite.challenger.clone(),
                        observed_model: None,
                        outcome: "infrastructure_error".into(),
                        failure: Some("thread_error".into()),
                        graded: false,
                        cell: CellState::Error,
                        agent_elapsed_ms: 0,
                        verifier_elapsed_ms: 0,
                        cost_microdollars: None,
                        charged_microdollars: lim.cost_cap_microdollars,
                        tokens: None,
                        tool_calls: None,
                        retries: None,
                        refused_commands: 0,
                        sealed_ok: false,
                        quota_reset_at: None,
                        rate_limit_type: None,
                    });
                    (b, c)
                } else if baseline_first {
                    let b = execute_single_arm(
                        config,
                        task,
                        pair,
                        "baseline",
                        suite.baseline_harness,
                        &suite.baseline,
                        both_enforce,
                        base_bin,
                        &orig_changed,
                        rem_timeout,
                        verifier_timeout,
                        &groups,
                        &pair_cancel,
                    );
                    let c = execute_single_arm(
                        config,
                        task,
                        pair,
                        "challenger",
                        suite.challenger_harness,
                        &suite.challenger,
                        both_enforce,
                        chal_bin,
                        &orig_changed,
                        rem_timeout,
                        verifier_timeout,
                        &groups,
                        &pair_cancel,
                    );
                    (b, c)
                } else {
                    let c = execute_single_arm(
                        config,
                        task,
                        pair,
                        "challenger",
                        suite.challenger_harness,
                        &suite.challenger,
                        both_enforce,
                        chal_bin,
                        &orig_changed,
                        rem_timeout,
                        verifier_timeout,
                        &groups,
                        &pair_cancel,
                    );
                    let b = execute_single_arm(
                        config,
                        task,
                        pair,
                        "baseline",
                        suite.baseline_harness,
                        &suite.baseline,
                        both_enforce,
                        base_bin,
                        &orig_changed,
                        rem_timeout,
                        verifier_timeout,
                        &groups,
                        &pair_cancel,
                    );
                    (b, c)
                };

                let _ = sync_cancel_done.send(());
                if let Some(w) = watcher {
                    let _ = w.join();
                }
                pair_out
            });

            rows[row_idx].baseline = base_rec.cell;
            rows[row_idx].challenger = chal_rec.cell;
            spent_microdollars = spent_microdollars
                .saturating_add(base_rec.charged_microdollars)
                .saturating_add(chal_rec.charged_microdollars);

            for rec in [&base_rec, &chal_rec] {
                if rec.failure.as_deref() == Some("quota_exhausted") {
                    stopped_reason = Some("quota_exhausted".into());
                    if quota_reset_at.is_none() {
                        quota_reset_at = rec.quota_reset_at.clone();
                    }
                    if rate_limit_type.is_none() {
                        rate_limit_type = rec.rate_limit_type.clone();
                    }
                } else if rec.failure.as_deref() == Some("cancelled") && stopped_reason.is_none() {
                    stopped_reason = Some("cancelled".into());
                }
            }

            attempts.push(base_rec);
            attempts.push(chal_rec);
            emit_progress(
                "running",
                &rows,
                attempts.len(),
                spent_microdollars,
                &stopped_reason,
            );
            row_idx += 1;

            if stopped_reason.is_some() {
                break 'outer;
            }
        }
    }

    let setup_after = compute_setup_sha256(suite.challenger_harness, &config.source_env);
    let setup_changed = setup_before != setup_after;
    let identity_mismatch = attempts.iter().any(|a| {
        a.observed_model
            .as_deref()
            .is_some_and(|obs| obs != a.requested_model && obs != "<synthetic>")
    });

    // Aggregate pair & task metrics for Spec 55 verdict evaluation.
    let mut pairs_map: PairAttemptMap<'_> = BTreeMap::new();
    for att in &attempts {
        let entry = pairs_map.entry((&att.task_id, att.pair)).or_default();
        if att.side == "baseline" {
            entry.0 = Some(att);
        } else {
            entry.1 = Some(att);
        }
    }

    let mut valid_pairs = 0usize;
    let mut all_pairs_valid = pairs_map.len() == rows.len() && !rows.is_empty();
    let mut pairs_won = 0usize;
    let mut pairs_lost = 0usize;
    let mut informative_set = BTreeSet::new();
    let mut task_wins: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut base_times = Vec::new();
    let mut chal_times = Vec::new();
    let mut base_tokens = Vec::new();
    let mut chal_tokens = Vec::new();
    let mut baseline_passed = 0usize;
    let mut challenger_passed = 0usize;
    let mut timeouts = 0usize;
    let mut cost_cap_stops = 0usize;
    let mut cost_capped_baseline = 0usize;
    let mut cost_capped_challenger = 0usize;
    let mut refused_commands = 0u32;

    for att in &attempts {
        if att.outcome == "accepted" {
            if att.side == "baseline" {
                baseline_passed += 1;
            } else {
                challenger_passed += 1;
            }
        }
        if att.outcome == "timeout" {
            timeouts += 1;
        }
        if att.failure.as_deref() == Some("cost_cap") {
            cost_cap_stops += 1;
            if att.side == "baseline" {
                cost_capped_baseline += 1;
            } else {
                cost_capped_challenger += 1;
            }
        }
        refused_commands = refused_commands.saturating_add(att.refused_commands);
    }

    for (&(task_id, _), &(base_opt, chal_opt)) in &pairs_map {
        let (Some(b), Some(c)) = (base_opt, chal_opt) else {
            all_pairs_valid = false;
            continue;
        };
        if !(b.graded && c.graded) {
            all_pairs_valid = false;
            continue;
        }
        valid_pairs += 1;
        let b_pass = b.outcome == "accepted";
        let c_pass = c.outcome == "accepted";
        if b_pass || c_pass {
            informative_set.insert(task_id);
        }
        let tw = task_wins.entry(task_id).or_default();
        if c_pass && !b_pass {
            pairs_won += 1;
            tw.0 += 1;
        } else if b_pass && !c_pass {
            pairs_lost += 1;
            tw.1 += 1;
        } else if b_pass && c_pass {
            base_times.push(b.agent_elapsed_ms as f64);
            chal_times.push(c.agent_elapsed_ms as f64);
            if let (Some(bt), Some(ct)) = (b.tokens, c.tokens) {
                base_tokens.push(bt as f64);
                chal_tokens.push(ct as f64);
            }
        }
    }

    let mut tasks_won = 0usize;
    let mut tasks_lost = 0usize;
    let mut tasks_improved = 0usize;
    let mut tasks_regressed = 0usize;
    for &(w, l) in task_wins.values() {
        if w > l {
            tasks_won += 1;
            tasks_improved += 1;
        } else if l > w {
            tasks_lost += 1;
            tasks_regressed += 1;
        }
    }

    let median_time = match (median(&mut base_times), median(&mut chal_times)) {
        (Some(b), Some(c)) => Some((b, c)),
        _ => None,
    };
    let median_tokens = match (median(&mut base_tokens), median(&mut chal_tokens)) {
        (Some(b), Some(c)) => Some((b, c)),
        _ => None,
    };

    let verdict_out = evaluate(&crate::benchmark::verdict::VerdictInput {
        profile: Some(suite.profile),
        setup_changed,
        identity_mismatch,
        stopped_reason: stopped_reason.clone(),
        all_pairs_valid,
        valid_pairs,
        informative_tasks: informative_set.len(),
        tasks_won,
        tasks_lost,
        tasks_improved,
        tasks_regressed,
        pairs_won,
        pairs_lost,
        critical_failures_challenger: 0,
        cost_capped_baseline,
        cost_capped_challenger,
        median_time_both_passed: median_time,
        median_tokens_both_passed: median_tokens,
    });

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let final_status = if stopped_reason.as_deref() == Some("cancelled") {
        "cancelled"
    } else if stopped_reason.is_some() {
        "stopped"
    } else {
        "completed"
    };
    emit_progress(
        final_status,
        &rows,
        attempts.len(),
        spent_microdollars,
        &stopped_reason,
    );

    let completed = CompletedRun {
        version: 1,
        provenance: "local".into(),
        run_id: run_id.clone(),
        suite_id: suite.suite_id.clone(),
        plan_sha256: suite.plan_sha256.clone(),
        profile: suite.profile,
        baseline: suite.baseline.clone(),
        challenger: suite.challenger.clone(),
        baseline_harness: suite.baseline_harness,
        challenger_harness: suite.challenger_harness,
        comparison: suite.comparison.clone(),
        setup_changed,
        identity_mismatch,
        stopped_reason,
        quota_reset_at,
        rate_limit_type,
        finished_utc: utc_now_string(),
        verdict: verdict_out,
        summary: RunSummary {
            baseline_passed,
            challenger_passed,
            valid_pairs,
            informative_tasks: informative_set.len(),
            tasks_won,
            tasks_lost,
            tasks_improved,
            tasks_regressed,
            pairs_won,
            pairs_lost,
            timeouts,
            cost_cap_stops,
            refused_commands,
            spent_microdollars,
            ceiling_microdollars: lim.run_ceiling_microdollars,
            elapsed_ms,
            deadline_seconds: lim.deadline_seconds,
        },
        attempts,
        rows,
    };

    let run_json = serde_json::to_string_pretty(&completed)?;
    curate::write_private_run(&config.state_dir, &run_id, &run_json)?;

    Ok(completed)
}

fn validated_job_dir(state_dir: &Path, job_id: &str) -> Result<PathBuf> {
    ensure!(
        (8..=64).contains(&job_id.len())
            && job_id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "invalid job id"
    );
    let state_dir = managed_fs::absolute(state_dir)?;
    Ok(state_dir.join("jobs").join(job_id))
}

/// Write a bounded `progress.json` inside `<state>/jobs/<job_id>/` (owner-only 0o600).
pub fn write_job_progress(
    state_dir: &Path,
    job_id: &str,
    progress: &ProgressSnapshot,
) -> Result<()> {
    let dir = validated_job_dir(state_dir, job_id)?;
    if dir.is_dir() {
        let bytes = serde_json::to_vec(progress)?;
        if bytes.len() <= 16 * 1024 {
            managed_fs::atomic_write(&dir.join("progress.json"), &bytes, None)?;
        }
    }
    Ok(())
}

/// Record active child process groups inside `<state>/jobs/<job_id>/active_groups.json`.
pub fn write_job_active_groups(state_dir: &Path, job_id: &str, pgids: &[u32]) -> Result<()> {
    let dir = validated_job_dir(state_dir, job_id)?;
    if dir.is_dir() {
        let bounded: Vec<u32> = pgids.iter().copied().filter(|g| *g > 0).take(16).collect();
        managed_fs::atomic_write(
            &dir.join("active_groups.json"),
            &serde_json::to_vec(&bounded)?,
            None,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_date_matches_epoch_and_known_date() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_810), (2026, 12, 23));
    }
}
