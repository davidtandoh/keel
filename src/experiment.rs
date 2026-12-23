//! Pure plan construction. A plan carries no execution authority; `runner` holds
//! the bounded executor and needs a separate context from its caller.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::PathBuf,
    process::ExitCode,
};

use anyhow::{Context, Result, ensure};
use keel::dispatch::sha256;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[path = "experiment_runner.rs"]
pub mod runner;

use runner::{CaseRunnerSpec, ExecutionContext, RepoRef, Request};

#[derive(clap::Subcommand)]
pub enum Command {
    /// Compare an optional component off and on without starting a worker.
    Plan {
        #[arg(long)]
        case: PathBuf,
        /// Print the complete machine-readable plan.
        #[arg(long)]
        json: bool,
    },
    /// Preview isolated paired attempts, or run them with --apply.
    Run {
        /// Frozen case with a repository, prompt, verifier and component sources.
        #[arg(long)]
        case: PathBuf,
        /// New file for recorded attempts. Defaults to the Keel state directory.
        #[arg(long)]
        out: Option<PathBuf>,
        /// New file for the scorecard. Defaults to the Studio evidence directory.
        #[arg(long)]
        score_out: Option<PathBuf>,
        /// Start the previewed attempts.
        #[arg(long)]
        apply: bool,
        /// Preview without starting a worker. This is the default.
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pin {
    pub(super) id: String,
    pub(super) sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    frozen_case_sha256: String,
    required: Vec<Pin>,
    optional: Vec<Pin>,
    vary: String,
    pairs: u8,
    seed: u32,
    max_microdollars_per_attempt: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_ref: Option<RepoRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempt_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_command: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<BTreeMap<String, PathBuf>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l0_lines_saved: Option<usize>,
}

impl Case {
    fn runner_spec(&self) -> CaseRunnerSpec {
        CaseRunnerSpec {
            repo_ref: self.repo_ref.clone(),
            prompt: self.prompt.clone(),
            verifier: self.verifier.clone(),
            verifier_timeout_seconds: self.verifier_timeout_seconds,
            max_attempt_seconds: self.max_attempt_seconds,
            agent_command: self.agent_command.clone(),
            challenger_command: None,
            hidden_checks: None,
            setup: None,
            components: self.components.clone(),
            l0_lines_saved: self.l0_lines_saved,
        }
    }
}

pub(super) fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn identifier(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

// JSON consumers include Studio, whose integer arithmetic must stay exact.
pub(super) const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

pub(super) fn spend_ceiling(attempts: u64, per_attempt: u64) -> Result<u64> {
    attempts
        .checked_mul(per_attempt)
        .filter(|n| *n > 0 && *n <= MAX_SAFE_INTEGER)
        .context("invalid or unsafe total cost")
}

fn planned(text: &str) -> Result<(Case, Value)> {
    crate::local_file::reject_secrets(text)?;
    let case: Case = serde_json::from_str(text)
        .map_err(|_| anyhow::anyhow!("invalid experiment case schema"))?;
    ensure!(
        digest(&case.frozen_case_sha256),
        "invalid frozen case digest"
    );
    ensure!((3..=64).contains(&case.pairs), "expected 3 to 64 pairs");
    ensure!(!case.required.is_empty(), "mandatory controls required");
    let mut ids = BTreeSet::new();
    let mut hashes = BTreeSet::new();
    for pin in case.required.iter().chain(&case.optional) {
        crate::local_file::reject_secrets(&pin.id)?;
        ensure!(identifier(&pin.id), "invalid component identifier");
        ensure!(digest(&pin.sha256), "invalid component digest");
        ensure!(
            ids.insert(&pin.id) && hashes.insert(&pin.sha256),
            "duplicate component or digest"
        );
    }
    ensure!(
        case.optional.iter().any(|pin| pin.id == case.vary),
        "vary must name one optional component"
    );
    case.runner_spec().validate()?;
    let attempts = 2 * u64::from(case.pairs);
    let ceiling = spend_ceiling(attempts, case.max_microdollars_per_attempt)?;
    let order: Vec<_> = (0..case.pairs)
        .map(|i| {
            let hash = sha256(format!("keel-plan-v1/{}/{i}", case.seed).as_bytes());
            if hash.as_bytes()[0] < b'8' {
                ["off", "on"]
            } else {
                ["on", "off"]
            }
        })
        .collect();
    let mut result = json!({
        "version":1, "execution_authorized":false,
        "case":case, "attempts": attempts, "max_microdollars": ceiling,
        "order":order, "on":ids,
        "off":ids.iter().filter(|id| id.as_str() != case.vary).collect::<Vec<_>>(),
        "requires":["fresh-workspace-home-session-memory-cache","no-host-credentials-or-sockets",
        "network-denied","isolated-scorer","attested-controls-and-activation","resource-and-spend-limits"]
    });
    result["plan_sha256"] = sha256(&serde_json::to_vec(&result)?).into();
    Ok((case, result))
}

impl Command {
    pub fn json_requested(&self) -> bool {
        matches!(
            self,
            Self::Plan { json: true, .. }
                | Self::Run { json: true, .. }
                | Self::Run { apply: true, .. }
        )
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        self.run_with_context(None, out)
    }

    /// Without a context, a run can be previewed but never applied.
    pub fn run_with_context(
        self,
        ctx: Option<&ExecutionContext<'_>>,
        out: &mut impl Write,
    ) -> Result<ExitCode> {
        match self {
            Self::Plan { case, json } => {
                let text = crate::local_file::read_text(&case, runner::CASE_BYTES)?;
                let (_, value) = planned(&text)?;
                if !json {
                    writeln!(out, "Offline preview only. No execution authorized.")?;
                }
                crate::json(out, &value)?;
                Ok(ExitCode::SUCCESS)
            }
            Self::Run {
                case,
                out: results,
                score_out,
                apply,
                dry_run: _,
                json,
            } => runner::run_ablation(
                &Request {
                    descriptor: &case,
                    out: results,
                    score_out,
                    apply,
                    json,
                },
                ctx,
                out,
            ),
        }
    }
}
