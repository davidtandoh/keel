//! Spec 20 tiered host housekeeping (`Observe`, `Safe Auto-Reclaim`, and `Propose & Approve`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};

use keel::reaper::{LeaseRecord, LeaseState};
use keel::schema::{self, Connection, Fleet, GIB};

use crate::workspace_settings::{self, Settings};
use crate::{managed_fs, ops_files, probe, process, sessions, terminal, worker_leases};

pub(crate) mod caches;
mod containers;
mod discovery;
mod engine;
mod holders;
mod workspace;
pub(crate) mod worktrees;

use holders::Holders;
use worktrees::WorktreeBuckets;

/// Bounded scans visit at most this many entries unless `--full` is set.
const DEFAULT_MAX_ENTRIES: usize = 2_000_000;
/// Interactive default: large enough for real workspaces, and any truncation
/// is reported as `truncated: true` rather than empty-as-clean.
const DEFAULT_BUDGET_MS: u64 = 20_000;
/// Studio and decision snapshots run inline, so they use a shorter budget.
const SNAPSHOT_BUDGET_MS: u64 = 5_000;
/// Deep enough for nested `node_modules` and build trees.
const DEFAULT_MAX_DEPTH: usize = 64;
/// Hard depth cap, also applied to `--full`, bounding descriptor-relative recursion.
const MAX_DEPTH_CAP: usize = 256;
/// Build outputs untouched for this many days are idle Tier 1 candidates.
const DEFAULT_IDLE_DAYS: u64 = 7;
/// Orphaned `keel-*` temp entries must be untouched this long and unheld.
const ORPHAN_TEMP_MIN_AGE_S: u64 = 24 * 60 * 60;
/// Container queries may take seconds; bounded scans skip them below this budget.
const CONTAINER_MIN_BUDGET_MS: u64 = 1_000;
/// Temp-root listing cap; a larger temp directory reports truncated coverage.
const MAX_TEMP_ENTRIES: usize = 65_536;
/// Hardlinked files tracked per target; bounds sizing memory to about 10 MiB.
/// Files beyond the cap are left out, so the estimate errs low.
const MAX_TRACKED_LINKS: usize = 262_144;
const DB_PROPOSAL_THRESHOLD_BYTES: u64 = GIB;
const MAX_LEASE_FILES: usize = 1024;
const MAX_LEASE_BYTES: usize = 256 * 1024;
const MAX_CODEX_BYTES: usize = 1024 * 1024;
const MAX_CODEX_SCAN_BUDGET: usize = 128;

/// Base reclaim timeout, extended by `RECLAIM_ENTRIES_PER_SECOND` for large trees.
const RECLAIM_SECONDS: u64 = 5;
/// Conservative unlink throughput on slow disks, used to size the reclaim timeout.
const RECLAIM_ENTRIES_PER_SECOND: u64 = 2_000;
/// Upper bound for one descriptor-relative reclaim subprocess.
const RECLAIM_MAX_SECONDS: u64 = 1_800;
/// Allow connection setup and JSON transfer in addition to the scan budget.
const SSH_MARGIN_SECONDS: u64 = 10;
const RECLAIM_SCRIPT: &str = include_str!("housekeep_reclaim.py");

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
    next_line_help = true,
    after_help = "Examples:\n  keel cleanup --dry-run\n  keel cleanup --full --workspace-root ~/work --json\n  keel cleanup --apply --tier safe --approve-merged-worktrees\n  keel cleanup --config fleet.yaml --all-hosts --dry-run\n\nWorkspace roots default to `roots` in ~/.config/keel/workspace.toml, then\nto existing ~/workspace, ~/projects, ~/src, ~/code, ~/repos and ~/dev.\nTemp roots default to $TMPDIR and /tmp; isolated --root scans skip them.\nTruncated scans are always reported."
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
    /// Replace the state directory (default ~/.keel, or $KEEL_STATE_DIR).
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
    /// Cap entries scanned.
    #[arg(long, default_value_t = DEFAULT_MAX_ENTRIES)]
    pub max_entries: usize,
    /// Scan time budget in ms.
    #[arg(long = "budget-ms", visible_alias = "deadline-ms", default_value_t = DEFAULT_BUDGET_MS)]
    pub budget_ms: u64,
    /// Scan without time or entry limits (depth stays capped).
    #[arg(long, conflicts_with_all = ["budget_ms", "max_entries"])]
    pub full: bool,
    /// Limit directory traversal depth.
    #[arg(long, default_value_t = DEFAULT_MAX_DEPTH)]
    pub max_depth: usize,
    /// Workspace root for build outputs and worktrees (repeatable).
    #[arg(long = "workspace-root", value_name = "DIR")]
    pub workspace_roots: Vec<PathBuf>,
    /// Extra root to search for worktrees (repeatable).
    #[arg(long = "worktree-root", value_name = "DIR")]
    pub worktree_roots: Vec<PathBuf>,
    /// Temp root for orphaned keel-* entries (repeatable).
    #[arg(long = "tmp-root", value_name = "DIR")]
    pub tmp_roots: Vec<PathBuf>,
    /// Days without changes before a build output counts as idle.
    #[arg(long, default_value_t = DEFAULT_IDLE_DAYS)]
    pub idle_days: u64,
    /// Remove idle build outputs anchored to a manifest.
    #[arg(long, requires = "apply")]
    pub approve_build_outputs: bool,
    /// Remove merged, clean, inactive Git worktrees.
    #[arg(long, requires = "apply")]
    pub approve_merged_worktrees: bool,
    /// Remove unmerged, clean, inactive Git worktrees.
    #[arg(long, requires = "apply")]
    pub approve_unmerged_worktrees: bool,
    /// Prune dangling container volumes (they may hold data).
    #[arg(long, alias = "approve-container-volumes", requires = "apply")]
    pub approve_docker_volumes: bool,
    /// Remove caches declared in workspace.toml.
    #[arg(long, requires = "apply")]
    pub approve_declared_caches: bool,
    /// Preview a commented workspace.toml. Add --apply to create it.
    #[arg(long, conflicts_with_all = ["host", "all_hosts"])]
    pub init_settings: bool,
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
    /// Tool that owns a cache or container candidate, such as `cargo` or `docker`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ecosystem: Option<String>,
}

/// A regenerable build directory, or a tagged cache directory, in a workspace root.
#[derive(Debug, Serialize)]
pub struct BuildOutput {
    pub path: String,
    pub project_root: String,
    pub manifest: String,
    pub bytes: u64,
    pub size_coverage: &'static str,
    pub age_s: Option<u64>,
    /// `idle`, `recent`, `active` (a live process is inside the project), or
    /// `unknown` (the process probe was incomplete).
    pub status: &'static str,
    /// `tier1` (idle, removable with approval), `tier2` (recent, review), or `protected`.
    pub tier: &'static str,
    pub removed: bool,
}

