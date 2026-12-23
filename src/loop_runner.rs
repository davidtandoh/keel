//! Bounded milestone driver over the existing ledger and host admission policy.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    jobs,
    loop_engine::{self, EscalationCategory, Event, Phase, Provider, QaVerdict},
    managed_fs, process, router, schema, sessions,
};

const AGENT_SECONDS: u64 = 600;
const GIT_SECONDS: u64 = 10;
const MIN_QUOTA_FLOOR: u8 = 10;
const MILESTONE_PRIORITY: &str = "p2";

#[derive(Args, Debug)]
pub struct Options {
    #[arg(long)]
    pub config: PathBuf,
    #[arg(long)]
    pub milestone: String,
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u8).range(1..=20))]
    pub max_ticks: u8,
    #[arg(long)]
    pub coder_cmd: Option<String>,
    #[arg(long)]
    pub reviewer_cmd: Option<String>,
    #[arg(long, default_value = "auto")]
    pub host: String,
    #[arg(long, conflicts_with = "apply")]
    pub dry_run: bool,
    #[arg(long)]
    pub apply: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    verdict: String,
    blockers: Vec<String>,
    summary: String,
}

fn command_text(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value.len() <= 4096 && !value.contains('\0'),
        "invalid agent command"
    );
    Ok(())
}

fn terminal(phase: &Phase) -> Option<String> {
    match phase {
        Phase::Complete { .. } => Some("completed".into()),
        Phase::AwaitingHuman { category, .. } => Some(
            match category {
                EscalationCategory::Credentials => "credentials",
                EscalationCategory::QuotaSpend => "quota_spend",
                EscalationCategory::MergeInfra => "merge_infra",
                EscalationCategory::Irreversible => "irreversible",
                EscalationCategory::ProductAmbiguity => "product_ambiguity",
                EscalationCategory::CircuitBreaker => "circuit_breaker",
            }
            .into(),
        ),
        Phase::Paused { .. } => Some("halted".into()),
        _ => None,
    }
}

fn preferred_provider(phase: &Phase) -> Provider {
    match phase {
        Phase::Building {
            builder_provider, ..
        }
        | Phase::Repairing {
            builder_provider, ..
        }
        | Phase::PreservationGate {
            builder_provider, ..
        } => *builder_provider,
        Phase::CrossModelQA {
            evaluator_provider, ..
        } => *evaluator_provider,
        Phase::AwaitingQuota {
            required_provider, ..
        } => *required_provider,
        _ if phase.iteration().is_multiple_of(2) => Provider::Codex,
        _ => Provider::Claude,
    }
}

fn route(
    fleet: &schema::Fleet,
    state: &loop_engine::MilestoneState,
    host: &str,
) -> Result<router::RouteDecision> {
    let provider = match preferred_provider(&state.phase) {
        Provider::Claude => "claude",
        Provider::Codex => "codex",
    };
    let mut request = router::RouteRequest {
        provider: Some(provider.into()),
        workload: "normal".into(),
        floor: state.quota_floor.max(MIN_QUOTA_FLOOR),
        allowed_profiles: Vec::new(),
        allowed_providers: state
            .allowed_providers
            .iter()
            .map(|p| {
                match p {
                    Provider::Claude => "claude",
                    Provider::Codex => "codex",
                }
                .into()
            })
            .collect(),
        preferred_profile: None,
        host_affinity: None,
        priority: Some(MILESTONE_PRIORITY.into()),
        ci_preempt: false,
    };
    let mut decision = if host == "auto" {
        router::route(fleet, &request)
    } else {
        router::route_for_host(fleet, &request, Some(host))
    }?;
    decision = router::check_ci_budget(fleet, &mut request, decision)?;
    if decision.decision != "selected" {
        return Ok(decision);
    }
    if host != "auto" && decision.host.as_deref() != Some(host) {
        decision.decision = "blocked";
        decision.reason = "requested host did not pass routing".into();
    }
    if let Some(id) = decision.host.as_deref()
        && !matches!(
            fleet.hosts.get(id).map(|h| &h.connection),
            Some(schema::Connection::Local {})
        )
    {
        decision.decision = "blocked";
        decision.reason = "selected host cannot run local milestone worktree".into();
    }
    Ok(decision)
}

