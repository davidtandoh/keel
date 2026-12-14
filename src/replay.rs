use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::Serialize;

use crate::hook::{Decision, Event, FIXTURE_BYTES, RecordedEvent, Verdict, evaluate};
use crate::input::{open_regular, read_bounded};

#[derive(Subcommand)]
pub enum Replay {
    /// Replay hook events offline from a JSONL fixture or ring buffer.
    Hooks(Options),
}

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    fixture: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Default, Serialize)]
struct Report {
    total_events: usize,
    allowed: usize,
    blocked: usize,
    unchanged: usize,
    newly_blocked: usize,
    newly_allowed: usize,
    no_prior_decision: usize,
    diffs: Vec<Diff>,
}

#[derive(Serialize)]
struct Diff {
    line: usize,
    event: Event,
    prior_decision: Option<Verdict>,
    #[serde(flatten)]
    current: Decision,
    change: &'static str,
}

pub fn run(Replay::Hooks(options): Replay, out: &mut impl Write) -> Result<ExitCode> {
    let file = open_regular(&options.fixture, OpenOptions::new().read(true), false)?;
    file.lock_shared()?;
    let bytes = read_bounded(file, FIXTURE_BYTES)?;
    ensure!(bytes.len() <= FIXTURE_BYTES, "hook fixture exceeds 4 MiB");

    let mut report = Report::default();
    for (index, line) in bytes.split(|byte| *byte == b'\n').enumerate() {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let line_number = index + 1;
        let RecordedEvent {
            event,
            payload,
            prior_decision,
        } = serde_json::from_slice(line)
            .map_err(|_| anyhow::anyhow!("invalid hook event"))
            .with_context(|| format!("fixture line {line_number}"))?;
        let current = evaluate(event, &payload);
        report.total_events += 1;
        match current.decision {
            Verdict::Allow => report.allowed += 1,
            Verdict::Block => report.blocked += 1,
        }
        let change = match prior_decision {
            None => {
                report.no_prior_decision += 1;
                "no_prior_decision"
            }
            Some(prior) if prior == current.decision => {
                report.unchanged += 1;
                "unchanged"
            }
            Some(Verdict::Allow) => {
                report.newly_blocked += 1;
                "newly_blocked"
            }
            Some(Verdict::Block) => {
                report.newly_allowed += 1;
                "newly_allowed"
            }
        };
        report.diffs.push(Diff {
            line: line_number,
            event,
            prior_decision,
            current,
            change,
        });
    }

    if options.json {
        crate::json(out, &report)?;
    } else {
        writeln!(
            out,
            "{} events: {} allowed, {} blocked, {} unchanged, {} newly blocked, {} newly allowed, {} without a prior decision",
            report.total_events,
            report.allowed,
            report.blocked,
            report.unchanged,
            report.newly_blocked,
            report.newly_allowed,
            report.no_prior_decision
        )?;
        for diff in &report.diffs {
            writeln!(
                out,
                "line {} {:?}: {:?} -> {:?} ({}, {})",
                diff.line,
                diff.event,
                diff.prior_decision,
                diff.current.decision,
                diff.change,
                diff.current.reason
            )?;
        }
    }
    Ok(ExitCode::SUCCESS)
}
