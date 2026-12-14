//! Spec 20 tiered host housekeeping (`Observe`, `Safe Auto-Reclaim`, and `Propose & Approve`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};

use keel::reaper::{LeaseRecord, LeaseState};
use keel::schema::{self, Connection, Fleet, GIB};

use crate::{jobs, managed_fs, probe, process, sessions, terminal, worker_leases};

const DEFAULT_MAX_ENTRIES: usize = 4096;
const MAX_ENTRIES_CAP: usize = 16384;
const DEFAULT_DEADLINE_MS: u64 = 2000;
const DEFAULT_MAX_DEPTH: usize = 6;
const MAX_DEPTH_CAP: usize = 16;
const DB_PROPOSAL_THRESHOLD_BYTES: u64 = GIB;
const MAX_LEASE_FILES: usize = 1024;
const MAX_LEASE_BYTES: usize = 256 * 1024;
const GIT_QUERY_SECONDS: u64 = 2;
const RECLAIM_SECONDS: u64 = 5;
const SSH_HOUSEKEEP_SECONDS: u64 = 10;
const RECLAIM_SCRIPT: &str = include_str!("housekeep_reclaim.py");

const ALLOWLISTED_CACHES: &[&str] = &[
    ".npm/_cacache",
    ".npm/_npx",
    ".cache/uv",
    ".cache/pnpm",
    "Library/Caches/pnpm",
];
const WORKTREE_ROOTS: &[&str] = &[".treehouse", ".no-mistakes/worktrees"];
const TRACING_STORES: &[&str] = &[".agents/state/observation/serve/mlflow.db", "mlflow.db"];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    #[default]
    Observe,
    Safe,
}

impl Tier {
    fn label(self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::Safe => "safe",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
enum Coverage {
    #[default]
    Complete,
    Unknown,
    Truncated,
    TimedOut,
}

impl Coverage {
    fn label(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Unknown => "unknown",
            Self::Truncated => "truncated",
            Self::TimedOut => "timed_out",
        }
    }

    fn combine(self, other: Self) -> Self {
        self.max(other)
    }
}

#[derive(Args, Clone)]
pub struct Options {
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[arg(long, conflicts_with = "all_hosts")]
    pub host: Option<String>,
    #[arg(long, requires = "config")]
    pub all_hosts: bool,
    /// Preview bounded housekeeping candidates without modifying files or leases.
    #[arg(long, conflicts_with = "apply")]
    pub dry_run: bool,
    /// Execute Tier 1 safe cleanup on allowlisted targets (requires --tier safe).
    #[arg(long)]
    pub apply: bool,
    #[arg(long, value_enum, default_value_t = Tier::Observe)]
    pub tier: Tier,
    #[arg(long)]
    pub json: bool,
    /// Override scan root (defaults to $HOME).
    #[arg(long)]
    pub root: Option<PathBuf>,
    /// Override Keel state directory (defaults to $HOME/.keel).
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
    #[arg(long, default_value_t = DEFAULT_MAX_ENTRIES)]
    pub max_entries: usize,
    #[arg(long, default_value_t = DEFAULT_DEADLINE_MS)]
    pub deadline_ms: u64,
    #[arg(long, default_value_t = DEFAULT_MAX_DEPTH)]
    pub max_depth: usize,
}

#[derive(Debug, Serialize)]
pub struct CategorySummary {
    pub category: &'static str,
    pub coverage: &'static str,
    pub candidate_count: usize,
    pub estimated_reclaimable_bytes: u64,
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Serialize)]
pub struct Candidate {
    pub category: &'static str,
    pub path: String,
    pub estimated_bytes: u64,
    pub action: &'static str,
    pub reclaimed: bool,
}

#[derive(Debug, Serialize)]
pub struct Refusal {
    pub category: &'static str,
    pub path: String,
    pub reason: &'static str,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct Tier2Proposal {
    pub proposal_id: String,
    pub prior_state_sha256: String,
    pub category: &'static str,
    pub summary: String,
    pub estimated_bytes: u64,
    pub requires_owner_approval: bool,
    pub automatic_execution_allowed: bool,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub mode: &'static str,
    pub tier: &'static str,
    pub coverage: &'static str,
    pub elapsed_ms: u64,
    pub estimated_reclaimable_bytes: u64,
    pub reclaimed_bytes: u64,
    pub pressure_cause: &'static str,
    pub categories: Vec<CategorySummary>,
    pub candidates: Vec<Candidate>,
    pub refusals: Vec<Refusal>,
    pub tier2_proposals: Vec<Tier2Proposal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audit_log_path: Option<String>,
}

#[derive(Serialize)]
struct AuditReceipt<'a> {
    observed_unix_s: u64,
    mode: &'static str,
    tier: &'static str,
    coverage: &'static str,
    elapsed_ms: u64,
    estimated_reclaimable_bytes: u64,
    reclaimed_bytes: u64,
    reclaimed_items: Vec<&'a str>,
    refusals: Vec<AuditRefusal<'a>>,
    tier2_proposal_ids: Vec<&'a str>,
}

#[derive(Serialize)]
struct AuditRefusal<'a> {
    category: &'a str,
    path: &'a str,
    reason: &'a str,
}

#[derive(Serialize)]
struct FleetReport {
    mode: &'static str,
    tier: &'static str,
    total_estimated_reclaimable_bytes: u64,
    total_reclaimed_bytes: u64,
    hosts: Vec<FleetHostOutcome>,
}