/// How the scan was bounded, so callers can tell complete from truncated.
#[derive(Debug, Serialize)]
pub struct ScanInfo {
    pub mode: &'static str,
    pub budget_ms: Option<u64>,
    pub max_entries: Option<usize>,
    pub max_depth: usize,
    pub workspace_roots: Vec<String>,
    pub worktree_roots: Vec<String>,
    pub tmp_roots: Vec<String>,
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
    /// True when any category stopped at the time, entry, or depth budget.
    pub truncated: bool,
    pub elapsed_ms: u64,
    pub scan: ScanInfo,
    /// Tier 1 bytes that `--apply --tier safe` reclaims without extra approval.
    pub estimated_reclaimable_bytes: u64,
    /// Bytes behind explicit approval flags (build outputs, worktrees, Docker volumes).
    pub approval_reclaimable_bytes: u64,
    pub reclaimed_bytes: u64,
    pub pressure_cause: &'static str,
    pub categories: Vec<CategorySummary>,
    pub candidates: Vec<Candidate>,
    pub refusals: Vec<Refusal>,
    pub tier2_proposals: Vec<Tier2Proposal>,
    pub build_outputs: Vec<BuildOutput>,
    pub worktree_buckets: WorktreeBuckets,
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
    deadline: Option<Instant>,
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
        let deadline = (!options.full).then(|| started + Duration::from_millis(options.budget_ms));
        let mut entries = if options.full {
            usize::MAX
        } else {
            options.max_entries.max(1)
        };
        let mut scans = N;
        // Allocate the fixed-size probes first. Divide all remaining entries evenly
        // across the directory scans.
        limits.map(|limit| {
            let max_entries = entries.div_ceil(scans).min(limit);
            entries -= max_entries;
            scans -= 1;
            Self {
                deadline,
                max_entries,
                max_depth: if options.full {
                    MAX_DEPTH_CAP
                } else {
                    options.max_depth.clamp(1, MAX_DEPTH_CAP)
                },
                entries_visited: 0,
            }
        })
    }

    /// The same limits with no entries used, for a repeat check before reclaim.
    fn renewed(&self) -> Self {
        Self {
            entries_visited: 0,
            ..*self
        }
    }

    fn remaining_ms(&self) -> u64 {
        self.deadline.map_or(u64::MAX, |deadline| {
            u64::try_from(
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis(),
            )
            .unwrap_or(u64::MAX)
        })
    }

    fn expired(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn visit(&mut self) -> Option<Coverage> {
        if self.expired() {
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
    if options.init_settings {
        let receipt = workspace_settings::init(options.root.as_deref(), options.apply)?;
        if options.json {
            crate::json(out, &receipt)?;
        } else {
            writeln!(
                out,
                "{}: {}\n\n{}",
                receipt["status"].as_str().unwrap_or_default(),
                terminal(receipt["path"].as_str().unwrap_or_default()),
                workspace_settings::TEMPLATE
            )?;
        }
        return Ok(ExitCode::SUCCESS);
    }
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
    let fleet = options.config.as_deref().map(schema::load).transpose()?;
    let report = run_local(&with_configured_roots(&options, fleet.as_ref()))?;
    if options.json {
        crate::json(out, &report)?;
    } else {
        render_human(&report, out)?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Add `cleanup.worktree_roots` from the fleet file to the requested roots.
pub(crate) fn with_configured_roots(options: &Options, fleet: Option<&Fleet>) -> Options {
    let mut options = options.clone();
    if let Some(cleanup) = fleet.and_then(|fleet| fleet.cleanup.as_ref()) {
        options
            .worktree_roots
            .extend(cleanup.worktree_roots.iter().map(PathBuf::from));
    }
    options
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
            if let Some(error) = &host.error {
                writeln!(out, "  {}", terminal(error))?;
            }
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
        host: host_filter.map(str::to_owned),
        all_hosts: host_filter.is_none(),
        dry_run: !apply_safe,
        apply: apply_safe,
        tier: if apply_safe {
            Tier::Safe
        } else {
            Tier::Observe
        },
        ..dry_run_options()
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
    let options = &with_configured_roots(options, fleet);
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
# Pass every option as a separate, literal argument.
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
  exec keel housekeep --json "$@"
fi
exit 127
"#;

fn remote_housekeep_command(options: &Options) -> Result<(String, u64)> {
    ensure!(
        !options.full,
        "remote --full is unsupported; specify --budget-ms"
    );
    let timeout = options.budget_ms.div_ceil(1000) + SSH_MARGIN_SECONDS;
    let mut args = vec![
        "--tier".to_owned(),
        options.tier.label().into(),
        if options.apply {
            "--apply"
        } else {
            "--dry-run"
        }
        .into(),
        "--budget-ms".into(),
        options.budget_ms.to_string(),
        "--max-entries".into(),
        options.max_entries.to_string(),
        "--max-depth".into(),
        options.max_depth.to_string(),
        "--idle-days".into(),
        options.idle_days.to_string(),
    ];
    for (flag, paths) in [
        ("--root", options.root.as_slice()),
        ("--state-dir", options.state_dir.as_slice()),
        ("--workspace-root", options.workspace_roots.as_slice()),
        ("--worktree-root", options.worktree_roots.as_slice()),
        ("--tmp-root", options.tmp_roots.as_slice()),
    ] {
        for path in paths {
            args.push(flag.into());
            args.push(path.to_str().context("remote roots must be UTF-8")?.into());
        }
    }
    for (flag, approved) in [
        ("--approve-build-outputs", options.approve_build_outputs),
        (
            "--approve-merged-worktrees",
            options.approve_merged_worktrees,
        ),
        (
            "--approve-unmerged-worktrees",
            options.approve_unmerged_worktrees,
        ),
        ("--approve-docker-volumes", options.approve_docker_volumes),
        ("--approve-declared-caches", options.approve_declared_caches),
    ] {
        if approved {
            args.push(flag.into());
        }
    }
    let words = args
        .iter()
        .map(|arg| process::shell_word(arg))
        .collect::<Vec<_>>()
        .join(" ");
    Ok((
        format!(
            "LC_ALL=C sh -c {} keel-housekeep {words}",
            process::shell_word(REMOTE_HOUSEKEEP_SHELL)
        ),
        timeout,
    ))
}

fn run_remote_housekeep(identity: &str, options: &Options) -> Result<serde_json::Value> {
    let (remote_cmd, timeout) = remote_housekeep_command(options)?;
    let mut cmd = keel::ssh::ssh_command(identity, 5, &remote_cmd)?;
    let (status, output) = process::bounded_output_status(&mut cmd, timeout)?;
    ensure!(
        status.code() != Some(127),
        "remote Keel is required; Python cannot enforce housekeeping options"
    );
    ensure!(
        status.success(),
        "remote Keel must support all requested cleanup flags (exit {status})"
    );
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
        "cleanup [{} / {}] coverage={} truncated={} scan={} elapsed={}ms\n  estimated={}B approval={}B reclaimed={}B",
        report.mode,
        report.tier,
        report.coverage,
        report.truncated,
        report.scan.mode,
        report.elapsed_ms,
        report.estimated_reclaimable_bytes,
        report.approval_reclaimable_bytes,
        report.reclaimed_bytes
    )?;
    if report.truncated {
        writeln!(
            out,
            "  Scan stopped at its budget. Rerun with --full or a larger --budget-ms for exact totals."
        )?;
    }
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
        for refusal in report
            .refusals
            .iter()
            .filter(|r| r.category == "live_worktrees")
        {
            writeln!(
                out,
                "  skipped {} ({})",
                terminal(&refusal.path),
                terminal(&refusal.detail)
            )?;
        }
    }
    if !report.tier2_proposals.is_empty() {
        writeln!(out, "  tier2_proposals={}", report.tier2_proposals.len())?;
    }
    for output in &report.build_outputs {
        writeln!(
            out,
            "  build {} [{} / {}] {}B ({})",
            terminal(&output.path),
            output.status,
            output.tier,
            output.bytes,
            output.manifest
        )?;
    }
    for worktree in report.worktree_buckets.all() {
        writeln!(
            out,
            "  worktree {} [{}] {}B ignored={}{}{}",
            terminal(&worktree.path),
            worktree.bucket,
            worktree.bytes,
            worktree
                .ignored_count
                .map_or_else(|| "unknown".into(), |n| n.to_string()),
            if worktree.reasons.is_empty() {
                ""
            } else {
                " reasons="
            },
            worktree.reasons.join(",")
        )?;
    }
    Ok(())
}

/// Bounded, read-only options for Studio, decisions, and MCP snapshots.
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
        budget_ms: SNAPSHOT_BUDGET_MS,
        full: false,
        max_depth: DEFAULT_MAX_DEPTH,
        workspace_roots: Vec::new(),
        worktree_roots: Vec::new(),
        tmp_roots: Vec::new(),
        idle_days: DEFAULT_IDLE_DAYS,
        approve_build_outputs: false,
        approve_merged_worktrees: false,
        approve_unmerged_worktrees: false,
        approve_docker_volumes: false,
        approve_declared_caches: false,
        init_settings: false,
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
    let isolated = options.root.is_some();
    let settings = workspace_settings::load(isolated.then_some(root.as_path()))?;
    let [
        mut leases,
        mut swap,
        mut tracing,
        mut codex,
        mut caches,
        mut lease_scan,
        mut scratch,
        mut temp,
        mut workspace_walk,
        mut builds,
        mut live,
    ] = ScanBudget::allocate(
        options,
        started,
        [
            1,
            1,
            TRACING_STORES.len() + 1,
            MAX_CODEX_SCAN_BUDGET,
            usize::MAX,
            usize::MAX,
            usize::MAX,
            usize::MAX,
            usize::MAX,
            usize::MAX,
            usize::MAX,
        ],
    );

    let mut findings = Findings::default();
    let tmp_roots = temp_roots(options);
    let workspace_roots = configured_roots(&options.workspace_roots, &settings, &root);
    let worktree_roots = discovery::worktree_roots(&options.worktree_roots, &root, &mut findings)?;
    let holders = ([&tmp_roots, &workspace_roots, &worktree_roots]
        .iter()
        .any(|roots| !roots.is_empty())
        || !settings.caches.is_empty())
    .then(Holders::probe);
    let holders = holders.unwrap_or_default();
    let ctx = ScanContext {
        home: &root,
        state_dir: &state_dir,
        apply: options.apply,
        holders: &holders,
        now: SystemTime::now(),
        owner_uid: fs::metadata(&root)?.uid(),
    };

    // 1. Regenerable ecosystem caches (environment ignored for isolated --root scans)
    let env_lookup = |name: &str| {
        if isolated {
            None
        } else {
            std::env::var_os(name)
        }
    };
    scan_caches(&root, env_lookup, &ctx, &mut caches, &mut findings);
    scan_declared_caches(
        &settings,
        &root,
        options.approve_declared_caches,
        &ctx,
        &mut caches,
        &mut findings,
    );

    // 2. Load active leases (fail closed for worktree deletion if corrupted)
    let active_leases =
        load_active_lease_paths(&root, &state_dir, &mut lease_scan, &mut findings.refusals);

    // 3. Extra worktree roots: collect checkouts, propose folders without Git
    let mut checkouts = discovery::scan_worktree_roots(
        &worktree_roots,
        &active_leases,
        &ctx,
        &mut scratch,
        &mut findings,
    );

    // 4. Expired worker leases
    scan_expired_leases(
        &state_dir,
        options.apply,
        &mut leases,
        &mut findings.candidates,
        &mut findings.refusals,
        &mut findings.categories,
    );

    // 5. Dead Codex project entries in ~/.codex/config.toml
    scan_dead_codex_projects(
        &root,
        isolated,
        options.apply,
        &mut codex,
        &mut findings.candidates,
        &mut findings.refusals,
        &mut findings.categories,
    );

    // 6. Cold-swap holders (Tier 2 proposal-only; skipped on isolated --root test scans unless overridden)
    let pressure_cause = scan_cold_swap_holders(
        probe_swap,
        system_override,
        &mut swap,
        &mut findings.candidates,
        &mut findings.tier2_proposals,
        &mut findings.categories,
    );

    // 7. Stateful tracing stores (Tier 2 proposal-only)
    scan_tracing_stores(
        &root,
        &state_dir,
        &mut tracing,
        &mut findings.candidates,
        &mut findings.refusals,
        &mut findings.tier2_proposals,
        &mut findings.categories,
    );

    // 8. Orphaned keel-* temp entries (Tier 1, age and live-process guarded)
    scan_orphan_temp(&tmp_roots, &ctx, &mut temp, &mut findings);

    // 9. Container build cache (Tier 1) and dangling volumes (approval); host scans
    // only, and skipped when the time budget cannot cover the engine query.
    if !isolated && temp.remaining_ms() >= CONTAINER_MIN_BUDGET_MS {
        scan_containers(
            options,
            settings.container_engine.as_deref(),
            &temp,
            &mut findings,
        );
    }

    // 10. Workspace build outputs and merge-aware live Git worktrees
    let mut walk = workspace::scan(
        &workspace_roots,
        &workspace::build_rules(&settings.build_rules),
        &mut workspace_walk,
    );
    if !options.tmp_roots.is_empty() {
        let mut scratch = workspace::workspace_roots(&options.tmp_roots, &root);
        scratch.retain(|dir| !workspace_roots.iter().any(|ws| dir.starts_with(ws)));
        let extra = workspace::scratch_gradle(&scratch, &mut workspace_walk);
        findings.cover("build_outputs", extra.coverage);
        walk.build_dirs.extend(
            extra
                .build_dirs
                .into_iter()
                .filter(|d| !workspace_roots.iter().any(|ws| d.path.starts_with(ws))),
        );
    }
    findings.cover("build_outputs", walk.coverage);
    findings.cover("live_worktrees", walk.coverage);
    let build_outputs =
        scan_build_outputs(walk.build_dirs, options, &ctx, &mut builds, &mut findings);
    checkouts.extend(walk.checkouts);
    let worktree_buckets = scan_live_worktrees(
        &checkouts,
        &discovery::ContainerBounds::new(&root, &workspace_roots, &state_dir),
        &active_leases,
        options,
        &ctx,
        &mut live,
        &mut findings,
    );

    let Findings {
        mut candidates,
        refusals,
        tier2_proposals,
        mut categories,
    } = findings;
    candidates.sort_by(|a, b| (a.category, &a.path).cmp(&(b.category, &b.path)));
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
        "orphan_temp",
        "container_caches",
        "build_outputs",
        "live_worktrees",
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

    let sum = |action: &str| {
        candidates
            .iter()
            .filter(|c| c.action == action)
            .fold(0_u64, |acc, c| acc.saturating_add(c.estimated_bytes))
    };
    let estimated_reclaimable_bytes = sum("tier1_safe_reclaim");
    let approval_reclaimable_bytes = build_outputs
        .iter()
        .filter(|b| b.tier == "tier1" && !b.removed)
        .map(|b| b.bytes)
        .chain(
            worktree_buckets
                .merged_clean
                .iter()
                .chain(&worktree_buckets.unmerged_clean)
                .filter(|w| !w.removed)
                .map(|w| w.bytes),
        )
        .fold(sum("tier2_approve"), u64::saturating_add);
    let reclaimed_bytes = candidates
        .iter()
        .filter(|c| c.reclaimed)
        .map(|c| c.estimated_bytes)
        .chain(build_outputs.iter().filter(|b| b.removed).map(|b| b.bytes))
        .chain(
            worktree_buckets
                .all()
                .filter(|w| w.removed)
                .map(|w| w.bytes),
        )
        .fold(0_u64, u64::saturating_add);
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mode = if options.apply { "apply" } else { "dry_run" };

    let audit_log_path = if options.apply {
        let path = append_audit_receipt(
            &state_dir,
            mode,
            options.tier.label(),
            overall_coverage.label(),
            elapsed_ms,
            estimated_reclaimable_bytes,
            reclaimed_bytes,
            candidates
                .iter()
                .filter(|c| c.reclaimed)
                .map(|c| c.path.as_str())
                .chain(
                    build_outputs
                        .iter()
                        .filter(|b| b.removed)
                        .map(|b| b.path.as_str()),
                )
                .chain(
                    worktree_buckets
                        .all()
                        .filter(|w| w.removed)
                        .map(|w| w.path.as_str()),
                )
                .collect(),
            &refusals,
            &tier2_proposals,
        )?;
        Some(path.display().to_string())
    } else {
        None
    };

    let display = |paths: &[PathBuf]| paths.iter().map(|p| p.display().to_string()).collect();
    Ok(Report {
        mode,
        tier: options.tier.label(),
        coverage: overall_coverage.label(),
        truncated: matches!(overall_coverage, Coverage::Truncated | Coverage::TimedOut),
        elapsed_ms,
        scan: ScanInfo {
            mode: if options.full { "full" } else { "bounded" },
            budget_ms: (!options.full).then_some(options.budget_ms),
            max_entries: (!options.full).then_some(options.max_entries),
            max_depth: leases.max_depth,
            workspace_roots: display(&workspace_roots),
            worktree_roots: display(&worktree_roots),
            tmp_roots: display(&tmp_roots),
        },
        estimated_reclaimable_bytes,
        approval_reclaimable_bytes,
        reclaimed_bytes,
        pressure_cause,
        categories: ordered_categories,
        candidates,
        refusals,
        tier2_proposals,
        build_outputs,
        worktree_buckets,
        audit_log_path,
    })
}

/// Workspace roots: command flags, then settings, then conventional directories.
fn configured_roots(flags: &[PathBuf], settings: &Settings, home: &Path) -> Vec<PathBuf> {
    if flags.is_empty() {
        let roots: Vec<PathBuf> = settings
            .roots
            .iter()
            .map(|path| workspace_settings::expand(path, home))
            .collect();
        workspace::workspace_roots(&roots, home)
    } else {
        workspace::workspace_roots(flags, home)
    }
}

/// Classify live worktrees below the configured workspace roots of `home` and
/// the configured extra roots. `keel inspect --clean` uses this so both commands
/// report the same buckets.
pub(crate) fn live_worktree_buckets(
    home: &Path,
    settings: &Settings,
    fleet: Option<&Fleet>,
) -> Result<WorktreeBuckets> {
    let options = with_configured_roots(&dry_run_options(), fleet);
    let [mut walk, mut scratch, mut live] =
        ScanBudget::allocate(&options, Instant::now(), [usize::MAX; 3]);
    let holders = Holders::probe();
    let state_dir = resolve_state_dir(None, None)?;
    let ctx = ScanContext {
        home,
        state_dir: &state_dir,
        apply: false,
        holders: &holders,
        now: SystemTime::now(),
        owner_uid: fs::metadata(home)?.uid(),
    };
    let mut findings = Findings::default();
    let roots = configured_roots(&[], settings, home);
    let extra = discovery::worktree_roots(&options.worktree_roots, home, &mut findings)?;
    let leases = load_active_lease_paths(home, &state_dir, &mut live, &mut findings.refusals);
    let mut checkouts =
        discovery::scan_worktree_roots(&extra, &leases, &ctx, &mut scratch, &mut findings);
    let rules = workspace::build_rules(&[]);
    checkouts.extend(workspace::scan(&roots, &rules, &mut walk).checkouts);
    Ok(scan_live_worktrees(
        &checkouts,
        &discovery::ContainerBounds::new(home, &roots, &state_dir),
        &leases,
        &options,
        &ctx,
        &mut live,
        &mut findings,
    ))
}

/// Findings accumulated by every category scanner in one run.
#[derive(Default)]
struct Findings {
    candidates: Vec<Candidate>,
    refusals: Vec<Refusal>,
    tier2_proposals: Vec<Tier2Proposal>,
    categories: BTreeMap<&'static str, CategoryState>,
}

impl Findings {
    fn cover(&mut self, category: &'static str, coverage: Coverage) {
        set_category_coverage(&mut self.categories, category, coverage);
    }

    fn refuse(
        &mut self,
        category: &'static str,
        path: &Path,
        reason: &'static str,
        detail: String,
    ) {
        self.refusals.push(Refusal {
            category,
            path: path.display().to_string(),
            reason,
            detail,
        });
    }

    /// Record an approval-gated category total and its batch proposal.
    fn approval(
        &mut self,
        category: &'static str,
        proposal: &'static str,
        items: &[(u64, bool)],
        summary: &str,
    ) {
        let state = self.categories.entry(category).or_default();
        for &(bytes, removed) in items {
            state.candidate_count += 1;
            state.estimated_bytes = state.estimated_bytes.saturating_add(bytes);
            if removed {
                state.reclaimed_bytes = state.reclaimed_bytes.saturating_add(bytes);
            }
        }
        let pending: Vec<u64> = items
            .iter()
            .filter(|(_, removed)| !removed)
            .map(|(b, _)| *b)
            .collect();
        if !pending.is_empty() {
            let bytes = pending.iter().fold(0_u64, |acc, b| acc.saturating_add(*b));
            self.tier2_proposals.push(build_tier2_proposal(
                proposal,
                &format!("{} {summary}", pending.len()),
                bytes,
            ));
        }
    }
}

/// Read-only inputs shared by the generic detectors.
struct ScanContext<'a> {
    /// Scanned home, whose default state directory may also hold leases.
    home: &'a Path,
    state_dir: &'a Path,
    apply: bool,
    holders: &'a Holders,
    now: SystemTime,
    /// Owner of the scan root; temp entries owned by anyone else are ignored.
    owner_uid: u32,
}

impl ScanContext<'_> {
    fn age_s(&self, newest: Option<SystemTime>) -> Option<u64> {
        newest.map(|t| self.now.duration_since(t).map_or(0, |d| d.as_secs()))
    }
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
    match (override_dir, override_root) {
        // An isolated scan ignores the environment, so it cannot reach host state.
        (None, Some(root)) => managed_fs::absolute(&keel::state_dir::default_in(root)),
        (explicit, _) => keel::state_dir::resolve(explicit),
    }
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

/// Result of one `lstat`-based, non-following directory measurement.
#[derive(Debug, Default)]
struct Measured {
    bytes: u64,
    entries: usize,
    newest_mtime: Option<SystemTime>,
    coverage: Coverage,
    /// Set when part of the tree could not be proven safe to reclaim.
    saw_unsafe: bool,
    /// Set when a `.git` entry exists anywhere below the target.
    saw_git: bool,
    /// Links still unseen per hardlinked inode; one target is one filesystem.
    links: HashMap<u64, u64>,
}

impl Measured {
    fn observe(&mut self, meta: &fs::Metadata) {
        self.entries += 1;
        if !meta.is_dir() && self.last_link(meta) {
            self.bytes = self.bytes.saturating_add(meta.len());
        }
        if let Ok(modified) = meta.modified() {
            self.newest_mtime = Some(self.newest_mtime.map_or(modified, |t| t.max(modified)));
        }
    }

    /// True once every link to the file is inside the target. Deleting fewer
    /// links frees nothing, so a file also linked elsewhere is never counted.
    fn last_link(&mut self, meta: &fs::Metadata) -> bool {
        if meta.nlink() <= 1 {
            return true;
        }
        if self.links.len() >= MAX_TRACKED_LINKS && !self.links.contains_key(&meta.ino()) {
            return false;
        }
        let unseen = self.links.entry(meta.ino()).or_insert(meta.nlink());
        *unseen = unseen.saturating_sub(1);
        *unseen == 0
    }
}

/// Size a target with `lstat` only. Internal symlinks are counted as links and
/// never followed, so they neither abort the scan nor leak outside the target.
/// Only a symlinked target root or path component is refused.
fn measure_dir_bounded(
    root: &Path,
    target: &Path,
    category: &'static str,
    budget: &mut ScanBudget,
    refusals: &mut Vec<Refusal>,
) -> Measured {
    let mut measured = Measured::default();
    let refuse = |refusals: &mut Vec<Refusal>, path: &Path, reason, detail: String| {
        refusals.push(Refusal {
            category,
            path: path.display().to_string(),
            reason,
            detail,
        });
    };
    if check_no_symlinks_under_root(root, target).is_err() {
        refuse(
            refusals,
            target,
            "symlink_target",
            "symlink component encountered in target path".into(),
        );
        measured.saw_unsafe = true;
        return measured;
    }
    let meta = match fs::symlink_metadata(target) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return measured,
        Err(error) => {
            refuse(
                refusals,
                target,
                "reclaim_failed",
                format!("stat failed: {error}"),
            );
            measured.coverage = Coverage::Unknown;
            measured.saw_unsafe = true;
            return measured;
        }
    };
    if meta.file_type().is_symlink() {
        refuse(
            refusals,
            target,
            "symlink_target",
            "target root is a symlink".into(),
        );
        measured.saw_unsafe = true;
        return measured;
    }
    measured.observe(&meta);
    if !meta.is_dir() {
        return measured;
    }
    let device = meta.dev();
    let mut stack = vec![(target.to_path_buf(), 0_usize)];
    'walk: while let Some((dir, depth)) = stack.pop() {
        if let Some(limit) = budget.visit() {
            measured.coverage = measured.coverage.combine(limit);
            break;
        }
        if depth > budget.max_depth {
            measured.coverage = measured.coverage.combine(Coverage::Truncated);
            measured.saw_unsafe = true;
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                measured.coverage = measured.coverage.combine(Coverage::Unknown);
                measured.saw_unsafe = true;
                refuse(
                    refusals,
                    &dir,
                    "budget_incomplete",
                    format!("read_dir failed: {error}"),
                );
                continue;
            }
        };
        for entry in entries {
            if let Some(limit) = budget.visit() {
                measured.coverage = measured.coverage.combine(limit);
                break 'walk;
            }
            let Ok(child_meta) =
                entry.and_then(|e| fs::symlink_metadata(e.path()).map(|m| (e.path(), m)))
            else {
                measured.coverage = measured.coverage.combine(Coverage::Unknown);
                measured.saw_unsafe = true;
                continue;
            };
            let (child, child_meta) = child_meta;
            measured.observe(&child_meta);
            measured.saw_git |= child
                .file_name()
                .is_some_and(|name| containers::is_git_entry(&name.to_string_lossy()));
            if child_meta.is_dir() {
                if child_meta.dev() != device {
                    measured.saw_unsafe = true;
                    refuse(
                        refusals,
                        &child,
                        "path_escape",
                        "mount point inside target refused".into(),
                    );
                    continue;
                }
                stack.push((child, depth + 1));
            }
        }
    }
    measured
}

