//! Spec 49: Harness effectiveness and workflow productivity (offline deterministic core).
//!
//! Locked defaults (ADR-0050):
//! - Human attention tracking is OFF by default and started/stopped manually by the operator.
//! - Attention is never inferred from clicks, open tabs, waiting workers, or wall time.
//! - Headline verified-outcomes-per-human-hour is hidden (`None`) whenever attention coverage
//!   is disabled, missing, unconfirmed, has unresolved attribution, or totals zero hours.
//! - Each experiment declares its own quality and cost gates with a floor of `MIN_TASKS_PER_ARM`
//!   (5) tasks per arm; meeting the floor alone does not prove sufficient evidence.
//! - Task difficulty is assigned by the operator before work starts.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dispatch::sha256;
use crate::local_file::{display_metadata, read_text, reject_secrets};

pub const REPORT_VERSION: u8 = 1;
pub const EVENT_VERSION: u8 = 1;
/// Owner-locked floor for tasks per arm in an effectiveness experiment gate.
pub const MIN_TASKS_PER_ARM: usize = 5;
pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
const MAX_EVENTS: usize = 4096;
const MAX_ATTENTION_INTERVALS: usize = 4096;
const MAX_EVIDENCE_FILES: usize = 32;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Compute a cohort effectiveness report (and optional comparison / experiment gate).
    Report {
        /// Versioned local effectiveness event log (JSON, up to 1 MiB).
        #[arg(long)]
        events: PathBuf,
        /// Optional candidate cohort event log to compare against `--events`.
        #[arg(long)]
        candidate: Option<PathBuf>,
        /// Optional experiment gate specification JSON.
        #[arg(long)]
        gate: Option<PathBuf>,
        /// Explicitly opt in to human attention tracking for this report (default: off).
        #[arg(long)]
        attention_enabled: bool,
        #[arg(long)]
        json: bool,
    },
    /// Summarize manual attention intervals, overlap-unioned totals, and coverage gaps.
    AttentionSummary {
        /// Versioned local effectiveness event log (JSON, up to 1 MiB).
        #[arg(long)]
        events: PathBuf,
        /// Explicitly opt in to human attention tracking (default: off).
        #[arg(long)]
        attention_enabled: bool,
        #[arg(long)]
        json: bool,
    },
    /// Preview retention pruning of expired attention intervals (never mutates in place).
    PruneAttention {
        /// Versioned local effectiveness event log (JSON, up to 1 MiB).
        #[arg(long)]
        events: PathBuf,
        /// Delete intervals whose `end_epoch_s` is strictly before this epoch timestamp.
        #[arg(long)]
        before_epoch: i64,
        #[arg(long)]
        json: bool,
    },
}