#[derive(Serialize)]
struct FleetHostOutcome {
    host_id: String,
    connection: &'static str,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Deserialize)]
struct WorktreeLeaseSnippet {
    path: PathBuf,
}

struct ScanBudget {
    deadline: Instant,
    max_entries: usize,
    max_depth: usize,
    entries_visited: usize,
}

impl ScanBudget {
    fn allocate<const N: usize>(
        options: &Options,
        started: Instant,
        limits: [usize; N],
    ) -> [Self; N] {
        let deadline =
            started + Duration::from_millis(options.deadline_ms.min(DEFAULT_DEADLINE_MS));
        let mut entries = options.max_entries.clamp(1, MAX_ENTRIES_CAP);
        let mut scans = N;
        // Allocate the fixed-size probes first. Divide all remaining entries evenly
        // across the directory scans, including their shared worktree discovery.
        limits.map(|limit| {
            let max_entries = entries.div_ceil(scans).min(limit);
            entries -= max_entries;
            scans -= 1;
            Self {
                deadline,
                max_entries,
                max_depth: options.max_depth.clamp(1, MAX_DEPTH_CAP),
                entries_visited: 0,
            }
        })
    }

    fn remaining_ms(&self) -> u64 {
        u64::try_from(
            self.deadline
                .saturating_duration_since(Instant::now())
                .as_millis(),
        )
        .unwrap_or(u64::MAX)
    }