fn python_executable() -> PathBuf {
    let standard = Path::new("/usr/bin/python3");
    if standard.is_file() {
        return standard.to_path_buf();
    }
    probe::local_executable("python3").unwrap_or_else(|| PathBuf::from("python3"))
}

/// What a reclaim target is, which decides the checks repeated before removal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReclaimKind {
    /// Tool-owned cache or temp entry.
    Dir,
    /// Untracked folder: refuse nested repositories and unrecognised state files.
    ScratchDir,
    /// Build output in a workspace: refuse nested repositories.
    BuildDir,
}

impl ReclaimKind {
    fn label(self) -> &'static str {
        match self {
            Self::Dir => "dir",
            Self::ScratchDir => "scratch_dir",
            Self::BuildDir => "build_dir",
        }
    }

    fn guard(self) -> serde_json::Value {
        match self {
            Self::Dir => serde_json::Value::Null,
            Self::ScratchDir => containers::guard_policy(),
            Self::BuildDir => serde_json::json!({}),
        }
    }
}

fn reclaim_dir_safe(
    root: &Path,
    target: &Path,
    state_dir: &Path,
    kind: ReclaimKind,
    budget: &ScanBudget,
    entries: usize,
) -> Result<()> {
    check_no_symlinks_under_root(root, target)?;
    // Match the scan: a relocated state directory does not void older leases.
    let lease_dirs = [state_dir.to_path_buf(), keel::state_dir::default_in(root)]
        .map(|dir| dir.join("worktrees").join(".leases").display().to_string());
    let policy = serde_json::json!({
        "kind": kind.label(),
        "guard": kind.guard(),
        "state_dir": state_dir.display().to_string(),
        "lease_dirs": lease_dirs,
    })
    .to_string();
    let mut cmd = Command::new(python_executable());
    cmd.args(["-IBS", "-c", RECLAIM_SCRIPT])
        .arg(root)
        .arg(target)
        .arg(budget.max_entries.to_string())
        // Files sit one level below the deepest measured directory.
        .arg((budget.max_depth + 1).to_string())
        .arg("apply")
        .arg(policy);
    let entries = u64::try_from(entries).unwrap_or(u64::MAX);
    let seconds = RECLAIM_SECONDS
        .saturating_add(entries / RECLAIM_ENTRIES_PER_SECOND)
        .min(RECLAIM_MAX_SECONDS);
    process::bounded_output(&mut cmd, seconds)
        .context("bounded descriptor-relative reclaim failed")?;
    Ok(())
}