impl Command {
    pub fn json_requested(&self) -> bool {
        matches!(
            self,
            Self::Report { json: true, .. }
                | Self::AttentionSummary { json: true, .. }
                | Self::PruneAttention { json: true, .. }
        )
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        match self {
            Self::Report {
                events,
                candidate,
                gate,
                attention_enabled,
                json,
            } => {
                let mut baseline_log = read_event_log(&events)?;
                if attention_enabled {
                    baseline_log.attention_tracking_enabled = true;
                }
                let candidate_log = match candidate {
                    Some(path) => {
                        let mut log = read_event_log(&path)?;
                        if attention_enabled {
                            log.attention_tracking_enabled = true;
                        }
                        Some(log)
                    }
                    None => None,
                };
                let gate_spec = match gate {
                    Some(path) => Some(read_gate_spec(&path)?),
                    None => None,
                };
                let report =
                    build_report(&baseline_log, candidate_log.as_ref(), gate_spec.as_ref())?;
                if json {
                    crate::json(out, &report)?;
                } else {
                    write_report_text(out, &report)?;
                }
                Ok(ExitCode::SUCCESS)
            }
            Self::AttentionSummary {
                events,
                attention_enabled,
                json,
            } => {
                let mut log = read_event_log(&events)?;
                if attention_enabled {
                    log.attention_tracking_enabled = true;
                }
                let baseline = compute_baseline(&log)?;
                let payload = json!({
                    "version": REPORT_VERSION,
                    "attention_tracking_enabled": log.attention_tracking_enabled,
                    "attention_coverage": baseline.attention_coverage,
                    "measured_human_seconds": baseline.measured_human_seconds,
                    "estimate_seconds_separate": baseline.estimate_seconds_separate,
                    "headline_outcomes_per_human_hour": baseline.verified_outcomes_per_human_hour,
                    "headline_suppressed_reasons": baseline.headline_suppressed_reasons,
                });
                if json {
                    crate::json_value(out, &payload)?;
                } else {
                    writeln!(
                        out,
                        "Attention tracking: {} · measured: {}s · estimates (separate): {}s",
                        if log.attention_tracking_enabled {
                            "enabled (manual)"
                        } else {
                            "off (default)"
                        },
                        baseline.measured_human_seconds,
                        baseline.estimate_seconds_separate
                    )?;
                    match baseline.verified_outcomes_per_human_hour {
                        Some(rate) => writeln!(out, "Headline rate: {rate:.3} outcomes/hour")?,
                        None => writeln!(
                            out,
                            "Headline rate: hidden ({})",
                            baseline.headline_suppressed_reasons.join("; ")
                        )?,
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
            Self::PruneAttention {
                events,
                before_epoch,
                json,
            } => {
                let mut log = read_event_log(&events)?;
                let removed = prune_expired_attention(&mut log, before_epoch);
                let payload = json!({
                    "version": REPORT_VERSION,
                    "dry_run": true,
                    "before_epoch_s": before_epoch,
                    "removed_intervals": removed,
                    "remaining_intervals": log.attention_intervals.len(),
                });
                if json {
                    crate::json_value(out, &payload)?;
                } else {
                    writeln!(
                        out,
                        "Preview prune (< {before_epoch}): {removed} removed, {} remaining",
                        log.attention_intervals.len()
                    )?;
                }
                Ok(ExitCode::SUCCESS)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Difficulty {
    Trivial,
    Easy,
    Medium,
    Hard,
}

impl Difficulty {
    fn rank(self) -> u8 {
        match self {
            Self::Trivial => 0,
            Self::Easy => 1,
            Self::Medium => 2,
            Self::Hard => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationState {
    On,
    Off,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptKind {
    Primary,
    Retry,
    Handoff,
    FollowUp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalState {
    Open,
    Verified,
    Reopened,
    Failed,
    Abandoned,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionCategory {
    Setup,
    Supervision,
    Review,
    Intervention,
    Rework,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionSource {
    ManualStartStop,
    RetrospectiveCorrection,
    Estimate,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationEvidence {
    pub verifier_id: String,
    pub criterion_id: String,
    pub passed: bool,
    pub evidence_digest: String,
    pub verified_at_epoch_s: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectivenessEvent {
    pub event_id: String,
    pub task_id: String,
    pub occurred_at_epoch_s: i64,
    pub payload: EventPayload,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum EventPayload {
    TaskDeclared {
        project: String,
        task_class: String,
        /// Must be assigned by the operator before work starts.
        preassigned_difficulty: Difficulty,
        criterion_id: String,
        model_version: String,
        adapter: String,
        harness_digest: String,
        #[serde(default)]
        environment: String,
        #[serde(default)]
        component_activation: BTreeMap<String, ActivationState>,
        #[serde(default)]
        assigned_before_start: bool,
    },
    AttemptRecorded {
        attempt_id: String,
        worker_id: String,
        kind: AttemptKind,
        started_at_epoch_s: i64,
        ended_at_epoch_s: i64,
        #[serde(default)]
        queue_seconds: u64,
        #[serde(default)]
        execution_seconds: u64,
        #[serde(default)]
        tokens: u64,
        #[serde(default)]
        cost_microdollars: Option<u64>,
        #[serde(default)]
        claimed_complete: bool,
        #[serde(default)]
        verification: Option<VerificationEvidence>,
    },
    TaskReopened {
        reason: String,
        #[serde(default)]
        defect: bool,
    },
    TaskClosed {
        state: TerminalState,
    },
    InterventionRecorded {
        count: u64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttentionInterval {
    pub interval_id: String,
    pub operator_id: String,
    /// Opaque task IDs covered by this interval (1 task = direct, >1 = shared).
    pub task_ids: Vec<String>,
    pub category: AttentionCategory,
    pub source: AttentionSource,
    pub start_epoch_s: i64,
    pub end_epoch_s: i64,
    #[serde(default)]
    pub confirmed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventLog {
    pub version: u8,
    pub cohort_id: String,
    pub window_start_epoch_s: i64,
    pub window_end_epoch_s: i64,
    pub cutoff_epoch_s: i64,
    #[serde(default)]
    pub followup_seconds: u64,
    /// Owner-locked default: attention tracking is OFF unless explicitly opted in.
    #[serde(default)]
    pub attention_tracking_enabled: bool,
    #[serde(default)]
    pub events: Vec<EffectivenessEvent>,
    #[serde(default)]
    pub attention_intervals: Vec<AttentionInterval>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentGateSpec {
    pub experiment_id: String,
    pub primary_metric: String,
    pub min_useful_effect: f64,
    /// Per-experiment arm floor; must be >= `MIN_TASKS_PER_ARM` (5).
    pub min_tasks_per_arm: usize,
    pub max_defect_rate: f64,
    pub max_reopen_rate: f64,
    #[serde(default)]
    pub max_cost_microdollars_per_task: Option<u64>,
    #[serde(default)]
    pub mandatory_controls: Vec<String>,
    #[serde(default)]
    pub requires_human_attention: bool,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskSummary {
    pub task_id: String,
    pub project: String,
    pub task_class: String,
    pub difficulty: Difficulty,
    pub model_version: String,
    pub harness_digest: String,
    pub environment: String,
    pub terminal_state: TerminalState,
    pub verified_at_cutoff: bool,
    pub first_pass_success: bool,
    pub reopened_count: u64,
    pub defect_count: u64,
    pub rework_count: u64,
    pub attempt_count: usize,
    pub distinct_workers: usize,
    pub intervention_count: u64,
    pub queue_seconds: u64,
    pub execution_seconds: u64,
    pub tokens: u64,
    pub cost_microdollars: Option<u64>,
    pub elapsed_to_verification_s: Option<u64>,
    pub unknown_activation_components: Vec<String>,
    pub component_activation: BTreeMap<String, ActivationState>,
    pub difficulty_assigned_before_start: bool,
    pub agent_claim_without_verifier: bool,
    pub attention_covered: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttentionCoverage {
    pub enabled: bool,
    pub tasks_covered: usize,
    pub tasks_total: usize,
    pub missing_task_ids: Vec<String>,
    pub rejected_intervals: usize,
    pub unallocated_shared_seconds: u64,
    pub gaps_unknown: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RateWithCounts {
    pub numerator: usize,
    pub denominator: usize,
    pub rate: Option<f64>,
}

impl RateWithCounts {
    fn new(numerator: usize, denominator: usize) -> Self {
        let rate = (denominator > 0).then(|| numerator as f64 / denominator as f64);
        Self {
            numerator,
            denominator,
            rate,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BaselineSummary {
    pub cohort_id: String,
    pub window_start_epoch_s: i64,
    pub window_end_epoch_s: i64,
    pub cutoff_epoch_s: i64,
    pub followup_complete: bool,
    pub tasks_total: usize,
    pub verified_outcomes: usize,
    pub open_tasks: usize,
    pub failed_tasks: usize,
    pub abandoned_tasks: usize,
    pub reopened_tasks: usize,
    pub defect_tasks: usize,
    pub total_attempts: usize,
    pub total_rework: u64,
    pub total_interventions: u64,
    pub total_queue_seconds: u64,
    pub total_execution_seconds: u64,
    pub total_tokens: u64,
    pub cost_per_verified_microdollars: Option<u64>,
    pub measured_human_seconds: u64,
    pub review_seconds: u64,
    pub rework_seconds: u64,
    pub estimate_seconds_separate: u64,
    /// Hidden (`None`) unless attention is enabled, fully covered, confirmed, and > 0s.
    pub verified_outcomes_per_human_hour: Option<f64>,
    pub headline_suppressed_reasons: Vec<String>,
    pub attention_coverage: AttentionCoverage,
    pub first_pass_success: RateWithCounts,
    pub reopen_rate: RateWithCounts,
    pub defect_rate: RateWithCounts,
    pub duplicate_events_ignored: usize,
    pub rejected_events: usize,
    pub evidence_digest: String,
    pub tasks: Vec<TaskSummary>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonVerdict {
    Improvement,
    Regression,
    TradeOff,
    Confounded,
    InsufficientEvidence,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StratumSummary {
    pub project: String,
    pub task_class: String,
    pub difficulty: Difficulty,
    pub model_version: String,
    pub environment: String,
    pub baseline_tasks: usize,
    pub candidate_tasks: usize,
    pub baseline_verified: usize,
    pub candidate_verified: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CohortComparison {
    pub verdict: ComparisonVerdict,
    pub baseline_digest: String,
    pub candidate_digest: String,
    pub task_mix_shift: bool,
    pub concurrent_changes: Vec<String>,
    pub missing_activation_components: Vec<String>,
    pub quality_regressed: bool,
    pub throughput_changed: Option<f64>,
    pub rework_delta: i64,
    pub intervention_delta: i64,
    pub review_seconds_delta: Option<i64>,
    pub cost_per_verified_delta: Option<i64>,
    pub strata: Vec<StratumSummary>,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GateEvaluation {
    pub experiment_id: String,
    pub primary_metric: String,
    pub min_tasks_per_arm_required: usize,
    pub baseline_arm_tasks: usize,
    pub candidate_arm_tasks: usize,
    pub floor_met: bool,
    pub quality_gate_passed: bool,
    pub cost_gate_passed: bool,
    pub sufficient_evidence: bool,
    pub adoption_recommended: bool,
    pub operator_time_saving_claim_allowed: bool,
    pub jobs_started: usize,
    pub blocked_reasons: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recommendation {
    Keep,
    Revise,
    Retire,
    CollectMoreEvidence,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EffectivenessReport {
    pub version: u8,
    pub stream: &'static str,
    pub recommendation: Recommendation,
    pub recommendations_enabled: bool,
    pub baseline: BaselineSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate: Option<BaselineSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison: Option<CohortComparison>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experiment_gate: Option<GateEvaluation>,
    pub limitations: Vec<String>,
    pub evidence_links: Vec<String>,
}

pub(crate) fn valid_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 96
        && display_metadata(trimmed, 96).is_some()
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/'))
}

pub fn read_event_log(path: &Path) -> Result<EventLog> {
    let text = read_text(path, MAX_INPUT_BYTES)?;
    parse_event_log(&text)
}

pub fn parse_event_log(text: &str) -> Result<EventLog> {
    reject_secrets(text)?;
    let log: EventLog = serde_json::from_str(text)
        .map_err(|err| anyhow::anyhow!("invalid effectiveness event log: {err}"))?;
    ensure!(
        log.version == EVENT_VERSION,
        "unsupported effectiveness event log version"
    );
    ensure!(valid_id(&log.cohort_id), "invalid cohort_id");
    ensure!(
        log.window_end_epoch_s >= log.window_start_epoch_s,
        "cohort window_end_epoch_s precedes window_start_epoch_s"
    );
    ensure!(
        log.cutoff_epoch_s >= log.window_start_epoch_s,
        "cutoff_epoch_s precedes window_start_epoch_s"
    );
    ensure!(
        log.events.len() <= MAX_EVENTS,
        "event log exceeds {MAX_EVENTS} events"
    );
    ensure!(
        log.attention_intervals.len() <= MAX_ATTENTION_INTERVALS,
        "event log exceeds {MAX_ATTENTION_INTERVALS} attention intervals"
    );
    Ok(log)
}

pub fn read_gate_spec(path: &Path) -> Result<ExperimentGateSpec> {
    let text = read_text(path, 64 * 1024)?;
    reject_secrets(&text)?;
    let spec: ExperimentGateSpec = serde_json::from_str(&text)
        .map_err(|err| anyhow::anyhow!("invalid experiment gate spec: {err}"))?;
    ensure!(valid_id(&spec.experiment_id), "invalid experiment_id");
    ensure!(valid_id(&spec.primary_metric), "invalid primary_metric");
    ensure!(
        spec.min_useful_effect.is_finite() && spec.min_useful_effect >= 0.0,
        "min_useful_effect must be finite and non-negative"
    );
    ensure!(
        (0.0..=1.0).contains(&spec.max_defect_rate) && (0.0..=1.0).contains(&spec.max_reopen_rate),
        "rate guardrails must be within 0.0..=1.0"
    );
    Ok(spec)
}

#[derive(Default)]
struct TaskAccumulator {
    project: String,
    task_class: String,
    difficulty: Option<Difficulty>,
    difficulty_assigned_before_start: bool,
    criterion_id: String,
    model_version: String,
    harness_digest: String,
    environment: String,
    component_activation: BTreeMap<String, ActivationState>,
    declared_at: Option<i64>,
    attempt_ids: BTreeSet<String>,
    worker_ids: BTreeSet<String>,
    first_attempt_started: Option<i64>,
    first_attempt_verified: bool,
    verified_at_cutoff: bool,
    verified_at_epoch_s: Option<i64>,
    reopened_count: u64,
    defect_count: u64,
    follow_up_count: u64,
    intervention_count: u64,
    queue_seconds: u64,
    execution_seconds: u64,
    tokens: u64,
    total_cost_microdollars: u64,
    any_cost_unknown: bool,
    terminal_state: Option<TerminalState>,
    agent_claim_without_verifier: bool,
    last_verification_epoch_s: Option<i64>,
    last_reopen_epoch_s: Option<i64>,
}

/// Union overlapping `[start, end)` intervals and return total merged seconds.
pub fn union_interval_seconds(intervals: &[(i64, i64)]) -> u64 {
    if intervals.is_empty() {
        return 0;
    }
    let mut sorted: Vec<(i64, i64)> = intervals.iter().copied().filter(|(s, e)| e > s).collect();
    sorted.sort_unstable();
    let mut total: u64 = 0;
    let mut iter = sorted.into_iter();
    if let Some((mut cur_s, mut cur_e)) = iter.next() {
        for (s, e) in iter {
            if s <= cur_e {
                if e > cur_e {
                    cur_e = e;
                }
            } else {
                total = total.saturating_add(cur_e.saturating_sub(cur_s) as u64);
                cur_s = s;
                cur_e = e;
            }
        }
        total = total.saturating_add(cur_e.saturating_sub(cur_s) as u64);
    }
    total
}

/// Remove attention intervals ending strictly before `before_epoch_s`.
pub fn prune_expired_attention(log: &mut EventLog, before_epoch_s: i64) -> usize {
    let before = log.attention_intervals.len();
    log.attention_intervals
        .retain(|interval| interval.end_epoch_s >= before_epoch_s);
    before - log.attention_intervals.len()
}

/// Delete all attention intervals associated with a specific opaque task ID.
pub fn delete_attention_for_task(log: &mut EventLog, task_id: &str) -> usize {
    let before = log.attention_intervals.len();
    log.attention_intervals.retain_mut(|interval| {
        interval.task_ids.retain(|id| id != task_id);
        !interval.task_ids.is_empty()
    });
    before - log.attention_intervals.len()
}

fn canonical_digest(value: &impl Serialize) -> Result<String> {
    Ok(sha256(&serde_json::to_vec(&serde_json::to_value(value)?)?))
}

pub fn compute_baseline(log: &EventLog) -> Result<BaselineSummary> {
    let mut seen_events = BTreeSet::new();
    let mut duplicate_events_ignored = 0usize;
    let mut rejected_events = 0usize;
    let mut tasks: BTreeMap<String, TaskAccumulator> = BTreeMap::new();

    // Sort deterministically by timestamp then event_id while keeping replay idempotent.
    let mut ordered: Vec<&EffectivenessEvent> = log.events.iter().collect();
    ordered.sort_by_key(|ev| (ev.occurred_at_epoch_s, ev.event_id.as_str()));

    for event in ordered {
        if !valid_id(&event.event_id) || !valid_id(&event.task_id) {
            rejected_events += 1;
            continue;
        }
        if !seen_events.insert(event.event_id.as_str()) {
            duplicate_events_ignored += 1;
            continue;
        }
        let acc = tasks.entry(event.task_id.clone()).or_default();
        match &event.payload {
            EventPayload::TaskDeclared {
                project,
                task_class,
                preassigned_difficulty,
                criterion_id,
                model_version,
                adapter,
                harness_digest,
                environment,
                component_activation,
                assigned_before_start,
            } => {
                if !valid_id(project)
                    || !valid_id(task_class)
                    || !valid_id(criterion_id)
                    || !valid_id(model_version)
                    || !valid_id(adapter)
                    || !valid_id(harness_digest)
                {
                    rejected_events += 1;
                    continue;
                }
                acc.project.clone_from(project);
                acc.task_class.clone_from(task_class);
                acc.difficulty = Some(*preassigned_difficulty);
                acc.difficulty_assigned_before_start = *assigned_before_start;
                acc.criterion_id.clone_from(criterion_id);
                acc.model_version.clone_from(model_version);
                acc.harness_digest.clone_from(harness_digest);
                acc.environment = if environment.is_empty() {
                    "default".to_owned()
                } else {
                    environment.clone()
                };
                acc.component_activation = component_activation.clone();
                acc.declared_at = Some(event.occurred_at_epoch_s);
            }
            EventPayload::AttemptRecorded {
                attempt_id,
                worker_id,
                kind,
                started_at_epoch_s,
                ended_at_epoch_s,
                queue_seconds,
                execution_seconds,
                tokens,
                cost_microdollars,
                claimed_complete,
                verification,
            } => {
                if !valid_id(attempt_id)
                    || !valid_id(worker_id)
                    || ended_at_epoch_s < started_at_epoch_s
                {
                    rejected_events += 1;
                    continue;
                }
                if !acc.attempt_ids.insert(attempt_id.clone()) {
                    duplicate_events_ignored += 1;
                    continue;
                }
                let is_first = acc.attempt_ids.len() == 1;
                acc.worker_ids.insert(worker_id.clone());
                if *kind == AttemptKind::FollowUp {
                    acc.follow_up_count = acc.follow_up_count.saturating_add(1);
                }
                acc.first_attempt_started = Some(
                    acc.first_attempt_started
                        .map_or(*started_at_epoch_s, |prev| prev.min(*started_at_epoch_s)),
                );
                acc.queue_seconds = acc.queue_seconds.saturating_add(*queue_seconds);
                acc.execution_seconds = acc.execution_seconds.saturating_add(*execution_seconds);
                acc.tokens = acc.tokens.saturating_add(*tokens);
                match cost_microdollars {
                    Some(cost) => {
                        acc.total_cost_microdollars =
                            acc.total_cost_microdollars.saturating_add(*cost);
                    }
                    None => acc.any_cost_unknown = true,
                }
                if let Some(ev) = verification {
                    if ev.verified_at_epoch_s <= log.cutoff_epoch_s
                        && ev.passed
                        && (acc.criterion_id.is_empty() || ev.criterion_id == acc.criterion_id)
                        && valid_id(&ev.verifier_id)
                        && valid_id(&ev.evidence_digest)
                    {
                        acc.verified_at_cutoff = true;
                        acc.last_verification_epoch_s = Some(
                            acc.last_verification_epoch_s
                                .map_or(ev.verified_at_epoch_s, |p| p.max(ev.verified_at_epoch_s)),
                        );
                        acc.verified_at_epoch_s = Some(
                            acc.verified_at_epoch_s
                                .map_or(ev.verified_at_epoch_s, |p| p.min(ev.verified_at_epoch_s)),
                        );
                        if is_first && acc.reopened_count == 0 {
                            acc.first_attempt_verified = true;
                        }
                    }
                } else if *claimed_complete {
                    acc.agent_claim_without_verifier = true;
                }
            }
            EventPayload::TaskReopened { defect, .. } => {
                if event.occurred_at_epoch_s <= log.cutoff_epoch_s {
                    acc.reopened_count = acc.reopened_count.saturating_add(1);
                    if *defect {
                        acc.defect_count = acc.defect_count.saturating_add(1);
                    }
                    acc.last_reopen_epoch_s = Some(
                        acc.last_reopen_epoch_s
                            .map_or(event.occurred_at_epoch_s, |p| {
                                p.max(event.occurred_at_epoch_s)
                            }),
                    );
                }
            }
            EventPayload::TaskClosed { state } => {
                if event.occurred_at_epoch_s <= log.cutoff_epoch_s {
                    acc.terminal_state = Some(*state);
                }
            }
            EventPayload::InterventionRecorded { count } => {
                if event.occurred_at_epoch_s <= log.cutoff_epoch_s {
                    acc.intervention_count = acc.intervention_count.saturating_add(*count);
                }
            }
        }
    }

    // Filter to tasks started in the cohort window (or declared in the cohort window).
    let cohort_tasks: BTreeMap<String, TaskAccumulator> = tasks
        .into_iter()
        .filter(|(_, acc)| {
            let anchor = acc.declared_at.or(acc.first_attempt_started);
            anchor.is_some_and(|t| t >= log.window_start_epoch_s && t <= log.window_end_epoch_s)
        })
        .collect();

    // Process manual human attention intervals (OFF by default; never inferred).
    let mut rejected_intervals = 0usize;
    let mut unallocated_shared_seconds = 0u64;
    let mut estimate_seconds_separate = 0u64;
    let mut covered_tasks = BTreeSet::new();
    let mut per_operator_all: BTreeMap<String, Vec<(i64, i64)>> = BTreeMap::new();
    let mut per_operator_review: BTreeMap<String, Vec<(i64, i64)>> = BTreeMap::new();
    let mut per_operator_rework: BTreeMap<String, Vec<(i64, i64)>> = BTreeMap::new();
    let mut seen_intervals = BTreeSet::new();
    let mut gaps_unknown = false;

    if log.attention_tracking_enabled {
        for interval in &log.attention_intervals {
            if !valid_id(&interval.interval_id)
                || !valid_id(&interval.operator_id)
                || interval.end_epoch_s <= interval.start_epoch_s
                || interval.end_epoch_s > log.cutoff_epoch_s
                || interval.task_ids.is_empty()
                || interval.task_ids.iter().any(|id| !valid_id(id))
            {
                rejected_intervals += 1;
                gaps_unknown = true;
                continue;
            }
            if !seen_intervals.insert(interval.interval_id.as_str()) {
                continue;
            }
            let span = (interval.start_epoch_s, interval.end_epoch_s);
            let dur = interval.end_epoch_s.saturating_sub(interval.start_epoch_s) as u64;
            if interval.source == AttentionSource::Estimate {
                estimate_seconds_separate = estimate_seconds_separate.saturating_add(dur);
                continue;
            }
            if !interval.confirmed {
                gaps_unknown = true;
                continue;
            }
            let matching_tasks: Vec<&str> = interval
                .task_ids
                .iter()
                .map(String::as_str)
                .filter(|id| cohort_tasks.contains_key(*id))
                .collect();
            if matching_tasks.is_empty() {
                continue;
            }
            if matching_tasks.len() > 1 {
                unallocated_shared_seconds = unallocated_shared_seconds.saturating_add(dur);
            }
            for task_id in matching_tasks {
                covered_tasks.insert(task_id.to_owned());
            }
            per_operator_all
                .entry(interval.operator_id.clone())
                .or_default()
                .push(span);
            if interval.category == AttentionCategory::Review {
                per_operator_review
                    .entry(interval.operator_id.clone())
                    .or_default()
                    .push(span);
            }
            if interval.category == AttentionCategory::Rework {
                per_operator_rework
                    .entry(interval.operator_id.clone())
                    .or_default()
                    .push(span);
            }
        }
    }

    let measured_human_seconds: u64 = per_operator_all
        .values()
        .map(|spans| union_interval_seconds(spans))
        .sum();
    let review_seconds: u64 = per_operator_review
        .values()
        .map(|spans| union_interval_seconds(spans))
        .sum();
    let rework_seconds: u64 = per_operator_rework
        .values()
        .map(|spans| union_interval_seconds(spans))
        .sum();

    let mut summaries = Vec::with_capacity(cohort_tasks.len());
    let mut verified_outcomes = 0usize;
    let mut open_tasks = 0usize;
    let mut failed_tasks = 0usize;
    let mut abandoned_tasks = 0usize;
    let mut reopened_tasks = 0usize;
    let mut defect_tasks = 0usize;
    let mut first_pass_count = 0usize;
    let mut total_attempts = 0usize;
    let mut total_rework = 0u64;
    let mut total_interventions = 0u64;
    let mut total_queue_seconds = 0u64;
    let mut total_execution_seconds = 0u64;
    let mut total_tokens = 0u64;
    let mut total_cost = 0u64;
    let mut any_cost_unknown = false;
    let mut missing_task_ids = Vec::new();

    for (task_id, acc) in cohort_tasks {
        // A reopened task loses credit until independently reverified after the reopen.
        let still_verified = acc.verified_at_cutoff
            && match (acc.last_verification_epoch_s, acc.last_reopen_epoch_s) {
                (Some(v), Some(r)) => v > r,
                (Some(_), None) => true,
                (None, _) => false,
            };
        let state = if still_verified {
            TerminalState::Verified
        } else if acc.reopened_count > 0
            && acc
                .last_reopen_epoch_s
                .is_some_and(|r| acc.last_verification_epoch_s.is_none_or(|v| r >= v))
        {
            TerminalState::Reopened
        } else {
            acc.terminal_state.unwrap_or(TerminalState::Open)
        };
        match state {
            TerminalState::Verified => verified_outcomes += 1,
            TerminalState::Open => open_tasks += 1,
            TerminalState::Failed => failed_tasks += 1,
            TerminalState::Abandoned => abandoned_tasks += 1,
            TerminalState::Reopened => {}
        }
        if acc.reopened_count > 0 {
            reopened_tasks += 1;
        }
        if acc.defect_count > 0 {
            defect_tasks += 1;
        }
        if still_verified && acc.first_attempt_verified {
            first_pass_count += 1;
        }
        let rework_count = acc.reopened_count.saturating_add(acc.follow_up_count);
        let attention_covered = covered_tasks.contains(&task_id);
        if !attention_covered {
            missing_task_ids.push(task_id.clone());
        }
        total_attempts = total_attempts.saturating_add(acc.attempt_ids.len());
        total_rework = total_rework.saturating_add(rework_count);
        total_interventions = total_interventions.saturating_add(acc.intervention_count);
        total_queue_seconds = total_queue_seconds.saturating_add(acc.queue_seconds);
        total_execution_seconds = total_execution_seconds.saturating_add(acc.execution_seconds);
        total_tokens = total_tokens.saturating_add(acc.tokens);
        if acc.any_cost_unknown || acc.attempt_ids.is_empty() {
            any_cost_unknown = true;
        } else {
            total_cost = total_cost.saturating_add(acc.total_cost_microdollars);
        }
        let unknown_activation_components: Vec<String> = acc
            .component_activation
            .iter()
            .filter(|(_, st)| **st == ActivationState::Unknown)
            .map(|(k, _)| k.clone())
            .collect();
        let elapsed_to_verification_s = match (acc.first_attempt_started, acc.verified_at_epoch_s) {
            (Some(start), Some(ver)) if still_verified && ver >= start => {
                Some(ver.saturating_sub(start) as u64)
            }
            _ => None,
        };
        summaries.push(TaskSummary {
            task_id,
            project: if acc.project.is_empty() {
                "unknown".to_owned()
            } else {
                acc.project
            },
            task_class: if acc.task_class.is_empty() {
                "unknown".to_owned()
            } else {
                acc.task_class
            },
            difficulty: acc.difficulty.unwrap_or(Difficulty::Medium),
            model_version: if acc.model_version.is_empty() {
                "unknown".to_owned()
            } else {
                acc.model_version
            },
            harness_digest: if acc.harness_digest.is_empty() {
                "unknown".to_owned()
            } else {
                acc.harness_digest
            },
            environment: if acc.environment.is_empty() {
                "default".to_owned()
            } else {
                acc.environment
            },
            terminal_state: state,
            verified_at_cutoff: still_verified,
            first_pass_success: still_verified && acc.first_attempt_verified,
            reopened_count: acc.reopened_count,
            defect_count: acc.defect_count,
            rework_count,
            attempt_count: acc.attempt_ids.len(),
            distinct_workers: acc.worker_ids.len(),
            intervention_count: acc.intervention_count,
            queue_seconds: acc.queue_seconds,
            execution_seconds: acc.execution_seconds,
            tokens: acc.tokens,
            cost_microdollars: (!acc.any_cost_unknown).then_some(acc.total_cost_microdollars),
            elapsed_to_verification_s,
            unknown_activation_components,
            component_activation: acc.component_activation,
            difficulty_assigned_before_start: acc.difficulty_assigned_before_start,
            agent_claim_without_verifier: acc.agent_claim_without_verifier,
            attention_covered,
        });
    }

    let tasks_total = summaries.len();
    let attention_coverage = AttentionCoverage {
        enabled: log.attention_tracking_enabled,
        tasks_covered: covered_tasks.len(),
        tasks_total,
        missing_task_ids,
        rejected_intervals,
        unallocated_shared_seconds,
        gaps_unknown,
    };

    // Locked rule: NEVER infer attention; hide headline rate when coverage is missing or disabled.
    let mut headline_suppressed_reasons = Vec::new();
    if !log.attention_tracking_enabled {
        headline_suppressed_reasons.push("attention_tracking_disabled".to_owned());
    } else {
        if tasks_total == 0 {
            headline_suppressed_reasons.push("empty_cohort".to_owned());
        }
        if !attention_coverage.missing_task_ids.is_empty() {
            headline_suppressed_reasons.push("missing_attention_coverage".to_owned());
        }
        if rejected_intervals > 0 || gaps_unknown {
            headline_suppressed_reasons
                .push("unresolved_or_invalid_attention_intervals".to_owned());
        }
        if measured_human_seconds == 0 {
            headline_suppressed_reasons.push("zero_confirmed_human_hours".to_owned());
        }
    }

    let verified_outcomes_per_human_hour = headline_suppressed_reasons
        .is_empty()
        .then(|| verified_outcomes as f64 / (measured_human_seconds as f64 / 3600.0));

    let cost_per_verified_microdollars =
        (!any_cost_unknown && verified_outcomes > 0).then(|| total_cost / verified_outcomes as u64);

    let followup_complete = log.cutoff_epoch_s
        >= log
            .window_end_epoch_s
            .saturating_add(log.followup_seconds as i64);

    let mut summary = BaselineSummary {
        cohort_id: log.cohort_id.clone(),
        window_start_epoch_s: log.window_start_epoch_s,
        window_end_epoch_s: log.window_end_epoch_s,
        cutoff_epoch_s: log.cutoff_epoch_s,
        followup_complete,
        tasks_total,
        verified_outcomes,
        open_tasks,
        failed_tasks,
        abandoned_tasks,
        reopened_tasks,
        defect_tasks,
        total_attempts,
        total_rework,
        total_interventions,
        total_queue_seconds,
        total_execution_seconds,
        total_tokens,
        cost_per_verified_microdollars,
        measured_human_seconds,
        review_seconds,
        rework_seconds,
        estimate_seconds_separate,
        verified_outcomes_per_human_hour,
        headline_suppressed_reasons,
        attention_coverage,
        first_pass_success: RateWithCounts::new(first_pass_count, tasks_total),
        reopen_rate: RateWithCounts::new(reopened_tasks, tasks_total),
        defect_rate: RateWithCounts::new(defect_tasks, tasks_total),
        duplicate_events_ignored,
        rejected_events,
        evidence_digest: String::new(),
        tasks: summaries,
    };
    summary.evidence_digest = canonical_digest(&summary)?;
    Ok(summary)
}

fn mean_difficulty(tasks: &[TaskSummary]) -> Option<f64> {
    if tasks.is_empty() {
        return None;
    }
    let sum: u64 = tasks.iter().map(|t| u64::from(t.difficulty.rank())).sum();
    Some(sum as f64 / tasks.len() as f64)
}

pub fn compare_cohorts(
    baseline: &BaselineSummary,
    candidate: &BaselineSummary,
) -> CohortComparison {
    let mut reasons = Vec::new();
    let mut concurrent_changes = Vec::new();
    let mut missing_activation: BTreeSet<String> = BTreeSet::new();

    // Stratify by (project, task_class, difficulty, model_version, environment).
    type StratumKey = (String, String, Difficulty, String, String);
    #[derive(Default)]
    struct StratumCounts {
        baseline_tasks: usize,
        candidate_tasks: usize,
        baseline_verified: usize,
        candidate_verified: usize,
    }
    let mut strata_map: BTreeMap<StratumKey, StratumCounts> = BTreeMap::new();
    let mut b_models = BTreeSet::new();
    let mut c_models = BTreeSet::new();
    let mut b_harnesses = BTreeSet::new();
    let mut c_harnesses = BTreeSet::new();

    for t in &baseline.tasks {
        b_models.insert(t.model_version.as_str());
        b_harnesses.insert(t.harness_digest.as_str());
        for comp in &t.unknown_activation_components {
            missing_activation.insert(comp.clone());
        }
        let key = (
            t.project.clone(),
            t.task_class.clone(),
            t.difficulty,
            t.model_version.clone(),
            t.environment.clone(),
        );
        let entry = strata_map.entry(key).or_default();
        entry.baseline_tasks += 1;
        if t.verified_at_cutoff {
            entry.baseline_verified += 1;
        }
    }
    for t in &candidate.tasks {
        c_models.insert(t.model_version.as_str());
        c_harnesses.insert(t.harness_digest.as_str());
        for comp in &t.unknown_activation_components {
            missing_activation.insert(comp.clone());
        }
        let key = (
            t.project.clone(),
            t.task_class.clone(),
            t.difficulty,
            t.model_version.clone(),
            t.environment.clone(),
        );
        let entry = strata_map.entry(key).or_default();
        entry.candidate_tasks += 1;
        if t.verified_at_cutoff {
            entry.candidate_verified += 1;
        }
    }

    let strata = strata_map
        .into_iter()
        .map(
            |((project, task_class, difficulty, model_version, environment), counts)| {
                StratumSummary {
                    project,
                    task_class,
                    difficulty,
                    model_version,
                    environment,
                    baseline_tasks: counts.baseline_tasks,
                    candidate_tasks: counts.candidate_tasks,
                    baseline_verified: counts.baseline_verified,
                    candidate_verified: counts.candidate_verified,
                }
            },
        )
        .collect();

    // Detect task-mix shift (e.g., shift toward easier difficulty).
    let task_mix_shift = match (
        mean_difficulty(&baseline.tasks),
        mean_difficulty(&candidate.tasks),
    ) {
        (Some(b), Some(c)) => (b - c).abs() >= 0.5,
        _ => false,
    };
    if task_mix_shift {
        reasons.push("task_mix_shift: difficulty distribution changed between cohorts".to_owned());
    }

    // Detect concurrent model upgrade alongside a harness change.
    if b_models != c_models && b_harnesses != c_harnesses {
        concurrent_changes.push("model_and_harness_changed_concurrently".to_owned());
        reasons.push("confounding: model version changed concurrently with harness".to_owned());
    }
    if !missing_activation.is_empty() {
        reasons.push(
            "missing_activation: component activation is unknown on one or more tasks".to_owned(),
        );
    }

    let b_defect = baseline.defect_rate.rate.unwrap_or(0.0);
    let c_defect = candidate.defect_rate.rate.unwrap_or(0.0);
    let b_reopen = baseline.reopen_rate.rate.unwrap_or(0.0);
    let c_reopen = candidate.reopen_rate.rate.unwrap_or(0.0);
    let quality_regressed = c_defect > b_defect || c_reopen > b_reopen;

    let throughput_changed = match (
        baseline.verified_outcomes_per_human_hour,
        candidate.verified_outcomes_per_human_hour,
    ) {
        (Some(b), Some(c)) => Some(c - b),
        _ => None,
    };

    let review_seconds_delta = (baseline.attention_coverage.enabled
        && candidate.attention_coverage.enabled
        && baseline.attention_coverage.missing_task_ids.is_empty()
        && candidate.attention_coverage.missing_task_ids.is_empty())
    .then(|| candidate.review_seconds as i64 - baseline.review_seconds as i64);

    let cost_per_verified_delta = match (
        baseline.cost_per_verified_microdollars,
        candidate.cost_per_verified_microdollars,
    ) {
        (Some(b), Some(c)) => Some(c as i64 - b as i64),
        _ => None,
    };

    let rework_delta = candidate.total_rework as i64 - baseline.total_rework as i64;
    let intervention_delta =
        candidate.total_interventions as i64 - baseline.total_interventions as i64;

    let verdict = if baseline.tasks_total == 0 || candidate.tasks_total == 0 {
        reasons.push("empty_cohort_for_comparison".to_owned());
        ComparisonVerdict::InsufficientEvidence
    } else if !concurrent_changes.is_empty() || task_mix_shift {
        ComparisonVerdict::Confounded
    } else if quality_regressed && throughput_changed.is_some_and(|delta| delta > 0.0) {
        reasons.push("trade_off: throughput increased while quality regressed".to_owned());
        ComparisonVerdict::TradeOff
    } else if quality_regressed && candidate.verified_outcomes > baseline.verified_outcomes {
        reasons.push("trade_off: verified count increased while quality regressed".to_owned());
        ComparisonVerdict::TradeOff
    } else if quality_regressed {
        reasons.push("quality_regressed: defects or reopenings increased".to_owned());
        ComparisonVerdict::Regression
    } else if throughput_changed.is_some_and(|d| d < 0.0) {
        reasons.push("throughput_regressed: verified outcomes per human hour fell".to_owned());
        ComparisonVerdict::Regression
    } else if throughput_changed.is_some_and(|d| d > 0.0) && missing_activation.is_empty() {
        ComparisonVerdict::Improvement
    } else {
        reasons.push(
            "insufficient_evidence: no measured attention delta or inconclusive metrics".to_owned(),
        );
        ComparisonVerdict::InsufficientEvidence
    };

    CohortComparison {
        verdict,
        baseline_digest: baseline.evidence_digest.clone(),
        candidate_digest: candidate.evidence_digest.clone(),
        task_mix_shift,
        concurrent_changes,
        missing_activation_components: missing_activation.into_iter().collect(),
        quality_regressed,
        throughput_changed,
        rework_delta,
        intervention_delta,
        review_seconds_delta,
        cost_per_verified_delta,
        strata,
        reasons,
    }
}

pub fn evaluate_gate(
    spec: &ExperimentGateSpec,
    baseline: &BaselineSummary,
    candidate: &BaselineSummary,
    comparison: &CohortComparison,
) -> GateEvaluation {
    let required_floor = spec.min_tasks_per_arm.max(MIN_TASKS_PER_ARM);
    let mut blocked_reasons = Vec::new();
    let floor_met =
        baseline.tasks_total >= required_floor && candidate.tasks_total >= required_floor;
    if spec.min_tasks_per_arm < MIN_TASKS_PER_ARM {
        blocked_reasons.push(format!(
            "declared min_tasks_per_arm ({}) below owner floor ({MIN_TASKS_PER_ARM})",
            spec.min_tasks_per_arm
        ));
    }
    if !floor_met {
        blocked_reasons.push(format!(
            "sample_floor_unmet: need >= {required_floor} tasks per arm (baseline={}, candidate={})",
            baseline.tasks_total, candidate.tasks_total
        ));
    }

    let c_defect = candidate.defect_rate.rate.unwrap_or(1.0);
    let c_reopen = candidate.reopen_rate.rate.unwrap_or(1.0);
    let quality_gate_passed = c_defect <= spec.max_defect_rate
        && c_reopen <= spec.max_reopen_rate
        && !comparison.quality_regressed;
    if !quality_gate_passed {
        blocked_reasons
            .push("quality_gate_failed: defects/reopenings exceed limit or regressed".to_owned());
    }

    let cost_gate_passed = match spec.max_cost_microdollars_per_task {
        Some(limit) => match candidate.cost_per_verified_microdollars {
            Some(actual) => actual <= limit,
            None => {
                blocked_reasons.push("cost_gate_unknown: task cost missing".to_owned());
                false
            }
        },
        None => true,
    };
    if spec.max_cost_microdollars_per_task.is_some()
        && candidate.cost_per_verified_microdollars.is_some_and(|c| {
            spec.max_cost_microdollars_per_task
                .is_some_and(|limit| c > limit)
        })
    {
        blocked_reasons.push("cost_gate_exceeded".to_owned());
    }

    let attention_ready = baseline.verified_outcomes_per_human_hour.is_some()
        && candidate.verified_outcomes_per_human_hour.is_some();
    if spec.requires_human_attention && !attention_ready {
        blocked_reasons.push(
            "attention_missing: cannot claim human time savings without measured coverage"
                .to_owned(),
        );
    }

    if comparison.verdict == ComparisonVerdict::Confounded {
        blocked_reasons.push("comparison_confounded".to_owned());
    }
    if !comparison.missing_activation_components.is_empty() {
        blocked_reasons.push("unknown_component_activation".to_owned());
    }
    // Meeting the floor alone does NOT prove sufficient evidence: we also require
    // an unconfounded comparison, quality/cost gates, and (if required) attention.
    let sufficient_evidence = floor_met
        && quality_gate_passed
        && cost_gate_passed
        && comparison.verdict == ComparisonVerdict::Improvement
        && comparison
            .throughput_changed
            .is_some_and(|delta| delta >= spec.min_useful_effect);
    if floor_met && !sufficient_evidence {
        blocked_reasons.push("floor_met_but_evidence_insufficient".to_owned());
    }

    let adoption_recommended = sufficient_evidence && blocked_reasons.is_empty();
    let operator_time_saving_claim_allowed = attention_ready && adoption_recommended;

    GateEvaluation {
        experiment_id: spec.experiment_id.clone(),
        primary_metric: spec.primary_metric.clone(),
        min_tasks_per_arm_required: required_floor,
        baseline_arm_tasks: baseline.tasks_total,
        candidate_arm_tasks: candidate.tasks_total,
        floor_met,
        quality_gate_passed,
        cost_gate_passed,
        sufficient_evidence,
        adoption_recommended,
        operator_time_saving_claim_allowed,
        jobs_started: 0,
        blocked_reasons,
    }
}

pub fn build_report(
    baseline_log: &EventLog,
    candidate_log: Option<&EventLog>,
    gate_spec: Option<&ExperimentGateSpec>,
) -> Result<EffectivenessReport> {
    let baseline = compute_baseline(baseline_log)?;
    let candidate = match candidate_log {
        Some(log) => Some(compute_baseline(log)?),
        None => None,
    };
    let comparison = candidate
        .as_ref()
        .map(|cand| compare_cohorts(&baseline, cand));
    let experiment_gate = match (gate_spec, candidate.as_ref(), comparison.as_ref()) {
        (Some(spec), Some(cand), Some(comp)) => Some(evaluate_gate(spec, &baseline, cand, comp)),
        _ => None,
    };

    let mut limitations = Vec::new();
    if !baseline.attention_coverage.enabled {
        limitations.push(
            "Attention tracking is off by default; operator hours are not measured.".to_owned(),
        );
    }
    if !baseline.followup_complete {
        limitations.push("Follow-up defect window is incomplete at cutoff.".to_owned());
    }
    if baseline.verified_outcomes_per_human_hour.is_none() {
        limitations.push(
            "Headline rate suppressed due to missing or disabled attention coverage.".to_owned(),
        );
    }
    limitations.push("Observational workflow cohorts cannot establish causality without a controlled paired run.".to_owned());

    let (recommendation, recommendations_enabled) =
        match (comparison.as_ref(), experiment_gate.as_ref()) {
            (_, Some(gate)) if gate.adoption_recommended => (Recommendation::Keep, true),
            (Some(comp), _) if comp.verdict == ComparisonVerdict::Regression => {
                (Recommendation::Retire, false)
            }
            (Some(comp), _) if comp.verdict == ComparisonVerdict::TradeOff => {
                (Recommendation::Revise, false)
            }
            _ => (Recommendation::CollectMoreEvidence, false),
        };

    let mut evidence_links = vec![format!(
        "cohort:{}@{}",
        baseline.cohort_id,
        &baseline.evidence_digest[..12]
    )];
    if let Some(cand) = &candidate {
        evidence_links.push(format!(
            "cohort:{}@{}",
            cand.cohort_id,
            &cand.evidence_digest[..12]
        ));
    }

    Ok(EffectivenessReport {
        version: REPORT_VERSION,
        stream: "observational",
        recommendation,
        recommendations_enabled,
        baseline,
        candidate,
        comparison,
        experiment_gate,
        limitations,
        evidence_links,
    })
}

fn write_report_text(out: &mut impl Write, report: &EffectivenessReport) -> Result<()> {
    let b = &report.baseline;
    writeln!(
        out,
        "Effectiveness report v{} · stream={} · cohort={}",
        report.version, report.stream, b.cohort_id
    )?;
    writeln!(
        out,
        "Tasks: {} (verified={}, open={}, failed={}, abandoned={}) · rework={} · interventions={}",
        b.tasks_total,
        b.verified_outcomes,
        b.open_tasks,
        b.failed_tasks,
        b.abandoned_tasks,
        b.total_rework,
        b.total_interventions
    )?;
    match b.verified_outcomes_per_human_hour {
        Some(rate) => writeln!(out, "Verified outcomes/human hour: {rate:.3}")?,
        None => writeln!(
            out,
            "Verified outcomes/human hour: hidden ({})",
            b.headline_suppressed_reasons.join(", ")
        )?,
    }
    if let Some(comp) = &report.comparison {
        writeln!(out, "Comparison verdict: {:?}", comp.verdict)?;
    }
    if let Some(gate) = &report.experiment_gate {
        writeln!(
            out,
            "Gate {}: floor_met={} quality={} cost={} adopt={} jobs_started={}",
            gate.experiment_id,
            gate.floor_met,
            gate.quality_gate_passed,
            gate.cost_gate_passed,
            gate.adoption_recommended,
            gate.jobs_started
        )?;
    }
    writeln!(out, "Recommendation: {:?}", report.recommendation)?;
    Ok(())
}

pub(crate) fn sorted_json_paths(dir: &Path, limit: usize) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    paths.sort();
    paths.truncate(limit);
    paths
}

pub(crate) fn collect_summary_reports(
    evidence_dir: Option<&Path>,
    subdir: &str,
    max_files: usize,
    mut build: impl FnMut(&Path) -> Option<Value>,
) -> (Vec<Value>, &'static str) {
    let Some(dir) = evidence_dir.map(|d| d.join(subdir)).filter(|d| d.is_dir()) else {
        return (Vec::new(), "no_data");
    };
    let mut reports = Vec::new();
    for path in sorted_json_paths(&dir, max_files) {
        if let Some(val) = build(&path) {
            reports.push(val);
        }
    }
    let status = if reports.is_empty() {
        "no_data"
    } else {
        "available"
    };
    (reports, status)
}

/// Read-only Studio Method summary sourced from `$KEEL_EVIDENCE_DIR/effectiveness/*.json`.
pub fn load_summary(evidence_dir: Option<&Path>) -> Value {
    let (reports, status) =
        collect_summary_reports(evidence_dir, "effectiveness", MAX_EVIDENCE_FILES, |path| {
            let log = read_event_log(path).ok()?;
            let report = build_report(&log, None, None).ok()?;
            serde_json::to_value(&report).ok()
        });
    json!({
        "version": REPORT_VERSION,
        "status": status,
        "attention_tracking_default": "off",
        "min_tasks_per_arm": MIN_TASKS_PER_ARM,
        "reports": reports,
    })
}