    fn visit(&mut self) -> Option<Coverage> {
        if Instant::now() >= self.deadline {
            return Some(Coverage::TimedOut);
        }
        if self.entries_visited >= self.max_entries {
            return Some(Coverage::Truncated);
        }
        self.entries_visited += 1;
        None
    }
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    if options.apply && options.tier != Tier::Safe {
        bail!("--apply requires --tier safe; Tier 2 actions are proposal-only and never automatic");
    }
    let use_fleet = options.all_hosts || options.host.is_some();
    if use_fleet {
        let config = options
            .config
            .as_deref()
            .context("--host and --all-hosts require --config")?;
        let fleet = schema::load(config)?;
        return run_fleet(&fleet, &options, out);
    }
    let report = run_local(&options)?;
    if options.json {
        crate::json(out, &report)?;
    } else {
        render_human(&report, out)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn run_fleet(fleet: &Fleet, options: &Options, out: &mut impl Write) -> Result<ExitCode> {
    if let Some(host_id) = &options.host {
        ensure!(
            fleet.hosts.contains_key(host_id),
            "unknown host `{host_id}` in fleet config"
        );
    }
    let selected: Vec<_> = fleet
        .hosts
        .iter()
        .filter(|(id, _)| {
            options
                .host
                .as_deref()
                .is_none_or(|target| target == id.as_str())
        })
        .collect();
    let mut outcomes = Vec::with_capacity(selected.len());
    let mut total_estimated = 0_u64;
    let mut total_reclaimed = 0_u64;
    for (id, host) in selected {
        let outcome = match &host.connection {
            Connection::Local {} => match run_local(options) {
                Ok(report) => {
                    total_estimated =
                        total_estimated.saturating_add(report.estimated_reclaimable_bytes);
                    total_reclaimed = total_reclaimed.saturating_add(report.reclaimed_bytes);
                    FleetHostOutcome {
                        host_id: id.clone(),
                        connection: "local",
                        status: "ok",
                        report: serde_json::to_value(report).ok(),
                        error: None,
                    }
                }
                Err(error) => FleetHostOutcome {
                    host_id: id.clone(),
                    connection: "local",
                    status: "unavailable",
                    report: None,
                    error: Some(format!("{error:#}")),
                },
            },
            Connection::Ssh { identity } => match run_remote_housekeep(identity, options) {
                Ok(value) => {
                    total_estimated = total_estimated
                        .saturating_add(value["estimated_reclaimable_bytes"].as_u64().unwrap_or(0));
                    total_reclaimed = total_reclaimed
                        .saturating_add(value["reclaimed_bytes"].as_u64().unwrap_or(0));
                    FleetHostOutcome {
                        host_id: id.clone(),
                        connection: "ssh",
                        status: "ok",
                        report: Some(value),
                        error: None,
                    }
                }
                Err(error) => FleetHostOutcome {
                    host_id: id.clone(),
                    connection: "ssh",
                    status: "unavailable",
                    report: None,
                    error: Some(format!("{error:#}")),
                },
            },
        };
        outcomes.push(outcome);
    }
    let summary = FleetReport {
        mode: if options.apply { "apply" } else { "dry_run" },
        tier: options.tier.label(),
        total_estimated_reclaimable_bytes: total_estimated,
        total_reclaimed_bytes: total_reclaimed,
        hosts: outcomes,
    };
    if options.json {
        crate::json(out, &summary)?;
    } else {
        writeln!(
            out,
            "housekeep ({} / {}): {} host(s), {} estimated bytes, {} reclaimed bytes",
            summary.mode,
            summary.tier,
            summary.hosts.len(),
            summary.total_estimated_reclaimable_bytes,
            summary.total_reclaimed_bytes
        )?;
        for host in &summary.hosts {
            writeln!(
                out,
                "- {} ({}): {}",
                terminal(&host.host_id),
                host.connection,
                host.status
            )?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_remote_housekeep(identity: &str, options: &Options) -> Result<serde_json::Value> {
    let args = [
        "housekeep",
        "--json",
        "--tier",
        options.tier.label(),
        if options.apply {
            "--apply"
        } else {
            "--dry-run"
        },
    ];
    let script = r#"keel "$@""#;
    let output = process::Target::ssh(identity).shell(script, &args, SSH_HOUSEKEEP_SECONDS)?;
    let value: serde_json::Value =
        serde_json::from_slice(&output).context("parse remote keel housekeep JSON")?;
    ensure!(
        value.is_object(),
        "remote housekeep must return a JSON object"
    );
    Ok(value)
}

fn render_human(report: &Report, out: &mut impl Write) -> Result<()> {
    writeln!(
        out,
        "housekeep [{} / {}] coverage={} elapsed={}ms estimated={}B reclaimed={}B",
        report.mode,
        report.tier,
        report.coverage,
        report.elapsed_ms,
        report.estimated_reclaimable_bytes,
        report.reclaimed_bytes
    )?;
    for cat in &report.categories {
        writeln!(
            out,
            "  {} ({}): candidates={} estimated={}B reclaimed={}B",
            cat.category,
            cat.coverage,
            cat.candidate_count,
            cat.estimated_reclaimable_bytes,
            cat.reclaimed_bytes
        )?;
    }
    if !report.refusals.is_empty() {
        writeln!(out, "  refusals={}", report.refusals.len())?;
    }
    if !report.tier2_proposals.is_empty() {
        writeln!(out, "  tier2_proposals={}", report.tier2_proposals.len())?;
    }
    Ok(())
}

pub(crate) fn dry_run_options() -> Options {
    Options {
        config: None,
        host: None,
        all_hosts: false,
        dry_run: true,
        apply: false,
        tier: Tier::Observe,
        json: true,
        root: None,
        state_dir: None,
        max_entries: DEFAULT_MAX_ENTRIES,
        deadline_ms: DEFAULT_DEADLINE_MS,
        max_depth: DEFAULT_MAX_DEPTH,
    }
}

pub(crate) fn run_local(options: &Options) -> Result<Report> {
    let started = Instant::now();
    let root = resolve_safe_root(options.root.as_deref())?;
    let state_dir = resolve_state_dir(options.state_dir.as_deref(), options.root.as_deref())?;
    let [
        mut leases,
        mut swap,
        mut tracing,
        mut caches,
        mut discovery,
        mut worktrees,
        mut scratch,
    ] = ScanBudget::allocate(
        options,
        started,
        [
            1,
            1,
            TRACING_STORES.len() + 1,
            MAX_ENTRIES_CAP,
            MAX_ENTRIES_CAP,
            MAX_ENTRIES_CAP,
            MAX_ENTRIES_CAP,
        ],
    );

    let mut candidates = Vec::new();
    let mut refusals = Vec::new();
    let mut tier2_proposals = Vec::new();
    let mut categories = BTreeMap::<&'static str, CategoryState>::new();

    // 1. Regenerable caches
    scan_caches(
        &root,
        options.apply,
        &mut caches,
        &mut candidates,
        &mut refusals,
        &mut categories,
    );

    // 2. Load active leases (fail closed for worktree deletion if corrupted)
    let (active_paths, lease_coverage) =
        load_active_lease_paths(&root, &state_dir, &mut discovery, &mut refusals);

    // 3. Unowned worktrees and scratch clones
    scan_worktrees(
        &root,
        options.apply,
        &active_paths,
        lease_coverage,
        &mut discovery,
        &mut worktrees,
        &mut scratch,
        &mut candidates,
        &mut refusals,
        &mut tier2_proposals,
        &mut categories,
    );

    // 4. Expired worker leases
    scan_expired_leases(
        &state_dir,
        options.apply,
        &mut leases,
        &mut candidates,
        &mut refusals,
        &mut categories,
    );

    // 5. Cold-swap holders (Tier 2 proposal-only; skipped on isolated --root test scans)
    let pressure_cause = scan_cold_swap_holders(
        options.root.is_none(),
        &mut swap,
        &mut candidates,
        &mut tier2_proposals,
        &mut categories,
    );

    // 6. Stateful tracing stores (Tier 2 proposal-only)
    scan_tracing_stores(
        &root,
        &state_dir,
        &mut tracing,
        &mut candidates,
        &mut refusals,
        &mut tier2_proposals,
        &mut categories,
    );

    let mut ordered_categories = Vec::new();
    let mut overall_coverage = Coverage::Complete;
    for name in [
        "regenerable_caches",
        "unowned_worktrees",
        "scratch_clones",
        "expired_leases",
        "cold_swap_holders",
        "tracing_stores",
    ] {
        let entry = categories.remove(name).unwrap_or_default();
        overall_coverage = overall_coverage.combine(entry.coverage);
        ordered_categories.push(CategorySummary {
            category: name,
            coverage: entry.coverage.label(),
            candidate_count: entry.candidate_count,
            estimated_reclaimable_bytes: entry.estimated_bytes,
            reclaimed_bytes: entry.reclaimed_bytes,
        });
    }

    let estimated_reclaimable_bytes = candidates
        .iter()
        .filter(|c| c.action == "tier1_safe_reclaim")
        .fold(0_u64, |acc, c| acc.saturating_add(c.estimated_bytes));
    let reclaimed_bytes = candidates
        .iter()
        .filter(|c| c.reclaimed)
        .fold(0_u64, |acc, c| acc.saturating_add(c.estimated_bytes));
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let audit_log_path = if options.apply {
        let path = append_audit_receipt(
            &state_dir,
            if options.apply { "apply" } else { "dry_run" },
            options.tier.label(),
            overall_coverage.label(),
            elapsed_ms,
            estimated_reclaimable_bytes,
            reclaimed_bytes,
            &candidates,
            &refusals,
            &tier2_proposals,
        )?;
        Some(path.display().to_string())
    } else {
        None
    };

    Ok(Report {
        mode: if options.apply { "apply" } else { "dry_run" },
        tier: options.tier.label(),
        coverage: overall_coverage.label(),
        elapsed_ms,
        estimated_reclaimable_bytes,
        reclaimed_bytes,
        pressure_cause,
        categories: ordered_categories,
        candidates,
        refusals,
        tier2_proposals,
        audit_log_path,
    })
}

#[derive(Default)]
struct CategoryState {
    coverage: Coverage,
    candidate_count: usize,
    estimated_bytes: u64,
    reclaimed_bytes: u64,
}

fn resolve_safe_root(override_root: Option<&Path>) -> Result<PathBuf> {
    let raw = match override_root {
        Some(path) => path.to_path_buf(),
        None => sessions::home()?,
    };
    let abs = managed_fs::absolute(&raw)?;
    let meta = fs::symlink_metadata(&abs)
        .with_context(|| format!("inspect scan root {}", abs.display()))?;
    ensure!(
        !meta.file_type().is_symlink() && meta.is_dir(),
        "scan root must be a non-symlink directory: {}",
        abs.display()
    );
    Ok(abs)
}

fn resolve_state_dir(override_dir: Option<&Path>, override_root: Option<&Path>) -> Result<PathBuf> {
    let raw = match (override_dir, override_root) {
        (Some(dir), _) => dir.to_path_buf(),
        (None, Some(root)) => root.join(".keel"),
        (None, None) => jobs::state_dir()?,
    };
    managed_fs::absolute(&raw)
}

fn check_no_symlinks_under_root(root: &Path, target: &Path) -> Result<()> {
    let rel = target
        .strip_prefix(root)
        .context("target escapes housekeeping root")?;
    let mut cursor = root.to_path_buf();
    for component in rel.components() {
        let std::path::Component::Normal(part) = component else {
            bail!("unsupported path component under housekeeping root");
        };
        cursor.push(part);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => ensure!(
                !meta.file_type().is_symlink(),
                "symlink encountered at {}",
                cursor.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn measure_dir_bounded(
    root: &Path,
    target: &Path,
    category: &'static str,
    budget: &mut ScanBudget,
    refusals: &mut Vec<Refusal>,
) -> (u64, Coverage, bool) {
    if check_no_symlinks_under_root(root, target).is_err() {
        refusals.push(Refusal {
            category,
            path: target.display().to_string(),
            reason: "symlink_target",
            detail: "symlink component encountered in target path".into(),
        });
        return (0, Coverage::Complete, true);
    }
    let meta = match fs::symlink_metadata(target) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return (0, Coverage::Complete, false);
        }
        Err(error) => {
            refusals.push(Refusal {
                category,
                path: target.display().to_string(),
                reason: "reclaim_failed",
                detail: format!("stat failed: {error}"),
            });
            return (0, Coverage::Unknown, true);
        }
    };
    if meta.file_type().is_symlink() {
        refusals.push(Refusal {
            category,
            path: target.display().to_string(),
            reason: "symlink_target",
            detail: "target root is a symlink".into(),
        });
        return (0, Coverage::Complete, true);
    }
    if !meta.is_dir() {
        return (meta.len(), Coverage::Complete, false);
    }

    let mut total_bytes = 0_u64;
    let mut stack = vec![(target.to_path_buf(), 0_usize)];
    let mut coverage = Coverage::Complete;
    let mut saw_unsafe = false;

    while let Some((dir, depth)) = stack.pop() {
        if let Some(limit) = budget.visit() {
            coverage = coverage.combine(limit);
            break;
        }
        if depth > budget.max_depth {
            coverage = coverage.combine(Coverage::Truncated);
            saw_unsafe = true;
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                coverage = coverage.combine(Coverage::Unknown);
                saw_unsafe = true;
                refusals.push(Refusal {
                    category,
                    path: dir.display().to_string(),
                    reason: "budget_incomplete",
                    detail: format!("read_dir failed: {error}"),
                });
                continue;
            }
        };
        for entry in entries {
            if let Some(limit) = budget.visit() {
                coverage = coverage.combine(limit);
                break;
            }
            let Ok(entry) = entry else {
                coverage = coverage.combine(Coverage::Unknown);
                saw_unsafe = true;
                continue;
            };
            let child = entry.path();
            let child_meta = match fs::symlink_metadata(&child) {
                Ok(meta) => meta,
                Err(_) => {
                    coverage = coverage.combine(Coverage::Unknown);
                    saw_unsafe = true;
                    continue;
                }
            };
            if child_meta.file_type().is_symlink() {
                saw_unsafe = true;
                refusals.push(Refusal {
                    category,
                    path: child.display().to_string(),
                    reason: "symlink_target",
                    detail: "symlink inside scan target refused".into(),
                });
                continue;
            }
            if child_meta.is_dir() {
                stack.push((child, depth + 1));
            } else {
                total_bytes = total_bytes.saturating_add(child_meta.len());
            }
        }
        if coverage != Coverage::Complete {
            break;
        }
    }
    (total_bytes, coverage, saw_unsafe)
}

fn python_executable() -> PathBuf {
    let standard = Path::new("/usr/bin/python3");
    if standard.is_file() {
        return standard.to_path_buf();
    }
    probe::local_executable("python3").unwrap_or_else(|| PathBuf::from("python3"))
}

fn reclaim_dir_safe(
    root: &Path,
    target: &Path,
    max_entries: usize,
    max_depth: usize,
) -> Result<()> {
    check_no_symlinks_under_root(root, target)?;
    let mut cmd = Command::new(python_executable());
    cmd.args(["-IBS", "-c", RECLAIM_SCRIPT])
        .arg(root)
        .arg(target)
        .arg(max_entries.min(MAX_ENTRIES_CAP).to_string())
        .arg(max_depth.min(MAX_DEPTH_CAP).to_string())
        .arg("apply");
    process::bounded_output(&mut cmd, RECLAIM_SECONDS)
        .context("bounded descriptor-relative reclaim failed")?;
    Ok(())
}

fn scan_caches(
    root: &Path,
    apply: bool,
    budget: &mut ScanBudget,
    candidates: &mut Vec<Candidate>,
    refusals: &mut Vec<Refusal>,
    categories: &mut BTreeMap<&'static str, CategoryState>,
) {
    let summary = categories.entry("regenerable_caches").or_default();
    for rel in ALLOWLISTED_CACHES {
        if let Some(limit) = budget.visit() {
            summary.coverage = summary.coverage.combine(limit);
            break;
        }
        let target = root.join(rel);
        match fs::symlink_metadata(&target) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                summary.coverage = summary.coverage.combine(Coverage::Unknown);
                continue;
            }
            Ok(meta) if meta.file_type().is_symlink() => {
                refusals.push(Refusal {
                    category: "regenerable_caches",
                    path: target.display().to_string(),
                    reason: "symlink_target",
                    detail: "allowlisted cache path is a symlink".into(),
                });
                continue;
            }
            Ok(_) => {}
        }
        let (bytes, cov, saw_unsafe) =
            measure_dir_bounded(root, &target, "regenerable_caches", budget, refusals);
        summary.coverage = summary.coverage.combine(cov);
        if cov != Coverage::Complete {
            if apply {
                refusals.push(Refusal {
                    category: "regenerable_caches",
                    path: target.display().to_string(),
                    reason: "budget_incomplete",
                    detail: "incomplete scan cannot be auto-reclaimed".into(),
                });
            }
            continue;
        }
        if saw_unsafe {
            continue;
        }
        let mut reclaimed = false;
        if apply {
            match reclaim_dir_safe(root, &target, budget.max_entries, budget.max_depth) {
                Ok(()) => {
                    reclaimed = true;
                    summary.reclaimed_bytes = summary.reclaimed_bytes.saturating_add(bytes);
                }
                Err(error) => {
                    refusals.push(Refusal {
                        category: "regenerable_caches",
                        path: target.display().to_string(),
                        reason: "reclaim_failed",
                        detail: format!("{error:#}"),
                    });
                }
            }
        }
        summary.candidate_count += 1;
        summary.estimated_bytes = summary.estimated_bytes.saturating_add(bytes);
        candidates.push(Candidate {
            category: "regenerable_caches",
            path: target.display().to_string(),
            estimated_bytes: bytes,
            action: "tier1_safe_reclaim",
            reclaimed,
        });
    }
}

fn load_active_lease_paths(
    root: &Path,
    state_dir: &Path,
    discovery: &mut ScanBudget,
    refusals: &mut Vec<Refusal>,
) -> (BTreeSet<PathBuf>, Coverage) {
    let mut paths = BTreeSet::new();
    let mut coverage = Coverage::Complete;
    if Instant::now() >= discovery.deadline {
        return (paths, Coverage::TimedOut);
    }

    let worker_leases_file = state_dir.join("worker-leases").join("leases.json");
    match managed_fs::regular_file(&worker_leases_file) {
        Ok(Some(_)) => match managed_fs::read_prefix(&worker_leases_file, MAX_LEASE_BYTES + 1)
            .and_then(|bytes| {
                ensure!(bytes.len() <= MAX_LEASE_BYTES, "worker leases exceed limit");
                Ok(serde_json::from_slice::<Vec<LeaseRecord>>(&bytes)?)
            }) {
            Ok(records) => {
                for record in records {
                    if record.state != LeaseState::Reaped
                        && let Some(dir) = record.ephemeral_dir
                        && let Ok(abs) = managed_fs::absolute(&dir)
                    {
                        paths.insert(abs);
                    }
                }
            }
            Err(error) => {
                coverage = Coverage::Unknown;
                refusals.push(Refusal {
                    category: "unowned_worktrees",
                    path: worker_leases_file.display().to_string(),
                    reason: "lease_store_unavailable",
                    detail: format!("worker lease store unreadable: {error:#}"),
                });
            }
        },
        Ok(None) => {}
        Err(error) => {
            coverage = Coverage::Unknown;
            refusals.push(Refusal {
                category: "unowned_worktrees",
                path: worker_leases_file.display().to_string(),
                reason: "lease_store_unavailable",
                detail: format!("worker lease store unsafe: {error:#}"),
            });
        }
    }

    for lease_dir in [
        state_dir.join("worktrees").join(".leases"),
        root.join(".treehouse").join(".leases"),
    ] {
        match fs::symlink_metadata(&lease_dir) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                coverage = Coverage::Unknown;
                refusals.push(Refusal {
                    category: "unowned_worktrees",
                    path: lease_dir.display().to_string(),
                    reason: "lease_store_unavailable",
                    detail: "worktree lease directory unreadable".into(),
                });
                continue;
            }
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                coverage = Coverage::Unknown;
                refusals.push(Refusal {
                    category: "unowned_worktrees",
                    path: lease_dir.display().to_string(),
                    reason: "symlink_target",
                    detail: "worktree lease directory is symlinked".into(),
                });
                continue;
            }
            Ok(_) => {}
        }
        let remaining = (discovery.max_entries - discovery.entries_visited).min(MAX_LEASE_FILES);
        let entries = match managed_fs::bounded_entries(&lease_dir, remaining + 1) {
            Ok(entries) => entries,
            Err(error) => {
                coverage = Coverage::Unknown;
                refusals.push(Refusal {
                    category: "unowned_worktrees",
                    path: lease_dir.display().to_string(),
                    reason: "lease_store_unavailable",
                    detail: format!("cannot list worktree leases: {error:#}"),
                });
                continue;
            }
        };
        for (index, entry) in entries.into_iter().enumerate() {
            if let Some(limit) = discovery.visit() {
                return (paths, coverage.combine(limit));
            }
            if index == MAX_LEASE_FILES {
                return (paths, Coverage::Truncated);
            }
            if entry.path().extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            match managed_fs::read_prefix(&entry.path(), MAX_LEASE_BYTES + 1).and_then(|bytes| {
                ensure!(bytes.len() <= MAX_LEASE_BYTES, "lease file too large");
                Ok(serde_json::from_slice::<WorktreeLeaseSnippet>(&bytes)?)
            }) {
                Ok(snippet) => {
                    if let Ok(abs) = managed_fs::absolute(&snippet.path) {
                        paths.insert(abs);
                    }
                }
                Err(error) => {
                    coverage = Coverage::Unknown;
                    refusals.push(Refusal {
                        category: "unowned_worktrees",
                        path: entry.path().display().to_string(),
                        reason: "lease_store_unavailable",
                        detail: format!("worktree lease invalid: {error:#}"),
                    });
                }
            }
        }
    }
    (paths, coverage)
}

fn set_category_coverage(
    categories: &mut BTreeMap<&'static str, CategoryState>,
    key: &'static str,
    coverage: Coverage,
) {
    let entry = categories.entry(key).or_default();
    entry.coverage = entry.coverage.combine(coverage);
}

#[allow(clippy::too_many_arguments)]
fn scan_worktrees(
    root: &Path,
    apply: bool,
    active_paths: &BTreeSet<PathBuf>,
    lease_coverage: Coverage,
    discovery: &mut ScanBudget,
    worktrees: &mut ScanBudget,
    scratch: &mut ScanBudget,
    candidates: &mut Vec<Candidate>,
    refusals: &mut Vec<Refusal>,
    tier2_proposals: &mut Vec<Tier2Proposal>,
    categories: &mut BTreeMap<&'static str, CategoryState>,
) {
    set_category_coverage(categories, "unowned_worktrees", lease_coverage);
    set_category_coverage(categories, "scratch_clones", lease_coverage);

    for rel in WORKTREE_ROOTS {
        if let Some(limit) = discovery.visit() {
            set_category_coverage(categories, "unowned_worktrees", limit);
            set_category_coverage(categories, "scratch_clones", limit);
            break;
        }
        let dir = root.join(rel);
        if check_no_symlinks_under_root(root, &dir).is_err() {
            refusals.push(Refusal {
                category: "unowned_worktrees",
                path: dir.display().to_string(),
                reason: "symlink_target",
                detail: "worktree root contains symlink".into(),
            });
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                set_category_coverage(categories, "unowned_worktrees", Coverage::Unknown);
                set_category_coverage(categories, "scratch_clones", Coverage::Unknown);
                refusals.push(Refusal {
                    category: "unowned_worktrees",
                    path: dir.display().to_string(),
                    reason: "budget_incomplete",
                    detail: format!("read worktree root failed: {error}"),
                });
                continue;
            }
        };
        let mut children = Vec::new();
        for entry in entries {
            if let Some(limit) = discovery.visit() {
                set_category_coverage(categories, "unowned_worktrees", limit);
                set_category_coverage(categories, "scratch_clones", limit);
                break;
            }
            match entry {
                Ok(entry) => children.push(entry.path()),
                Err(_) => {
                    set_category_coverage(categories, "unowned_worktrees", Coverage::Unknown);
                    set_category_coverage(categories, "scratch_clones", Coverage::Unknown);
                }
            }
        }
        children.sort();

        for child in children {
            if Instant::now() >= discovery.deadline {
                set_category_coverage(categories, "unowned_worktrees", Coverage::TimedOut);
                set_category_coverage(categories, "scratch_clones", Coverage::TimedOut);
                return;
            }
            if child
                .file_name()
                .is_some_and(|n| n == ".leases" || n == ".metadata_never_index")
            {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&child) else {
                set_category_coverage(categories, "unowned_worktrees", Coverage::Unknown);
                set_category_coverage(categories, "scratch_clones", Coverage::Unknown);
                continue;
            };
            if meta.file_type().is_symlink() {
                refusals.push(Refusal {
                    category: "unowned_worktrees",
                    path: child.display().to_string(),
                    reason: "symlink_target",
                    detail: "worktree entry is a symlink".into(),
                });
                continue;
            }
            if !meta.is_dir() {
                continue;
            }
            let abs_child = managed_fs::absolute(&child).unwrap_or_else(|_| child.clone());
            if active_paths.contains(&abs_child) {
                refusals.push(Refusal {
                    category: "unowned_worktrees",
                    path: child.display().to_string(),
                    reason: "active_lease",
                    detail: "protected by active worker or worktree lease".into(),
                });
                continue;
            }
            let git_marker = child.join(".git");
            let (category, budget) = match fs::symlink_metadata(&git_marker) {
                Ok(git_meta) if git_meta.file_type().is_symlink() => {
                    refusals.push(Refusal {
                        category: "unowned_worktrees",
                        path: git_marker.display().to_string(),
                        reason: "symlink_target",
                        detail: ".git marker is a symlink".into(),
                    });
                    continue;
                }
                Ok(git_meta) if git_meta.is_dir() => {
                    refusals.push(Refusal {
                        category: "unowned_worktrees",
                        path: child.display().to_string(),
                        reason: "primary_checkout",
                        detail: "full primary checkout (.git directory) refused".into(),
                    });
                    continue;
                }
                Ok(_) => match git_worktree_dirty(&child) {
                    Ok(false) => ("unowned_worktrees", &mut *worktrees),
                    Ok(true) => {
                        let (bytes, cov, _) = measure_dir_bounded(
                            root,
                            &child,
                            "unowned_worktrees",
                            worktrees,
                            refusals,
                        );
                        set_category_coverage(categories, "unowned_worktrees", cov);
                        refusals.push(Refusal {
                            category: "unowned_worktrees",
                            path: child.display().to_string(),
                            reason: "dirty_worktree",
                            detail: "dirty Git worktree refused; emitted Tier 2 proposal".into(),
                        });
                        tier2_proposals.push(build_tier2_proposal(
                            "dirty_worktree",
                            &format!(
                                "dirty worktree at {} requires owner review before removal",
                                child
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("worktree")
                            ),
                            bytes,
                        ));
                        continue;
                    }
                    Err(error) => {
                        set_category_coverage(categories, "unowned_worktrees", Coverage::Unknown);
                        refusals.push(Refusal {
                            category: "unowned_worktrees",
                            path: child.display().to_string(),
                            reason: "git_status_uncertain",
                            detail: format!("cannot verify clean worktree: {error:#}"),
                        });
                        continue;
                    }
                },
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    ("scratch_clones", &mut *scratch)
                }
                Err(_) => {
                    set_category_coverage(categories, "unowned_worktrees", Coverage::Unknown);
                    set_category_coverage(categories, "scratch_clones", Coverage::Unknown);
                    refusals.push(Refusal {
                        category: "unowned_worktrees",
                        path: child.display().to_string(),
                        reason: "git_status_uncertain",
                        detail: "cannot inspect .git marker".into(),
                    });
                    continue;
                }
            };

            let (bytes, cov, saw_unsafe) =
                measure_dir_bounded(root, &child, category, budget, refusals);
            let summary = categories.entry(category).or_default();
            summary.coverage = summary.coverage.combine(cov);
            if cov != Coverage::Complete || lease_coverage != Coverage::Complete {
                if apply {
                    refusals.push(Refusal {
                        category,
                        path: child.display().to_string(),
                        reason: "budget_incomplete",
                        detail: "incomplete scan or lease check blocks reclaim".into(),
                    });
                }
                continue;
            }
            if saw_unsafe {
                continue;
            }
            let mut reclaimed = false;
            if apply {
                // Re-verify active lease and clean Git state immediately prior to removal.
                let still_clean = if category == "unowned_worktrees" {
                    matches!(git_worktree_dirty(&child), Ok(false))
                } else {
                    true
                };
                if active_paths.contains(&abs_child) {
                    refusals.push(Refusal {
                        category,
                        path: child.display().to_string(),
                        reason: "active_lease",
                        detail: "lease became active prior to reclaim".into(),
                    });
                    continue;
                }
                if !still_clean {
                    refusals.push(Refusal {
                        category,
                        path: child.display().to_string(),
                        reason: "dirty_worktree",
                        detail: "worktree became dirty prior to reclaim".into(),
                    });
                    continue;
                }
                match reclaim_dir_safe(root, &child, budget.max_entries, budget.max_depth) {
                    Ok(()) => {
                        reclaimed = true;
                        summary.reclaimed_bytes = summary.reclaimed_bytes.saturating_add(bytes);
                    }
                    Err(error) => {
                        refusals.push(Refusal {
                            category,
                            path: child.display().to_string(),
                            reason: "reclaim_failed",
                            detail: format!("{error:#}"),
                        });
                    }
                }
            }
            summary.candidate_count += 1;
            summary.estimated_bytes = summary.estimated_bytes.saturating_add(bytes);
            candidates.push(Candidate {
                category,
                path: child.display().to_string(),
                estimated_bytes: bytes,
                action: "tier1_safe_reclaim",
                reclaimed,
            });
        }
    }
}