fn run_command(
    command: &str,
    cwd: &Path,
    state: &loop_engine::MilestoneState,
    host: &str,
    profile: &str,
) -> Result<(bool, String)> {
    command_text(command)?;
    let mut child = Command::new("sh");
    child
        .args(["-c", command])
        .current_dir(cwd)
        .env("KEEL_LOOP_MILESTONE", &state.milestone_id)
        .env("KEEL_LOOP_ITERATION", state.phase.iteration().to_string())
        .env("KEEL_LOOP_HOST", host)
        .env("KEEL_LOOP_PROFILE", profile);
    let (status, bytes) = process::bounded_output_status(&mut child, AGENT_SECONDS)?;
    Ok((status.success(), String::from_utf8(bytes)?))
}

fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let bytes = process::bounded_output(
        Command::new("git").arg("-C").arg(cwd).args(args),
        GIT_SECONDS,
    )?;
    Ok(String::from_utf8(bytes)?.trim().into())
}

fn commit_build(cwd: &Path, state: &loop_engine::MilestoneState) -> Result<String> {
    if !git(cwd, &["status", "--porcelain"])?.is_empty() {
        git(cwd, &["add", "-A"])?;
        git(
            cwd,
            &[
                "-c",
                "user.name=Keel",
                "-c",
                "user.email=keel@localhost",
                "commit",
                "-m",
                &format!("keel: Build iteration {}", state.phase.iteration()),
            ],
        )?;
    }
    git(cwd, &["rev-parse", "HEAD"])
}

fn receipt(report: &Value) -> Result<PathBuf> {
    let dir = keel::state_dir::for_home(&sessions::home()?)?.join("receipts");
    let _lock = managed_fs::lock_directory(&dir, true)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let path = dir.join(format!("loop-run-{}.json", jobs::new_id()?));
    let bytes = serde_json::to_vec(report)?;
    ensure!(bytes.len() <= 1024 * 1024, "run receipt too large");
    managed_fs::atomic_write(&path, &bytes, None)?;
    Ok(path)
}

fn halt_reason(decision: &router::RouteDecision) -> String {
    if decision.reason == "preempted_ci_budget" {
        decision.reason.clone()
    } else {
        "no_eligible_host".into()
    }
}