/// Report a measured Tier 1 target and, on apply, reclaim it only after a
/// complete and safe measurement.
fn finish_tier1(
    (category, ecosystem, kind): (&'static str, &str, ReclaimKind),
    root: &Path,
    target: &Path,
    measured: &Measured,
    ctx: &ScanContext<'_>,
    budget: &ScanBudget,
    findings: &mut Findings,
) {
    findings.cover(category, measured.coverage);
    if measured.coverage != Coverage::Complete {
        if ctx.apply {
            findings.refuse(
                category,
                target,
                "budget_incomplete",
                "incomplete scan cannot be auto-reclaimed".into(),
            );
        }
        return;
    }
    if measured.saw_unsafe {
        return;
    }
    let mut reclaimed = false;
    if ctx.apply {
        match reclaim_dir_safe(root, target, ctx.state_dir, kind, budget, measured.entries) {
            Ok(()) => reclaimed = true,
            Err(error) => findings.refuse(category, target, "reclaim_failed", format!("{error:#}")),
        }
    }
    let state = findings.categories.entry(category).or_default();
    state.candidate_count += 1;
    state.estimated_bytes = state.estimated_bytes.saturating_add(measured.bytes);
    if reclaimed {
        state.reclaimed_bytes = state.reclaimed_bytes.saturating_add(measured.bytes);
    }
    findings.candidates.push(Candidate {
        category,
        path: target.display().to_string(),
        estimated_bytes: measured.bytes,
        action: "tier1_safe_reclaim",
        reclaimed,
        ecosystem: Some(ecosystem.to_owned()),
    });
}

fn scan_caches(
    home: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ctx: &ScanContext<'_>,
    budget: &mut ScanBudget,
    findings: &mut Findings,
) {
    const CATEGORY: &str = "regenerable_caches";
    findings.cover(CATEGORY, Coverage::Complete);
    for cache in caches::cache_dirs(home, env) {
        if budget.expired() {
            findings.cover(CATEGORY, Coverage::TimedOut);
            break;
        }
        let Some((root, target)) = cache_target(home, cache.path) else {
            continue;
        };
        match fs::symlink_metadata(&target) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                findings.cover(CATEGORY, Coverage::Unknown);
                continue;
            }
            Ok(meta) if meta.file_type().is_symlink() => {
                findings.refuse(
                    CATEGORY,
                    &target,
                    "symlink_target",
                    "allowlisted cache path is a symlink".into(),
                );
                continue;
            }
            Ok(_) => {}
        }
        let measured =
            measure_dir_bounded(&root, &target, CATEGORY, budget, &mut findings.refusals);
        finish_tier1(
            (CATEGORY, cache.ecosystem, ReclaimKind::Dir),
            &root,
            &target,
            &measured,
            ctx,
            budget,
            findings,
        );
    }
}

/// Home caches reclaim relative to home; relocated caches relative to their
/// canonical parent, so descriptor-relative opens never follow links.
fn cache_target(home: &Path, path: PathBuf) -> Option<(PathBuf, PathBuf)> {
    if path.starts_with(home) {
        return Some((home.to_path_buf(), path));
    }
    let parent = path.parent()?.canonicalize().ok()?;
    let target = parent.join(path.file_name()?);
    Some((parent, target))
}

/// Caches the user declared. Keel cannot prove that they are regenerable, so
/// each one waits for `--approve-declared-caches`.
fn scan_declared_caches(
    settings: &Settings,
    home: &Path,
    approved: bool,
    ctx: &ScanContext<'_>,
    budget: &mut ScanBudget,
    findings: &mut Findings,
) {
    const CATEGORY: &str = "regenerable_caches";
    let mut items = Vec::new();
    for cache in &settings.caches {
        let path = workspace_settings::expand(&cache.path, home);
        let Some((root, target)) = cache_target(home, path) else {
            continue;
        };
        match fs::symlink_metadata(&target) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            _ => {}
        }
        // Never offer the home directory, Keel state or a Git checkout, even if
        // the settings name one.
        if home.starts_with(&target)
            || ctx.state_dir.starts_with(&target)
            || target.starts_with(ctx.state_dir)
            || fs::symlink_metadata(target.join(".git")).is_ok()
        {
            findings.refuse(
                CATEGORY,
                &target,
                "protected_path",
                format!("declared cache {} overlaps protected data", cache.name),
            );
            continue;
        }
        let measured =
            measure_dir_bounded(&root, &target, CATEGORY, budget, &mut findings.refusals);
        findings.cover(CATEGORY, measured.coverage);
        if measured.saw_unsafe {
            continue;
        }
        // A declaration never outranks the worktree rules.
        if measured.saw_git {
            findings.refuse(
                CATEGORY,
                &target,
                containers::NESTED_REPOS,
                format!(
                    "declared cache {} contains a Git repository or worktree",
                    cache.name
                ),
            );
            continue;
        }
        let mut reclaimed = false;
        if ctx.apply && approved {
            if !ctx.holders.complete() || ctx.holders.holds(&target) {
                findings.refuse(
                    CATEGORY,
                    &target,
                    "active_process",
                    "a live process may hold this declared cache".into(),
                );
            } else if measured.coverage == Coverage::Complete {
                match reclaim_dir_safe(
                    &root,
                    &target,
                    ctx.state_dir,
                    ReclaimKind::BuildDir,
                    budget,
                    measured.entries,
                ) {
                    Ok(()) => reclaimed = true,
                    Err(error) => {
                        findings.refuse(CATEGORY, &target, "reclaim_failed", format!("{error:#}"));
                    }
                }
            } else {
                findings.refuse(
                    CATEGORY,
                    &target,
                    "budget_incomplete",
                    "incomplete scan cannot be reclaimed".into(),
                );
            }
        }
        items.push((measured.bytes, reclaimed));
        findings.candidates.push(Candidate {
            category: CATEGORY,
            path: target.display().to_string(),
            estimated_bytes: measured.bytes,
            action: "tier2_approve",
            reclaimed,
            ecosystem: Some(cache.name.clone()),
        });
    }
    findings.approval(
        CATEGORY,
        "declared_caches",
        &items,
        "declared caches; approve with --approve-declared-caches",
    );
}