fn git_worktree_dirty(worktree: &Path) -> Result<bool> {
    let mut cmd = process::git_command(worktree);
    cmd.args(["status", "--porcelain"]);
    let output = process::bounded_output(&mut cmd, GIT_QUERY_SECONDS)
        .context("run git status --porcelain")?;
    Ok(!output.is_empty())
}

fn scan_expired_leases(
    state_dir: &Path,
    apply: bool,
    budget: &mut ScanBudget,
    candidates: &mut Vec<Candidate>,
    refusals: &mut Vec<Refusal>,
    categories: &mut BTreeMap<&'static str, CategoryState>,
) {
    let summary = categories.entry("expired_leases").or_default();
    if let Some(limit) = budget.visit() {
        summary.coverage = summary.coverage.combine(limit);
        return;
    }
    let leases_dir = state_dir.join("worker-leases");
    match worker_leases::reap(state_dir, None, None, apply) {
        Ok(report) => {
            for (task_id, err) in &report.errors {
                summary.coverage = Coverage::Unknown;
                refusals.push(Refusal {
                    category: "expired_leases",
                    path: format!("worker-lease:{task_id}"),
                    reason: "reclaim_failed",
                    detail: err.clone(),
                });
            }
            for action in report.actions {
                let reclaimed = apply && action.state == LeaseState::Reaped;
                summary.candidate_count += 1;
                candidates.push(Candidate {
                    category: "expired_leases",
                    path: format!("worker-lease:{}", action.task_id),
                    estimated_bytes: 0,
                    action: "tier1_safe_reclaim",
                    reclaimed,
                });
            }
        }
        Err(error) => {
            summary.coverage = summary.coverage.combine(Coverage::Unknown);
            refusals.push(Refusal {
                category: "expired_leases",
                path: leases_dir.display().to_string(),
                reason: "lease_store_unavailable",
                detail: format!("worker lease reap failed: {error:#}"),
            });
        }
    }
}