fn one_tick(
    options: &Options,
    fleet: &schema::Fleet,
    selected_host: &mut Option<String>,
    selected_profile: &mut Option<String>,
) -> Result<Option<String>> {
    let id = &options.milestone;
    let mut state = loop_engine::read_state(id)?;
    for _ in 0..12 {
        if let Some(reason) = terminal(&state.phase) {
            return Ok(Some(reason));
        }
        let decision = route(fleet, &state, &options.host)?;
        if decision.decision != "selected" {
            return Ok(Some(halt_reason(&decision)));
        }
        let host = decision.host.context("selected route has no host")?;
        let profile = decision
            .profile_id
            .context("selected route has no profile")?;
        *selected_host = Some(host.clone());
        *selected_profile = Some(profile.clone());
        let lease = loop_engine::running_lease(id)?;
        ensure!(
            loop_engine::read_state(id)?.revision == state.revision,
            "loop state changed during routing"
        );
        let pct = decision
            .remaining_percent
            .context("selected route has no quota")?;
        let mut quota = state.quota.clone();
        match preferred_provider(&state.phase) {
            Provider::Claude => quota.claude_fresh_pct = Some(pct),
            Provider::Codex => quota.codex_fresh_pct = Some(pct),
        }
        if quota != state.quota {
            state = loop_engine::feed_event(
                id,
                Event::QuotaEvaluated {
                    claude_fresh_pct: quota.claude_fresh_pct,
                    codex_fresh_pct: quota.codex_fresh_pct,
                    claude_locked_or_stale: quota.claude_locked_or_stale,
                    codex_locked_or_stale: quota.codex_locked_or_stale,
                },
            )?;
        }
        match &state.phase {
            Phase::Planning { iteration } => {
                let iteration = *iteration;
                let opposite = match preferred_provider(&state.phase) {
                    Provider::Claude => "codex",
                    Provider::Codex => "claude",
                };
                drop(lease);
                let other = router::route_for_host(
                    fleet,
                    &router::RouteRequest {
                        provider: Some(opposite.into()),
                        workload: "normal".into(),
                        floor: state.quota_floor.max(MIN_QUOTA_FLOOR),
                        allowed_profiles: Vec::new(),
                        allowed_providers: Vec::new(),
                        preferred_profile: None,
                        host_affinity: None,
                        priority: Some(MILESTONE_PRIORITY.into()),
                        ci_preempt: false,
                    },
                    Some(&host),
                )?;
                if other.decision != "selected" || other.host.as_deref() != Some(&host) {
                    return Ok(Some("no_eligible_host".into()));
                }
                let _lease = loop_engine::running_lease(id)?;
                ensure!(
                    loop_engine::read_state(id)?.revision == state.revision,
                    "loop state changed during reviewer routing"
                );
                let other_pct = other
                    .remaining_percent
                    .context("reviewer route has no quota")?;
                let mut quota = state.quota.clone();
                match preferred_provider(&state.phase) {
                    Provider::Claude => quota.codex_fresh_pct = Some(other_pct),
                    Provider::Codex => quota.claude_fresh_pct = Some(other_pct),
                }
                if quota != state.quota {
                    let _ = loop_engine::feed_event(
                        id,
                        Event::QuotaEvaluated {
                            claude_fresh_pct: quota.claude_fresh_pct,
                            codex_fresh_pct: quota.codex_fresh_pct,
                            claude_locked_or_stale: false,
                            codex_locked_or_stale: false,
                        },
                    )?;
                }
                state = loop_engine::feed_event(
                    id,
                    Event::PlanReady {
                        increment_id: format!("increment-{iteration}"),
                        summary: format!("Build iteration {iteration}"),
                    },
                )?;
            }
            Phase::Building { .. } | Phase::Repairing { .. } => {
                let cwd = loop_engine::builder_worktree(id)?;
                let command = options
                    .coder_cmd
                    .as_deref()
                    .context("--coder-cmd required for apply")?;
                let command_lease = loop_engine::command_lease(id)?;
                drop(lease);
                let result = run_command(command, &cwd, &state, &host, &profile);
                let _lease = loop_engine::running_lease(id)?;
                drop(command_lease);
                let (ok, _) = result?;
                let event = if ok {
                    Event::BuilderFinished {
                        commit_sha: commit_build(&cwd, &state)?,
                    }
                } else {
                    Event::BuilderFailed {
                        reason: "coder command failed".into(),
                    }
                };
                state = loop_engine::feed_event(id, event)?;
                if !ok {
                    return Ok(terminal(&state.phase));
                }
            }
            Phase::PreservationGate { .. } => {
                state = loop_engine::tick_gate(id, lease)?;
            }
            Phase::CrossModelQA { .. } => {
                let cwd = loop_engine::builder_worktree(id)?;
                let command = options
                    .reviewer_cmd
                    .as_deref()
                    .context("--reviewer-cmd required for apply")?;
                let command_lease = loop_engine::command_lease(id)?;
                drop(lease);
                let result = run_command(command, &cwd, &state, &host, &profile);
                let _lease = loop_engine::running_lease(id)?;
                drop(command_lease);
                let (ok, output) = result?;
                let review = if ok && output.len() <= 64 * 1024 {
                    serde_json::from_str::<Review>(&output).ok()
                } else {
                    None
                };
                let (verdict, summary) = match review {
                    Some(review) if review.verdict == "pass" && review.blockers.is_empty() => {
                        (QaVerdict::Accept, review.summary)
                    }
                    Some(review) if review.verdict == "fail" => (
                        QaVerdict::Repair,
                        format!("{}: {}", review.summary, review.blockers.join(", ")),
                    ),
                    _ => (QaVerdict::Repair, "invalid reviewer verdict".into()),
                };
                state = loop_engine::feed_event(id, Event::EvaluatorVerdict { verdict, summary })?;
                return Ok(terminal(&state.phase));
            }
            Phase::AwaitingQuota { .. } => return Ok(Some("no_eligible_host".into())),
            _ => return Ok(terminal(&state.phase).or_else(|| Some("halted".into()))),
        }
    }
    Ok(Some("halted".into()))
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    ensure!(
        (1..=20).contains(&options.max_ticks),
        "max ticks out of range"
    );
    let fleet = schema::load(&options.config)?;
    if options.host != "auto" {
        ensure!(fleet.hosts.contains_key(&options.host), "unknown host");
    }
    match loop_engine::running_lease(&options.milestone) {
        Ok(lease) => drop(lease),
        Err(error) => return loop_engine::pause_or_error(error, options.json, out),
    }
    let state = loop_engine::read_state(&options.milestone)?;
    let initial = terminal(&state.phase);
    let decision = if initial.is_none() {
        Some(route(&fleet, &state, &options.host)?)
    } else {
        None
    };
    let mut eligible = decision
        .as_ref()
        .is_some_and(|decision| decision.decision == "selected");
    if eligible && matches!(state.phase, Phase::Planning { .. }) {
        let opposite = match preferred_provider(&state.phase) {
            Provider::Claude => "codex",
            Provider::Codex => "claude",
        };
        let reviewer = router::route_for_host(
            &fleet,
            &router::RouteRequest {
                provider: Some(opposite.into()),
                workload: "normal".into(),
                floor: state.quota_floor.max(MIN_QUOTA_FLOOR),
                allowed_profiles: Vec::new(),
                allowed_providers: Vec::new(),
                preferred_profile: None,
                host_affinity: None,
                priority: Some(MILESTONE_PRIORITY.into()),
                ci_preempt: false,
            },
            decision.as_ref().and_then(|d| d.host.as_deref()),
        )?;
        eligible = reviewer.decision == "selected";
    }
    let mut halt_reason =
        initial.or_else(|| decision.as_ref().filter(|_| !eligible).map(halt_reason));
    let mut selected_host = decision.as_ref().and_then(|d| d.host.clone());
    let mut selected_profile = decision.as_ref().and_then(|d| d.profile_id.clone());
    if !options.apply {
        let report = json!({"status":"planned","milestone":options.milestone,"selected_host":selected_host,
            "ai_dlc_mechanism":state.ai_dlc_mechanism.unwrap_or_default(),
            "selected_profile":selected_profile,"current_iteration":state.phase.iteration(),
            "remaining_iterations":state.max_iterations.saturating_sub(state.completed_iterations),
            "max_ticks":options.max_ticks,"would_execute":eligible,"halt_reason":halt_reason});
        if options.json {
            crate::json(out, &report)?;
        } else {
            writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    ensure!(
        options.coder_cmd.is_some() && options.reviewer_cmd.is_some(),
        "coder and reviewer commands required for apply"
    );
    let mut ticks = 0;
    while halt_reason.is_none() && ticks < options.max_ticks {
        halt_reason = match one_tick(&options, &fleet, &mut selected_host, &mut selected_profile) {
            Ok(reason) => reason,
            Err(error) => return loop_engine::pause_or_error(error, options.json, out),
        };
        ticks += 1;
    }
    if halt_reason.is_none() {
        halt_reason = Some("max_ticks".into());
    }
    let final_state = loop_engine::read_state(&options.milestone)?;
    let mut report = json!({"status":"applied","ticks_executed":ticks,"selected_host":selected_host,
        "selected_profile":selected_profile,"final_state":final_state,"halt_reason":halt_reason});
    let path = receipt(&report)?;
    report["receipt_path"] = json!(path);
    if options.json {
        crate::json(out, &report)?;
    } else {
        writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
    }
    Ok(ExitCode::SUCCESS)
}