/// Temp roots for orphaned `keel-*` entries. Isolated `--root` scans skip the
/// host temp directories unless `--tmp-root` names one explicitly.
fn temp_roots(options: &Options) -> Vec<PathBuf> {
    let raw = if !options.tmp_roots.is_empty() {
        options.tmp_roots.clone()
    } else if options.root.is_some() {
        Vec::new()
    } else {
        #[cfg(unix)]
        {
            vec![
                std::env::temp_dir(),
                PathBuf::from("/tmp"),
                PathBuf::from("/var/tmp"),
            ]
        }
        #[cfg(not(unix))]
        {
            vec![std::env::temp_dir(), PathBuf::from("/tmp")]
        }
    };
    let mut roots: Vec<PathBuf> = raw
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .filter(|path| path.is_dir())
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

fn scan_orphan_temp(
    roots: &[PathBuf],
    ctx: &ScanContext<'_>,
    budget: &mut ScanBudget,
    findings: &mut Findings,
) {
    const CATEGORY: &str = "orphan_temp";
    findings.cover(CATEGORY, Coverage::Complete);
    for root in roots {
        let entries = match managed_fs::bounded_entries(root, MAX_TEMP_ENTRIES + 1) {
            Ok(entries) => entries,
            Err(_) => {
                findings.cover(CATEGORY, Coverage::Unknown);
                continue;
            }
        };
        if entries.len() > MAX_TEMP_ENTRIES {
            findings.cover(CATEGORY, Coverage::Truncated);
        }
        let mut names: Vec<PathBuf> = entries
            .into_iter()
            .take(MAX_TEMP_ENTRIES)
            .filter(|e| e.file_name().to_string_lossy().starts_with("keel-"))
            .map(|e| e.path())
            .collect();
        names.sort();
        for target in names {
            if budget.expired() {
                findings.cover(CATEGORY, Coverage::TimedOut);
                return;
            }
            let Ok(meta) = fs::symlink_metadata(&target) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                findings.refuse(
                    CATEGORY,
                    &target,
                    "symlink_target",
                    "temp entry is a symlink".into(),
                );
                continue;
            }
            // Only the scanning user's regular files and directories are candidates.
            if meta.uid() != ctx.owner_uid || !(meta.is_dir() || meta.is_file()) {
                continue;
            }
            let measured =
                measure_dir_bounded(root, &target, CATEGORY, budget, &mut findings.refusals);
            if ctx
                .age_s(measured.newest_mtime)
                .is_none_or(|age| age < ORPHAN_TEMP_MIN_AGE_S)
            {
                continue;
            }
            if !ctx.holders.complete() {
                findings.refuse(
                    CATEGORY,
                    &target,
                    "activity_unknown",
                    "process activity probe incomplete".into(),
                );
                continue;
            }
            if ctx.holders.holds(&target) {
                findings.refuse(
                    CATEGORY,
                    &target,
                    "active_process",
                    "a live process holds this temp entry".into(),
                );
                continue;
            }
            // A temp name never outranks the worktree rules: a checkout or
            // unrecognised state inside keeps the whole entry.
            if meta.is_dir()
                && let Some((reason, detail)) =
                    containers::inspect(&target, &mut budget.renewed()).refusal()
            {
                findings.refuse(CATEGORY, &target, reason, detail);
                continue;
            }
            finish_tier1(
                (CATEGORY, "keel", ReclaimKind::ScratchDir),
                root,
                &target,
                &measured,
                ctx,
                budget,
                findings,
            );
        }
    }
}

fn scan_containers(
    options: &Options,
    configured: Option<&str>,
    budget: &ScanBudget,
    findings: &mut Findings,
) {
    const CATEGORY: &str = "container_caches";
    let from_env = std::env::var("KEEL_CONTAINER_ENGINE")
        .ok()
        .filter(|name| !name.is_empty());
    let configured = from_env.as_deref().or(configured);
    if configured == Some("none") {
        return;
    }
    let engines = engine::engines(configured, probe::local_executable);
    let Some((engine, usage)) = engines
        .into_iter()
        .find_map(|engine| engine.usage().map(|usage| (engine, usage)))
    else {
        findings.cover(CATEGORY, Coverage::Unknown);
        return;
    };
    if budget.remaining_ms() < CONTAINER_MIN_BUDGET_MS {
        findings.cover(CATEGORY, Coverage::TimedOut);
    } else if let Some(images) = engine.superseded_images() {
        report_superseded_images(&engine, &images, findings);
    } else {
        findings.cover(CATEGORY, Coverage::Unknown);
    }
    let push = |findings: &mut Findings,
                path: &str,
                bytes: u64,
                action,
                prune_volumes: bool,
                approved: bool| {
        let mut reclaimed = false;
        if approved {
            match engine.prune(prune_volumes) {
                Ok(()) => reclaimed = true,
                Err(error) => findings.refuse(
                    CATEGORY,
                    Path::new(path),
                    "reclaim_failed",
                    format!("{error:#}"),
                ),
            }
        }
        findings.candidates.push(Candidate {
            category: CATEGORY,
            path: path.to_owned(),
            estimated_bytes: bytes,
            action,
            reclaimed,
            ecosystem: Some(engine.name.clone()),
        });
        reclaimed
    };
    if usage.build_cache_bytes > 0 {
        let reclaimed = push(
            findings,
            &format!("{}:build_cache", engine.name),
            usage.build_cache_bytes,
            "tier1_safe_reclaim",
            false,
            options.apply,
        );
        let state = findings.categories.entry(CATEGORY).or_default();
        state.candidate_count += 1;
        state.estimated_bytes = state
            .estimated_bytes
            .saturating_add(usage.build_cache_bytes);
        if reclaimed {
            state.reclaimed_bytes = state
                .reclaimed_bytes
                .saturating_add(usage.build_cache_bytes);
        }
    }
    if usage.dangling_volumes > 0 {
        let approved = options.apply && options.approve_docker_volumes;
        let reclaimed = push(
            findings,
            &format!("{}:dangling_volumes", engine.name),
            usage.volume_bytes,
            "tier2_approve",
            true,
            approved,
        );
        findings.approval(
            CATEGORY,
            "docker_volumes",
            &[(usage.volume_bytes, reclaimed)],
            &format!(
                "dangling {} volume group may hold data; approve with --approve-docker-volumes",
                engine.title()
            ),
        );
    }
}

/// List superseded image tags for review. Keel never removes an image.
fn report_superseded_images(
    engine: &engine::Engine,
    images: &[engine::SupersededImage],
    findings: &mut Findings,
) {
    const CATEGORY: &str = "container_caches";
    for image in images {
        findings.candidates.push(Candidate {
            category: CATEGORY,
            path: format!("{}:image/{}", engine.name, image.reference),
            estimated_bytes: image.bytes,
            action: "tier2_propose",
            reclaimed: false,
            ecosystem: Some(engine.name.clone()),
        });
    }
    let items: Vec<(u64, bool)> = images.iter().map(|i| (i.bytes, false)).collect();
    findings.approval(
        CATEGORY,
        "superseded_docker_images",
        &items,
        &format!(
            "superseded {} images unused by any container; sizes include shared layers, so this is an upper bound; review and remove manually",
            engine.title()
        ),
    );
}

fn scan_build_outputs(
    dirs: Vec<workspace::BuildDir>,
    options: &Options,
    ctx: &ScanContext<'_>,
    budget: &mut ScanBudget,
    findings: &mut Findings,
) -> Vec<BuildOutput> {
    const CATEGORY: &str = "build_outputs";
    let idle_s = options.idle_days.saturating_mul(24 * 60 * 60);
    let mut outputs = Vec::new();
    for dir in dirs {
        if budget.expired() {
            findings.cover(CATEGORY, Coverage::TimedOut);
            break;
        }
        let measured = measure_dir_bounded(
            &dir.project_root,
            &dir.path,
            CATEGORY,
            budget,
            &mut findings.refusals,
        );
        findings.cover(CATEGORY, measured.coverage);
        let age_s = ctx.age_s(measured.newest_mtime);
        let (status, mut tier) = if !ctx.holders.complete() {
            ("unknown", "protected")
        } else if ctx.holders.holds(&dir.activity_root) {
            ("active", "protected")
        } else if age_s.is_some_and(|age| age >= idle_s) {
            ("idle", if dir.review_only { "tier2" } else { "tier1" })
        } else {
            ("recent", "tier2")
        };
        // Gradle owns every checkout inside its dependency cache.
        let kind = if dir.owns_checkouts {
            ReclaimKind::Dir
        } else {
            ReclaimKind::BuildDir
        };
        if kind == ReclaimKind::BuildDir && measured.saw_git {
            tier = "protected";
            findings.refuse(
                CATEGORY,
                &dir.path,
                containers::NESTED_REPOS,
                "build output contains a Git repository or worktree".into(),
            );
        }
        let mut removed = false;
        if ctx.apply && options.approve_build_outputs && tier == "tier1" {
            if measured.coverage != Coverage::Complete || measured.saw_unsafe {
                findings.refuse(
                    CATEGORY,
                    &dir.path,
                    "budget_incomplete",
                    "incomplete scan cannot be reclaimed".into(),
                );
            } else {
                match reclaim_dir_safe(
                    &dir.project_root,
                    &dir.path,
                    ctx.state_dir,
                    kind,
                    budget,
                    measured.entries,
                ) {
                    Ok(()) => removed = true,
                    Err(error) => {
                        findings.refuse(CATEGORY, &dir.path, "reclaim_failed", format!("{error:#}"))
                    }
                }
            }
        }
        outputs.push(BuildOutput {
            path: dir.path.display().to_string(),
            project_root: dir.project_root.display().to_string(),
            manifest: dir.manifest,
            bytes: measured.bytes,
            size_coverage: measured.coverage.label(),
            age_s,
            status,
            tier,
            removed,
        });
    }
    let idle: Vec<(u64, bool)> = outputs
        .iter()
        .filter(|o| o.tier == "tier1")
        .map(|o| (o.bytes, o.removed))
        .collect();
    findings.approval(
        CATEGORY,
        "idle_build_outputs",
        &idle,
        "idle build outputs can be regenerated; approve with --approve-build-outputs",
    );
    let tagged: Vec<(u64, bool)> = outputs
        .iter()
        .filter(|o| o.tier == "tier2" && o.status == "idle")
        .map(|o| (o.bytes, false))
        .collect();
    findings.approval(
        CATEGORY,
        "tagged_caches",
        &tagged,
        "idle directories carry a CACHEDIR.TAG; review each one and remove it by hand",
    );
    outputs
}

