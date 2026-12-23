//! Spec 50: Deterministic historical workflow analysis and advisory-only benchmark discovery.
//!
//! Locked boundaries (ADR-0051):
//! - Zero AI or external credentials required; deterministic offline replay.
//! - Sealed holdouts are partitioned by `task_family` BEFORE discovery so fixes and retries
//!   cannot cross into discovery or advisor input. Exposed holdouts are retired explicitly.
//! - Honest abstention on partial/unavailable coverage, thin support, or unresolved confounders.
//! - Proposed comparisons are strictly advisory-only (`execution_authorized: false`,
//!   `auto_schedule: false`, `jobs_started: 0`).
//! - External/stub advisor outputs are validated locally: unknown references, sealed IDs,
//!   inflated counts, executable commands, and grant requests are refused.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dispatch::sha256;
use crate::effectiveness::{collect_summary_reports, valid_id};
use crate::local_file::{display_metadata, read_text, reject_secrets};

pub mod live_advisor;

pub use live_advisor::{
    AdvisorBudget, AdvisorBudgetEnvelope, AdvisorDryRunPreview, AdvisorHttpRequest,
    AdvisorHttpResponse, AdvisorProposalSummary, AdvisorProvider, AdvisorTransport,
    CurlAdvisorTransport, DEFAULT_TIMEOUT_SECS, LiveAdvisorConfig, LiveAdvisorRun,
    invoke_live_advisor, preview_live_advisor,
};