fn scan_cold_swap_holders(
    run_host_probe: bool,
    budget: &mut ScanBudget,
    candidates: &mut Vec<Candidate>,
    tier2_proposals: &mut Vec<Tier2Proposal>,
    categories: &mut BTreeMap<&'static str, CategoryState>,
) -> &'static str {
    let summary = categories.entry("cold_swap_holders").or_default();
    if let Some(limit) = budget.visit() {
        summary.coverage = summary.coverage.combine(limit);
        return "unknown";
    }
    if !run_host_probe {
        return "unknown";
    }
    if budget.remaining_ms() < 400 {
        summary.coverage = Coverage::Unknown;
        return "unknown";
    }
    let Ok(system) = probe::probe_local(false) else {
        summary.coverage = summary.coverage.combine(Coverage::Unknown);
        return "unknown";
    };
    let Some(attribution) = system.metrics.swap_attribution else {
        summary.coverage = Coverage::Unknown;
        return "unknown";
    };
    if system.metrics.process_sample_status == Some("partial") || attribution.cause == "unknown" {
        summary.coverage = Coverage::Unknown;
    }
    for proc in attribution.top_processes {
        summary.candidate_count += 1;
        summary.estimated_bytes = summary.estimated_bytes.saturating_add(proc.bytes);
        candidates.push(Candidate {
            category: "cold_swap_holders",
            path: format!("pid:{}", proc.pid),
            estimated_bytes: proc.bytes,
            action: "tier2_propose",
            reclaimed: false,
        });
        tier2_proposals.push(build_tier2_proposal(
            "process_holder",
            &format!(
                "review cold-swap holder {} (never killed automatically)",
                proc.command
            ),
            proc.bytes,
        ));
    }
    attribution.cause
}