/// Classify every linked worktree of every discovered repository. This is the
/// only path that removes a worktree, and it always needs an approval flag.
fn scan_live_worktrees(
    checkouts: &[PathBuf],
    bounds: &discovery::ContainerBounds,
    leases: &LeaseSnapshot,
    options: &Options,
    ctx: &ScanContext<'_>,
    budget: &mut ScanBudget,
    findings: &mut Findings,
) -> WorktreeBuckets {
    const CATEGORY: &str = "live_worktrees";
    let discovery::Repositories { repos, linked } =
        discovery::repositories(checkouts, budget, findings);
    let mut seen = BTreeSet::new();
    let mut buckets = WorktreeBuckets::default();
    let mut coverage = leases.coverage;
    let mut refusals = Vec::new();
    for repo in &repos {
        if budget.expired() {
            coverage = coverage.combine(Coverage::TimedOut);
            break;
        }
        let mut measure = |path: &Path| {
            let measured = measure_dir_bounded(path, path, CATEGORY, budget, &mut refusals);
            coverage = coverage.combine(measured.coverage);
            (
                measured.bytes,
                measured.coverage.label(),
                ctx.age_s(measured.newest_mtime),
            )
        };
        let mut wt_ctx = worktrees::ClassifyContext {
            holders: ctx.holders,
            measure: &mut measure,
            leases,
        };
        if let Err(error) = worktrees::classify_repo(repo, &mut wt_ctx, &mut buckets, &mut seen) {
            coverage = coverage.combine(Coverage::Unknown);
            refusals.push(Refusal {
                category: CATEGORY,
                path: repo.display().to_string(),
                reason: "git_status_uncertain",
                detail: format!("{error:#}"),
            });
        }
    }
    findings.refusals.extend(refusals);
    findings.cover(CATEGORY, coverage);
    if !budget.expired() {
        for path in linked.difference(&seen) {
            findings.refuse(
                "unowned_worktrees",
                path,
                "git_status_uncertain",
                "Git does not register a worktree at this path".into(),
            );
        }
    }

    // A tool that Keel cannot interpret may still be using a clean worktree.
    let mut inspected = BTreeMap::new();
    buckets.protect(|worktree| {
        let path = Path::new(&worktree.path);
        let container = bounds.container_of(path, ctx.owner_uid);
        let unclear = inspected
            .entry(container)
            .or_insert_with_key(|c| c.unclear(&mut budget.renewed()));
        let detail = unclear.as_ref()?;
        findings.refuse(
            CATEGORY,
            path,
            "container_not_understood",
            format!("clean worktree kept: its container {detail}"),
        );
        let name = path.file_name().and_then(|n| n.to_str());
        findings.tier2_proposals.push(build_tier2_proposal(
            "container_worktree",
            &format!(
                "clean worktree at {} sits in a container that Keel cannot interpret and requires owner review",
                name.unwrap_or("worktree")
            ),
            worktree.bytes,
        ));
        Some("container_not_understood")
    });

    if ctx.apply && (options.approve_merged_worktrees || options.approve_unmerged_worktrees) {
        for (approved, bucket) in [
            (options.approve_merged_worktrees, &mut buckets.merged_clean),
            (
                options.approve_unmerged_worktrees,
                &mut buckets.unmerged_clean,
            ),
        ] {
            for worktree in bucket.iter_mut().filter(|_| approved) {
                let path = PathBuf::from(&worktree.path);
                // Surroundings may have changed since classification.
                if let Some(detail) = bounds
                    .container_of(&path, ctx.owner_uid)
                    .unclear(&mut budget.renewed())
                {
                    findings.refuse(
                        CATEGORY,
                        &path,
                        "container_not_understood",
                        format!("container changed prior to removal: {detail}"),
                    );
                    continue;
                }
                let fresh = load_active_lease_paths(
                    ctx.home,
                    ctx.state_dir,
                    budget,
                    &mut findings.refusals,
                );
                findings.cover(CATEGORY, fresh.coverage);
                match worktrees::remove(worktree, &fresh, &Holders::probe()) {
                    Ok(()) => worktree.removed = true,
                    Err(error) => findings.refuse(
                        CATEGORY,
                        Path::new(&worktree.path),
                        "reclaim_failed",
                        format!("{error:#}"),
                    ),
                }
            }
        }
    }
    let items = |bucket: &[worktrees::LiveWorktree]| -> Vec<(u64, bool)> {
        bucket.iter().map(|w| (w.bytes, w.removed)).collect()
    };
    findings.approval(
        CATEGORY,
        "merged_worktrees",
        &items(&buckets.merged_clean),
        "merged clean worktrees; batch-approve with --approve-merged-worktrees",
    );
    findings.approval(
        CATEGORY,
        "unmerged_worktrees",
        &items(&buckets.unmerged_clean),
        "unmerged clean worktrees; confirm with --approve-unmerged-worktrees",
    );
    buckets
}

struct LeaseSnapshot {
    paths: BTreeSet<PathBuf>,
    coverage: Coverage,
}

impl LeaseSnapshot {
    fn protection(&self, path: &Path) -> Option<&'static str> {
        if self
            .paths
            .iter()
            .any(|p| p.starts_with(path) || path.starts_with(p))
        {
            Some("active_lease")
        } else if self.coverage != Coverage::Complete {
            Some("lease_status_unknown")
        } else {
            None
        }
    }
}

