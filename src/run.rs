//! Local admission for detached workers and explicit foreground commands.
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use anyhow::{Context, Result};
use clap::Args;

use crate::governor::{Governor, State};
use crate::{control, jobs, probe, terminal};
use keel::json_value as json;

#[derive(Args)]
#[command(
    after_help = "Example: keel run -- echo ready\nPass -- before the executable and its literal arguments.\nRefusals exit with 75 for pressure or 125 for a stop. Launch failures exit\nwith 126, or 127 for a missing command. Otherwise Keel returns the child's\nexit code. Check admitted in --json to distinguish a child exiting 75."
)]
pub struct Options {
    /// Use this fleet YAML instead of the user config.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Print JSON on stdout and child output on stderr.
    #[arg(long)]
    pub json: bool,
    /// Permit this foreground command under Yellow pressure.
    #[arg(long, conflicts_with = "override_governor")]
    allow_yellow: bool,
    /// Accept Yellow or Red pressure. Stops still apply.
    #[arg(long)]
    override_governor: bool,
    /// Label this invocation.
    #[arg(long, short = 'w')]
    name: Option<String>,
    /// Executable and literal arguments, after --.
    #[arg(last = true, required = true, num_args = 1.., value_name = "COMMAND")]
    command: Vec<OsString>,
}

#[derive(Clone, Copy)]
pub enum Policy {
    Standard,
    AllowYellow,
    Override,
}

impl Policy {
    fn permits(self, report: &Governor<'_>) -> bool {
        report.allow_background_spawns
            || matches!(self, Self::Override)
            || (report.state == State::Yellow && matches!(self, Self::AllowYellow))
    }
}

#[derive(Debug)]
enum Refusal {
    Stop,
    Pressure(State, String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stop => write!(
                f,
                "dispatch stopped. {} Check `keel stop --status` for details.",
                control::RESUME_HINT
            ),
            Self::Pressure(state, reasons) => {
                write!(
                    f,
                    "governor {state}: {reasons}. Check `keel workers` and `keel cleanup`, then retry"
                )?;
                if *state == State::Yellow {
                    f.write_str(" or use `keel run --allow-yellow -- ...` for essential work")
                } else {
                    f.write_str(
                        " or explicitly accept the risk with `keel run --override-governor -- ...`",
                    )
                }
            }
        }
    }
}

impl std::error::Error for Refusal {}

fn check_stop(state: &Path) -> Result<()> {
    control::read(state)?
        .ensure_dispatch_allowed()
        .context(Refusal::Stop)
}

/// Hold the returned control lock through spawn, never through child execution.
/// Check stops on both sides of the probe so an emergency stop never waits for it.
pub fn admit(state: &Path, config: Option<&Path>, policy: Policy) -> Result<(File, State)> {
    check_stop(state)?;
    let discovered = if config.is_none() {
        crate::discover_config()?
    } else {
        None
    };
    let fleet = crate::load_fleet(config.or(discovered.as_deref()))?;
    let defaults = crate::Resources::default();
    let resources = crate::local_host(fleet.as_ref())
        .model
        .map_or(&defaults, |host| &host.resources);
    let system = probe::local_snapshot(resources.yellow_max_background_workers > 0);
    let fallback = probe::Metrics::default();
    let report = crate::governor_report(&system, &fallback, resources);
    // This display report reads the default control directory. If a stop clears
    // before the locked check below, its earlier RED can conservatively hold this
    // attempt. Retry after resume. The explicit state path still gates spawn.
    let lock = control::lock_private_directory(state)?;
    check_stop(state)?;
    if !policy.permits(&report) {
        return Err(Refusal::Pressure(report.state, report.reasons.join(", ")).into());
    }
    Ok((lock, report.state))
}

pub fn execute(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let (program, args) = options.command.split_first().context("missing command")?;
    let policy = if options.override_governor {
        Policy::Override
    } else if options.allow_yellow {
        Policy::AllowYellow
    } else {
        Policy::Standard
    };
    let (lock, state) = match admit(&jobs::state_dir()?, options.config.as_deref(), policy) {
        Ok(grant) => grant,
        Err(error) => {
            let (code, state) = match error.downcast_ref::<Refusal>() {
                Some(Refusal::Stop) => (125, None),
                Some(Refusal::Pressure(state, _)) => (75, Some(*state)),
                None => return Err(error),
            };
            if options.json {
                json(
                    out,
                    &serde_json::json!({
                        "admitted": false, "name": options.name, "state": state,
                        "error": format!("{error:#}"), "exit_code": code,
                    }),
                )?;
            } else {
                eprintln!(
                    "keel: {}",
                    crate::human::wrap(&terminal(&error.to_string()), 6)
                );
            }
            return Ok(ExitCode::from(code));
        }
    };
    let mut command = Command::new(program);
    command.args(args);
    if options.json {
        command.stdout(Stdio::from(io::stderr()));
    } else if let Some(name) = &options.name {
        eprintln!("keel: running {} ({state})", terminal(name));
    }
    let child = command.spawn();
    drop(lock);
    let (code, error) = match child {
        Ok(mut child) => {
            let status = child.wait()?;
            let code = status
                .code()
                .or_else(|| status.signal().map(|signal| 128 + signal))
                .context("child exited without a status")?;
            (u8::try_from(code)?, None)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (
            127,
            Some(format!("command not found: {}", program.to_string_lossy())),
        ),
        Err(error) => (
            126,
            Some(format!("launch {}: {error}", program.to_string_lossy())),
        ),
    };
    if options.json {
        let mut receipt = serde_json::json!({
            "admitted": true, "name": options.name, "state": state, "exit_code": code,
        });
        if let Some(message) = error {
            receipt["error"] = message.into();
        }
        json(out, &receipt)?;
    } else if let Some(message) = error {
        eprintln!("keel: {}", terminal(&message));
    }
    Ok(ExitCode::from(code))
}
