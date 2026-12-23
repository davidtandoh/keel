//! Keel milestone loop: pure policy above, bounded local persistence below.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

use crate::{
    accounts, factory, managed_fs,
    schema::{self, AgentHarness, AiDlcMechanism, Fleet, ProjectFactory},
};

// Part A: no filesystem, clock, process, network, or environment access.

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Claude,
    Codex,
}

impl Provider {
    pub fn opposite(self) -> Self {
        match self {
            Self::Claude => Self::Codex,
            Self::Codex => Self::Claude,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EscalationCategory {
    Credentials,
    QuotaSpend,
    MergeInfra,
    Irreversible,
    ProductAmbiguity,
    CircuitBreaker,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResumePoint {
    Planning,
    Building {
        attempt: u8,
        increment_id: String,
        builder_provider: Provider,
    },
    CrossModelQA {
        attempt: u8,
        increment_id: String,
        builder_provider: Provider,
        commit_sha: String,
        preservation_receipt_id: String,
    },
    Repairing {
        attempt: u8,
        increment_id: String,
        builder_provider: Provider,
        reason: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Phase {
    Planning {
        iteration: u32,
    },
    Building {
        iteration: u32,
        attempt: u8,
        increment_id: String,
        builder_provider: Provider,
        idempotency_key: String,
    },
    PreservationGate {
        iteration: u32,
        attempt: u8,
        increment_id: String,
        builder_provider: Provider,
        commit_sha: String,
    },
    CrossModelQA {
        iteration: u32,
        attempt: u8,
        increment_id: String,
        builder_provider: Provider,
        evaluator_provider: Provider,
        commit_sha: String,
        preservation_receipt_id: String,
        idempotency_key: String,
    },
    Repairing {
        iteration: u32,
        attempt: u8,
        increment_id: String,
        builder_provider: Provider,
        reason: String,
    },
    AwaitingQuota {
        iteration: u32,
        resume_phase: ResumePoint,
        required_provider: Provider,
        reason: String,
    },
    AwaitingHuman {
        iteration: u32,
        category: EscalationCategory,
        reason: String,
        resume_phase: ResumePoint,
    },
    Paused {
        iteration: u32,
        previous_phase: Box<Phase>,
    },
    Complete {
        completed_iterations: u32,
        final_commit_sha: String,
    },
}

impl Phase {
    pub fn iteration(&self) -> u32 {
        match self {
            Self::Planning { iteration }
            | Self::Building { iteration, .. }
            | Self::PreservationGate { iteration, .. }
            | Self::CrossModelQA { iteration, .. }
            | Self::Repairing { iteration, .. }
            | Self::AwaitingQuota { iteration, .. }
            | Self::AwaitingHuman { iteration, .. }
            | Self::Paused { iteration, .. } => *iteration,
            Self::Complete {
                completed_iterations,
                ..
            } => *completed_iterations,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct QuotaSnapshot {
    pub claude_fresh_pct: Option<u8>,
    pub codex_fresh_pct: Option<u8>,
    pub claude_locked_or_stale: bool,
    pub codex_locked_or_stale: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MilestoneState {
    pub milestone_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_dlc_mechanism: Option<AiDlcMechanism>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coder_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coder_provider: Option<Provider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_provider: Option<Provider>,
    pub repo: String,
    pub charter: String,
    pub branch: String,
    pub locked_globs: Vec<String>,
    pub allowed_providers: Vec<Provider>,
    pub max_iterations: u32,
    pub quota_floor: u8,
    pub quota: QuotaSnapshot,
    pub phase: Phase,
    pub completed_iterations: u32,
    pub last_commit_sha: Option<String>,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QaVerdict {
    Accept,
    Repair,
    Escalate,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanAction {
    Resume,
    Abort,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    PlanReady {
        increment_id: String,
        summary: String,
    },
    CharterSatisfied {
        final_commit_sha: String,
    },
    AmbiguousCharter {
        reason: String,
    },
    QuotaEvaluated {
        claude_fresh_pct: Option<u8>,
        codex_fresh_pct: Option<u8>,
        claude_locked_or_stale: bool,
        codex_locked_or_stale: bool,
    },
    BuilderFinished {
        commit_sha: String,
    },
    BuilderFailed {
        reason: String,
    },
    PreservationChecked {
        passed: bool,
        touched_locked_paths: Vec<String>,
        receipt_id: String,
        detail: String,
    },
    EvaluatorVerdict {
        verdict: QaVerdict,
        summary: String,
    },
    HumanResolved {
        action: HumanAction,
    },
    PauseRequested,
    ResumeRequested,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Effect {
    EmitPlanner {
        iteration: u32,
        idempotency_key: String,
    },
    EmitBuilder {
        iteration: u32,
        attempt: u8,
        increment_id: String,
        provider: Provider,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_id: Option<String>,
        idempotency_key: String,
        repair_context: Option<String>,
    },
    RunPreservationGate {
        iteration: u32,
        commit_sha: String,
        locked_globs: Vec<String>,
    },
    EmitCrossModelQA {
        iteration: u32,
        commit_sha: String,
        evaluator: Provider,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_id: Option<String>,
        idempotency_key: String,
    },
    AdvanceMilestoneBranch {
        iteration: u32,
        commit_sha: String,
        increment_id: String,
    },
    RecordDecision {
        category: EscalationCategory,
        title: String,
        why: String,
    },
    RecordFrozenFinding {
        iteration: u32,
        commit_sha: String,
        summary: String,
    },
}

fn ready(state: &MilestoneState, provider: Provider) -> bool {
    if !state.allowed_providers.contains(&provider) {
        return false;
    }
    let (pct, stale) = match provider {
        Provider::Claude => (
            state.quota.claude_fresh_pct,
            state.quota.claude_locked_or_stale,
        ),
        Provider::Codex => (
            state.quota.codex_fresh_pct,
            state.quota.codex_locked_or_stale,
        ),
    };
    !stale && pct.is_some_and(|value| value <= 100 && value >= state.quota_floor)
}

fn key(stage: &str, iteration: u32, attempt: u8) -> String {
    format!("{stage}-{iteration}-{attempt}")
}

fn await_quota(iteration: u32, point: ResumePoint, provider: Provider) -> Phase {
    Phase::AwaitingQuota {
        iteration,
        resume_phase: point,
        required_provider: provider,
        reason: "provider disallowed, unavailable, stale, locked, or below quota floor".into(),
    }
}

fn resume_point(state: &MilestoneState, iteration: u32, point: ResumePoint) -> Phase {
    match point {
        ResumePoint::Planning => Phase::Planning { iteration },
        ResumePoint::Building {
            attempt,
            increment_id,
            builder_provider,
        } => {
            if !ready(state, builder_provider) {
                return await_quota(
                    iteration,
                    ResumePoint::Building {
                        attempt,
                        increment_id,
                        builder_provider,
                    },
                    builder_provider,
                );
            }
            Phase::Building {
                iteration,
                attempt,
                increment_id,
                builder_provider,
                idempotency_key: key("build", iteration, attempt),
            }
        }
        ResumePoint::CrossModelQA {
            attempt,
            increment_id,
            builder_provider,
            commit_sha,
            preservation_receipt_id,
        } => {
            let evaluator_provider = builder_provider.opposite();
            if !ready(state, evaluator_provider) {
                return await_quota(
                    iteration,
                    ResumePoint::CrossModelQA {
                        attempt,
                        increment_id,
                        builder_provider,
                        commit_sha,
                        preservation_receipt_id,
                    },
                    evaluator_provider,
                );
            }
            Phase::CrossModelQA {
                iteration,
                attempt,
                increment_id,
                builder_provider,
                evaluator_provider,
                commit_sha,
                preservation_receipt_id,
                idempotency_key: key("qa", iteration, attempt),
            }
        }
        ResumePoint::Repairing {
            attempt,
            increment_id,
            builder_provider,
            reason,
        } => {
            if !ready(state, builder_provider) {
                return await_quota(
                    iteration,
                    ResumePoint::Repairing {
                        attempt,
                        increment_id,
                        builder_provider,
                        reason,
                    },
                    builder_provider,
                );
            }
            Phase::Repairing {
                iteration,
                attempt,
                increment_id,
                builder_provider,
                reason,
            }
        }
    }
}

fn repair_or_break(
    iteration: u32,
    attempt: u8,
    increment_id: String,
    builder_provider: Provider,
    reason: String,
) -> (Phase, Vec<Effect>) {
    if attempt >= 3 {
        let resume_phase = ResumePoint::Repairing {
            attempt: 1,
            increment_id,
            builder_provider,
            reason: reason.clone(),
        };
        (
            Phase::AwaitingHuman {
                iteration,
                category: EscalationCategory::CircuitBreaker,
                reason: reason.clone(),
                resume_phase,
            },
            vec![Effect::RecordDecision {
                category: EscalationCategory::CircuitBreaker,
                title: "Three failed attempts".into(),
                why: reason,
            }],
        )
    } else {
        (
            Phase::Repairing {
                iteration,
                attempt: attempt + 1,
                increment_id,
                builder_provider,
                reason,
            },
            Vec::new(),
        )
    }
}

/// Return the effects due for a phase. Repeating a tick preserves each key.
pub fn reconcile(state: &MilestoneState) -> Vec<Effect> {
    match &state.phase {
        Phase::Planning { iteration } if *iteration <= state.max_iterations => {
            vec![Effect::EmitPlanner {
                iteration: *iteration,
                idempotency_key: key("plan", *iteration, 0),
            }]
        }
        Phase::Building {
            iteration,
            attempt,
            increment_id,
            builder_provider,
            idempotency_key,
        } if ready(state, *builder_provider) => vec![Effect::EmitBuilder {
            iteration: *iteration,
            attempt: *attempt,
            increment_id: increment_id.clone(),
            provider: *builder_provider,
            profile_id: state
                .coder_profile
                .as_ref()
                .filter(|_| state.coder_provider == Some(*builder_provider))
                .cloned(),
            idempotency_key: idempotency_key.clone(),
            repair_context: None,
        }],
        Phase::Repairing {
            iteration,
            attempt,
            increment_id,
            builder_provider,
            reason,
        } if ready(state, *builder_provider) => vec![Effect::EmitBuilder {
            iteration: *iteration,
            attempt: *attempt,
            increment_id: increment_id.clone(),
            provider: *builder_provider,
            profile_id: state
                .coder_profile
                .as_ref()
                .filter(|_| state.coder_provider == Some(*builder_provider))
                .cloned(),
            idempotency_key: key("build", *iteration, *attempt),
            repair_context: Some(reason.clone()),
        }],
        Phase::PreservationGate {
            iteration,
            commit_sha,
            ..
        } => {
            let mut locked_globs = vec![".keel".into(), ".keel/**".into()];
            locked_globs.extend(state.locked_globs.iter().cloned());
            vec![Effect::RunPreservationGate {
                iteration: *iteration,
                commit_sha: commit_sha.clone(),
                locked_globs,
            }]
        }
        Phase::CrossModelQA {
            iteration,
            commit_sha,
            builder_provider,
            evaluator_provider,
            idempotency_key,
            ..
        } if *evaluator_provider == builder_provider.opposite()
            && ready(state, *evaluator_provider) =>
        {
            vec![Effect::EmitCrossModelQA {
                iteration: *iteration,
                commit_sha: commit_sha.clone(),
                evaluator: *evaluator_provider,
                profile_id: state
                    .reviewer_profile
                    .as_ref()
                    .filter(|_| state.reviewer_provider == Some(*evaluator_provider))
                    .cloned(),
                idempotency_key: idempotency_key.clone(),
            }]
        }
        _ => Vec::new(),
    }
}

/// Apply one observed event. Unknown phase/event pairs leave state unchanged.
pub fn step(mut state: MilestoneState, event: Event) -> (MilestoneState, Vec<Effect>) {
    let original = state.clone();
    let previous = state.phase.clone();
    let mut extra = Vec::new();
    state.phase = match (previous.clone(), event) {
        (
            Phase::Paused {
                iteration: _,
                previous_phase,
            },
            Event::ResumeRequested,
        ) => *previous_phase,
        (phase @ Phase::Complete { .. }, Event::PauseRequested) => phase,
        (phase @ Phase::Paused { .. }, Event::PauseRequested) => phase,
        (phase, Event::PauseRequested) => Phase::Paused {
            iteration: phase.iteration(),
            previous_phase: Box::new(phase),
        },
        (Phase::Planning { iteration }, Event::PlanReady { increment_id, .. })
            if iteration <= state.max_iterations && !increment_id.is_empty() =>
        {
            let preferred = state.coder_provider.unwrap_or(if iteration % 2 == 1 {
                Provider::Claude
            } else {
                Provider::Codex
            });
            let provider = if state.allowed_providers.contains(&preferred) {
                preferred
            } else if state.allowed_providers.contains(&preferred.opposite()) {
                preferred.opposite()
            } else {
                preferred
            };
            resume_point(
                &state,
                iteration,
                ResumePoint::Building {
                    attempt: 1,
                    increment_id,
                    builder_provider: provider,
                },
            )
        }
        (Phase::Planning { iteration }, Event::CharterSatisfied { final_commit_sha })
            if !final_commit_sha.is_empty() =>
        {
            Phase::Complete {
                completed_iterations: iteration.saturating_sub(1),
                final_commit_sha,
            }
        }
        (Phase::Planning { iteration }, Event::AmbiguousCharter { reason }) => {
            extra.push(Effect::RecordDecision {
                category: EscalationCategory::ProductAmbiguity,
                title: "Charter needs a decision".into(),
                why: reason.clone(),
            });
            Phase::AwaitingHuman {
                iteration,
                category: EscalationCategory::ProductAmbiguity,
                reason,
                resume_phase: ResumePoint::Planning,
            }
        }
        (
            Phase::Building {
                iteration,
                attempt,
                increment_id,
                builder_provider,
                ..
            }
            | Phase::Repairing {
                iteration,
                attempt,
                increment_id,
                builder_provider,
                ..
            },
            Event::BuilderFinished { commit_sha },
        ) if !commit_sha.is_empty() => Phase::PreservationGate {
            iteration,
            attempt,
            increment_id,
            builder_provider,
            commit_sha,
        },
        (
            Phase::Building {
                iteration,
                attempt,
                increment_id,
                builder_provider,
                ..
            }
            | Phase::Repairing {
                iteration,
                attempt,
                increment_id,
                builder_provider,
                ..
            },
            Event::BuilderFailed { reason },
        ) => {
            let (phase, effects) =
                repair_or_break(iteration, attempt, increment_id, builder_provider, reason);
            extra.extend(effects);
            phase
        }
        (
            Phase::PreservationGate {
                iteration,
                attempt,
                increment_id,
                builder_provider,
                commit_sha,
            },
            Event::PreservationChecked {
                passed,
                touched_locked_paths,
                receipt_id,
                detail,
            },
        ) => {
            if !touched_locked_paths.is_empty() {
                let confirmed = check_locked_paths(&touched_locked_paths, &state.locked_globs);
                let paths = if confirmed.is_empty() {
                    &touched_locked_paths
                } else {
                    &confirmed
                };
                let reason = format!("locked paths changed: {}", paths.join(", "));
                extra.push(Effect::RecordDecision {
                    category: EscalationCategory::Irreversible,
                    title: "Preservation lock violated".into(),
                    why: reason.clone(),
                });
                Phase::AwaitingHuman {
                    iteration,
                    category: EscalationCategory::Irreversible,
                    reason,
                    resume_phase: ResumePoint::Repairing {
                        attempt: 1,
                        increment_id,
                        builder_provider,
                        reason: "replace tampered commit".into(),
                    },
                }
            } else if !passed || receipt_id.is_empty() {
                let (phase, effects) =
                    repair_or_break(iteration, attempt, increment_id, builder_provider, detail);
                extra.extend(effects);
                phase
            } else {
                resume_point(
                    &state,
                    iteration,
                    ResumePoint::CrossModelQA {
                        attempt,
                        increment_id,
                        builder_provider,
                        commit_sha,
                        preservation_receipt_id: receipt_id,
                    },
                )
            }
        }
        (
            Phase::CrossModelQA {
                iteration,
                attempt,
                increment_id,
                builder_provider,
                evaluator_provider,
                commit_sha,
                preservation_receipt_id,
                ..
            },
            Event::EvaluatorVerdict { verdict, summary },
        ) if evaluator_provider == builder_provider.opposite()
            && ready(&state, evaluator_provider) =>
        {
            match verdict {
                QaVerdict::Accept => {
                    extra.push(Effect::AdvanceMilestoneBranch {
                        iteration,
                        commit_sha: commit_sha.clone(),
                        increment_id,
                    });
                    extra.push(Effect::RecordFrozenFinding {
                        iteration,
                        commit_sha: commit_sha.clone(),
                        summary,
                    });
                    state.completed_iterations = iteration;
                    state.last_commit_sha = Some(commit_sha.clone());
                    if iteration >= state.max_iterations {
                        Phase::Complete {
                            completed_iterations: iteration,
                            final_commit_sha: commit_sha,
                        }
                    } else {
                        Phase::Planning {
                            iteration: iteration + 1,
                        }
                    }
                }
                QaVerdict::Repair => {
                    let (phase, effects) = repair_or_break(
                        iteration,
                        attempt,
                        increment_id,
                        builder_provider,
                        summary,
                    );
                    extra.extend(effects);
                    phase
                }
                QaVerdict::Escalate => {
                    extra.push(Effect::RecordDecision {
                        category: EscalationCategory::ProductAmbiguity,
                        title: "Evaluator needs a decision".into(),
                        why: summary.clone(),
                    });
                    Phase::AwaitingHuman {
                        iteration,
                        category: EscalationCategory::ProductAmbiguity,
                        reason: summary,
                        resume_phase: ResumePoint::CrossModelQA {
                            attempt,
                            increment_id,
                            builder_provider,
                            commit_sha,
                            preservation_receipt_id,
                        },
                    }
                }
            }
        }
        (
            Phase::AwaitingHuman {
                iteration,
                resume_phase,
                ..
            },
            Event::HumanResolved {
                action: HumanAction::Resume,
            },
        ) => resume_point(&state, iteration, resume_phase),
        (
            Phase::AwaitingHuman { .. },
            Event::HumanResolved {
                action: HumanAction::Abort,
            },
        ) => Phase::Paused {
            iteration: previous.iteration(),
            previous_phase: Box::new(previous),
        },
        (
            phase,
            Event::QuotaEvaluated {
                claude_fresh_pct,
                codex_fresh_pct,
                claude_locked_or_stale,
                codex_locked_or_stale,
            },
        ) => {
            state.quota = QuotaSnapshot {
                claude_fresh_pct,
                codex_fresh_pct,
                claude_locked_or_stale,
                codex_locked_or_stale,
            };
            match phase {
                Phase::AwaitingQuota {
                    iteration,
                    resume_phase,
                    ..
                } => resume_point(&state, iteration, resume_phase),
                Phase::Building {
                    iteration,
                    attempt,
                    increment_id,
                    builder_provider,
                    ..
                } if !ready(&state, builder_provider) => await_quota(
                    iteration,
                    ResumePoint::Building {
                        attempt,
                        increment_id,
                        builder_provider,
                    },
                    builder_provider,
                ),
                Phase::Repairing {
                    iteration,
                    attempt,
                    increment_id,
                    builder_provider,
                    reason,
                } if !ready(&state, builder_provider) => await_quota(
                    iteration,
                    ResumePoint::Repairing {
                        attempt,
                        increment_id,
                        builder_provider,
                        reason,
                    },
                    builder_provider,
                ),
                Phase::CrossModelQA {
                    iteration,
                    attempt,
                    increment_id,
                    builder_provider,
                    commit_sha,
                    preservation_receipt_id,
                    evaluator_provider,
                    ..
                } if !ready(&state, evaluator_provider) => await_quota(
                    iteration,
                    ResumePoint::CrossModelQA {
                        attempt,
                        increment_id,
                        builder_provider,
                        commit_sha,
                        preservation_receipt_id,
                    },
                    evaluator_provider,
                ),
                other => other,
            }
        }
        (phase, _) => phase,
    };
    if state != original {
        state.revision = state.revision.saturating_add(1);
        extra.extend(reconcile(&state));
    }
    (state, extra)
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let (mut p, mut t) = (0, 0);
    let (mut star, mut retry) = (None, 0);
    let pattern = pattern.as_bytes();
    let text = text.as_bytes();
    while t < text.len() {
        if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            p += 1;
            retry = t;
        } else if let Some(position) = star {
            p = position + 1;
            retry += 1;
            t = retry;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|byte| *byte == b'*')
}

/// Return changed paths covered by the implicit state lock or charter globs.
pub fn check_locked_paths(changed_files: &[String], locked_globs: &[String]) -> Vec<String> {
    changed_files
        .iter()
        .filter(|path| {
            let normalized = path.strip_prefix("./").unwrap_or(path);
            normalized == ".keel"
                || normalized.starts_with(".keel/")
                || normalized.starts_with('/')
                || normalized.split('/').any(|part| part == "..")
                || locked_globs
                    .iter()
                    .any(|pattern| glob_match(pattern, normalized))
        })
        .cloned()
        .collect()
}

// Part B: all operating-system interactions stay below this boundary.

const MAX_LEDGER: usize = 16 * 1024 * 1024;
const MAX_STATE: usize = 64 * 1024;
const MAX_MILESTONES: usize = 256;

#[derive(Args, Debug)]
pub struct InitOptions {
    milestone_id: String,
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long, requires = "config")]
    factory: Option<String>,
    #[arg(long)]
    repo: PathBuf,
    #[arg(long)]
    charter: String,
    #[arg(long = "locked-glob")]
    locked_globs: Vec<String>,
    #[arg(long = "allowed-provider", value_enum)]
    allowed_providers: Vec<Provider>,
    #[arg(long, default_value_t = 70)]
    max_iterations: u32,
    #[arg(long, default_value_t = 40)]
    quota_floor: u8,
    #[arg(long)]
    gate_command: Option<String>,
    #[arg(long)]
    coder_profile: Option<String>,
    #[arg(long)]
    reviewer_profile: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub struct IdOptions {
    milestone_id: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub struct ListOptions {
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub struct TickOptions {
    milestone_id: String,
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    json: bool,
}
#[derive(Args, Debug)]
pub struct FeedOptions {
    milestone_id: String,
    #[arg(long)]
    event_json: String,
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand, Debug)]
pub enum LoopCommand {
    #[command(name = "start", visible_alias = "init")]
    Init(InitOptions),
    List(ListOptions),
    Status(IdOptions),
    Pause(IdOptions),
    Resume(IdOptions),
    Tick(TickOptions),
    Feed(FeedOptions),
    #[cfg(not(test))]
    Run(crate::loop_runner::Options),
}

impl LoopCommand {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::Init(o) => o.json,
            Self::List(o) => o.json,
            Self::Status(o) | Self::Pause(o) | Self::Resume(o) => o.json,
            Self::Tick(o) => o.json,
            Self::Feed(o) => o.json,
            #[cfg(not(test))]
            Self::Run(o) => o.json,
        }
    }
}

#[derive(Deserialize, Serialize)]
struct LedgerRecord {
    sequence: u64,
    utc: String,
    event: Option<Event>,
    state: MilestoneState,
    effects: Vec<Effect>,
}

pub(crate) struct Lease {
    path: PathBuf,
}
impl Drop for Lease {
    fn drop(&mut self) {
        // The only deletion in this module releases our own create-new lease.
        let release_lease = fs::remove_file;
        let _ = release_lease(&self.path);
    }
}

fn valid_id(id: &str) -> bool {
    (2..=64).contains(&id.len())
        && (id.as_bytes()[0].is_ascii_lowercase() || id.as_bytes()[0].is_ascii_digit())
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

fn root() -> Result<PathBuf> {
    let home = std::env::var_os("KEEL_TEST_HOME")
        .or_else(|| std::env::var_os("HOME"))
        .context("HOME is not set")?;
    let home = managed_fs::absolute(Path::new(&home))?;
    managed_fs::check_directory(&home)?;
    Ok(keel::state_dir::for_home(&home)?.join("milestones"))
}

fn milestone_dir(id: &str) -> Result<PathBuf> {
    ensure!(valid_id(id), "invalid milestone id");
    let root = root()?;
    managed_fs::check_directory(&root)?;
    Ok(root.join(id))
}

fn lease(dir: &Path) -> Result<Lease> {
    managed_fs::check_directory(dir)?;
    let path = dir.join("loop.lock");
    managed_fs::regular_file(&path)?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("milestone is locked: {}", dir.display()))?;
    Ok(Lease { path })
}

fn utc_now() -> Result<String> {
    let duration = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let seconds = i64::try_from(duration.as_secs())?;
    crate::utc::format_timestamp((seconds, duration.subsec_nanos())).context("format UTC timestamp")
}

fn canonical(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(&serde_json::to_value(value)?)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn append(dir: &Path, record: &LedgerRecord) -> Result<()> {
    let path = dir.join("events.jsonl");
    let size = managed_fs::regular_file(&path)?
        .context("missing event ledger")?
        .len();
    let bytes = canonical(record)?;
    ensure!(
        size.saturating_add(bytes.len() as u64) <= MAX_LEDGER as u64,
        "event ledger full"
    );
    let mut file = keel::input::open_regular(&path, OpenOptions::new().append(true), true)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(())
}

fn save(dir: &Path, state: &MilestoneState) -> Result<()> {
    let bytes = canonical(state)?;
    ensure!(bytes.len() <= MAX_STATE, "state exceeds limit");
    managed_fs::atomic_write(&dir.join("state.json"), &bytes, None)
}

fn visit_ledger(
    dir: &Path,
    bytes_left: &mut usize,
    mut visit: impl FnMut(LedgerRecord) -> Result<()>,
) -> Result<()> {
    managed_fs::check_directory(dir)?;
    let path = dir.join("events.jsonl");
    let limit = MAX_LEDGER.min(*bytes_left);
    let bytes = managed_fs::read_prefix(&path, limit + 1)?;
    ensure!(bytes.len() <= limit, "event ledger exceeds scan limit");
    *bytes_left -= bytes.len();
    let text = std::str::from_utf8(&bytes)?;
    ensure!(
        text.ends_with('\n'),
        "event ledger has an incomplete record"
    );
    for (count, line) in text.lines().enumerate() {
        let record: LedgerRecord = serde_json::from_str(line)?;
        ensure!(
            record.sequence == count as u64,
            "event ledger sequence mismatch"
        );
        ensure!(
            record.state.revision == record.sequence,
            "event ledger state mismatch"
        );
        visit(record)?;
    }
    Ok(())
}

fn load(dir: &Path) -> Result<(MilestoneState, usize, bool)> {
    let mut latest = None;
    let mut count = 0;
    let mut bytes_left = MAX_LEDGER;
    visit_ledger(dir, &mut bytes_left, |record| {
        latest = Some(record.state);
        count += 1;
        Ok(())
    })?;
    let state = latest.context("empty event ledger")?;
    let snapshot_path = dir.join("state.json");
    let saved = if managed_fs::regular_file(&snapshot_path)?.is_some() {
        let snapshot = managed_fs::read_prefix(&snapshot_path, MAX_STATE + 1)?;
        ensure!(snapshot.len() <= MAX_STATE, "state exceeds limit");
        let saved: MilestoneState = serde_json::from_slice(&snapshot)?;
        ensure!(
            saved.revision <= state.revision,
            "state snapshot is ahead of ledger"
        );
        Some(saved)
    } else {
        None
    };
    let stale = saved.as_ref() != Some(&state);
    Ok((state, count, stale))
}

pub(crate) fn observe_slo(
    root: &Path,
    bytes_left: &mut usize,
    evaluator: &mut keel::slo::Evaluator,
) -> Result<()> {
    use keel::slo::{Observation, Outcome};

    let entries = managed_fs::bounded_entries(root, MAX_MILESTONES + 1)?;
    ensure!(entries.len() <= MAX_MILESTONES, "too many milestones");
    for entry in entries {
        ensure!(
            entry.file_name().to_str().is_some_and(valid_id),
            "invalid milestone directory name"
        );
        visit_ledger(&entry.path(), bytes_left, |record| {
            let delivery = |success, false_completion, no_progress| Outcome::Delivery {
                success,
                false_completion,
                no_progress,
            };
            let outcome = match &record.event {
                Some(Event::EvaluatorVerdict { verdict, .. }) => delivery(
                    *verdict == QaVerdict::Accept,
                    *verdict == QaVerdict::Repair,
                    false,
                ),
                Some(Event::BuilderFailed { .. }) => delivery(false, false, true),
                Some(Event::PreservationChecked {
                    touched_locked_paths,
                    ..
                }) => Outcome::Safety {
                    policy_compliance: touched_locked_paths.is_empty(),
                },
                _ => return Ok(()),
            };
            let (seconds, _) =
                crate::utc::timestamp(&record.utc).context("invalid milestone event timestamp")?;
            evaluator.observe(Observation {
                unix_seconds: u64::try_from(seconds)?,
                outcome,
            });
            Ok(())
        })?;
    }
    Ok(())
}

fn transition(dir: &Path, event: Event) -> Result<(MilestoneState, Vec<Effect>, usize)> {
    let (state, count, stale) = load(dir)?;
    if stale {
        save(dir, &state)?;
    }
    let (next, effects) = step(state.clone(), event.clone());
    if next == state {
        return Ok((state, effects, count));
    }
    let record = LedgerRecord {
        sequence: next.revision,
        utc: utc_now()?,
        event: Some(event),
        state: next.clone(),
        effects: effects.clone(),
    };
    append(dir, &record)?;
    save(dir, &next)?;
    Ok((next, effects, count + 1))
}

fn output(out: &mut impl Write, json: bool, value: &impl Serialize) -> Result<()> {
    if json {
        out.write_all(&canonical(value)?)?;
    } else {
        writeln!(out, "{}", serde_json::to_string_pretty(value)?)?;
    }
    Ok(())
}
// Git and a configured gate have finite leases; a stalled child cannot hold a
// milestone lock indefinitely.
const GIT_SECONDS: u64 = 10;
const GATE_SECONDS: u64 = 60;

fn git_bytes(repo: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let bytes =
        crate::process::bounded_output(crate::process::git_command(repo).args(args), GIT_SECONDS)?;
    ensure!(bytes.len() <= 64 * 1024, "git output exceeds limit");
    Ok(bytes)
}
fn git(repo: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git_bytes(repo, args)?)?.trim().to_owned())
}

fn check_scoped_checkout(repo: &Path) -> Result<()> {
    let git_dir = repo.join(".git");
    ensure!(
        factory::canonical_directory(repo)?.as_deref() == Some(repo)
            && managed_fs::directory(&git_dir)?.is_some(),
        "scoped loop requires a repository with its own .git directory"
    );
    for (option, expected) in [
        ("--show-toplevel", repo),
        ("--absolute-git-dir", git_dir.as_path()),
        ("--git-common-dir", git_dir.as_path()),
    ] {
        let actual = git(repo, &["rev-parse", "--path-format=absolute", option])?;
        ensure!(
            Path::new(&actual) == expected,
            "Git metadata resolves outside the scoped checkout"
        );
    }
    Ok(())
}

fn milestone_worktree(state: &MilestoneState, dir: &Path, base: &str) -> Result<PathBuf> {
    let repo = Path::new(&state.repo);
    let existing = git(repo, &["branch", "--list", &state.branch])?;
    if existing.is_empty() {
        git(repo, &["branch", &state.branch, base])?;
    }
    let path = dir.join("milestone-worktree");
    if managed_fs::directory(&path)?.is_some() {
        ensure!(
            git(&path, &["branch", "--show-current"])? == state.branch,
            "milestone worktree branch mismatch"
        );
    } else {
        git(
            repo,
            &[
                "worktree",
                "add",
                "--",
                path.to_str()
                    .context("milestone worktree path is not UTF-8")?,
                &state.branch,
            ],
        )?;
    }
    Ok(path)
}

fn worktree(state: &MilestoneState, dir: &Path) -> Result<PathBuf> {
    let repo = Path::new(&state.repo);
    if state.factory.is_some() {
        check_scoped_checkout(repo)?;
    }
    ensure!(
        managed_fs::directory(repo)?.is_some(),
        "repository unavailable"
    );
    let path = dir.join("worktree");
    let build_branch = format!("keel/build/{}", state.milestone_id);
    let base = managed_fs::read_prefix(&dir.join("base.txt"), 128)?;
    let base = std::str::from_utf8(&base)?.trim();
    ensure!(
        base.len() == 40 && base.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid milestone base"
    );
    milestone_worktree(state, dir, base)?;
    if managed_fs::directory(&path)?.is_some() {
        ensure!(
            git(&path, &["branch", "--show-current"])? == build_branch,
            "build worktree branch mismatch"
        );
        return Ok(path);
    }
    git(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            &build_branch,
            "--",
            path.to_str().context("worktree path is not UTF-8")?,
            &state.branch,
        ],
    )?;
    Ok(path)
}

fn preservation(
    state: &MilestoneState,
    dir: &Path,
    iteration: u32,
    commit: &str,
    mut takeover: keel::takeover::GateLease,
) -> Result<(Event, keel::takeover::GateLease)> {
    let tree = worktree(state, dir)?;
    let head = git(&tree, &["rev-parse", "HEAD"])?;
    ensure!(
        head == commit,
        "builder commit is not milestone worktree HEAD"
    );
    ensure!(
        git(&tree, &["status", "--porcelain"])?.is_empty(),
        "milestone worktree is dirty"
    );
    let base = if let Some(sha) = &state.last_commit_sha {
        sha.clone()
    } else {
        String::from_utf8(managed_fs::read_prefix(&dir.join("base.txt"), 128)?)?
            .trim()
            .to_owned()
    };
    let diff = format!("{base}..HEAD");
    let changed = git_bytes(&tree, &["diff", "--name-only", "-z", &diff, "--"])?;
    let changed: Vec<String> = changed
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8(path.to_vec()))
        .collect::<std::result::Result<_, _>>()?;
    let locked = check_locked_paths(&changed, &state.locked_globs);
    let gate_path = dir.join("gate-command.txt");
    let gate_passed = if managed_fs::regular_file(&gate_path)?.is_some() {
        let command_text = String::from_utf8(managed_fs::read_prefix(&gate_path, 4097)?)?;
        ensure!(command_text.len() <= 4096, "gate command exceeds limit");
        let mut command = ProcessCommand::new("sh");
        command.args(["-c", command_text.trim()]).current_dir(&tree);
        drop(takeover);
        let passed = crate::process::bounded_output(&mut command, GATE_SECONDS).is_ok();
        takeover = running_lease(&state.milestone_id)?;
        passed
    } else {
        true
    };
    let passed = locked.is_empty() && gate_passed;
    let receipt_id = format!("gate-{iteration}-{commit}");
    let evidence_dir = dir.join("evidence").join(format!("iter_{iteration}"));
    let _lock = managed_fs::lock_directory(&evidence_dir, true)?;
    managed_fs::atomic_write(
        &evidence_dir.join("gate.json"),
        &canonical(&serde_json::json!({
            "receipt_id":receipt_id,"commit_sha":commit,"base_sha":base,"passed":passed,
            "changed_paths":changed,"touched_locked_paths":locked,"gate_passed":gate_passed
        }))?,
        None,
    )?;
    Ok((
        Event::PreservationChecked {
            passed,
            touched_locked_paths: locked,
            receipt_id,
            detail: if passed {
                "preservation gate passed"
            } else {
                "preservation gate failed"
            }
            .into(),
        },
        takeover,
    ))
}

fn frozen_finding(
    state: &MilestoneState,
    iteration: u32,
    commit: &str,
    summary: &str,
) -> Result<()> {
    let dir = keel::state_dir::for_home(&crate::sessions::home()?)?.join("evals");
    let _lock = managed_fs::lock_directory(&dir, true)?;
    let path = dir.join("frozen-findings.jsonl");
    let existing = if managed_fs::regular_file(&path)?.is_some() {
        managed_fs::read_prefix(&path, 2 * 1024 * 1024 + 1)?
    } else {
        Vec::new()
    };
    ensure!(
        existing.len() <= 2 * 1024 * 1024,
        "frozen findings exceed limit"
    );
    let safe =
        crate::local_file::display_metadata(summary, 1024).unwrap_or_else(|| "[redacted]".into());
    let finding = serde_json::json!({"milestone_id":state.milestone_id,"iteration":iteration,
        "commit_sha":commit,"summary":safe,"category":"conformance_test","verified":true});
    let mut bytes = existing;
    let record = canonical(&finding)?;
    if !bytes
        .split(|byte| *byte == b'\n')
        .any(|line| line == &record[..record.len() - 1])
    {
        ensure!(
            bytes.len() + record.len() <= 2 * 1024 * 1024,
            "frozen findings exceed limit"
        );
        bytes.extend(record);
        managed_fs::atomic_write(&path, &bytes, None)?;
    }
    Ok(())
}

fn execute_effects(state: &MilestoneState, dir: &Path, effects: &[Effect]) -> Result<()> {
    for effect in effects {
        match effect {
            Effect::EmitBuilder { .. } => {
                worktree(state, dir)?;
            }
            Effect::AdvanceMilestoneBranch { commit_sha, .. } => {
                let tree = worktree(state, dir)?;
                let current = git(&tree, &["rev-parse", "HEAD"])?;
                ensure!(
                    current == *commit_sha,
                    "verified commit is not milestone branch HEAD"
                );
                let milestone = milestone_worktree(state, dir, &current)?;
                ensure!(
                    git(&milestone, &["status", "--porcelain"])?.is_empty(),
                    "milestone worktree is dirty"
                );
                let previous = git(&milestone, &["rev-parse", "HEAD"])?;
                if previous != *commit_sha {
                    git(&milestone, &["merge", "--ff-only", commit_sha])?;
                }
            }
            Effect::RecordFrozenFinding {
                iteration,
                commit_sha,
                summary,
            } => frozen_finding(state, *iteration, commit_sha, summary)?,
            _ => {}
        }
    }
    Ok(())
}

#[derive(Serialize)]
pub(crate) struct MilestoneSummary {
    milestone_id: String,
    phase: Phase,
    iteration: u32,
    branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    factory: Option<String>,
}

fn milestones() -> Result<Vec<MilestoneSummary>> {
    let mut states = Vec::new();
    for entry in managed_fs::bounded_entries(&root()?, MAX_MILESTONES + 1)? {
        ensure!(states.len() < MAX_MILESTONES, "too many milestones");
        let id = entry.file_name().to_string_lossy().into_owned();
        ensure!(valid_id(&id), "invalid milestone directory name");
        let (state, _, _) = load(&entry.path())?;
        states.push(MilestoneSummary {
            milestone_id: state.milestone_id,
            iteration: state.phase.iteration(),
            phase: state.phase,
            branch: state.branch,
            factory: state.factory,
        });
    }
    Ok(states)
}

pub(crate) fn active_factory_loops(id: &str) -> Result<Vec<MilestoneSummary>> {
    Ok(milestones()?
        .into_iter()
        .filter(|state| {
            state.factory.as_deref() == Some(id) && !matches!(state.phase, Phase::Complete { .. })
        })
        .collect())
}

pub fn list_read_only() -> Result<serde_json::Value> {
    Ok(serde_json::json!({"milestones":milestones()?}))
}

fn profile_provider(fleet: Option<&Fleet>, profile: Option<&str>) -> Result<Option<Provider>> {
    let Some(id) = profile else {
        return Ok(None);
    };
    ensure!(
        schema::valid_agent_profile_id(id),
        "invalid loop agent profile ID"
    );
    let defaults = accounts::synthetic();
    let declared = fleet
        .map(|fleet| fleet.agent_profiles.as_slice())
        .filter(|profiles| !profiles.is_empty());
    let harness = declared
        .unwrap_or(&defaults)
        .iter()
        .find(|profile| profile.id == id)
        .map(|profile| profile.harness);
    ensure!(
        declared.is_none() || harness.is_some(),
        "loop references an unknown agent profile"
    );
    Ok(harness.map(|harness| match harness {
        AgentHarness::Claude => Provider::Claude,
        AgentHarness::Codex => Provider::Codex,
    }))
}

fn scoped_repo(scope: &ProjectFactory, repo: &Path) -> Result<PathBuf> {
    // Persist the absolute path validated for Git and subsequent loop effects.
    let outside = "repository is outside the factory allowlist or uses an unsafe path";
    let repo = factory::canonical_directory(repo)
        .map_err(|_| anyhow::anyhow!(outside))?
        .context(outside)?;
    ensure!(
        factory::contains_repo(scope, &repo).map_err(|_| anyhow::anyhow!(outside))?,
        "{outside}"
    );
    check_scoped_checkout(&repo)?;
    Ok(repo)
}

#[derive(Debug)]
pub(crate) struct TakeoverPause(Option<String>);

impl std::fmt::Display for TakeoverPause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(worker) => write!(f, "Paused for takeover ({})", crate::terminal(worker)),
            None => f.write_str("Paused for takeover ledger recovery"),
        }
    }
}

impl std::error::Error for TakeoverPause {}

pub(crate) fn running_lease(id: &str) -> Result<keel::takeover::GateLease> {
    let lease = keel::takeover::TakeoverGate::for_milestone(id)?.lease()?;
    if lease.active().is_some() || lease.recovery_required() {
        return Err(TakeoverPause(lease.active().map(|active| active.worker_id.clone())).into());
    }
    Ok(lease)
}

pub(crate) fn pause_or_error(
    error: anyhow::Error,
    json: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let Some(pause) = error.downcast_ref::<TakeoverPause>() else {
        return Err(error);
    };
    if json {
        output(
            out,
            true,
            &serde_json::json!({
                "status": "paused_for_takeover",
                "effects": [{"kind": "paused_for_takeover", "worker_id": pause.0}],
            }),
        )?;
    } else {
        writeln!(out, "{pause}")?;
    }
    Ok(ExitCode::SUCCESS)
}

pub fn run(command: LoopCommand, out: &mut impl Write) -> Result<ExitCode> {
    let gated = match &command {
        LoopCommand::Resume(o) => Some(o.milestone_id.as_str()),
        LoopCommand::Tick(o) => Some(o.milestone_id.as_str()),
        LoopCommand::Feed(o) => Some(o.milestone_id.as_str()),
        _ => None,
    };
    let takeover = match gated.map(running_lease).transpose() {
        Ok(lease) => lease,
        Err(error) => return pause_or_error(error, command.json_requested(), out),
    };
    match command {
        #[cfg(not(test))]
        LoopCommand::Run(options) => return crate::loop_runner::run(options, out),
        LoopCommand::Init(o) => {
            ensure!(
                o.max_iterations > 0 && o.max_iterations <= 10_000,
                "max iterations out of range"
            );
            ensure!(o.quota_floor <= 100, "quota floor out of range");
            ensure!(
                !o.charter.trim().is_empty() && o.charter.len() <= 12 * 1024,
                "charter must be 1 to 12288 bytes"
            );
            ensure!(
                o.locked_globs
                    .iter()
                    .all(|glob| !glob.is_empty() && !glob.starts_with('/') && !glob.contains("..")),
                "invalid locked glob"
            );
            let fleet = o.config.as_deref().map(schema::load).transpose()?;
            let scope = o
                .factory
                .as_deref()
                .map(|id| {
                    factory::lookup(fleet.as_ref().context("--factory requires --config")?, id)
                })
                .transpose()?;
            let repo = match scope {
                Some(scope) => scoped_repo(scope, &o.repo)?,
                None => managed_fs::absolute(&o.repo)?,
            };
            ensure!(
                managed_fs::directory(&repo)?.is_some(),
                "repository directory does not exist"
            );
            let base = git(&repo, &["rev-parse", "HEAD"]).ok();
            ensure!(
                base.as_ref().is_none_or(|base| {
                    base.len() == 40 && base.bytes().all(|b| b.is_ascii_hexdigit())
                }),
                "invalid base commit"
            );
            let gate_command = o
                .gate_command
                .as_deref()
                .or_else(|| scope.and_then(ProjectFactory::effective_verify_cmd));
            if let Some(command) = gate_command {
                ensure!(
                    !command.is_empty() && command.len() <= 4096 && !command.contains('\0'),
                    "invalid gate command"
                );
            }
            let coder_profile = o
                .coder_profile
                .or_else(|| scope.and_then(|scope| scope.coder_profile.clone()));
            let reviewer_profile = o
                .reviewer_profile
                .or_else(|| scope.and_then(|scope| scope.reviewer_profile.clone()));
            let coder_provider = profile_provider(fleet.as_ref(), coder_profile.as_deref())?;
            let reviewer_provider = profile_provider(fleet.as_ref(), reviewer_profile.as_deref())?;
            let dir = milestone_dir(&o.milestone_id)?;
            let _admission = managed_fs::lock_directory(&root()?, true)?;
            if let Some((scope, fleet)) = scope.zip(fleet.as_ref()) {
                let limit = usize::from(factory::concurrency_limit(fleet, scope));
                ensure!(
                    active_factory_loops(&scope.id)?.len() < limit,
                    "factory concurrent loop limit reached; complete an active milestone before starting another"
                );
            }
            ensure!(
                managed_fs::directory(&dir)?.is_none(),
                "milestone already exists"
            );
            fs::create_dir_all(&dir)?;
            let _lock = lease(&dir)?;
            if let Some(base) = base {
                managed_fs::atomic_write(
                    &dir.join("base.txt"),
                    format!("{base}\n").as_bytes(),
                    None,
                )?;
            }
            if let Some(command) = gate_command {
                managed_fs::atomic_write(&dir.join("gate-command.txt"), command.as_bytes(), None)?;
            }
            let allowed_providers = if o.allowed_providers.is_empty() {
                vec![Provider::Claude, Provider::Codex]
            } else {
                o.allowed_providers
            };
            let state = MilestoneState {
                milestone_id: o.milestone_id.clone(),
                factory: o.factory,
                ai_dlc_mechanism: scope.map(ProjectFactory::ai_dlc_mechanism),
                coder_profile,
                reviewer_profile,
                coder_provider,
                reviewer_provider,
                repo: repo.display().to_string(),
                charter: o.charter,
                branch: format!("keel/milestone/{}", o.milestone_id),
                locked_globs: o.locked_globs,
                allowed_providers,
                max_iterations: o.max_iterations,
                quota_floor: if scope.is_some() {
                    o.quota_floor.max(factory::MIN_QUOTA_FLOOR)
                } else {
                    o.quota_floor
                },
                quota: QuotaSnapshot::default(),
                phase: Phase::Planning { iteration: 1 },
                completed_iterations: 0,
                last_commit_sha: None,
                revision: 0,
            };
            let path = dir.join("events.jsonl");
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)?;
            append(
                &dir,
                &LedgerRecord {
                    sequence: 0,
                    utc: utc_now()?,
                    event: None,
                    state: state.clone(),
                    effects: Vec::new(),
                },
            )?;
            save(&dir, &state)?;
            output(out, o.json, &state)?;
        }
        LoopCommand::List(o) => {
            output(out, o.json, &list_read_only()?)?;
        }
        LoopCommand::Status(o) => {
            let (state, event_count, snapshot_stale) = load(&milestone_dir(&o.milestone_id)?)?;
            output(
                out,
                o.json,
                &serde_json::json!({ "state": state, "event_count": event_count,
                "snapshot_stale": snapshot_stale }),
            )?;
        }
        LoopCommand::Pause(o) => {
            let dir = milestone_dir(&o.milestone_id)?;
            let _lock = lease(&dir)?;
            let (state, effects, event_count) = transition(&dir, Event::PauseRequested)?;
            output(
                out,
                o.json,
                &serde_json::json!({ "state": state, "effects": effects, "event_count": event_count }),
            )?;
        }
        LoopCommand::Resume(o) => {
            let dir = milestone_dir(&o.milestone_id)?;
            let _lock = lease(&dir)?;
            let (state, effects, event_count) = transition(&dir, Event::ResumeRequested)?;
            output(
                out,
                o.json,
                &serde_json::json!({ "state": state, "effects": effects, "event_count": event_count }),
            )?;
        }
        LoopCommand::Tick(o) => {
            let dir = milestone_dir(&o.milestone_id)?;
            let _lock = lease(&dir)?;
            let (state, event_count, stale) = load(&dir)?;
            if stale && !o.dry_run && !o.apply {
                save(&dir, &state)?;
            }
            let effects = reconcile(&state);
            let mut applied = None;
            if o.apply {
                execute_effects(&state, &dir, &effects)?;
                if let Some(Effect::RunPreservationGate {
                    iteration,
                    commit_sha,
                    ..
                }) = effects.first()
                {
                    let (event, _takeover) = match preservation(
                        &state,
                        &dir,
                        *iteration,
                        commit_sha,
                        takeover.context("missing takeover gate")?,
                    ) {
                        Ok(result) => result,
                        Err(error) => return pause_or_error(error, o.json, out),
                    };
                    let (next, next_effects, count) = transition(&dir, event)?;
                    applied = Some(
                        serde_json::json!({"state":next,"effects":next_effects,"event_count":count}),
                    );
                } else if stale {
                    save(&dir, &state)?;
                }
            }
            output(
                out,
                o.json,
                &serde_json::json!({ "state": state, "effects": effects,
                "event_count": event_count, "dry_run": !o.apply, "snapshot_stale": stale,
                "applied": applied }),
            )?;
        }
        LoopCommand::Feed(o) => {
            ensure!(o.event_json.len() <= 16 * 1024, "event exceeds limit");
            let event: Event = serde_json::from_str(&o.event_json)?;
            ensure!(
                !matches!(event, Event::PreservationChecked { .. }),
                "preservation receipts require tick --apply"
            );
            let dir = milestone_dir(&o.milestone_id)?;
            let _lock = lease(&dir)?;
            let (state, _, _) = load(&dir)?;
            let (next, effects) = step(state.clone(), event.clone());
            ensure!(next != state, "event does not apply in current phase");
            execute_effects(&state, &dir, &effects)?;
            let (state, effects, event_count) = transition(&dir, event)?;
            output(
                out,
                o.json,
                &serde_json::json!({"state":state,"effects":effects,"event_count":event_count}),
            )?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(not(test))]
pub(crate) fn read_state(id: &str) -> Result<MilestoneState> {
    Ok(load(&milestone_dir(id)?)?.0)
}

#[cfg(not(test))]
pub(crate) fn feed_event(id: &str, event: Event) -> Result<MilestoneState> {
    let dir = milestone_dir(id)?;
    let _lock = lease(&dir)?;
    let (state, _, _) = load(&dir)?;
    let (next, effects) = step(state.clone(), event.clone());
    ensure!(next != state, "event does not apply in current phase");
    execute_effects(&state, &dir, &effects)?;
    Ok(transition(&dir, event)?.0)
}

#[cfg(not(test))]
pub(crate) fn tick_gate(id: &str, takeover: keel::takeover::GateLease) -> Result<MilestoneState> {
    let dir = milestone_dir(id)?;
    let _lock = lease(&dir)?;
    let (state, _, _) = load(&dir)?;
    let Effect::RunPreservationGate {
        iteration,
        commit_sha,
        ..
    } = reconcile(&state)
        .into_iter()
        .next()
        .context("preservation gate not due")?
    else {
        anyhow::bail!("preservation gate not due");
    };
    let (event, _takeover) = preservation(&state, &dir, iteration, &commit_sha, takeover)?;
    Ok(transition(&dir, event)?.0)
}

#[cfg(not(test))]
pub(crate) fn command_lease(id: &str) -> Result<Lease> {
    lease(&milestone_dir(id)?)
}

#[cfg(not(test))]
pub(crate) fn builder_worktree(id: &str) -> Result<PathBuf> {
    let dir = milestone_dir(id)?;
    let state = load(&dir)?.0;
    worktree(&state, &dir)
}