fn load_active_lease_paths(
    root: &Path,
    state_dir: &Path,
    discovery: &mut ScanBudget,
    refusals: &mut Vec<Refusal>,
) -> LeaseSnapshot {
    let mut paths = BTreeSet::new();
    let mut coverage = Coverage::Complete;
    if discovery.expired() {
        return LeaseSnapshot {
            paths,
            coverage: Coverage::TimedOut,
        };
    }

    // Job and worker lease records stay in the default directory even when the
    // environment relocates other state, so always honour leases found there.
    let default_state = keel::state_dir::default_in(root);
    let mut state_dirs = vec![state_dir];
    if default_state != state_dir {
        state_dirs.push(&default_state);
    }
    for state_dir in &state_dirs {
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
                        {
                            match managed_fs::absolute(&dir) {
                                Ok(abs) => {
                                    paths.insert(abs.canonicalize().unwrap_or(abs));
                                }
                                Err(_) => coverage = Coverage::Unknown,
                            }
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
    }

    for state_dir in &state_dirs {
        let store = state_dir.join("worktrees").join(".leases");
        coverage = coverage.combine(load_worktree_leases(
            &store, discovery, &mut paths, refusals,
        ));
    }
    LeaseSnapshot { paths, coverage }
}

/// Read Keel's own worktree lease store. Any unreadable part is unknown.
fn load_worktree_leases(
    lease_dir: &Path,
    discovery: &mut ScanBudget,
    paths: &mut BTreeSet<PathBuf>,
    refusals: &mut Vec<Refusal>,
) -> Coverage {
    let mut coverage = Coverage::Complete;
    match fs::symlink_metadata(lease_dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Coverage::Complete,
        Err(_) => {
            refusals.push(Refusal {
                category: "unowned_worktrees",
                path: lease_dir.display().to_string(),
                reason: "lease_store_unavailable",
                detail: "worktree lease directory unreadable".into(),
            });
            return Coverage::Unknown;
        }
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            refusals.push(Refusal {
                category: "unowned_worktrees",
                path: lease_dir.display().to_string(),
                reason: "symlink_target",
                detail: "worktree lease directory is symlinked".into(),
            });
            return Coverage::Unknown;
        }
        Ok(_) => {}
    }
    let remaining = (discovery.max_entries - discovery.entries_visited).min(MAX_LEASE_FILES);
    let entries = match managed_fs::bounded_entries(lease_dir, remaining + 1) {
        Ok(entries) => entries,
        Err(error) => {
            refusals.push(Refusal {
                category: "unowned_worktrees",
                path: lease_dir.display().to_string(),
                reason: "lease_store_unavailable",
                detail: format!("cannot list worktree leases: {error:#}"),
            });
            return Coverage::Unknown;
        }
    };
    for (index, entry) in entries.into_iter().enumerate() {
        if let Some(limit) = discovery.visit() {
            return coverage.combine(limit);
        }
        if index == MAX_LEASE_FILES {
            return coverage.combine(Coverage::Truncated);
        }
        if entry.path().extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        match managed_fs::read_prefix(&entry.path(), MAX_LEASE_BYTES + 1).and_then(|bytes| {
            ensure!(bytes.len() <= MAX_LEASE_BYTES, "lease file too large");
            Ok(serde_json::from_slice::<WorktreeLeaseSnippet>(&bytes)?)
        }) {
            Ok(snippet) => match managed_fs::absolute(&snippet.path) {
                Ok(abs) => {
                    paths.insert(abs.canonicalize().unwrap_or(abs));
                }
                Err(_) => coverage = Coverage::Unknown,
            },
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
    coverage
}

fn set_category_coverage(
    categories: &mut BTreeMap<&'static str, CategoryState>,
    key: &'static str,
    coverage: Coverage,
) {
    let entry = categories.entry(key).or_default();
    entry.coverage = entry.coverage.combine(coverage);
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
                    ecosystem: None,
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
            ecosystem: None,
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
            ecosystem: None,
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
                    ecosystem: None,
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
    reclaimed_items: Vec<&str>,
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
        reclaimed_items,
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
    let (_, source) = schema::load_with_source(&config_path)?;
    build_tune_resources_plan(config_path, &source, request)
}

fn build_tune_resources_plan(
    config_path: PathBuf,
    source: &str,
    request: &TuneResourcesRequest,
) -> Result<TuneResourcesPlan> {
    ensure!(
        request.cold_swap_ceiling_mb.is_some() || request.yellow_max_background_workers.is_some(),
        "specify at least one of cold_swap_ceiling_mb or yellow_max_background_workers"
    );
    let prior_config_sha256 = keel::dispatch::sha256(source.as_bytes());
    let (fleet, mut doc) = schema::parse_document(source)?;
    let host = fleet
        .hosts
        .get(&request.host_id)
        .with_context(|| format!("unknown host '{}'", request.host_id))?;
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

/// Apply a SHA-256-bound resource tuning plan atomically under the parent directory lock.
pub fn apply_tune_resources(plan: &TuneResourcesPlan) -> Result<TuneResourcesReceipt> {
    apply_tune_resources_with_before_lock(plan, || Ok(()))
}

fn apply_tune_resources_with_before_lock(
    plan: &TuneResourcesPlan,
    before_lock: impl FnOnce() -> Result<()>,
) -> Result<TuneResourcesReceipt> {
    const STALE_ERR: &str =
        "fleet config changed since tune plan was generated; re-run preview and retry";
    let config_path = managed_fs::absolute(&plan.config_path)?;
    let parent = config_path
        .parent()
        .context("fleet config has no parent directory")?;
    managed_fs::create_private_directory(parent)?;
    before_lock()?;
    let _lock = managed_fs::lock_directory(parent, false)?;
    let Some(_) = managed_fs::regular_file(&config_path)? else {
        bail!("{STALE_ERR}");
    };
    let current_bytes = managed_fs::read_prefix(&config_path, schema::MAX_CONFIG_BYTES + 1)?;
    ensure!(
        current_bytes.len() <= schema::MAX_CONFIG_BYTES,
        "fleet config exceeds 1 MiB"
    );
    let current_sha = keel::dispatch::sha256(&current_bytes);
    ensure!(current_sha == plan.prior_config_sha256, "{STALE_ERR}");
    let current_source = String::from_utf8(current_bytes).context("fleet config must be UTF-8")?;
    let recomputed =
        build_tune_resources_plan(config_path.clone(), &current_source, &plan.request)?;
    ensure!(
        recomputed.next_config_sha256 == plan.next_config_sha256,
        "rendered fleet config changed since tune plan was generated; re-run preview and retry"
    );
    let backup_path = managed_fs::write_with_backup_if_matches(
        &config_path,
        recomputed.rendered_yaml.as_bytes(),
        schema::MAX_CONFIG_BYTES,
        managed_fs::ExpectedState::Sha256(&plan.prior_config_sha256),
        STALE_ERR,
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

    #[test]
    fn remote_budget_roots_and_approvals_are_preserved() {
        let mut opts = dry_run_options();
        opts.budget_ms = 120_001;
        opts.tier = Tier::Safe;
        opts.apply = true;
        opts.root = Some("root's dir".into());
        opts.state_dir = Some("state".into());
        opts.workspace_roots = vec!["one".into(), "two".into()];
        opts.worktree_roots = vec!["~/pool".into()];
        opts.tmp_roots = vec!["scratch".into()];
        opts.idle_days = 12;
        opts.approve_build_outputs = true;
        opts.approve_merged_worktrees = true;
        opts.approve_unmerged_worktrees = true;
        opts.approve_docker_volumes = true;
        let (cmd, timeout) = remote_housekeep_command(&opts).unwrap();
        assert_eq!(timeout, 131);
        for pair in [
            "--budget-ms 120001",
            "--root root's dir",
            "--state-dir state",
            "--workspace-root one",
            "--workspace-root two",
            "--worktree-root ~/pool",
            "--tmp-root scratch",
            "--idle-days 12",
            "--tier safe",
            "--apply",
            "--approve-build-outputs",
            "--approve-merged-worktrees",
            "--approve-unmerged-worktrees",
            "--approve-docker-volumes",
        ] {
            let words = pair
                .splitn(2, ' ')
                .map(process::shell_word)
                .collect::<Vec<_>>()
                .join(" ");
            assert!(cmd.contains(&words), "{pair}");
        }
        opts.full = true;
        assert!(
            remote_housekeep_command(&opts)
                .unwrap_err()
                .to_string()
                .contains("--full")
        );
    }

    #[test]
    fn requested_budget_sets_every_scan_deadline() {
        let mut opts = dry_run_options();
        opts.budget_ms = 120_000;
        let start = Instant::now();
        for scan in ScanBudget::allocate(&opts, start, [1, usize::MAX]) {
            assert_eq!(
                scan.deadline.map(|d| d - start),
                Some(Duration::from_secs(120))
            );
        }
    }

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
    fn worktree_guards_cover_leases_ignored_data_and_detached_commits() {
        let (root, repo, wt) = linked_fixture();
        let state = root.join("state");
        let leases = state.join("worker-leases");
        fs::create_dir_all(&leases).unwrap();
        let opts = dry_run_options();
        let ctx = ScanContext {
            home: &root,
            state_dir: &state,
            apply: false,
            holders: &Holders::from_paths(vec![]),
            now: SystemTime::now(),
            owner_uid: 0,
        };
        let scan = || {
            let [mut budget] = ScanBudget::allocate(&opts, Instant::now(), [usize::MAX]);
            let leases = load_active_lease_paths(&root, &state, &mut budget, &mut Vec::new());
            scan_live_worktrees(
                std::slice::from_ref(&repo),
                &discovery::ContainerBounds::new(&root, &[], &state),
                &leases,
                &opts,
                &ctx,
                &mut budget,
                &mut Findings::default(),
            )
        };
        assert_eq!(scan().merged_clean.len(), 1);
        for path in [&wt, &root, &wt.join("nested")] {
            let lease = serde_json::json!([{"task_id":"task","worker_id":"worker","pid":1,"pgid":1,
                "host_boot_id":"fixture","start_time_ticks":1,"lease_expires_epoch_s":1,
                "lease_expires_boot_ns":1,"grace_secs":1,"state":"active","ephemeral_dir":path}]);
            fs::write(leases.join("leases.json"), lease.to_string()).unwrap();
            let result = scan();
            assert!(
                result
                    .dirty_or_active
                    .iter()
                    .any(|w| w.active && w.reasons.contains(&"active_lease"))
            );
        }
        fs::write(leases.join("leases.json"), "invalid").unwrap();
        assert_eq!(scan().dirty_or_active.len(), 1);
        fs::remove_file(leases.join("leases.json")).unwrap();
        fs::write(repo.join(".git/info/exclude"), "private\n").unwrap();
        fs::write(wt.join("private"), "fixture").unwrap();
        let result = scan();
        assert_eq!(result.dirty_or_active[0].ignored_count, Some(1));
        fs::remove_file(wt.join("private")).unwrap();
        fixture_git(&wt, &["commit", "--allow-empty", "-m", "orphan"]);
        assert!(
            scan()
                .dirty_or_active
                .iter()
                .any(|w| w.reasons.contains(&"detached_unreachable"))
        );
        fixture_git(&wt, &["tag", "keep"]);
        assert_eq!(scan().merged_clean.len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn removal_rejects_changes_since_classification() {
        let (root, repo, wt) = linked_fixture();
        let state = root.join("state");
        let mut opts = dry_run_options();
        opts.full = true;
        let [mut budget] = ScanBudget::allocate(&opts, Instant::now(), [usize::MAX]);
        let leases = load_active_lease_paths(&root, &state, &mut budget, &mut vec![]);
        let holders = Holders::from_paths(vec![]);
        let ctx = ScanContext {
            home: &root,
            state_dir: &state,
            apply: false,
            holders: &holders,
            now: SystemTime::now(),
            owner_uid: 0,
        };
        fixture_git(&wt, &["switch", "-c", "topic"]);
        fs::write(wt.join("file"), "fixture").unwrap();
        fixture_git(&wt, &["add", "file"]);
        fixture_git(&wt, &["commit", "-m", "topic"]);
        fixture_git(&repo, &["merge", "--ff-only", "topic"]);
        let scanned = scan_live_worktrees(
            std::slice::from_ref(&repo),
            &discovery::ContainerBounds::new(&root, &[], &state),
            &leases,
            &opts,
            &ctx,
            &mut budget,
            &mut Findings::default(),
        )
        .merged_clean
        .pop()
        .unwrap();
        let refuse = |reason: &str, holders: &Holders| {
            let [mut budget] = ScanBudget::allocate(&opts, Instant::now(), [usize::MAX]);
            let fresh = load_active_lease_paths(&root, &state, &mut budget, &mut vec![]);
            let err = worktrees::remove(&scanned, &fresh, holders).unwrap_err();
            assert!(err.to_string().contains(reason), "{err:#}");
            assert!(wt.exists());
        };
        let store = state.join("worktrees/.leases");
        fs::create_dir_all(&store).unwrap();
        let file = store.join("new.json");
        fs::write(&file, serde_json::json!({"path": wt}).to_string()).unwrap();
        refuse("active_lease", &holders);
        fs::remove_file(file).unwrap();
        refuse(
            "active_process",
            &Holders::from_paths(vec![wt.join("file")]),
        );
        fixture_git(&repo, &["worktree", "lock", wt.to_str().unwrap()]);
        refuse("locked", &holders);
        fixture_git(&repo, &["worktree", "unlock", wt.to_str().unwrap()]);
        fs::write(repo.join(".git/info/exclude"), "private\n").unwrap();
        fs::write(wt.join("private"), "fixture").unwrap();
        refuse("ignored_files", &holders);
        fs::remove_file(wt.join("private")).unwrap();
        fixture_git(&repo, &["reset", "--hard", "HEAD^"]);
        refuse("merge classification changed", &holders);
        fixture_git(&wt, &["commit", "--allow-empty", "-m", "new"]);
        refuse("HEAD changed", &holders);
        let mut unregistered = scanned;
        unregistered.path = root.display().to_string();
        assert!(
            worktrees::remove(&unregistered, &leases, &holders)
                .unwrap_err()
                .to_string()
                .contains("registered")
        );
        fs::remove_dir_all(root).unwrap();
    }

    fn full_budget() -> ScanBudget {
        let mut opts = dry_run_options();
        opts.full = true;
        let [budget] = ScanBudget::allocate(&opts, Instant::now(), [usize::MAX]);
        budget
    }

    /// Each target becomes unsafe after classification, so only the reclaim
    /// script is left to refuse it. Removing the marker makes it succeed.
    #[test]
    fn reclaim_script_rechecks_nested_repositories_and_state_files() {
        let root = temp_dir("reclaim-guard");
        let state = root.join("state");
        let budget = full_budget();
        let cases = [
            (ReclaimKind::ScratchDir, "slot-a/.git/HEAD"),
            (ReclaimKind::ScratchDir, "slot-a/repo/.git"),
            (ReclaimKind::ScratchDir, "pool-state.json"),
            (ReclaimKind::ScratchDir, "slot-a/slot.lock"),
            (ReclaimKind::BuildDir, "slot-a/repo/.git"),
        ];
        for (index, (kind, marker)) in cases.into_iter().enumerate() {
            let target = root.join(format!("pool-dir-{index}"));
            let marker = target.join(marker);
            fs::create_dir_all(marker.parent().unwrap()).unwrap();
            fs::write(&marker, "x").unwrap();
            fs::write(target.join("a-file"), "keep").unwrap();
            fs::write(target.join("Cargo.lock"), "").unwrap();
            let reclaim = || reclaim_dir_safe(&root, &target, &state, kind, &budget, 8);
            assert!(reclaim().is_err(), "{}", marker.display());
            assert!(marker.exists() && target.join("a-file").exists());
            if marker.parent().unwrap().ends_with(".git") {
                fs::remove_dir_all(marker.parent().unwrap()).unwrap();
            } else {
                fs::remove_file(&marker).unwrap();
            }
            reclaim().unwrap();
            assert!(!target.exists());
        }
        // A dependency tree may hold its own lock files and directory links.
        let output = root.join("output");
        fs::create_dir_all(output.join("real")).unwrap();
        fs::write(output.join("cache.lock"), "").unwrap();
        std::os::unix::fs::symlink("real", output.join("link")).unwrap();
        reclaim_dir_safe(&root, &output, &state, ReclaimKind::BuildDir, &budget, 8).unwrap();
        assert!(!output.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incomplete_container_scans_fail_closed() {
        let root = temp_dir("incomplete");
        fs::create_dir_all(root.join("plain/one/two")).unwrap();
        let plain = root.join("plain");
        let mut budget = full_budget();
        assert!(containers::inspect(&plain, &mut budget).refusal().is_none());

        let reason =
            |budget: &mut ScanBudget| containers::inspect(&plain, budget).refusal().map(|r| r.0);
        let incomplete = Some(containers::SCAN_INCOMPLETE);
        budget.max_entries = 2;
        assert_eq!(reason(&mut budget.renewed()), incomplete, "entry limit");
        let mut budget = full_budget();
        budget.max_depth = 1;
        assert_eq!(reason(&mut budget), incomplete, "depth limit");
        let mut budget = full_budget();
        budget.deadline = Some(Instant::now());
        assert_eq!(reason(&mut budget), incomplete, "deadline");

        let link = plain.join("one/link");
        std::os::unix::fs::symlink("two", &link).unwrap();
        assert_eq!(reason(&mut full_budget()), incomplete, "directory link");
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("missing", &link).unwrap();
        assert_eq!(reason(&mut full_budget()), None, "dangling link");

        for part in ["objects", "refs"] {
            fs::create_dir(plain.join("one").join(part)).unwrap();
        }
        fs::write(plain.join("one/HEAD"), "").unwrap();
        assert_eq!(
            reason(&mut full_budget()),
            Some(containers::NESTED_REPOS),
            "bare repository"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn superseded_images_are_listed_for_review_only() {
        let mut findings = Findings::default();
        let engine = engine::engines(Some("/usr/bin/docker"), |_| None)
            .pop()
            .unwrap();
        let images = [engine::SupersededImage {
            reference: "app:v1".into(),
            bytes: 7,
        }];
        report_superseded_images(&engine, &images, &mut findings);
        assert_eq!(findings.candidates[0].path, "docker:image/app:v1");
        assert_eq!(findings.candidates[0].action, "tier2_propose");
        assert!(!findings.candidates[0].reclaimed);
        assert_eq!(findings.categories["container_caches"].estimated_bytes, 7);
        assert!(!findings.tier2_proposals[0].automatic_execution_allowed);
    }

    fn fixture_git(dir: &Path, args: &[&str]) {
        let mut cmd = process::git_command(dir);
        cmd.args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args);
        process::bounded_output(&mut cmd, 10).unwrap();
    }

    fn linked_fixture() -> (PathBuf, PathBuf, PathBuf) {
        let root = temp_dir("linked");
        let repo = root.join("repo");
        let wt = root.join("linked");
        fs::create_dir(&repo).unwrap();
        fixture_git(&repo, &["init", "-b", "main"]);
        fixture_git(&repo, &["commit", "--allow-empty", "-m", "base"]);
        fixture_git(
            &repo,
            &["worktree", "add", "--detach", wt.to_str().unwrap()],
        );
        (root, repo, wt)
    }

    #[test]
    fn gradle_cache_walk_prunes_trees_and_requires_idle_approval() {
        let root = temp_dir("gradle");
        for (name, marker) in [
            ("gradle", "modules-2"),
            ("gradle-home", "jars-9"),
            ("custom", "8.10.2"),
            (".hidden", "transforms-4"),
        ] {
            let cache = root.join(name).join("caches");
            fs::create_dir_all(cache.join(marker)).unwrap();
            fs::create_dir_all(cache.join("nested/.git")).unwrap();
        }
        fs::create_dir_all(root.join("wrapper-only/wrapper/dists")).unwrap();
        fs::create_dir_all(root.join("wrapper-only/caches")).unwrap();
        fs::create_dir_all(root.join("unrelated/caches/data")).unwrap();
        fs::create_dir_all(root.join("app/.gradle")).unwrap();
        fs::write(root.join("app/settings.gradle.kts"), "").unwrap();
        let mut opts = dry_run_options();
        opts.max_entries = 100;
        for i in 0..120 {
            fs::create_dir(root.join(format!("gradle/caches/modules-2/{i}"))).unwrap();
        }
        let [mut walk] = ScanBudget::allocate(&opts, Instant::now(), [usize::MAX]);
        let scan = workspace::scan(
            std::slice::from_ref(&root),
            &workspace::build_rules(&[]),
            &mut walk,
        );
        assert_eq!(scan.coverage, Coverage::Complete);
        assert!(scan.checkouts.is_empty());
        assert_eq!(scan.build_dirs.len(), 6);
        assert!(
            !scan
                .build_dirs
                .iter()
                .any(|d| d.path.starts_with(root.join("unrelated")))
        );
        opts.full = true;
        let [mut budget] = ScanBudget::allocate(&opts, Instant::now(), [usize::MAX]);
        let mut ctx = ScanContext {
            home: &root,
            state_dir: &root.join("state"),
            apply: true,
            holders: &Holders::from_paths(vec![]),
            now: SystemTime::now(),
            owner_uid: 0,
        };
        let outputs = scan_build_outputs(
            scan.build_dirs,
            &opts,
            &ctx,
            &mut budget,
            &mut Findings::default(),
        );
        assert!(outputs.iter().all(|o| o.tier == "tier2" && !o.removed));
        ctx.now += Duration::from_secs(365 * 86400);
        fs::create_dir_all(root.join("other/target")).unwrap();
        fs::write(root.join("other/Cargo.toml"), "").unwrap();
        let scan = workspace::scratch_gradle(std::slice::from_ref(&root), &mut budget);
        assert_eq!(scan.build_dirs.len(), 6);
        let outputs = scan_build_outputs(
            scan.build_dirs,
            &opts,
            &ctx,
            &mut budget,
            &mut Findings::default(),
        );
        assert!(outputs.iter().all(|o| o.tier == "tier1" && !o.removed));
        fs::remove_dir_all(root).unwrap();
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

    #[test]
    fn apply_tune_resources_refuses_concurrent_modification_before_lock() {
        let dir = temp_dir("tune-concurrent");
        let cfg = dir.join("fleet.yaml");
        let backup = dir.join("fleet.yaml.bak");
        let initial = "schema_version: '2'\nrung: 3\nhosts:\n  local:\n    profile: laptop\n    connection: {kind: local}\n  worker:\n    profile: linux-worker\n    connection: {kind: ssh, identity: worker.example}\n";
        let updated = "schema_version: '2'\nrung: 3\nhosts:\n  local:\n    profile: laptop\n    connection: {kind: local}\n    resources: {cold_swap_ceiling_mb: 8192}\n  worker:\n    profile: linux-worker\n    connection: {kind: ssh, identity: worker.example}\n  beta:\n    profile: linux-worker\n    connection: {kind: ssh, identity: beta.example}\n";
        fs::write(&cfg, initial).unwrap();
        let plan = preview_tune_resources(
            &cfg,
            &TuneResourcesRequest {
                host_id: "local".into(),
                cold_swap_ceiling_mb: Some(4096),
                yellow_max_background_workers: Some(1),
            },
        )
        .unwrap();

        let lock = managed_fs::lock_directory(&dir, false).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let plan_worker = plan.clone();
        let worker = std::thread::spawn(move || {
            apply_tune_resources_with_before_lock(&plan_worker, move || {
                tx.send(()).unwrap();
                Ok(())
            })
        });

        rx.recv().unwrap();
        assert_eq!(
            keel::dispatch::sha256(&fs::read(&cfg).unwrap()),
            plan.prior_config_sha256
        );
        fs::write(&cfg, updated).unwrap();
        drop(lock);

        let err = worker.join().unwrap().unwrap_err();
        assert!(
            err.to_string()
                .contains("fleet config changed since tune plan was generated")
        );
        assert_eq!(fs::read_to_string(&cfg).unwrap(), updated);
        assert!(!backup.exists());

        // Pre-existing backup stays intact and a deleted config is rejected without recreating it.
        fs::write(&backup, initial).unwrap();
        fs::remove_file(&cfg).unwrap();
        let err = apply_tune_resources(&plan).unwrap_err();
        assert!(
            err.to_string()
                .contains("fleet config changed since tune plan was generated")
        );
        assert!(!cfg.exists());
        assert_eq!(fs::read_to_string(&backup).unwrap(), initial);

        let _ = fs::remove_dir_all(&dir);
    }
}