fn scan_tracing_stores(
    root: &Path,
    state_dir: &Path,
    budget: &mut ScanBudget,
    candidates: &mut Vec<Candidate>,
    refusals: &mut Vec<Refusal>,
    tier2_proposals: &mut Vec<Tier2Proposal>,
    categories: &mut BTreeMap<&'static str, CategoryState>,
) {
    let summary = categories.entry("tracing_stores").or_default();
    let mut seen = BTreeSet::new();
    let mut targets: Vec<PathBuf> = TRACING_STORES.iter().map(|rel| root.join(rel)).collect();
    targets.push(state_dir.join("mlflow.db"));

    for path in targets {
        let abs = managed_fs::absolute(&path).unwrap_or(path);
        if !seen.insert(abs.clone()) {
            continue;
        }
        if let Some(limit) = budget.visit() {
            summary.coverage = summary.coverage.combine(limit);
            break;
        }
        match fs::symlink_metadata(&abs) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                summary.coverage = summary.coverage.combine(Coverage::Unknown);
                continue;
            }
            Ok(meta) if meta.file_type().is_symlink() => {
                refusals.push(Refusal {
                    category: "tracing_stores",
                    path: abs.display().to_string(),
                    reason: "symlink_target",
                    detail: "tracing store path is a symlink".into(),
                });
                continue;
            }
            Ok(meta) if meta.is_file() && meta.len() >= DB_PROPOSAL_THRESHOLD_BYTES => {
                let bytes = meta.len();
                summary.candidate_count += 1;
                summary.estimated_bytes = summary.estimated_bytes.saturating_add(bytes);
                candidates.push(Candidate {
                    category: "tracing_stores",
                    path: abs.display().to_string(),
                    estimated_bytes: bytes,
                    action: "tier2_propose",
                    reclaimed: false,
                });
                tier2_proposals.push(build_tier2_proposal(
                    "stateful_db_compaction",
                    &format!(
                        "tracing SQLite store exceeds 1 GiB ({} bytes); inspect retention and run manual compaction/vacuum",
                        bytes
                    ),
                    bytes,
                ));
            }
            Ok(_) => {}
        }
    }
}

