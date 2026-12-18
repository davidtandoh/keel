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

use crate::{jobs, managed_fs, ops_files, probe, process, sessions, terminal, worker_leases};

const DEFAULT_MAX_ENTRIES: usize = 16384;
const MAX_ENTRIES_CAP: usize = 65536;
const DEFAULT_DEADLINE_MS: u64 = 2000;
const DEFAULT_MAX_DEPTH: usize = 6;
const MAX_DEPTH_CAP: usize = 16;
const DB_PROPOSAL_THRESHOLD_BYTES: u64 = GIB;
const MAX_LEASE_FILES: usize = 1024;
const MAX_LEASE_BYTES: usize = 256 * 1024;
const MAX_CODEX_BYTES: usize = 1024 * 1024;
const MAX_CODEX_SCAN_BUDGET: usize = 128;
const GIT_QUERY_SECONDS: u64 = 2;
const RECLAIM_SECONDS: u64 = 5;
const SSH_HOUSEKEEP_SECONDS: u64 = 10;
const RECLAIM_SCRIPT: &str = include_str!("housekeep_reclaim.py");

const ALLOWLISTED_CACHES: &[&str] = &[
    ".npm/_cacache",
    ".npm/_npx",
    ".npm/_logs",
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
#[command(
    after_help = "Examples:\n  keel cleanup --dry-run\n  keel cleanup --config fleet.yaml --all-hosts --dry-run"
)]
pub struct Options {
    /// Read host policy from this fleet YAML.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Scan only this configured host ID.
    #[arg(long, conflicts_with = "all_hosts")]
    pub host: Option<String>,
    /// Scan every host in --config.
    #[arg(long, requires = "config")]
    pub all_hosts: bool,
    /// Preview only. Keep files and leases.
    #[arg(long, conflicts_with = "apply")]
    pub dry_run: bool,
    /// Apply approved targets with --tier safe.
    #[arg(long)]
    pub apply: bool,
    /// Select observe or safe.
    #[arg(long, value_enum, hide_possible_values = true, default_value_t = Tier::Observe)]
    pub tier: Tier,
    /// Print the cleanup report as JSON.
    #[arg(long)]
    pub json: bool,
    /// Override scan root (defaults to $HOME).
    #[arg(long)]
    pub root: Option<PathBuf>,
    /// Use this directory instead of $HOME/.keel.
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
    /// Cap entries scanned.
    #[arg(long, default_value_t = DEFAULT_MAX_ENTRIES)]
    pub max_entries: usize,
    /// Limit scan time in ms.
    #[arg(long, default_value_t = DEFAULT_DEADLINE_MS)]
    pub deadline_ms: u64,
    /// Limit directory traversal depth.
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

#[derive(Debug, Serialize)]
pub struct FleetReport {
    pub mode: &'static str,
    pub tier: &'static str,
    pub total_estimated_reclaimable_bytes: u64,
    pub total_reclaimed_bytes: u64,
    pub hosts: Vec<FleetHostOutcome>,
}

#[derive(Debug, Serialize)]
pub struct FleetHostOutcome {
    pub host_id: String,
    pub connection: &'static str,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TuneResourcesRequest {
    pub host_id: String,
    #[serde(default)]
    pub cold_swap_ceiling_mb: Option<u32>,
    #[serde(default)]
    pub yellow_max_background_workers: Option<u16>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TuneResourcesPlan {
    pub config_path: PathBuf,
    pub host_id: String,
    pub request: TuneResourcesRequest,
    pub prior_config_sha256: String,
    pub next_config_sha256: String,
    pub before_cold_swap_ceiling_mb: Option<u32>,
    pub after_cold_swap_ceiling_mb: Option<u32>,
    pub before_yellow_max_background_workers: u16,
    pub after_yellow_max_background_workers: u16,
    pub summary: String,
    #[serde(skip)]
    rendered_yaml: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TuneResourcesReceipt {
    pub status: &'static str,
    pub config_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<PathBuf>,
    pub prior_config_sha256: String,
    pub next_config_sha256: String,
    pub host_id: String,
    pub cold_swap_ceiling_mb: Option<u32>,
    pub yellow_max_background_workers: u16,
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
        let host_filter = options.host.as_deref().filter(|h| *h != "all");
        let fleet = options.config.as_deref().map(schema::load).transpose()?;
        if options.all_hosts && fleet.is_none() {
            anyhow::bail!("--all-hosts requires --config");
        }
        return run_fleet(fleet.as_ref(), host_filter, &options, out);
    }
    let report = run_local(&options)?;
    if options.json {
        crate::json(out, &report)?;
    } else {
        render_human(&report, out)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn run_fleet(
    fleet: Option<&Fleet>,
    host_filter: Option<&str>,
    options: &Options,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let summary = collect_fleet_with_options(fleet, host_filter, options, run_remote_housekeep)?;
    if options.json {
        crate::json(out, &summary)?;
    } else {
        writeln!(
            out,
            "cleanup ({} / {})   {} hosts\n  {} estimated bytes, {} reclaimed bytes",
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

/// Collect housekeeping reports across the entire fleet or a single selected host.
pub fn collect_fleet_or_host(
    fleet: Option<&Fleet>,
    host_filter: Option<&str>,
    apply_safe: bool,
) -> Result<FleetReport> {
    let host_filter = host_filter.filter(|h| *h != "all");
    collect_fleet_or_host_with(fleet, host_filter, apply_safe, run_remote_housekeep)
}

/// Collect housekeeping reports across fleet or single host using a custom remote probe runner.
pub fn collect_fleet_or_host_with<F>(
    fleet: Option<&Fleet>,
    host_filter: Option<&str>,
    apply_safe: bool,
    probe_runner: F,
) -> Result<FleetReport>
where
    F: FnMut(&str, &Options) -> Result<serde_json::Value>,
{
    let options = Options {
        config: None,
        host: host_filter.map(str::to_owned),
        all_hosts: host_filter.is_none(),
        dry_run: !apply_safe,
        apply: apply_safe,
        tier: if apply_safe {
            Tier::Safe
        } else {
            Tier::Observe
        },
        json: true,
        root: None,
        state_dir: None,
        max_entries: DEFAULT_MAX_ENTRIES,
        deadline_ms: DEFAULT_DEADLINE_MS,
        max_depth: DEFAULT_MAX_DEPTH,
    };
    collect_fleet_with_options(fleet, host_filter, &options, probe_runner)
}

fn collect_fleet_with_options<F>(
    fleet: Option<&Fleet>,
    host_filter: Option<&str>,
    options: &Options,
    mut probe_runner: F,
) -> Result<FleetReport>
where
    F: FnMut(&str, &Options) -> Result<serde_json::Value>,
{
    let host_filter = host_filter.filter(|h| *h != "all");
    if options.apply && options.tier != Tier::Safe {
        bail!("--apply requires --tier safe; Tier 2 actions are proposal-only and never automatic");
    }
    let Some(fleet) = fleet else {
        if let Some(host_id) = host_filter {
            ensure!(
                host_id == "local",
                "unknown host '{host_id}' — pass --config <fleet.yaml>"
            );
        }
        let outcome = match run_local(options) {
            Ok(report) => FleetHostOutcome {
                host_id: "local".into(),
                connection: "local",
                status: "ok",
                report: serde_json::to_value(&report).ok(),
                error: None,
            },
            Err(error) => FleetHostOutcome {
                host_id: "local".into(),
                connection: "local",
                status: "unavailable",
                report: None,
                error: Some(format!("{error:#}")),
            },
        };
        let estimated = outcome
            .report
            .as_ref()
            .and_then(|v| v["estimated_reclaimable_bytes"].as_u64())
            .unwrap_or(0);
        let reclaimed = outcome
            .report
            .as_ref()
            .and_then(|v| v["reclaimed_bytes"].as_u64())
            .unwrap_or(0);
        return Ok(FleetReport {
            mode: if options.apply { "apply" } else { "dry_run" },
            tier: options.tier.label(),
            total_estimated_reclaimable_bytes: estimated,
            total_reclaimed_bytes: reclaimed,
            hosts: vec![outcome],
        });
    };

    if let Some(host_id) = host_filter {
        ensure!(
            fleet.hosts.contains_key(host_id),
            "unknown host '{host_id}' — run keel host list"
        );
    }
    let selected: Vec<_> = fleet
        .hosts
        .iter()
        .filter(|(id, _)| host_filter.is_none_or(|target| target == id.as_str()))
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
            Connection::Ssh { identity } => match probe_runner(identity, options) {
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
    Ok(FleetReport {
        mode: if options.apply { "apply" } else { "dry_run" },
        tier: options.tier.label(),
        total_estimated_reclaimable_bytes: total_estimated,
        total_reclaimed_bytes: total_reclaimed,
        hosts: outcomes,
    })
}

const REMOTE_HOUSEKEEP_SHELL: &str = r#"
set -eu
tier=$1
mode=$2
for extra_dir in "${HOME:-}/.local/bin" "${HOME:-}/.cargo/bin" /opt/homebrew/bin /usr/local/bin; do
  if [ -d "$extra_dir" ]; then
    case ":$PATH:" in
      *":$extra_dir:"*) ;;
      *) PATH="$PATH:$extra_dir" ;;
    esac
  fi
done
export PATH
if command -v keel >/dev/null 2>&1; then
  exec keel housekeep --json --tier "$tier" "$mode"
fi
if [ "$mode" = "--apply" ]; then
  printf 'keel binary is required on remote host for --apply\n' >&2
  exit 1
fi
exec python3 -B -c '
import json, os, pathlib, time
started = time.monotonic()
deadline = started + 1.8
home = pathlib.Path(os.environ["HOME"])
caches = [".npm/_cacache", ".npm/_npx", ".npm/_logs", ".cache/uv", ".cache/pnpm", "Library/Caches/pnpm"]
candidates = []
max_entries = 16384
visited = 0
cov_caches = "complete"
for rel in caches:
    p = home / rel
    if not p.exists() or p.is_symlink():
        continue
    cache_bytes = 0
    stack = [p]
    while stack:
        if time.monotonic() >= deadline:
            cov_caches = "timed_out"; break
        if visited >= max_entries:
            cov_caches = "truncated"; break
        d = stack.pop()
        try:
            with os.scandir(d) as it:
                for entry in it:
                    visited += 1
                    if visited > max_entries:
                        cov_caches = "truncated"; break
                    if entry.is_symlink():
                        continue
                    if entry.is_dir(follow_symlinks=False):
                        stack.append(pathlib.Path(entry.path))
                    elif entry.is_file(follow_symlinks=False):
                        cache_bytes += entry.stat(follow_symlinks=False).st_size
        except OSError:
            cov_caches = "unknown"
    if cov_caches == "complete":
        candidates.append(dict(category="regenerable_caches", path=str(p), estimated_bytes=cache_bytes, action="tier1_safe_reclaim", reclaimed=False))
elapsed = int((time.monotonic() - started) * 1000)
total = sum(c["estimated_bytes"] for c in candidates)
print(json.dumps(dict(
    mode="dry_run", tier="observe", coverage=cov_caches, elapsed_ms=elapsed,
    estimated_reclaimable_bytes=total, reclaimed_bytes=0, pressure_cause="unknown",
    categories=[dict(category="regenerable_caches", coverage=cov_caches, candidate_count=len(candidates), estimated_reclaimable_bytes=total, reclaimed_bytes=0)],
    candidates=candidates, refusals=[], tier2_proposals=[]
)))
'
"#;

fn run_remote_housekeep(identity: &str, options: &Options) -> Result<serde_json::Value> {
    let tier = options.tier.label();
    let mode = if options.apply {
        "--apply"
    } else {
        "--dry-run"
    };
    let remote_cmd = format!(
        "LC_ALL=C sh -c {} keel-housekeep {} {}",
        process::shell_word(REMOTE_HOUSEKEEP_SHELL),
        process::shell_word(tier),
        process::shell_word(mode),
    );
    let mut cmd = keel::ssh::ssh_command(identity, 5, &remote_cmd)?;
    let output = process::bounded_output(&mut cmd, SSH_HOUSEKEEP_SECONDS)?;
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
        "cleanup [{} / {}] coverage={} elapsed={}ms\n  estimated={}B reclaimed={}B",
        report.mode,
        report.tier,
        report.coverage,
        report.elapsed_ms,
        report.estimated_reclaimable_bytes,
        report.reclaimed_bytes
    )?;
    if report.coverage == "unknown" {
        writeln!(
            out,
            "  Some categories lack evidence. Totals cover observed candidates only."
        )?;
    }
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
    run_local_with_system(options, options.root.is_none(), None)
}

pub(crate) fn run_local_with_system(
    options: &Options,
    probe_swap: bool,
    system_override: Option<&probe::System>,
) -> Result<Report> {
    let started = Instant::now();
    let root = resolve_safe_root(options.root.as_deref())?;
    let state_dir = resolve_state_dir(options.state_dir.as_deref(), options.root.as_deref())?;
    let [
        mut leases,
        mut swap,
        mut tracing,
        mut codex,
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
            MAX_CODEX_SCAN_BUDGET,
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
        &state_dir,
        options.apply,
        &mut caches,
        &mut candidates,
        &mut refusals,
        &mut categories,
    );

    // 2. Load active leases (fail closed for worktree deletion if corrupted)
    let (active_paths, lease_coverage) =
        load_active_lease_paths(&root, &state_dir, &mut discovery, &mut refusals);

    // 3. Unowned worktrees and scratch clones (including broken Git worktrees)
    scan_worktrees(
        &root,
        &state_dir,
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

    // 5. Dead Codex project entries in ~/.codex/config.toml
    scan_dead_codex_projects(
        &root,
        options.root.is_some(),
        options.apply,
        &mut codex,
        &mut candidates,
        &mut refusals,
        &mut categories,
    );

    // 6. Cold-swap holders (Tier 2 proposal-only; skipped on isolated --root test scans unless overridden)
    let pressure_cause = scan_cold_swap_holders(
        probe_swap,
        system_override,
        &mut swap,
        &mut candidates,
        &mut tier2_proposals,
        &mut categories,
    );

    // 7. Stateful tracing stores (Tier 2 proposal-only)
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
        "dead_codex_projects",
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
    state_dir: &Path,
    kind: &str,
    max_entries: usize,
    max_depth: usize,
) -> Result<()> {
    check_no_symlinks_under_root(root, target)?;
    let lease_dirs = [
        state_dir
            .join("worktrees")
            .join(".leases")
            .display()
            .to_string(),
        root.join(".treehouse")
            .join(".leases")
            .display()
            .to_string(),
    ];
    let policy = serde_json::json!({
        "kind": kind,
        "state_dir": state_dir.display().to_string(),
        "lease_dirs": lease_dirs,
    })
    .to_string();
    let mut cmd = Command::new(python_executable());
    cmd.args(["-IBS", "-c", RECLAIM_SCRIPT])
        .arg(root)
        .arg(target)
        .arg(max_entries.min(MAX_ENTRIES_CAP).to_string())
        .arg(max_depth.min(MAX_DEPTH_CAP).to_string())
        .arg("apply")
        .arg(policy);
    process::bounded_output(&mut cmd, RECLAIM_SECONDS)
        .context("bounded descriptor-relative reclaim failed")?;
    Ok(())
}

fn scan_caches(
    root: &Path,
    state_dir: &Path,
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
            match reclaim_dir_safe(
                root,
                &target,
                state_dir,
                "dir",
                budget.max_entries,
                budget.max_depth,
            ) {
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
    state_dir: &Path,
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
            let (category, budget, reclaim_kind) = match fs::symlink_metadata(&git_marker) {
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
                    Ok(false) => ("unowned_worktrees", &mut *worktrees, "clean_worktree"),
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
                        if matches!(is_broken_git_worktree(&child), Ok(true)) {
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
                                reason: "git_status_uncertain",
                                detail: "broken Git worktree refused by Tier 1 (uncertain Git status); emitted Tier 2 proposal".into(),
                            });
                            candidates.push(Candidate {
                                category: "unowned_worktrees",
                                path: child.display().to_string(),
                                estimated_bytes: bytes,
                                action: "tier2_propose",
                                reclaimed: false,
                            });
                            tier2_proposals.push(build_tier2_proposal(
                                "uncertain_git_status",
                                &format!(
                                    "broken Git worktree at {} has uncertain Git status and requires owner review before removal",
                                    child
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("worktree")
                                ),
                                bytes,
                            ));
                            continue;
                        } else {
                            set_category_coverage(
                                categories,
                                "unowned_worktrees",
                                Coverage::Unknown,
                            );
                            refusals.push(Refusal {
                                category: "unowned_worktrees",
                                path: child.display().to_string(),
                                reason: "git_status_uncertain",
                                detail: format!("cannot verify clean worktree: {error:#}"),
                            });
                            continue;
                        }
                    }
                },
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    ("scratch_clones", &mut *scratch, "dir")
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
                let still_valid = match reclaim_kind {
                    "clean_worktree" => matches!(git_worktree_dirty(&child), Ok(false)),
                    _ => true,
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
                if !still_valid {
                    refusals.push(Refusal {
                        category,
                        path: child.display().to_string(),
                        reason: if reclaim_kind == "clean_worktree" {
                            "dirty_worktree"
                        } else {
                            "git_status_uncertain"
                        },
                        detail: "worktree state changed prior to reclaim".into(),
                    });
                    continue;
                }
                match reclaim_dir_safe(
                    root,
                    &child,
                    state_dir,
                    reclaim_kind,
                    budget.max_entries,
                    budget.max_depth,
                ) {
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

fn is_broken_git_worktree(worktree: &Path) -> Result<bool> {
    let git_file = worktree.join(".git");
    let Some(meta) = managed_fs::regular_file_without_links(&git_file)? else {
        return Ok(false);
    };
    if meta.len() > 4096 {
        return Ok(false);
    }
    let bytes = managed_fs::read_prefix(&git_file, 4096)?;
    let text = std::str::from_utf8(&bytes).unwrap_or("");
    let Some(raw) = text.trim().strip_prefix("gitdir:") else {
        return Ok(false);
    };
    let raw = raw.trim();
    if raw.is_empty() || raw.contains('\0') {
        return Ok(false);
    }
    let gitdir = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        worktree.join(raw)
    };
    Ok(matches!(fs::symlink_metadata(&gitdir), Err(e) if e.kind() == io::ErrorKind::NotFound))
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

#[derive(Deserialize)]
struct CodexProjectsDoc {
    #[serde(default)]
    projects: BTreeMap<String, toml::Table>,
}

fn is_missing_project_path(path: &Path) -> bool {
    ops_files::checked_path(path).is_ok()
        && matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
        && path
            .ancestors()
            .skip(1)
            .find_map(|parent| match fs::symlink_metadata(parent) {
                Ok(meta) => Some(meta.is_dir()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(_) => Some(false),
            })
            == Some(true)
}

fn prune_codex_projects_toml(body: &str, dead_projects: &[String]) -> Result<String> {
    let mut table = toml::from_str::<toml::Table>(body)?;
    let entries = table
        .get_mut("projects")
        .and_then(toml::Value::as_table_mut)
        .context("missing projects table")?;
    for key in dead_projects {
        entries.remove(key);
    }
    if entries.is_empty() {
        table.remove("projects");
    }
    let mut updated = String::with_capacity(body.len());
    let mut omit = false;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            omit = toml::from_str::<toml::Table>(trimmed)
                .ok()
                .and_then(|mut section| section.remove("projects"))
                .and_then(|value| value.as_table().and_then(|t| t.keys().next().cloned()))
                .is_some_and(|key| dead_projects.contains(&key));
        }
        if !omit || trimmed.is_empty() || trimmed.starts_with('#') {
            updated.push_str(line);
        }
    }
    ensure!(
        toml::from_str::<toml::Table>(&updated).is_ok_and(|actual| actual == table),
        "cannot prune Codex TOML layout without changing other settings"
    );
    Ok(updated)
}

fn scan_dead_codex_projects(
    root: &Path,
    isolated_root: bool,
    apply: bool,
    budget: &mut ScanBudget,
    candidates: &mut Vec<Candidate>,
    refusals: &mut Vec<Refusal>,
    categories: &mut BTreeMap<&'static str, CategoryState>,
) {
    let summary = categories.entry("dead_codex_projects").or_default();
    if let Some(limit) = budget.visit() {
        summary.coverage = summary.coverage.combine(limit);
        return;
    }
    let codex_dir = if isolated_root {
        root.join(".codex")
    } else {
        std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join(".codex"))
    };
    let codex_config = codex_dir.join("config.toml");
    if codex_config.starts_with(root) && check_no_symlinks_under_root(root, &codex_config).is_err()
    {
        refusals.push(Refusal {
            category: "dead_codex_projects",
            path: codex_config.display().to_string(),
            reason: "symlink_target",
            detail: "Codex config path contains a symlink".into(),
        });
        return;
    }
    match managed_fs::regular_file_without_links(&codex_config) {
        Ok(Some(_)) => {}
        Ok(None) => {
            if fs::symlink_metadata(&codex_config).is_ok() {
                refusals.push(Refusal {
                    category: "dead_codex_projects",
                    path: codex_config.display().to_string(),
                    reason: "symlink_target",
                    detail: "Codex config path is a symlink or non-regular file".into(),
                });
            }
            return;
        }
        Err(_) => {
            summary.coverage = Coverage::Unknown;
            return;
        }
    }
    let Ok(bytes) = managed_fs::read_prefix(&codex_config, MAX_CODEX_BYTES + 1) else {
        summary.coverage = Coverage::Unknown;
        return;
    };
    if bytes.len() > MAX_CODEX_BYTES {
        summary.coverage = Coverage::Truncated;
        refusals.push(Refusal {
            category: "dead_codex_projects",
            path: codex_config.display().to_string(),
            reason: "budget_incomplete",
            detail: "Codex config exceeds 1 MiB".into(),
        });
        return;
    }
    let Ok(body) = std::str::from_utf8(&bytes) else {
        summary.coverage = Coverage::Unknown;
        return;
    };
    let Ok(parsed) = toml::from_str::<CodexProjectsDoc>(body) else {
        summary.coverage = Coverage::Unknown;
        return;
    };
    let mut dead_projects = Vec::new();
    for key in parsed.projects.into_keys() {
        if let Some(limit) = budget.visit() {
            summary.coverage = summary.coverage.combine(limit);
            break;
        }
        let path = Path::new(&key);
        if path.is_absolute()
            && !path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            && path.parent().is_some()
            && key.len() <= 4096
            && !key.contains('\0')
            && is_missing_project_path(path)
        {
            dead_projects.push(key);
        }
    }
    if dead_projects.is_empty() {
        return;
    }
    let mut reclaimed_all = false;
    if apply && summary.coverage == Coverage::Complete {
        let result = (|| -> Result<()> {
            ensure!(
                dead_projects
                    .iter()
                    .all(|p| is_missing_project_path(Path::new(p))),
                "Codex project path changed before prune"
            );
            let updated = prune_codex_projects_toml(body, &dead_projects)?;
            managed_fs::write_with_backup(&codex_config, updated.as_bytes(), MAX_CODEX_BYTES)?;
            Ok(())
        })();
        match result {
            Ok(()) => reclaimed_all = true,
            Err(error) => {
                refusals.push(Refusal {
                    category: "dead_codex_projects",
                    path: codex_config.display().to_string(),
                    reason: "reclaim_failed",
                    detail: format!("{error:#}"),
                });
            }
        }
    }
    for project in dead_projects {
        summary.candidate_count += 1;
        candidates.push(Candidate {
            category: "dead_codex_projects",
            path: project,
            estimated_bytes: 0,
            action: "tier1_safe_reclaim",
            reclaimed: reclaimed_all,
        });
    }
}

fn scan_cold_swap_holders(
    run_host_probe: bool,
    system_override: Option<&probe::System>,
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
    let owned_system;
    let system = if let Some(system) = system_override {
        system
    } else {
        if !run_host_probe {
            return "unknown";
        }
        if budget.remaining_ms() < 400 {
            summary.coverage = Coverage::Unknown;
            return "unknown";
        }
        let secs = budget.remaining_ms().div_ceil(1000).clamp(1, 2);
        let Ok(probed) = probe::diagnostic(process::Target::local(), secs) else {
            summary.coverage = summary.coverage.combine(Coverage::Unknown);
            return "unknown";
        };
        owned_system = probed;
        &owned_system
    };
    let Some(attribution) = system.metrics.swap_attribution.as_ref() else {
        if system.metrics.swap_used_bytes.is_some() {
            return "normal";
        }
        summary.coverage = Coverage::Unknown;
        return "unknown";
    };
    if system.metrics.process_sample_status == Some("partial") || attribution.cause == "unknown" {
        summary.coverage = Coverage::Unknown;
    }
    for proc in &attribution.top_processes {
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

/// Preview guarded updates to `cold_swap_ceiling_mb` and `yellow_max_background_workers` in `fleet.yaml`.
pub fn preview_tune_resources(
    config_path: &Path,
    request: &TuneResourcesRequest,
) -> Result<TuneResourcesPlan> {
    ensure!(
        request.cold_swap_ceiling_mb.is_some() || request.yellow_max_background_workers.is_some(),
        "specify at least one of cold_swap_ceiling_mb or yellow_max_background_workers"
    );
    let config_path = managed_fs::absolute(config_path)?;
    let (fleet, source) = schema::load_with_source(&config_path)?;
    let host = fleet
        .hosts
        .get(&request.host_id)
        .with_context(|| format!("unknown host '{}'", request.host_id))?;
    let prior_config_sha256 = keel::dispatch::sha256(source.as_bytes());
    let (_, mut doc) = schema::parse_document(&source)?;
    let hosts_map = doc
        .get_mut("hosts")
        .and_then(serde_yaml_ng::Value::as_mapping_mut)
        .context("fleet config has no hosts mapping")?;
    let host_entry = hosts_map
        .get_mut(serde_yaml_ng::Value::String(request.host_id.clone()))
        .and_then(serde_yaml_ng::Value::as_mapping_mut)
        .context("host entry must be a mapping")?;
    let resources_key = serde_yaml_ng::Value::String("resources".into());
    if !host_entry.contains_key(&resources_key) {
        host_entry.insert(
            resources_key.clone(),
            serde_yaml_ng::Value::Mapping(serde_yaml_ng::Mapping::new()),
        );
    }
    let resources_map = host_entry
        .get_mut(&resources_key)
        .and_then(serde_yaml_ng::Value::as_mapping_mut)
        .context("host resources must be a mapping")?;
    if let Some(ceiling) = request.cold_swap_ceiling_mb {
        resources_map.insert(
            serde_yaml_ng::Value::String("cold_swap_ceiling_mb".into()),
            serde_yaml_ng::Value::Number(ceiling.into()),
        );
    }
    if let Some(workers) = request.yellow_max_background_workers {
        resources_map.insert(
            serde_yaml_ng::Value::String("yellow_max_background_workers".into()),
            serde_yaml_ng::Value::Number(workers.into()),
        );
    }
    let rendered_yaml = serde_yaml_ng::to_string(&doc)?;
    let updated_fleet =
        schema::parse(&rendered_yaml).context("updated resources failed schema validation")?;
    let updated_host = updated_fleet
        .hosts
        .get(&request.host_id)
        .context("updated host missing after schema parse")?;
    let next_config_sha256 = keel::dispatch::sha256(rendered_yaml.as_bytes());
    let summary = format!(
        "Tune {} resources: cold_swap_ceiling_mb {:?} -> {:?}, yellow_max_background_workers {} -> {}",
        request.host_id,
        host.resources.cold_swap_ceiling_mb,
        updated_host.resources.cold_swap_ceiling_mb,
        host.resources.yellow_max_background_workers,
        updated_host.resources.yellow_max_background_workers,
    );
    Ok(TuneResourcesPlan {
        config_path,
        host_id: request.host_id.clone(),
        request: request.clone(),
        prior_config_sha256,
        next_config_sha256,
        before_cold_swap_ceiling_mb: host.resources.cold_swap_ceiling_mb,
        after_cold_swap_ceiling_mb: updated_host.resources.cold_swap_ceiling_mb,
        before_yellow_max_background_workers: host.resources.yellow_max_background_workers,
        after_yellow_max_background_workers: updated_host.resources.yellow_max_background_workers,
        summary,
        rendered_yaml,
    })
}

/// Apply a SHA-256-bound resource tuning plan atomically via `managed_fs::write_with_backup`.
pub fn apply_tune_resources(plan: &TuneResourcesPlan) -> Result<TuneResourcesReceipt> {
    let config_path = managed_fs::absolute(&plan.config_path)?;
    let (_, current_source) = schema::load_with_source(&config_path)?;
    let current_sha = keel::dispatch::sha256(current_source.as_bytes());
    ensure!(
        current_sha == plan.prior_config_sha256,
        "fleet config changed since tune plan was generated"
    );
    let recomputed = preview_tune_resources(&config_path, &plan.request)?;
    ensure!(
        recomputed.next_config_sha256 == plan.next_config_sha256,
        "rendered fleet config changed since tune plan was generated"
    );
    let parent = config_path
        .parent()
        .context("fleet config has no parent directory")?;
    managed_fs::create_private_directory(parent)?;
    let _lock = managed_fs::lock_directory(parent, false)?;
    let backup_path = managed_fs::write_with_backup(
        &config_path,
        recomputed.rendered_yaml.as_bytes(),
        schema::MAX_CONFIG_BYTES,
    )?;
    Ok(TuneResourcesReceipt {
        status: "applied",
        config_path,
        backup_path,
        prior_config_sha256: plan.prior_config_sha256.clone(),
        next_config_sha256: recomputed.next_config_sha256,
        host_id: plan.host_id.clone(),
        cold_swap_ceiling_mb: recomputed.after_cold_swap_ceiling_mb,
        yellow_max_background_workers: recomputed.after_yellow_max_background_workers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "keel-housekeep-unit-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn cold_swap_holders_wire_top_processes_into_tier2_proposals() {
        let dir = temp_dir("swap");
        let state = dir.join("state");
        fs::create_dir_all(&state).unwrap();
        let mut opts = dry_run_options();
        opts.root = Some(dir.clone());
        opts.state_dir = Some(state);
        let system = probe::System {
            hostname: "fixture".into(),
            os: "Darwin".into(),
            arch: "arm64".into(),
            metrics: probe::Metrics {
                swap_used_bytes: Some(2 * GIB),
                swap_attribution: Some(probe::SwapAttribution {
                    cause: "cold_process_swap",
                    summary: "Cold swap in browser".into(),
                    psi_some_avg10: None,
                    memory_free_percent: Some(52),
                    shmem_bytes: None,
                    tmpfs_tmp_bytes: None,
                    process_swap_bytes: None,
                    compressor_stored_bytes: Some(2 * GIB),
                    top_processes: vec![probe::SwapProcess {
                        pid: 4242,
                        command: "BrowserHelper".into(),
                        bytes: 512 * schema::MIB,
                    }],
                }),
                ..probe::Metrics::default()
            },
            tools: None,
            extra_tools: None,
            tailscale: None,
        };
        let report = run_local_with_system(&opts, true, Some(&system)).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(report.pressure_cause, "cold_process_swap");
        let holders = report
            .categories
            .iter()
            .find(|c| c.category == "cold_swap_holders")
            .unwrap();
        assert_eq!(holders.coverage, "complete");
        assert_eq!(holders.candidate_count, 1);
        assert_eq!(holders.estimated_reclaimable_bytes, 512 * schema::MIB);
        assert!(
            report
                .tier2_proposals
                .iter()
                .any(|p| p.category == "process_holder" && p.summary.contains("BrowserHelper"))
        );
    }

    #[test]
    fn tune_resources_and_fleet_collect_enforce_digest_and_host_filter() {
        let dir = temp_dir("tune");
        let cfg = dir.join("fleet.yaml");
        fs::write(
            &cfg,
            "schema_version: '2'\nrung: 3\nhosts:\n  local:\n    profile: laptop\n    connection: {kind: local}\n  worker:\n    profile: linux-worker\n    connection: {kind: ssh, identity: worker.example}\n",
        )
        .unwrap();
        let fleet = schema::load(&cfg).unwrap();
        let remote_only =
            collect_fleet_or_host_with(Some(&fleet), Some("worker"), false, |id, _| {
                assert_eq!(id, "worker.example");
                Ok(serde_json::json!({
                    "estimated_reclaimable_bytes": 1234,
                    "reclaimed_bytes": 0
                }))
            })
            .unwrap();
        assert_eq!(remote_only.hosts.len(), 1);
        assert_eq!(remote_only.total_estimated_reclaimable_bytes, 1234);

        let plan = preview_tune_resources(
            &cfg,
            &TuneResourcesRequest {
                host_id: "local".into(),
                cold_swap_ceiling_mb: Some(4096),
                yellow_max_background_workers: Some(1),
            },
        )
        .unwrap();
        let receipt = apply_tune_resources(&plan).unwrap();
        assert_eq!(receipt.status, "applied");
        assert!(receipt.backup_path.is_some());
        assert!(apply_tune_resources(&plan).is_err());

        let reloaded = schema::load(&cfg).unwrap();
        assert_eq!(
            reloaded.hosts["local"].resources.cold_swap_ceiling_mb,
            Some(4096)
        );
        assert_eq!(
            reloaded.hosts["local"]
                .resources
                .yellow_max_background_workers,
            1
        );
        let _ = fs::remove_dir_all(&dir);
        let _ = collect_fleet_or_host(None, Some("unknown-host"), false);
    }
}