pub const DISCOVERY_VERSION: u8 = 1;
pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
pub const DEFAULT_MIN_SUPPORT_TASKS: usize = 3;
pub const DEFAULT_HOLDOUT_PCT: u8 = 25;
const MAX_RECORDS: usize = 4096;
const MAX_EVIDENCE_FILES: usize = 32;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Analyze historical workflow records and emit deterministic candidates or honest abstention.
    Analyze {
        /// Versioned history snapshot JSON (up to 1 MiB).
        #[arg(long)]
        input: PathBuf,
        /// Optional external/stub advisor proposal JSON to validate locally.
        #[arg(long, conflicts_with_all = ["advisor_live", "advisor_dry_run"])]
        advisor: Option<PathBuf>,
        /// Opt in to calling a live LLM advisor within the operator budget caps.
        #[arg(long, conflicts_with_all = ["advisor", "advisor_dry_run"])]
        advisor_live: bool,
        /// Print the redacted advisor payload and token/cost envelope without calling the network.
        #[arg(long, conflicts_with_all = ["advisor", "advisor_live"])]
        advisor_dry_run: bool,
        /// Provider backend for --advisor-live / --advisor-dry-run.
        #[arg(long, value_enum, default_value_t = AdvisorProvider::Openai)]
        advisor_provider: AdvisorProvider,
        /// Pinned model identifier for --advisor-live / --advisor-dry-run.
        #[arg(long)]
        advisor_model: Option<String>,
        /// Endpoint URL override (required for --advisor-provider compatible).
        #[arg(long)]
        advisor_endpoint: Option<String>,
        /// Environment variable name holding the provider API key (read only in --advisor-live).
        #[arg(long)]
        advisor_api_key_env: Option<String>,
        /// Hard spend ceiling in USD (required for --advisor-live).
        #[arg(long)]
        max_cost_usd: Option<f64>,
        /// Hard total token ceiling (prompt + completion; required for --advisor-live).
        #[arg(long)]
        max_tokens: Option<u32>,
        /// Request timeout in seconds for --advisor-live (1..=120).
        #[arg(long, default_value_t = DEFAULT_TIMEOUT_SECS)]
        advisor_timeout_secs: u64,
        /// Optional policy override JSON.
        #[arg(long)]
        policy: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Partition task families into workflow, regression, representative, and sealed holdout sets.
    Split {
        /// Versioned history snapshot JSON (up to 1 MiB).
        #[arg(long)]
        input: PathBuf,
        /// Deterministic hash seed for task-family splitting.
        #[arg(long, default_value_t = 42)]
        seed: u32,
        /// Percentage of task families reserved as sealed holdout (10..=50).
        #[arg(long, default_value_t = DEFAULT_HOLDOUT_PCT)]
        holdout_pct: u8,
        /// Task family IDs already exposed that must be retired from active holdouts.
        #[arg(long = "retire-family")]
        retire_families: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Validate a local checkpoint before resuming benchmark discovery.
    VerifyCheckpoint {
        /// Checkpoint JSON path.
        #[arg(long)]
        checkpoint: PathBuf,
        #[arg(long)]
        owner: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        split_digest: String,
        #[arg(long)]
        json: bool,
    },
}

impl Command {
    pub fn json_requested(&self) -> bool {
        matches!(
            self,
            Self::Analyze { json: true, .. }
                | Self::Split { json: true, .. }
                | Self::VerifyCheckpoint { json: true, .. }
        )
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        match self {
            Self::Analyze {
                input,
                advisor,
                advisor_live,
                advisor_dry_run,
                advisor_provider,
                advisor_model,
                advisor_endpoint,
                advisor_api_key_env,
                max_cost_usd,
                max_tokens,
                advisor_timeout_secs,
                policy,
                json,
            } => {
                let snapshot = read_snapshot(&input)?;
                let policy = match policy {
                    Some(path) => read_policy(&path)?,
                    None => DiscoveryPolicy::default(),
                };
                let advisor_proposal = match advisor {
                    Some(path) => Some(read_advisor_proposal(&path)?),
                    None => None,
                };
                let live_config = if advisor_live || advisor_dry_run {
                    let cost_usd = if advisor_live {
                        max_cost_usd.ok_or_else(|| {
                            anyhow::anyhow!(
                                "--advisor-live requires explicit --max-cost-usd budget cap"
                            )
                        })?
                    } else {
                        max_cost_usd.unwrap_or(0.05)
                    };
                    let tokens = if advisor_live {
                        max_tokens.ok_or_else(|| {
                            anyhow::anyhow!(
                                "--advisor-live requires explicit --max-tokens budget cap"
                            )
                        })?
                    } else {
                        max_tokens.unwrap_or(2048)
                    };
                    let endpoint_url = match advisor_endpoint {
                        Some(url) => url,
                        None => advisor_provider
                            .default_endpoint()
                            .map(str::to_owned)
                            .ok_or_else(|| {
                                anyhow::anyhow!(
                                    "--advisor-provider compatible requires --advisor-endpoint"
                                )
                            })?,
                    };
                    let model = advisor_model
                        .unwrap_or_else(|| advisor_provider.default_model().to_owned());
                    let budget = AdvisorBudget::from_usd(
                        advisor_provider,
                        cost_usd,
                        tokens,
                        advisor_timeout_secs,
                    )?;
                    Some(LiveAdvisorConfig {
                        opt_in: advisor_live,
                        dry_run: advisor_dry_run,
                        provider: advisor_provider,
                        model,
                        endpoint_url,
                        api_key_env: advisor_api_key_env,
                        budget,
                    })
                } else {
                    ensure!(
                        advisor_model.is_none()
                            && advisor_endpoint.is_none()
                            && advisor_api_key_env.is_none()
                            && max_cost_usd.is_none()
                            && max_tokens.is_none(),
                        "advisor options require explicit --advisor-live or --advisor-dry-run"
                    );
                    None
                };
                let transport = CurlAdvisorTransport;
                let report = analyze_snapshot_with_advisor(
                    &snapshot,
                    &policy,
                    advisor_proposal.as_ref(),
                    live_config.as_ref(),
                    if advisor_live { Some(&transport) } else { None },
                )?;
                if json {
                    crate::json(out, &report)?;
                } else {
                    write_report_text(out, &report)?;
                }
                Ok(ExitCode::SUCCESS)
            }
            Self::Split {
                input,
                seed,
                holdout_pct,
                retire_families,
                json,
            } => {
                let snapshot = read_snapshot(&input)?;
                let mut manifest = split_by_family(&snapshot, seed, holdout_pct)?;
                for family in retire_families {
                    retire_exposed_holdout(&mut manifest, &family, "operator_marked_exposed", 0)?;
                }
                if json {
                    crate::json(out, &manifest)?;
                } else {
                    writeln!(
                        out,
                        "Split digest: {} · discovery={} · sealed={} · retired={}",
                        manifest.split_digest,
                        manifest.workflow_history_ids.len(),
                        manifest.sealed_holdout_ids.len(),
                        manifest.retired_holdout_families.len()
                    )?;
                }
                Ok(ExitCode::SUCCESS)
            }
            Self::VerifyCheckpoint {
                checkpoint,
                owner,
                revision,
                split_digest,
                json,
            } => {
                let text = read_text(&checkpoint, 64 * 1024)?;
                reject_secrets(&text)?;
                let cp: DiscoveryCheckpoint = serde_json::from_str(&text)
                    .map_err(|err| anyhow::anyhow!("invalid discovery checkpoint: {err}"))?;
                let validation = validate_checkpoint_resume(&cp, &owner, &revision, &split_digest);
                let payload = json!({
                    "version": DISCOVERY_VERSION,
                    "valid": validation.is_ok(),
                    "reason": validation.err().map(|e| e.to_string()),
                    "checkpoint_step": cp.last_verified_step,
                    "split_digest": cp.split_digest,
                });
                if json {
                    crate::json_value(out, &payload)?;
                } else if payload["valid"] == true {
                    writeln!(out, "Checkpoint valid at step {}", cp.last_verified_step)?;
                } else {
                    writeln!(
                        out,
                        "Checkpoint refused: {}",
                        payload["reason"].as_str().unwrap_or("invalid")
                    )?;
                }
                Ok(if payload["valid"] == true {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(2)
                })
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageState {
    Complete,
    Partial,
    Unavailable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceCoverage {
    pub state: CoverageState,
    #[serde(default)]
    pub missing_sources: Vec<String>,
    #[serde(default)]
    pub skipped_count: usize,
    #[serde(default)]
    pub capped: bool,
    #[serde(default)]
    pub freshness_seconds: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowRecord {
    pub task_id: String,
    pub attempt_id: String,
    /// Fixes, retries, and near-duplicates share a `task_family` and never split across partitions.
    pub task_family: String,
    pub project: String,
    pub pattern_key: String,
    pub model_version: String,
    #[serde(default)]
    pub difficulty: String,
    #[serde(default)]
    pub failed: bool,
    #[serde(default)]
    pub reopened: bool,
    #[serde(default)]
    pub is_scheduled_rerun: bool,
    #[serde(default)]
    pub elapsed_seconds: u64,
    /// Separate from elapsed wall time; `None` means untracked / unknown.
    #[serde(default)]
    pub active_human_seconds: Option<u64>,
    #[serde(default)]
    pub estimated_cost_microdollars: Option<u64>,
    #[serde(default)]
    pub opted_out: bool,
    #[serde(default)]
    pub verifier_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistorySnapshot {
    pub version: u8,
    pub window_id: String,
    pub source_revision: String,
    pub coverage: SourceCoverage,
    #[serde(default)]
    pub records: Vec<WorkflowRecord>,
    #[serde(default)]
    pub dismissed_patterns: Vec<String>,
    #[serde(default)]
    pub allowed_verifiers: Vec<String>,
    #[serde(default)]
    pub exposed_holdout_families: Vec<String>,
    #[serde(default)]
    pub split_seed: Option<u32>,
    #[serde(default)]
    pub holdout_pct: Option<u8>,
    #[serde(default)]
    pub budget_microdollars: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryPolicy {
    pub min_support_tasks: usize,
    pub max_records: usize,
    pub require_complete_coverage: bool,
    pub disallow_unresolved_confounders: bool,
}

impl Default for DiscoveryPolicy {
    fn default() -> Self {
        Self {
            min_support_tasks: DEFAULT_MIN_SUPPORT_TASKS,
            max_records: MAX_RECORDS,
            require_complete_coverage: true,
            disallow_unresolved_confounders: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RetiredHoldout {
    pub family: String,
    pub reason: String,
    pub retired_at_epoch_s: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DatasetManifest {
    pub version: u8,
    pub seed: u32,
    pub holdout_pct: u8,
    pub split_digest: String,
    pub workflow_history_ids: Vec<String>,
    pub regression_case_ids: Vec<String>,
    pub representative_ids: Vec<String>,
    pub sealed_holdout_ids: Vec<String>,
    pub sealed_holdout_families: Vec<String>,
    pub retired_holdout_families: Vec<RetiredHoldout>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CandidatePattern {
    pub pattern_key: String,
    /// Distinct affected tasks (NOT raw retry count).
    pub distinct_affected_tasks: usize,
    pub eligible_tasks: usize,
    pub support_fraction: f64,
    pub raw_attempt_count: usize,
    pub comparable_successes: usize,
    pub unknown_human_time_tasks: usize,
    pub active_human_seconds_observed: u64,
    pub elapsed_seconds_total: u64,
    pub task_ids: Vec<String>,
    pub families: Vec<String>,
    pub confounders: Vec<String>,
    pub dismissed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrequencyBaselineEntry {
    pub pattern_key: String,
    pub raw_attempt_count: usize,
    pub distinct_affected_tasks: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Abstention {
    pub reason: String,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdvisorProposal {
    pub pattern_key: String,
    pub hypothesis: String,
    pub alternative_explanation: String,
    pub cited_task_ids: Vec<String>,
    pub claimed_affected_count: usize,
    pub verifier_id: String,
    #[serde(default)]
    pub requested_command: Option<String>,
    #[serde(default)]
    pub request_execution: bool,
    #[serde(default)]
    pub request_grant: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AdvisorValidationResult {
    pub accepted: bool,
    pub rejected_reasons: Vec<String>,
    pub recomputed_affected_count: Option<usize>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    AdvisoryReady,
    Blocked,
    InsufficientEvidence,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProposedComparison {
    pub plan_digest: String,
    pub status: PlanStatus,
    pub execution_authorized: bool,
    pub auto_schedule: bool,
    pub approval_required: bool,
    pub jobs_started: usize,
    pub pattern_key: String,
    pub baseline_label: String,
    pub challenger_label: String,
    pub verifier_id: Option<String>,
    pub primary_metric: String,
    pub fixed_controls: Vec<String>,
    pub excluded_case_ids: Vec<String>,
    pub budget_microdollars: Option<u64>,
    pub stop_rule: String,
    pub blocked_reasons: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveryReport {
    pub version: u8,
    pub window_id: String,
    pub source_revision: String,
    pub advisor_mode: &'static str,
    pub coverage: SourceCoverage,
    pub evidence_digest: String,
    pub split_manifest: DatasetManifest,
    pub eligible_distinct_tasks: usize,
    pub duplicates_deduplicated: usize,
    pub scheduled_reruns_excluded: usize,
    pub opted_out_excluded: usize,
    pub abstention: Option<Abstention>,
    pub candidates: Vec<CandidatePattern>,
    pub frequency_baseline: Vec<FrequencyBaselineEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advisor_validation: Option<AdvisorValidationResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advisor_budget: Option<AdvisorBudgetEnvelope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advisor_dry_run_preview: Option<AdvisorDryRunPreview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advisor_proposal_summary: Option<AdvisorProposalSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposed_comparison: Option<ProposedComparison>,
    pub invalidated_proposals: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryCheckpoint {
    pub version: u8,
    pub owner_id: String,
    pub source_revision: String,
    pub evidence_digest: String,
    pub split_digest: String,
    pub task_ids: Vec<String>,
    pub attempt_ids: Vec<String>,
    pub last_verified_step: String,
    pub decision_status: String,
    #[serde(default)]
    pub outstanding_risks: Vec<String>,
    pub next_check: String,
}

fn canonical_digest(value: &impl Serialize) -> Result<String> {
    Ok(sha256(&serde_json::to_vec(&serde_json::to_value(value)?)?))
}

pub fn read_snapshot(path: &Path) -> Result<HistorySnapshot> {
    let text = read_text(path, MAX_INPUT_BYTES)?;
    parse_snapshot(&text)
}

pub fn parse_snapshot(text: &str) -> Result<HistorySnapshot> {
    reject_secrets(text)?;
    let snapshot: HistorySnapshot = serde_json::from_str(text)
        .map_err(|err| anyhow::anyhow!("invalid benchmark discovery snapshot: {err}"))?;
    ensure!(
        snapshot.version == DISCOVERY_VERSION,
        "unsupported benchmark discovery snapshot version"
    );
    ensure!(valid_id(&snapshot.window_id), "invalid window_id");
    ensure!(
        valid_id(&snapshot.source_revision),
        "invalid source_revision"
    );
    ensure!(
        snapshot.records.len() <= MAX_RECORDS,
        "snapshot exceeds {MAX_RECORDS} records"
    );
    Ok(snapshot)
}

pub fn read_policy(path: &Path) -> Result<DiscoveryPolicy> {
    let text = read_text(path, 64 * 1024)?;
    reject_secrets(&text)?;
    let policy: DiscoveryPolicy = serde_json::from_str(&text)
        .map_err(|err| anyhow::anyhow!("invalid discovery policy: {err}"))?;
    ensure!(
        policy.min_support_tasks >= 1,
        "min_support_tasks must be >= 1"
    );
    Ok(policy)
}

pub fn read_advisor_proposal(path: &Path) -> Result<AdvisorProposal> {
    let text = read_text(path, 64 * 1024)?;
    reject_secrets(&text)?;
    serde_json::from_str(&text).map_err(|err| anyhow::anyhow!("invalid advisor proposal: {err}"))
}

fn recompute_split_digest(manifest: &mut DatasetManifest) -> Result<()> {
    let payload = json!({
        "version": manifest.version,
        "seed": manifest.seed,
        "holdout_pct": manifest.holdout_pct,
        "workflow_history_ids": manifest.workflow_history_ids,
        "regression_case_ids": manifest.regression_case_ids,
        "representative_ids": manifest.representative_ids,
        "sealed_holdout_ids": manifest.sealed_holdout_ids,
        "sealed_holdout_families": manifest.sealed_holdout_families,
        "retired_holdout_families": manifest.retired_holdout_families,
    });
    manifest.split_digest = canonical_digest(&payload)?;
    Ok(())
}

/// Group all records by `task_family` before splitting so related tasks/retries never leak
/// across discovery and sealed evaluation partitions.
pub fn split_by_family(
    snapshot: &HistorySnapshot,
    seed: u32,
    holdout_pct: u8,
) -> Result<DatasetManifest> {
    ensure!(
        (10..=50).contains(&holdout_pct),
        "holdout_pct must be between 10 and 50"
    );
    let mut families: BTreeMap<String, Vec<&WorkflowRecord>> = BTreeMap::new();
    for rec in &snapshot.records {
        if rec.opted_out || !valid_id(&rec.task_id) || !valid_id(&rec.task_family) {
            continue;
        }
        families
            .entry(rec.task_family.clone())
            .or_default()
            .push(rec);
    }

    let exposed: BTreeSet<&str> = snapshot
        .exposed_holdout_families
        .iter()
        .map(String::as_str)
        .collect();

    let mut workflow_history_ids = BTreeSet::new();
    let mut regression_case_ids = BTreeSet::new();
    let mut representative_ids = BTreeSet::new();
    let mut sealed_holdout_ids = BTreeSet::new();
    let mut sealed_holdout_families = BTreeSet::new();
    let mut retired_holdout_families = Vec::new();

    for (family, recs) in families {
        let digest = sha256(format!("keel-spec50-split-v1/{seed}/{family}").as_bytes());
        let bucket = u8::from_str_radix(&digest[..2], 16).unwrap_or(0) % 100;
        let is_exposed = exposed.contains(family.as_str());
        if is_exposed {
            retired_holdout_families.push(RetiredHoldout {
                family: family.clone(),
                reason: "exposed_before_split".to_owned(),
                retired_at_epoch_s: 0,
            });
        }
        let in_sealed = !is_exposed && bucket < holdout_pct;
        if in_sealed {
            sealed_holdout_families.insert(family);
            for rec in recs {
                sealed_holdout_ids.insert(rec.task_id.clone());
            }
        } else {
            for rec in recs {
                workflow_history_ids.insert(rec.task_id.clone());
                if rec.failed || rec.reopened {
                    regression_case_ids.insert(rec.task_id.clone());
                } else {
                    representative_ids.insert(rec.task_id.clone());
                }
            }
        }
    }

    let mut manifest = DatasetManifest {
        version: DISCOVERY_VERSION,
        seed,
        holdout_pct,
        split_digest: String::new(),
        workflow_history_ids: workflow_history_ids.into_iter().collect(),
        regression_case_ids: regression_case_ids.into_iter().collect(),
        representative_ids: representative_ids.into_iter().collect(),
        sealed_holdout_ids: sealed_holdout_ids.into_iter().collect(),
        sealed_holdout_families: sealed_holdout_families.into_iter().collect(),
        retired_holdout_families,
    };
    recompute_split_digest(&mut manifest)?;
    Ok(manifest)
}

/// Retire a holdout family that was exposed to discovery or an advisor, updating `split_digest`.
pub fn retire_exposed_holdout(
    manifest: &mut DatasetManifest,
    family: &str,
    reason: &str,
    retired_at_epoch_s: i64,
) -> Result<bool> {
    ensure!(valid_id(family), "invalid family id");
    let removed = manifest.sealed_holdout_families.iter().any(|f| f == family);
    if removed {
        manifest.sealed_holdout_families.retain(|f| f != family);
        manifest.retired_holdout_families.push(RetiredHoldout {
            family: family.to_owned(),
            reason: display_metadata(reason, 128).unwrap_or_else(|| "exposed".to_owned()),
            retired_at_epoch_s,
        });
        recompute_split_digest(manifest)?;
    }
    Ok(removed)
}

/// Validate an optional external or stub advisor proposal strictly against Keel's local counts,
/// discovery-only task IDs (excluding sealed holdouts), and allowlisted verifiers.
pub fn validate_advisor_proposal(
    proposal: &AdvisorProposal,
    candidates: &[CandidatePattern],
    sealed_task_ids: &BTreeSet<String>,
    allowed_verifiers: &BTreeSet<String>,
) -> AdvisorValidationResult {
    let mut rejected = Vec::new();
    if proposal.requested_command.is_some() {
        rejected.push("executable_command_forbidden".to_owned());
    }
    if proposal.request_execution {
        rejected.push("execution_request_forbidden".to_owned());
    }
    if proposal.request_grant {
        rejected.push("grant_request_forbidden".to_owned());
    }
    if proposal.hypothesis.trim().is_empty() || proposal.alternative_explanation.trim().is_empty() {
        rejected.push("hypothesis_or_alternative_missing".to_owned());
    }
    if !allowed_verifiers.is_empty() && !allowed_verifiers.contains(&proposal.verifier_id) {
        rejected.push("unknown_or_disallowed_verifier".to_owned());
    }
    for id in &proposal.cited_task_ids {
        if sealed_task_ids.contains(id) {
            rejected.push(format!("sealed_holdout_referenced:{id}"));
        }
    }
    let Some(cand) = candidates
        .iter()
        .find(|c| c.pattern_key == proposal.pattern_key)
    else {
        rejected.push("unknown_pattern_key".to_owned());
        return AdvisorValidationResult {
            accepted: false,
            rejected_reasons: rejected,
            recomputed_affected_count: None,
        };
    };
    let known: BTreeSet<&str> = cand.task_ids.iter().map(String::as_str).collect();
    for id in &proposal.cited_task_ids {
        if !sealed_task_ids.contains(id) && !known.contains(id.as_str()) {
            rejected.push(format!("nonexistent_task_reference:{id}"));
        }
    }
    if proposal.claimed_affected_count != cand.distinct_affected_tasks {
        rejected.push(format!(
            "inflated_or_mismatched_count: claimed={} recomputed={}",
            proposal.claimed_affected_count, cand.distinct_affected_tasks
        ));
    }
    AdvisorValidationResult {
        accepted: rejected.is_empty(),
        rejected_reasons: rejected,
        recomputed_affected_count: Some(cand.distinct_affected_tasks),
    }
}

/// Bind an operator approval to the exact recomputed plan digest.
pub fn verify_approval_binding(plan: &ProposedComparison, approved_digest: &str) -> Result<()> {
    ensure!(
        plan.plan_digest == approved_digest,
        "approval digest does not match current recomputed plan (stale approval or evidence drift)"
    );
    ensure!(
        plan.status == PlanStatus::AdvisoryReady,
        "plan is not ready for execution approval"
    );
    Ok(())
}

/// Verify checkpoint integrity before resuming benchmark discovery on another worker.
pub fn validate_checkpoint_resume(
    checkpoint: &DiscoveryCheckpoint,
    current_owner: &str,
    current_revision: &str,
    current_split_digest: &str,
) -> Result<()> {
    ensure!(
        checkpoint.version == DISCOVERY_VERSION,
        "unsupported checkpoint version"
    );
    ensure!(
        checkpoint.owner_id == current_owner,
        "stale checkpoint owner"
    );
    ensure!(
        checkpoint.source_revision == current_revision,
        "checkpoint source revision mismatch"
    );
    ensure!(
        checkpoint.split_digest == current_split_digest,
        "split digest altered since checkpoint"
    );
    Ok(())
}

/// Build a strictly advisory-only proposed comparison (starts zero jobs).
pub fn build_proposed_comparison(
    candidate: &CandidatePattern,
    verifier_id: Option<&str>,
    allowed_verifiers: &BTreeSet<String>,
    budget_microdollars: Option<u64>,
    excluded_case_ids: Vec<String>,
) -> Result<ProposedComparison> {
    let mut blocked = Vec::new();
    let valid_verifier = verifier_id.filter(|v| {
        valid_id(v) && (allowed_verifiers.is_empty() || allowed_verifiers.contains(*v))
    });
    if valid_verifier.is_none() {
        blocked.push("missing_or_invalid_verifier".to_owned());
    }
    if budget_microdollars.is_none_or(|b| b == 0) {
        blocked.push("missing_budget_ceiling".to_owned());
    }
    let status = if !blocked.is_empty() {
        PlanStatus::Blocked
    } else if !candidate.confounders.is_empty() {
        PlanStatus::InsufficientEvidence
    } else {
        PlanStatus::AdvisoryReady
    };

    let mut plan = ProposedComparison {
        plan_digest: String::new(),
        status,
        execution_authorized: false,
        auto_schedule: false,
        approval_required: true,
        jobs_started: 0,
        pattern_key: candidate.pattern_key.clone(),
        baseline_label: "current_method".to_owned(),
        challenger_label: format!("targeted_check_{}", candidate.pattern_key),
        verifier_id: valid_verifier.map(str::to_owned),
        primary_metric: "independent_verifier_pass_rate".to_owned(),
        fixed_controls: vec![
            "same_frozen_cases".to_owned(),
            "independent_verifier_both_arms".to_owned(),
            "sealed_holdout_excluded".to_owned(),
        ],
        excluded_case_ids,
        budget_microdollars,
        stop_rule: "stop_on_budget_ceiling_or_quality_regression".to_owned(),
        blocked_reasons: blocked,
    };
    plan.plan_digest = canonical_digest(&plan)?;
    Ok(plan)
}

pub fn analyze_snapshot(
    snapshot: &HistorySnapshot,
    policy: &DiscoveryPolicy,
    advisor_proposal: Option<&AdvisorProposal>,
) -> Result<DiscoveryReport> {
    analyze_snapshot_with_advisor(snapshot, policy, advisor_proposal, None, None)
}

pub fn analyze_snapshot_with_advisor(
    snapshot: &HistorySnapshot,
    policy: &DiscoveryPolicy,
    advisor_proposal: Option<&AdvisorProposal>,
    live_config: Option<&LiveAdvisorConfig>,
    transport: Option<&dyn AdvisorTransport>,
) -> Result<DiscoveryReport> {
    if let Some(cfg) = live_config {
        ensure!(
            advisor_proposal.is_none(),
            "cannot combine --advisor proposal file with live advisor config"
        );
        if !cfg.dry_run {
            ensure!(
                cfg.opt_in,
                "live advisor requires explicit opt-in (--advisor-live)"
            );
        }
        cfg.validate()?;
    }
    let seed = snapshot.split_seed.unwrap_or(42);
    let holdout_pct = snapshot.holdout_pct.unwrap_or(DEFAULT_HOLDOUT_PCT);
    let split_manifest = split_by_family(snapshot, seed, holdout_pct)?;
    let sealed_ids: BTreeSet<String> = split_manifest.sealed_holdout_ids.iter().cloned().collect();
    let dismissed: BTreeSet<&str> = snapshot
        .dismissed_patterns
        .iter()
        .map(String::as_str)
        .collect();
    let allowed_verifiers: BTreeSet<String> = snapshot.allowed_verifiers.iter().cloned().collect();

    // Deduplicate by (task_id, attempt_id); exclude opted-out, scheduled reruns, and sealed holdouts.
    let mut seen_attempts = BTreeSet::new();
    let mut duplicates_deduplicated = 0usize;
    let mut scheduled_reruns_excluded = 0usize;
    let mut opted_out_excluded = 0usize;
    let mut invalidated_proposals = Vec::new();
    let mut discovery_records: Vec<&WorkflowRecord> = Vec::new();

    for rec in snapshot.records.iter().take(policy.max_records) {
        if rec.opted_out {
            opted_out_excluded += 1;
            invalidated_proposals.push(rec.pattern_key.clone());
            continue;
        }
        if !valid_id(&rec.task_id) || !valid_id(&rec.attempt_id) || !valid_id(&rec.pattern_key) {
            continue;
        }
        if !seen_attempts.insert((rec.task_id.as_str(), rec.attempt_id.as_str())) {
            duplicates_deduplicated += 1;
            continue;
        }
        if rec.is_scheduled_rerun {
            scheduled_reruns_excluded += 1;
            continue;
        }
        if sealed_ids.contains(&rec.task_id) {
            continue;
        }
        discovery_records.push(rec);
    }
    invalidated_proposals.sort();
    invalidated_proposals.dedup();

    // Track per-task metadata across discovery records (never exposing sealed holdout contents).
    let mut all_discovery_tasks = BTreeSet::new();
    let mut global_models = BTreeSet::new();
    let mut global_difficulties = BTreeSet::new();

    #[derive(Default)]
    struct PatternAcc {
        affected_tasks: BTreeSet<String>,
        success_tasks: BTreeSet<String>,
        all_tasks: BTreeSet<String>,
        families: BTreeSet<String>,
        models: BTreeSet<String>,
        difficulties: BTreeSet<String>,
        raw_attempts: usize,
        unknown_human_tasks: BTreeSet<String>,
        human_seconds_by_task: BTreeMap<String, u64>,
        elapsed_seconds: u64,
        verifier_id: Option<String>,
    }

    let mut patterns: BTreeMap<String, PatternAcc> = BTreeMap::new();
    for rec in &discovery_records {
        all_discovery_tasks.insert(rec.task_id.as_str());
        global_models.insert(rec.model_version.as_str());
        if !rec.difficulty.is_empty() {
            global_difficulties.insert(rec.difficulty.as_str());
        }
        let acc = patterns.entry(rec.pattern_key.clone()).or_default();
        acc.all_tasks.insert(rec.task_id.clone());
        acc.families.insert(rec.task_family.clone());
        acc.models.insert(rec.model_version.clone());
        if !rec.difficulty.is_empty() {
            acc.difficulties.insert(rec.difficulty.clone());
        }
        acc.raw_attempts += 1;
        acc.elapsed_seconds = acc.elapsed_seconds.saturating_add(rec.elapsed_seconds);
        if rec.failed || rec.reopened {
            acc.affected_tasks.insert(rec.task_id.clone());
        } else {
            acc.success_tasks.insert(rec.task_id.clone());
        }
        match rec.active_human_seconds {
            Some(secs) => {
                let e = acc
                    .human_seconds_by_task
                    .entry(rec.task_id.clone())
                    .or_insert(0);
                *e = (*e).max(secs);
            }
            None => {
                acc.unknown_human_tasks.insert(rec.task_id.clone());
            }
        }
        if acc.verifier_id.is_none() && rec.verifier_id.is_some() {
            acc.verifier_id.clone_from(&rec.verifier_id);
        }
    }

    let eligible_distinct_tasks = all_discovery_tasks.len();

    // Frequency-only baseline ranking (raw attempts descending, then pattern key).
    let mut frequency_baseline: Vec<FrequencyBaselineEntry> = patterns
        .iter()
        .map(|(key, acc)| FrequencyBaselineEntry {
            pattern_key: key.clone(),
            raw_attempt_count: acc.raw_attempts,
            distinct_affected_tasks: acc.affected_tasks.len(),
        })
        .collect();
    frequency_baseline.sort_by(|a, b| {
        b.raw_attempt_count
            .cmp(&a.raw_attempt_count)
            .then_with(|| a.pattern_key.cmp(&b.pattern_key))
    });

    // Policy ranking: distinct affected tasks descending, stable tie-break by pattern_key.
    let mut candidates = Vec::new();
    let mut candidate_verifiers: BTreeMap<String, Option<String>> = BTreeMap::new();
    for (pattern_key, acc) in patterns {
        let distinct_affected = acc.affected_tasks.len();
        if distinct_affected == 0 {
            continue;
        }
        let mut confounders = Vec::new();
        if acc.models.len() > 1 {
            confounders.push("multiple_model_versions".to_owned());
        }
        if acc.difficulties.len() > 1 {
            confounders.push("mixed_task_difficulty".to_owned());
        }
        let support_fraction = if eligible_distinct_tasks > 0 {
            distinct_affected as f64 / eligible_distinct_tasks as f64
        } else {
            0.0
        };
        candidate_verifiers.insert(pattern_key.clone(), acc.verifier_id);
        candidates.push(CandidatePattern {
            dismissed: dismissed.contains(pattern_key.as_str()),
            task_ids: acc.affected_tasks.into_iter().collect(),
            families: acc.families.into_iter().collect(),
            distinct_affected_tasks: distinct_affected,
            eligible_tasks: eligible_distinct_tasks,
            support_fraction,
            raw_attempt_count: acc.raw_attempts,
            comparable_successes: acc.success_tasks.len(),
            unknown_human_time_tasks: acc.unknown_human_tasks.len(),
            active_human_seconds_observed: acc.human_seconds_by_task.values().sum(),
            elapsed_seconds_total: acc.elapsed_seconds,
            confounders,
            pattern_key,
        });
    }
    candidates.sort_by(|a, b| {
        b.distinct_affected_tasks
            .cmp(&a.distinct_affected_tasks)
            .then_with(|| a.pattern_key.cmp(&b.pattern_key))
    });

    let sealed_families: BTreeSet<String> = split_manifest
        .sealed_holdout_families
        .iter()
        .cloned()
        .collect();

    // Honest abstention logic (computed before any paid live advisor call).
    let top_active = candidates.iter().find(|c| !c.dismissed);
    let abstention =
        if policy.require_complete_coverage && snapshot.coverage.state != CoverageState::Complete {
            Some(Abstention {
                reason: "partial_or_unavailable_coverage".to_owned(),
                detail: format!(
                    "Coverage is {:?}; ranking and recommendations withheld.",
                    snapshot.coverage.state
                ),
            })
        } else if snapshot.coverage.capped || snapshot.coverage.skipped_count > 0 {
            Some(Abstention {
                reason: "truncated_history_window".to_owned(),
                detail: "Snapshot was capped or skipped records; ranking withheld.".to_owned(),
            })
        } else if let Some(top) = top_active {
            if top.distinct_affected_tasks < policy.min_support_tasks {
                Some(Abstention {
                    reason: "thin_support".to_owned(),
                    detail: format!(
                        "Top pattern '{}' affects {} distinct task(s); minimum support is {}.",
                        top.pattern_key, top.distinct_affected_tasks, policy.min_support_tasks
                    ),
                })
            } else if policy.disallow_unresolved_confounders && !top.confounders.is_empty() {
                Some(Abstention {
                    reason: "unresolved_confounders".to_owned(),
                    detail: format!(
                        "Top pattern '{}' has unresolved confounders: {}.",
                        top.pattern_key,
                        top.confounders.join(", ")
                    ),
                })
            } else {
                None
            }
        } else {
            Some(Abstention {
                reason: "no_actionable_pattern".to_owned(),
                detail: "No recurring non-dismissed failure pattern found in eligible tasks."
                    .to_owned(),
            })
        };

    // Optional advisor path: static external file, dry-run preview, or budgeted live advisor.
    let mut advisor_mode = "deterministic_no_ai";
    let mut advisor_validation = None;
    let mut advisor_budget = None;
    let mut advisor_dry_run_preview = None;
    let mut advisor_proposal_summary = None;
    let mut validated_verifier_override: Option<String> = None;

    if let Some(proposal) = advisor_proposal {
        let validation =
            validate_advisor_proposal(proposal, &candidates, &sealed_ids, &allowed_verifiers);
        if validation.accepted {
            validated_verifier_override = Some(proposal.verifier_id.clone());
        }
        advisor_validation = Some(validation);
        advisor_mode = "validated_external_proposal";
    } else if let Some(cfg) = live_config {
        if cfg.dry_run {
            let (envelope, preview) = preview_live_advisor(
                cfg,
                &snapshot.window_id,
                &snapshot.source_revision,
                &candidates,
                &sealed_ids,
                &sealed_families,
                &allowed_verifiers,
            )?;
            advisor_budget = Some(envelope);
            advisor_dry_run_preview = Some(preview);
            advisor_mode = "live_advisor_dry_run";
        } else if abstention.is_none() {
            let transport = transport
                .ok_or_else(|| anyhow::anyhow!("live advisor requires a configured transport"))?;
            let run = invoke_live_advisor(
                cfg,
                &snapshot.window_id,
                &snapshot.source_revision,
                &candidates,
                &sealed_ids,
                &sealed_families,
                &allowed_verifiers,
                transport,
            )?;
            if run.validation.accepted {
                validated_verifier_override = Some(run.proposal.verifier_id.clone());
                advisor_mode = "live_advisor_validated";
            } else {
                advisor_mode = "live_advisor_rejected";
            }
            advisor_validation = Some(run.validation);
            advisor_budget = Some(run.budget_envelope);
            advisor_proposal_summary = Some(run.proposal_summary);
        }
    }

    let proposed_comparison = if abstention.is_none() {
        if let Some(top) = top_active {
            let verifier = validated_verifier_override.as_deref().or_else(|| {
                candidate_verifiers
                    .get(&top.pattern_key)
                    .and_then(Option::as_deref)
            });
            Some(build_proposed_comparison(
                top,
                verifier,
                &allowed_verifiers,
                snapshot.budget_microdollars,
                split_manifest.sealed_holdout_ids.clone(),
            )?)
        } else {
            None
        }
    } else {
        None
    };

    let evidence_digest = canonical_digest(&json!({
        "window_id": snapshot.window_id,
        "source_revision": snapshot.source_revision,
        "split_digest": split_manifest.split_digest,
        "candidates": candidates,
    }))?;

    Ok(DiscoveryReport {
        version: DISCOVERY_VERSION,
        window_id: snapshot.window_id.clone(),
        source_revision: snapshot.source_revision.clone(),
        advisor_mode,
        coverage: snapshot.coverage.clone(),
        evidence_digest,
        split_manifest,
        eligible_distinct_tasks,
        duplicates_deduplicated,
        scheduled_reruns_excluded,
        opted_out_excluded,
        abstention,
        candidates,
        frequency_baseline,
        advisor_validation,
        advisor_budget,
        advisor_dry_run_preview,
        advisor_proposal_summary,
        proposed_comparison,
        invalidated_proposals,
    })
}

fn write_report_text(out: &mut impl Write, report: &DiscoveryReport) -> Result<()> {
    writeln!(
        out,
        "Benchmark discovery v{} · window={} · mode={} · coverage={:?}",
        report.version, report.window_id, report.advisor_mode, report.coverage.state
    )?;
    writeln!(
        out,
        "Eligible tasks: {} · sealed holdouts: {} · retired families: {}",
        report.eligible_distinct_tasks,
        report.split_manifest.sealed_holdout_ids.len(),
        report.split_manifest.retired_holdout_families.len()
    )?;
    if let Some(budget) = &report.advisor_budget {
        let obs = match (
            budget.observed_cost_microdollars,
            budget.observed_input_tokens,
            budget.observed_output_tokens,
        ) {
            (Some(cost), Some(inp), Some(out_tok)) => format!(
                " · observed=${:.6} ({}/{} tok)",
                cost as f64 / 1_000_000.0,
                inp.saturating_add(out_tok),
                budget.max_tokens
            ),
            _ => String::new(),
        };
        writeln!(
            out,
            "Advisor budget ({} / {}): cap=${:.6} · est_max=${:.6} · est_in={} max_out={} max_tok={}{}",
            budget.provider,
            budget.model,
            budget.max_cost_microdollars as f64 / 1_000_000.0,
            budget.estimated_max_cost_microdollars as f64 / 1_000_000.0,
            budget.estimated_input_tokens,
            budget.max_output_tokens,
            budget.max_tokens,
            obs
        )?;
    }
    if let Some(preview) = &report.advisor_dry_run_preview {
        writeln!(
            out,
            "Dry-run preview: network_called={} · prompt_sha256={} · sealed_excluded={} ({} families)",
            preview.network_called,
            &preview.prompt_sha256[..12],
            preview.sealed_holdouts_excluded,
            preview.sealed_families_excluded
        )?;
        writeln!(
            out,
            "Redacted payload: {}",
            serde_json::to_string(&preview.redacted_payload)?
        )?;
    }
    if let Some(val) = &report.advisor_validation {
        if val.accepted {
            writeln!(
                out,
                "Advisor validation: accepted (recomputed count={})",
                val.recomputed_affected_count
                    .map_or_else(|| "none".to_owned(), |n| n.to_string())
            )?;
        } else {
            writeln!(
                out,
                "Advisor validation: rejected ({})",
                val.rejected_reasons.join(", ")
            )?;
        }
    }
    if let Some(ab) = &report.abstention {
        writeln!(out, "Abstained ({}): {}", ab.reason, ab.detail)?;
    } else if let Some(plan) = &report.proposed_comparison {
        writeln!(
            out,
            "Advisory proposal: {} · status={:?} · jobs_started={} · digest={}",
            plan.pattern_key,
            plan.status,
            plan.jobs_started,
            &plan.plan_digest[..12]
        )?;
    }
    Ok(())
}

const KNOWN_ADVISOR_MODES: [&str; 5] = [
    "deterministic_no_ai",
    "validated_external_proposal",
    "live_advisor_dry_run",
    "live_advisor_validated",
    "live_advisor_rejected",
];

fn load_report_file(path: &Path, policy: &DiscoveryPolicy) -> Option<Value> {
    let text = read_text(path, MAX_INPUT_BYTES).ok()?;
    reject_secrets(&text).ok()?;
    if let Ok(snapshot) = parse_snapshot(&text) {
        let report = analyze_snapshot(&snapshot, policy, None).ok()?;
        return serde_json::to_value(&report).ok();
    }
    let val: Value = serde_json::from_str(&text).ok()?;
    let version = val.get("version").and_then(Value::as_u64)?;
    let window_id = val.get("window_id").and_then(Value::as_str)?;
    let source_revision = val.get("source_revision").and_then(Value::as_str)?;
    let mode = val.get("advisor_mode").and_then(Value::as_str)?;
    if version != u64::from(DISCOVERY_VERSION)
        || !valid_id(window_id)
        || !valid_id(source_revision)
        || !KNOWN_ADVISOR_MODES.contains(&mode)
    {
        return None;
    }
    if let Some(plan) = val.get("proposed_comparison").and_then(Value::as_object)
        && (plan.get("execution_authorized").and_then(Value::as_bool) != Some(false)
            || plan.get("auto_schedule").and_then(Value::as_bool) != Some(false)
            || plan.get("jobs_started").and_then(Value::as_u64) != Some(0))
    {
        return None;
    }
    Some(val)
}

/// Read-only Studio Method summary sourced from `$KEEL_EVIDENCE_DIR/benchmark-discovery/*.json`.
pub fn load_summary(evidence_dir: Option<&Path>) -> Value {
    let policy = DiscoveryPolicy::default();
    let (reports, status) = collect_summary_reports(
        evidence_dir,
        "benchmark-discovery",
        MAX_EVIDENCE_FILES,
        |path| load_report_file(path, &policy),
    );
    let advisor_mode = reports
        .iter()
        .find_map(|r| {
            r.get("advisor_mode")
                .and_then(Value::as_str)
                .filter(|m| *m != "deterministic_no_ai")
        })
        .unwrap_or("deterministic_no_ai");
    let advisor_budget_enforced = reports
        .iter()
        .any(|r| r.pointer("/advisor_budget/budget_enforced") == Some(&Value::Bool(true)));
    json!({
        "version": DISCOVERY_VERSION,
        "status": status,
        "advisor_mode": advisor_mode,
        "advisor_budget_enforced": advisor_budget_enforced,
        "reports": reports,
    })
}
