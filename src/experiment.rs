//! Pure plan construction. No adapter or execution authority.
use std::{collections::BTreeSet, io::Write, path::PathBuf, process::ExitCode};

use anyhow::{Context, Result, ensure};
use keel::dispatch::sha256;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pin {
    pub(super) id: String,
    pub(super) sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Case {
    frozen_case_sha256: String,
    required: Vec<Pin>,
    optional: Vec<Pin>,
    vary: String,
    pairs: u8,
    seed: u32,
    max_microdollars_per_attempt: u64,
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

fn plan(text: &str) -> Result<Value> {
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
    Ok(result)
}

impl Command {
    pub fn json_requested(&self) -> bool {
        matches!(self, Self::Plan { json: true, .. })
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let Self::Plan { case, json } = self;
        let text = crate::local_file::read_text(&case, 64 * 1024)?;
        let value = plan(&text)?;
        if !json {
            writeln!(out, "Offline preview only. No execution authorized.")?;
        }
        crate::json(out, &value)?;
        Ok(ExitCode::SUCCESS)
    }
}
