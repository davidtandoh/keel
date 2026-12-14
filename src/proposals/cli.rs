use super::{DEFAULT_CAP, audit, propose};
use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use std::{io::Write, path::PathBuf, process::ExitCode};

#[derive(Args)]
pub(super) struct Location {
    /// Directory for hash-keyed proposals and the append-only audit.
    #[arg(long)]
    pub store: PathBuf,
    /// Isolated canonical JSON configuration outside the store.
    #[arg(long)]
    pub config: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub(super) struct WriteMode {
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    /// Commit the previewed operation.
    #[arg(long)]
    pub apply: bool,
}

#[derive(ValueEnum, Clone, Copy)]
pub(super) enum Criterion {
    Regression,
    Improvement,
}

impl Criterion {
    pub fn qualifies(self, baseline: usize, challenger: usize) -> bool {
        match self {
            Self::Regression => challenger < baseline,
            Self::Improvement => challenger > baseline,
        }
    }
}

#[derive(Args)]
pub struct Propose {
    #[command(flatten)]
    pub(super) location: Location,
    #[command(flatten)]
    pub(super) write: WriteMode,
    /// Spec 14 suite and separately recorded attempts.
    #[arg(long)]
    pub(super) suite: PathBuf,
    #[arg(long)]
    pub(super) results: PathBuf,
    /// Frozen epoch, case, score digest and accepted/planned counts.
    #[arg(long)]
    pub(super) evidence: PathBuf,
    /// Candidate case, target config and per-attempt cost ceiling.
    #[arg(long)]
    pub(super) change: PathBuf,
    #[arg(long)]
    pub(super) active_epoch: u64,
    #[arg(long, default_value_t = DEFAULT_CAP)]
    pub(super) cap: u64,
    #[arg(long, value_enum, default_value = "regression")]
    pub(super) criterion: Criterion,
}

#[derive(Args)]
pub struct Review {
    #[command(flatten)]
    pub(super) location: Location,
    /// Content-addressed proposal ID returned by propose.
    #[arg(long)]
    pub(super) id: String,
}

#[derive(Args)]
pub struct Decide {
    #[command(flatten)]
    pub(super) review: Review,
    #[command(flatten)]
    pub(super) write: WriteMode,
    /// Owner label for the decision history.
    #[arg(long)]
    pub(super) owner: String,
    /// Unique positive decision number in this store.
    #[arg(long)]
    pub(super) decision: u64,
}

#[derive(Args)]
pub struct Transition {
    #[command(flatten)]
    pub(super) location: Location,
    #[command(flatten)]
    pub(super) write: WriteMode,
    /// Saved JSON approval receipt from this store.
    #[arg(long)]
    pub(super) grant: PathBuf,
}

impl Transition {
    pub fn json_requested(&self) -> bool {
        self.location.json || self.write.apply
    }
}

#[derive(Subcommand)]
pub enum Command {
    /// Verify a per-case comparison and preview its bounded change.
    #[command(visible_alias = "plan")]
    Propose(Propose),
    /// Record an owner rejection.
    Reject(Decide),
    /// Issue a single-use grant. Save the JSON receipt for apply and rollback.
    Approve(Decide),
    /// Preview the authorized replacement of the prior config.
    Apply(Transition),
    /// Preview restoration of the exact prior bytes.
    Rollback(Transition),
    /// Show the proposal, observed config hash and recorded history.
    Status(Review),
}

impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::Propose(args) => args.location.json || args.write.apply,
            Self::Reject(args) | Self::Approve(args) => {
                args.review.location.json || args.write.apply
            }
            Self::Apply(args) | Self::Rollback(args) => args.json_requested(),
            Self::Status(args) => args.location.json,
        }
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let json = self.json_requested();
        let receipt = match self {
            Self::Propose(args) => propose(&args),
            Self::Reject(args) => audit::decide(&args, false),
            Self::Approve(args) => audit::decide(&args, true),
            Self::Apply(args) => audit::transition(&args, false),
            Self::Rollback(args) => audit::transition(&args, true),
            Self::Status(args) => audit::status(&args),
        }?;
        let status = receipt["status"].as_str().unwrap_or("unknown");
        if !json {
            writeln!(out, "{status}")?;
        }
        crate::json(out, &receipt)?;
        Ok(
            if matches!(
                status,
                "withheld" | "prior mismatch" | "invalid or consumed"
            ) {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            },
        )
    }
}
