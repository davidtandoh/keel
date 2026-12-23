//! Read local reliability evidence for the CLI and the cached UI endpoint.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{actions, jobs, loop_engine, managed_fs, schema};
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use keel::slo::{Evaluator, Report};

const MAX_RECEIPTS: usize = 1024;
const MAX_LEDGER_SCAN_BYTES: usize = 64 * 1024 * 1024;

#[derive(Subcommand)]
pub enum Command {
    /// Show the current delivery and safety error budgets.
    Status(Options),
}

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

pub fn collect(state: &Path, config: Option<&Path>) -> Result<Report> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut evaluator = Evaluator::new(now);
    let receipts = managed_fs::bounded_entries(&state.join("receipts"), MAX_RECEIPTS + 1)?;
    ensure!(receipts.len() <= MAX_RECEIPTS, "too many receipts");
    for entry in receipts {
        if let actions::StoredReceipt::Slo(observation) = actions::read_receipt(&entry.path())? {
            evaluator.observe(observation);
        }
    }

    let home_milestones = state.join("milestones");
    let workspace = match config {
        Some(path) => managed_fs::absolute(path)?
            .parent()
            .context("fleet config has no parent directory")?
            .to_owned(),
        None => managed_fs::absolute(&std::env::current_dir()?)?,
    };
    let workspace_milestones = workspace.join(".keel/milestones");
    let mut bytes_left = MAX_LEDGER_SCAN_BYTES;
    loop_engine::observe_slo(&home_milestones, &mut bytes_left, &mut evaluator)?;
    // `jobs::state_dir` ignores the overrides, while milestones follow them.
    if let Ok(relocated) = keel::state_dir::resolve(None).map(|dir| dir.join("milestones"))
        && relocated != home_milestones
        && keel::state_dir::overridden()
    {
        loop_engine::observe_slo(&relocated, &mut bytes_left, &mut evaluator)?;
    }
    if workspace_milestones != home_milestones {
        loop_engine::observe_slo(&workspace_milestones, &mut bytes_left, &mut evaluator)?;
    }
    Ok(evaluator.report())
}

impl Command {
    pub fn json_requested(&self) -> bool {
        let Self::Status(options) = self;
        options.json
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let Self::Status(options) = self;
        let config = options.config.as_deref().map(schema::load).transpose()?;
        let report = collect(
            &jobs::state_dir()?,
            config
                .as_ref()
                .and_then(|fleet| fleet.config_path.as_deref()),
        )?;
        if options.json {
            crate::json(out, &report)?;
        } else {
            writeln!(
                out,
                "Budget {:?} | Samples {:?} | Recommended autonomy {}",
                report.budget_state, report.sample_sufficiency, report.recommended_autonomy
            )?;
            writeln!(
                out,
                "Delivery samples over 30 days: {} | Safety violations over 30 days: {}",
                report.tier_1.policy_window.sample_count, report.tier_2.violations
            )?;
        }
        Ok(ExitCode::SUCCESS)
    }
}