fn build_tier2_proposal(
    category: &'static str,
    summary: &str,
    estimated_bytes: u64,
) -> Tier2Proposal {
    let prior_input = format!("{category}:{estimated_bytes}:{summary}");
    let prior_state_sha256 = keel::dispatch::sha256(prior_input.as_bytes());
    let id_input = format!("spec20:{prior_state_sha256}:{category}");
    let proposal_id = keel::dispatch::sha256(id_input.as_bytes());
    Tier2Proposal {
        proposal_id,
        prior_state_sha256,
        category,
        summary: summary.to_owned(),
        estimated_bytes,
        requires_owner_approval: true,
        automatic_execution_allowed: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn append_audit_receipt(
    state_dir: &Path,
    mode: &'static str,
    tier: &'static str,
    coverage: &'static str,
    elapsed_ms: u64,
    estimated_reclaimable_bytes: u64,
    reclaimed_bytes: u64,
    candidates: &[Candidate],
    refusals: &[Refusal],
    tier2_proposals: &[Tier2Proposal],
) -> Result<PathBuf> {
    managed_fs::create_private_directory(state_dir)?;
    let log_path = state_dir.join("housekeep-audit.jsonl");
    if let Ok(meta) = fs::symlink_metadata(&log_path) {
        ensure!(
            !meta.file_type().is_symlink() && meta.is_file(),
            "refusing unsafe housekeep audit log {}",
            log_path.display()
        );
    }
    let observed_unix_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let receipt = AuditReceipt {
        observed_unix_s,
        mode,
        tier,
        coverage,
        elapsed_ms,
        estimated_reclaimable_bytes,
        reclaimed_bytes,
        reclaimed_items: candidates
            .iter()
            .filter(|c| c.reclaimed)
            .map(|c| c.path.as_str())
            .collect(),
        refusals: refusals
            .iter()
            .map(|r| AuditRefusal {
                category: r.category,
                path: r.path.as_str(),
                reason: r.reason,
            })
            .collect(),
        tier2_proposal_ids: tier2_proposals
            .iter()
            .map(|p| p.proposal_id.as_str())
            .collect(),
    };
    let mut line = serde_json::to_vec(&receipt)?;
    line.push(b'\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .with_context(|| format!("open {}", log_path.display()))?;
    file.write_all(&line)?;
    file.sync_all()?;
    Ok(log_path)
}
