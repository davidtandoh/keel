mod accounts;
#[cfg(feature = "ui")]
mod actions;
mod adapters;
mod advise;
mod backpass;
mod backup;
mod catalog;
mod ci_budget;
mod component;
mod control;
mod coordinators;
mod decisions;
mod demo;
#[cfg(feature = "ui")]
mod demo_seed;
mod doctor;
mod eject;
mod export;
mod factory;
mod fleet_compare;
mod fleet_deploy;
#[cfg(feature = "ui")]
mod fleet_freshness;
mod fleet_sync;
mod front_door;
mod governor;
mod hook;
mod host;
mod housekeep;
mod human;
mod init;
mod inspect;
mod jobs;
mod kb;
mod loop_engine;
#[cfg(not(test))]
mod loop_runner;

mod managed_paths;
mod mcp;
mod mcp_oversight;
mod mcp_write;
mod method;
mod method_sync;
mod network;
mod notify_cli;
mod nudge;
mod onboard;
mod ops_files;
mod probe;
mod process;
mod profile_sync;
mod projects;
#[cfg(test)]
mod public_tree;
mod quota;
mod ratchet;
mod reconcile;
mod replay;
mod report;
mod router;
mod run;
mod schedule;
mod security;
mod sessions;
mod slo_status;
mod traces;
mod tracing;
#[cfg(feature = "ui")]
mod ui;
mod upgrade;
mod utc;
#[cfg(feature = "ui")]
mod voice;
mod watch;
mod worker_leases;
mod workspace_settings;
mod worktree;

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use serde::Serialize;

use crate::doctor::{Check, Outcome};
use crate::human::{badge, heading, hint, wrap};
use crate::process::Target;
use keel::schema::{self, Connection, Fleet, Host, Resources};
use keel::session_backend::{BackendAvailability, REX_CONTROL, resolve_backend};
#[cfg(feature = "ui")]
use keel::setup_hub::method_pack;
use keel::{
    benchmark, context_hub, effectiveness, experiment, json, local_file, proposals, workers,
};
use keel::{dispatch, input, managed_fs, pipeline, session_backend, workspace_roots};

#[derive(Parser)]
#[command(
    version = env!("KEEL_BUILD_VERSION"),
    about = "Stop your agent fleet from overloading your machines",
    after_help = "Without a command, keel shows a local dashboard and exits 0 even under pressure.\nRun keel help-all for all fleet commands."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// List all public commands by task.
    #[command(display_order = 50)]
    HelpAll,
    /// Validate a fleet manifest and report unsupported schedule providers.
    #[command(display_order = 50)]
    Validate(ConfigOptions),
    /// Run a local command after checking stop flags and machine capacity.
    #[command(display_order = 3)]
    Run(run::Options),
    /// Inspect CI allowance and recent workflow health.
    #[command(display_order = 50)]
    Ci {
        #[command(subcommand)]
        command: ci_budget::Command,
    },
    /// Preview rendered changes to fleet tracing and host policy.
    #[command(display_order = 50)]
    Plan {
        #[command(flatten)]
        options: ConfigOptions,
        #[arg(long, default_value = ".keel")]
        state_dir: PathBuf,
    },
    /// Reconcile rendered fleet artifacts and write an apply receipt.
    #[command(display_order = 50, visible_alias = "reconcile")]
    Apply {
        #[command(flatten)]
        options: ConfigOptions,
        #[arg(long)]
        state_dir: PathBuf,
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
        #[arg(long)]
        apply: bool,
    },
    /// List, probe, or add fleet hosts.
    #[command(display_order = 50)]
    Host {
        #[command(subcommand)]
        command: host::HostCommand,
    },
    /// Inspect tracing health or send a small OTLP canary.
    #[command(display_order = 50)]
    Tracing {
        #[command(subcommand)]
        command: tracing::Command,
    },
    /// Inspect, test, or evaluate outbound notifications.
    #[command(display_order = 50)]
    Notify {
        #[command(subcommand)]
        command: notify_cli::Command,
    },
    /// Check local security, preview sensors and manage the opt-in watchdog.
    #[command(display_order = 50)]
    Security {
        #[command(subcommand)]
        command: security::Command,
    },
    /// Explore MLflow trace stories.
    #[command(display_order = 50)]
    Traces {
        #[command(subcommand)]
        command: traces::Command,
    },
    /// Check decision records, deterministic context slices (Spec 56) or on-demand context (Spec 53).
    #[command(display_order = 50)]
    Context {
        #[command(subcommand)]
        command: projects::ContextCommand,
    },
    /// Audit repositories in the local workshop.
    #[command(display_order = 50)]
    Projects(projects::Options),
    /// Validate, preview and approve Context Hub manifests (Spec 47).
    #[command(display_order = 50)]
    ContextHub {
        #[command(subcommand)]
        command: context_hub::cli::Command,
    },
    /// Inspect scoped project factories.
    #[command(display_order = 50)]
    Factory {
        #[command(subcommand)]
        command: factory::Command,
    },
    /// Read or change emergency stop flags.
    #[command(display_order = 9)]
    Stop(control::Options),
    /// Inspect delivery and safety error budgets.
    #[command(display_order = 50)]
    Slo {
        #[command(subcommand)]
        command: slo_status::Command,
    },
    /// Inspect fleet agent profiles and sign-in health.
    #[command(display_order = 50)]
    Accounts(Options),
    /// Show live coding workers on this host or across the fleet.
    #[command(
        display_order = 4,
        after_help = "Examples:\n  keel workers\n  keel workers --config fleet.yaml --host local\n  keel workers backends"
    )]
    Workers {
        #[command(flatten)]
        options: Options,
        /// Probe one host ID (default without config: local).
        #[arg(long)]
        host: Option<String>,
        #[command(subcommand)]
        command: Option<WorkersCommand>,
    },
    /// Preview or reconcile declared fleet drift.
    #[command(display_order = 50)]
    Fleet {
        #[command(subcommand)]
        command: fleet_sync::Command,
    },
    /// Inspect the configured relay and aggregate outbox.
    #[command(display_order = 50, visible_alias = "inbox")]
    FrontDoor {
        #[command(subcommand)]
        command: front_door::Command,
    },
    /// Inspect configured coordinator checkouts and session hygiene.
    #[command(display_order = 50)]
    Coordinators(Options),
    /// Show all open operator decisions.
    #[command(display_order = 6)]
    Decisions(DecisionOptions),
    /// Reconcile a durable milestone loop.
    #[command(display_order = 50)]
    Loop {
        #[command(subcommand)]
        command: loop_engine::LoopCommand,
    },
    /// Show hardware and tools on this host and configured SSH hosts.
    #[command(display_order = 2)]
    Status(Options),
    /// Read saved network connectivity samples on declared hosts.
    #[command(display_order = 50)]
    Network(Options),
    /// Check local prerequisites, resource pressure and config validity.
    #[command(display_order = 8)]
    Doctor(DoctorOptions),
    /// Audit local and configured SSH hosts for hygiene findings.
    #[command(display_order = 50)]
    Inspect(InspectOptions),
    /// Preview cleanup or apply safe changes.
    #[command(name = "cleanup", display_order = 5, visible_alias = "housekeep")]
    Housekeep(housekeep::Options),
    /// List, render or calculate the next local execution of fleet schedules.
    #[command(display_order = 50)]
    Schedule(schedule::Options),
    /// Summarize recorded outcomes or create an anonymized card with --share.
    #[command(display_order = 50)]
    Report(report::Options),
    /// Export a public stack recipe.
    #[command(display_order = 50)]
    Export(export::Options),
    /// Unregister Keel-managed timers and hooks.
    #[command(display_order = 50)]
    Eject(eject::Options),
    /// Preflight an ordered fleet upgrade. Apply only with --apply.
    #[command(display_order = 50)]
    Upgrade(upgrade::Options),
    /// Evaluate load and worker admission.
    #[command(display_order = 50)]
    Governor {
        #[command(subcommand)]
        command: GovernorCommand,
    },
    /// Detect patch loops and 7-day churn hotspots (Spec 52).
    #[command(display_order = 50)]
    PatchLoops(keel::patch_loop::Options),
    /// Search, propose, approve, and curate repository knowledge.
    #[command(display_order = 50)]
    Kb {
        #[command(subcommand)]
        command: kb::Command,
    },
    /// Review skill health, trace findings, and offline evaluations.
    #[command(
        name = "retro",
        alias = "backpass",
        visible_alias = "skill-review",
        display_order = 50
    )]
    Retro(backpass::Options),
    /// Inspect or sync local harness instructions.
    #[command(display_order = 50, args_conflicts_with_subcommands = true)]
    Method {
        #[command(flatten)]
        options: Options,
        #[command(subcommand)]
        command: Option<MethodCommand>,
    },
    /// Assemble read-only fleet and method evidence for advisor review.
    #[command(display_order = 50)]
    Advise(advise::AdviseOptions),
    /// Evaluate a harness hook event from stdin.
    #[command(display_order = 50)]
    Hook(hook::Options),
    /// Compare a policy against recorded events.
    #[command(display_order = 50)]
    Replay {
        #[command(subcommand)]
        command: replay::Replay,
    },
    /// Preview or write a fleet manifest calibrated to this host.
    #[command(display_order = 1)]
    Init(init::Options),
    /// Preview or apply a local Day-0 setup.
    #[command(display_order = 50)]
    Onboard(onboard::Options),
    /// Plan a model comparison, score supplied attempts, or discover workflow benchmarks offline.
    #[command(display_order = 50)]
    Benchmark {
        #[command(subcommand)]
        command: benchmark::Command,
    },
    /// Measure verified task outcomes, opt-in human attention, and experiment gates (Spec 49).
    #[command(display_order = 50)]
    Effectiveness {
        #[command(subcommand)]
        command: effectiveness::Command,
    },
    /// Show operator decisions or review isolated benchmark proposals.
    #[command(display_order = 50, args_conflicts_with_subcommands = true)]
    Proposals {
        #[command(flatten)]
        options: DecisionOptions,
        #[command(subcommand)]
        command: Option<proposals::Command>,
    },
    /// Preview or apply the verified inverse of an offline proposal.
    #[command(display_order = 50)]
    Rollback(proposals::Transition),
    /// Preview paired experiments offline.
    #[command(display_order = 50)]
    Experiment {
        #[command(subcommand)]
        command: experiment::Command,
    },
    /// Preview or audit repository catalog descriptors.
    #[command(display_order = 50)]
    Catalog {
        #[command(subcommand)]
        command: catalog::Command,
    },
    /// Print shell completions.
    #[command(display_order = 50)]
    Completions {
        shell: worktree::completions::ShellKind,
    },
    /// Manage isolated Git worktree leases.
    #[command(display_order = 50)]
    Worktree {
        #[command(subcommand)]
        command: worktree::Command,
    },
    /// Serve diagnostics, proposals and guarded actions over MCP on stdin and stdout.
    #[command(display_order = 50)]
    Mcp(mcp::Options),
    /// Search local harness session transcripts.
    #[command(display_order = 50)]
    Sessions {
        #[command(subcommand)]
        command: sessions::Command,
    },
    /// Serve Keel Studio with loopback controls. Use --read-only to lock.
    #[cfg(feature = "ui")]
    #[command(display_order = 7)]
    Ui(ui::Options),
    /// List, inspect, or cancel durable detached jobs.
    #[command(display_order = 50)]
    Jobs {
        #[command(subcommand)]
        command: jobs::JobCommand,
    },
    /// Verify a task envelope and preview or record its admission.
    #[command(display_order = 50)]
    Dispatch(EnvelopeOptions),
    /// Inspect declarative orchestration pipelines.
    #[command(display_order = 50)]
    Pipeline {
        #[command(subcommand)]
        command: PipelineCommand,
    },
    /// Select an eligible host and signed-in account.
    #[command(display_order = 50)]
    Route(router::Options),
    /// Internal detached job runner.
    #[command(name = "_run-job", hide = true)]
    RunJob { job_id: String },
    #[command(name = "_exec-worker", hide = true)]
    ExecWorker {
        job_id: String,
        #[arg(long)]
        scope: bool,
    },
    /// List or verify pinned binaries, or plan fleet tool synchronization.
    #[command(display_order = 50)]
    Component {
        #[command(subcommand)]
        command: component::Command,
    },
    /// Preview or record a local SQLite and knowledge-base backup.
    #[command(display_order = 50)]
    Backup(backup::Options),
    /// Publish load governor and OS pressure state.
    #[command(display_order = 50)]
    Watch(watch::Options),
    /// Preview or scaffold an isolated worker demo.
    #[command(display_order = 50)]
    Demo(demo::Options),
    /// Inspect pluggable ecosystem adapters and render their descriptors.
    #[command(display_order = 50)]
    Adapter {
        #[command(subcommand)]
        command: AdapterCommand,
    },
    /// Emit the fleet-v2 JSON Schema.
    #[command(display_order = 50)]
    Schema {
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum MethodCommand {
    /// Preview rule projection from a local method checkout. Write only with --apply.
    Sync(method_sync::Options),
    /// Export bounded per-host skill telemetry.
    Telemetry {
        #[arg(long)]
        local: bool,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum AdapterCommand {
    /// List all adapter selections and their safety invariants.
    List(AdapterOptions),
    /// Check local adapter readiness and fleet policy.
    Check {
        #[command(flatten)]
        options: AdapterOptions,
        /// Cross-check active adapters against a component lockfile.
        #[arg(long)]
        lock: Option<PathBuf>,
    },
    /// Render adapter descriptors and any configured Obsidian index.
    Render(AdapterOptions),
    /// Print a tailnet-only preview command for a local branch port.
    PreviewRoute {
        #[command(flatten)]
        options: AdapterOptions,
        #[arg(long)]
        branch: String,
        #[arg(long)]
        port: u16,
    },
}

impl AdapterCommand {
    fn options(&self) -> &AdapterOptions {
        match self {
            Self::List(options)
            | Self::Check { options, .. }
            | Self::Render(options)
            | Self::PreviewRoute { options, .. } => options,
        }
    }
}

#[derive(Args)]
struct AdapterOptions {
    /// Read and validate the specified fleet YAML.
    #[arg(long)]
    config: PathBuf,
    /// Emit machine-readable JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum GovernorCommand {
    /// Report the governor state for the local host.
    Status(Options),
}

#[derive(Args)]
struct ConfigOptions {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct Options {
    /// Read and validate the specified fleet YAML.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Emit machine-readable JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct DecisionOptions {
    #[command(flatten)]
    options: Options,
    /// Include live account and coordinator evidence.
    #[arg(long)]
    operator_evidence: bool,
}

#[derive(Args)]
struct DoctorOptions {
    #[command(flatten)]
    options: Options,
    /// Check component pins across configured hosts.
    #[arg(long)]
    lock: Option<PathBuf>,
}

#[derive(Args)]
struct InspectOptions {
    #[command(flatten)]
    options: Options,
    #[arg(long)]
    clean: bool,
    /// Run the full operator audit outside the diagnostic fleet budget.
    #[arg(long, conflicts_with = "clean")]
    full: bool,
    /// Explicitly preview the cleanup plan (the default with --clean).
    #[arg(long, requires = "clean", conflicts_with = "apply")]
    dry_run: bool,
    #[arg(long, requires = "clean")]
    apply: bool,
}

struct HostProbe<'a> {
    id: &'a str,
    target: Target<'a>,
    local: bool,
    model: Option<&'a Host>,
}

#[derive(Serialize)]
struct HostReport<T> {
    id: String,
    connection: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    diagnostic_status: Option<&'static str>,
    #[serde(flatten)]
    result: ProbeResult<T>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ProbeResult<T> {
    Available { data: T },
    Unavailable { error: String },
}

impl<T> HostReport<T> {
    fn new(host: &HostProbe<'_>, result: Result<T>) -> Self {
        Self {
            id: host.id.to_owned(),
            connection: if host.local { "local" } else { "ssh" },
            diagnostic_status: None,
            result: ProbeResult::from(result),
        }
    }

    fn unavailable(&self) -> bool {
        matches!(self.result, ProbeResult::Unavailable { .. })
    }
}

impl<T> HostReport<T> {
    fn diagnostic_with(
        host: &HostProbe<'_>,
        result: Result<T>,
        coverage: impl FnOnce(&T) -> &'static str,
    ) -> Self {
        let status = match &result {
            Ok(data) => coverage(data),
            Err(error) if error.is::<process::ProbeTimeout>() => "timed_out",
            Err(_) => "unavailable",
        };
        let mut report = Self::new(host, result);
        report.diagnostic_status = Some(status);
        report
    }
}

fn memory_coverage(system: &probe::System) -> &'static str {
    let swap = system.metrics.swap_used_bytes.is_some();
    let pressure = system
        .metrics
        .swap_attribution
        .as_ref()
        .is_some_and(|attr| attr.psi_some_avg10.is_some() || attr.memory_free_percent.is_some());
    match (swap, pressure) {
        (true, true) => "measured",
        (false, false) => "missing",
        _ => "partial",
    }
}

impl<T> From<Result<T>> for ProbeResult<T> {
    fn from(result: Result<T>) -> Self {
        match result {
            Ok(data) => Self::Available { data },
            Err(error) => Self::Unavailable {
                error: format!("{error:#}"),
            },
        }
    }
}

fn local_host(fleet: Option<&Fleet>) -> HostProbe<'_> {
    let declared = fleet.and_then(|fleet| {
        fleet
            .hosts
            .iter()
            .find(|(_, host)| matches!(host.connection, Connection::Local {}))
    });
    HostProbe {
        id: declared.map_or("local", |(id, _)| id.as_str()),
        target: Target::local(),
        local: true,
        model: declared.map(|(_, host)| host),
    }
}

fn hosts(fleet: Option<&Fleet>) -> impl Iterator<Item = HostProbe<'_>> {
    std::iter::once(local_host(fleet)).chain(
        fleet
            .into_iter()
            .flat_map(|fleet| &fleet.hosts)
            .filter_map(|(id, host)| {
                let Connection::Ssh { identity } = &host.connection else {
                    return None;
                };
                Some(HostProbe {
                    id,
                    target: Target::ssh(identity),
                    local: false,
                    model: Some(host),
                })
            }),
    )
}

// Discovery can authorize SSH probes. Never search the working directory or
// trust a relative XDG path, a linked file, or a replaceable parent directory.
pub(crate) fn user_config_path() -> Result<Option<PathBuf>> {
    keel::ssh::user_config_path()
}

pub(crate) fn resolve_existing_config(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return managed_fs::absolute(path);
    }
    let path = discover_config()?.context(
        "fleet config missing — run `keel host add <target> --apply` or `keel init --write`, or pass `--config`",
    )?;
    managed_fs::absolute(&path)
}

pub(crate) fn resolve_target_config(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return managed_fs::absolute(path);
    }
    if let Some(existing) = discover_config()? {
        return managed_fs::absolute(&existing);
    }
    let path = user_config_path()?
        .context("unable to resolve ~/.config/keel/fleet.yaml — set $HOME or pass --config")?;
    managed_fs::absolute(&path)
}

fn config_uid() -> Result<u32> {
    // Query the effective user without trusting USER, HOME ownership or PATH.
    // A local numeric ID lookup needs no directory service or network.
    const ID_TIMEOUT_SECONDS: u64 = 2;
    let output = process::bounded_output(
        std::process::Command::new("/usr/bin/id").arg("-u"),
        ID_TIMEOUT_SECONDS,
    )
    .context("verify fleet config owner")?;
    Ok(std::str::from_utf8(&output)?.trim().parse()?)
}

fn trusted_config_directory(dir: &std::fs::Metadata, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    dir.is_dir()
        && (dir.uid() == uid || dir.uid() == 0)
        && (dir.mode() & 0o022 == 0 || dir.mode() & 0o1000 != 0)
}

pub(crate) fn discover_config() -> Result<Option<PathBuf>> {
    use std::os::unix::fs::MetadataExt;

    let Some(candidate) = user_config_path()? else {
        return Ok(None);
    };
    let path = managed_fs::absolute(&candidate)?;
    let Some(file) = managed_fs::regular_file(&path)? else {
        return Ok(None);
    };
    let uid = config_uid()?;
    anyhow::ensure!(
        file.uid() == uid
            && file.mode() & 0o400 != 0
            && file.mode() & 0o022 == 0
            && path.ancestors().skip(1).all(|parent| {
                std::fs::symlink_metadata(parent)
                    .is_ok_and(|dir| trusted_config_directory(&dir, uid))
            }),
        "check ownership and permissions on {} and its parent directories",
        path.display()
    );
    Ok(Some(path))
}

// Local diagnostics and recovery can proceed without a usable manifest.
// Keep the warning out of JSON and avoid echoing potentially private YAML.
fn discover_for_recovery() -> Result<Option<Fleet>> {
    discover_config()
        .and_then(|path| load_fleet(path.as_deref()))
        .inspect_err(|_| eprintln!("keel: warning: cannot use the user fleet config. Using local defaults. Run `keel doctor` to diagnose it."))
}

fn worker_fleet(config: Option<&Path>) -> Result<Option<Fleet>> {
    match config {
        Some(path) => schema::load(path).map(Some),
        None => Ok(discover_for_recovery().unwrap_or_default()),
    }
}

fn discover_for_command(command: &mut Command) -> Result<()> {
    let config = match command {
        Command::Status(options)
        | Command::Accounts(options)
        | Command::Network(options)
        | Command::Governor {
            command: GovernorCommand::Status(options),
        }
        | Command::Workers {
            options,
            command: None,
            ..
        } => &mut options.config,
        Command::Decisions(options)
        | Command::Proposals {
            options,
            command: None,
        } => &mut options.options.config,
        Command::Inspect(options) => &mut options.options.config,
        Command::Mcp(options) => &mut options.config,
        Command::Watch(options) => &mut options.config,
        Command::Notify { command } => command.config_mut(),
        #[cfg(feature = "ui")]
        Command::Ui(options) if !options.demo => &mut options.config,
        Command::Housekeep(options) => &mut options.config,
        Command::Method {
            command: Some(MethodCommand::Telemetry { config, .. }),
            ..
        } => config,
        _ => return Ok(()),
    };
    if config.is_none() {
        *config = discover_config()?;
    }
    Ok(())
}

fn load(options: &Options) -> Result<Option<Fleet>> {
    load_fleet(options.config.as_deref())
}

fn load_fleet(path: Option<&std::path::Path>) -> Result<Option<Fleet>> {
    path.map(schema::load).transpose()
}

fn worker_probe_error(error: anyhow::Error) -> anyhow::Error {
    if error.is::<process::ProbeTimeout>() {
        io::Error::from(io::ErrorKind::TimedOut).into()
    } else {
        error
    }
}

#[test]
fn worker_probe_timeout_reports_timeout() -> Result<()> {
    let roster = workers::collect(None, None, |_| {
        Err(worker_probe_error(process::ProbeTimeout(1).into()))
    })?;
    assert_eq!(
        serde_json::to_value(roster)?["host_failures"]["local"],
        "timeout"
    );
    Ok(())
}

fn worker_roster(fleet: Option<&Fleet>, host: Option<&str>) -> Result<workers::Roster> {
    if let Some(id) = host
        && !fleet.map_or(id == "local", |fleet| fleet.hosts.contains_key(id))
    {
        anyhow::bail!("unknown host '{id}' — run keel host list");
    }
    workers::collect(fleet, host, |connection| {
        let target = match connection {
            Connection::Local {} => Target::local(),
            Connection::Ssh { identity } => Target::ssh(identity),
        };
        target
            .shell(
                workers::PROBE_SHELL,
                workers::PROBE_ARGS,
                workers::PROBE_SECONDS,
            )
            .map_err(worker_probe_error)
    })
}

fn terminal(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if character.is_control() {
            escaped.extend(character.escape_default());
        } else {
            escaped.push(character);
        }
    }
    escaped
}

fn gib(bytes: Option<u64>) -> String {
    bytes.map_or_else(
        || "—".into(),
        |bytes| format!("{:.2}", bytes as f64 / schema::GIB as f64),
    )
}

fn host_reports<T: Send>(
    fleet: Option<&Fleet>,
    probe: impl Fn(&HostProbe<'_>) -> Result<T> + Sync,
) -> Vec<HostReport<T>> {
    let hosts: Vec<_> = hosts(fleet).collect();
    if let [local] = hosts.as_slice() {
        return vec![HostReport::new(local, probe(local))];
    }
    std::thread::scope(|scope| {
        let probe = &probe;
        // Start every probe before joining in host order.
        let mut pending = Vec::with_capacity(hosts.len());
        for host in &hosts {
            let worker = std::thread::Builder::new().spawn_scoped(scope, move || probe(host));
            pending.push((host, worker));
        }
        pending
            .into_iter()
            .map(|(host, worker)| {
                let result = worker
                    .context("start host probe")
                    .and_then(|worker| {
                        worker
                            .join()
                            .map_err(|_| anyhow::anyhow!("host probe worker failed"))
                    })
                    .and_then(|result| result);
                HostReport::new(host, result)
            })
            .collect()
    })
}

// A diagnostic read may use two probe slots. Reserve time for the
// subprocess runner to reap a timed-out process group before the deadline.
const DIAGNOSTIC_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);
const DIAGNOSTIC_PARALLELISM: usize = 2;

fn diagnostic_reports(
    fleet: Option<&Fleet>,
    include_tools: bool,
) -> Vec<HostReport<probe::System>> {
    diagnostic_reports_until(fleet, include_tools, diagnostic_deadline())
}

fn diagnostic_deadline() -> std::time::Instant {
    std::time::Instant::now() + DIAGNOSTIC_BUDGET
}

fn diagnostic_reports_until(
    fleet: Option<&Fleet>,
    include_tools: bool,
    deadline: std::time::Instant,
) -> Vec<HostReport<probe::System>> {
    bounded_host_reports_until(
        fleet,
        deadline,
        |host, target| {
            if include_tools {
                probe::status_with_budget(
                    target,
                    host.model
                        .and_then(|model| model.coordinator_checkout.as_deref()),
                    // Allow the one-second tool watchdog to publish partial inventory.
                    3,
                    true,
                )
            } else {
                probe::diagnostic(target, 2)
            }
        },
        memory_coverage,
    )
}

fn bounded_host_reports_until<T: Send>(
    fleet: Option<&Fleet>,
    deadline: std::time::Instant,
    probe: impl Fn(&HostProbe<'_>, Target<'_>) -> Result<T> + Sync,
    coverage: impl Fn(&T) -> &'static str,
) -> Vec<HostReport<T>> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hosts: Vec<_> = hosts(fleet).collect();
    let next = AtomicUsize::new(0);
    let mut completed = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..DIAGNOSTIC_PARALLELISM.min(hosts.len()))
            .filter_map(|_| {
                std::thread::Builder::new()
                    .spawn_scoped(scope, || {
                        let mut completed = Vec::new();
                        while let Some(host) = hosts.get(next.fetch_add(1, Ordering::Relaxed)) {
                            if deadline.saturating_duration_since(std::time::Instant::now())
                                < process::REAP_GRACE + std::time::Duration::from_secs(1)
                            {
                                break;
                            }
                            completed.push((host.id, probe(host, host.target.until(deadline))));
                        }
                        completed
                    })
                    .ok()
            })
            .collect();
        workers
            .into_iter()
            .filter_map(|worker| worker.join().ok())
            .flatten()
            .collect::<std::collections::BTreeMap<_, _>>()
    });
    hosts
        .iter()
        .map(|host| {
            let result = completed
                .remove(host.id)
                .unwrap_or_else(|| Err(process::ProbeTimeout(0).into()));
            HostReport::diagnostic_with(host, result, &coverage)
        })
        .collect()
}

fn status_reports(fleet: Option<&Fleet>) -> Vec<HostReport<probe::System>> {
    host_reports(fleet, |host| {
        probe::status(
            host.target,
            host.model
                .and_then(|model| model.coordinator_checkout.as_deref()),
        )
    })
}

fn status_reports_for_tools(
    fleet: Option<&Fleet>,
    extra_tools: &[&str],
) -> Vec<HostReport<probe::System>> {
    if extra_tools.is_empty() {
        return status_reports(fleet);
    }
    host_reports(fleet, |host| {
        probe::status_with_extra_tools(
            host.target,
            host.model
                .and_then(|model| model.coordinator_checkout.as_deref()),
            extra_tools,
        )
    })
}

fn run_status(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let fleet = load(&options)?;
    let reports = diagnostic_reports(fleet.as_ref(), true);
    if options.json {
        keel::json_value(out, &serde_json::json!({ "hosts": reports }))?;
    } else {
        let config = options.config.as_ref().map_or_else(
            || "none".to_owned(),
            |path| terminal(&path.to_string_lossy()),
        );
        writeln!(out, "Config   {}", wrap(&config, 9))?;
        print_backends(fleet.as_ref(), out)?;
        let defaults = Resources::default();
        for report in &reports {
            let id = &report.id;
            let data = match &report.result {
                ProbeResult::Available { data } => data,
                ProbeResult::Unavailable { error } => {
                    writeln!(out, "\nHost state   {id}   unavailable")?;
                    writeln!(out, "  {}", wrap(&terminal(error), 2))?;
                    continue;
                }
            };
            let policy = fleet
                .as_ref()
                .and_then(|fleet| fleet.hosts.get(id))
                .map_or(&defaults, |host| &host.resources);
            let metrics = &data.metrics;
            let governor = governor::evaluate(metrics, policy);
            let state = if report.connection == "local" {
                governor::effective_admission(&control::admission_state(), governor).state
            } else {
                governor.state
            };
            writeln!(
                out,
                "\nHost state   {id}   {}   via {}",
                badge(&state.to_string()),
                report.connection
            )?;
            writeln!(
                out,
                "  {}",
                wrap(
                    &terminal(&format!("{}   {} / {}", data.hostname, data.os, data.arch)),
                    2
                )
            )?;
            writeln!(
                out,
                "  RAM {} / {} GiB   Swap {} GiB   Disk free {} GiB",
                gib(metrics.ram_used_bytes),
                gib(metrics.ram_total_bytes),
                gib(metrics.swap_used_bytes),
                gib(metrics.free_disk_bytes)
            )?;
            if let Some(status) = report
                .diagnostic_status
                .filter(|status| *status != "measured")
            {
                writeln!(out, "  Pressure coverage: {status}")?;
            }
            if let Some(tools) = &data.tools {
                for (detected, title) in [
                    (true, "  TOOL            VERSION"),
                    (false, "  Tools not detected"),
                ] {
                    if !tools.values().any(|tool| tool.present == detected) {
                        continue;
                    }
                    writeln!(out, "\n{}", heading(title))?;
                    for (name, tool) in tools.iter().filter(|(_, tool)| tool.present == detected) {
                        let version = tool.version.as_deref().unwrap_or(if tool.present {
                            "present"
                        } else {
                            "missing"
                        });
                        writeln!(out, "  {name:<15} {}", wrap(&terminal(version), 18))?;
                    }
                }
            }
        }
    }
    Ok(exit(reports.iter().any(HostReport::unavailable)))
}

fn run_doctor(doctor: DoctorOptions, out: &mut impl Write) -> Result<ExitCode> {
    render_doctor_checks(doctor, false, out)
}

#[cfg(feature = "ui")]
pub(crate) fn doctor_json(config: Option<&Path>) -> serde_json::Value {
    let mut bytes = Vec::new();
    match render_doctor_checks(
        DoctorOptions {
            options: Options {
                config: config.map(Path::to_path_buf),
                json: true,
            },
            lock: None,
        },
        false,
        &mut bytes,
    )
    .and_then(|_| Ok(serde_json::from_slice::<serde_json::Value>(&bytes)?))
    {
        Ok(report) => report,
        Err(_) => serde_json::json!({
            "host": local_host(None).id,
            "outcome": "fail",
            "checks": [],
            "host_checks": [],
            "status": "unavailable"
        }),
    }
}

fn render_doctor_checks(
    doctor: DoctorOptions,
    diagnostic: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let DoctorOptions { mut options, lock } = doctor;
    let mut checks = Vec::new();
    let selected = if options.config.is_none() && !diagnostic {
        discover_config().and_then(|config| {
            options.config = config;
            load(&options)
        })
    } else {
        load(&options)
    };
    let config_valid = selected.is_ok();
    let fleet = match selected {
        Ok(fleet) => {
            if fleet.is_some() {
                checks.push(Check::pass("fleet_config", "fleet-v2 config is valid"));
            }
            fleet
        }
        Err(error) => {
            let hint = if options.config.is_none() {
                "Use an absolute XDG_CONFIG_HOME and a readable, user-owned fleet.yaml. Rerun `keel doctor`."
            } else {
                "Check fleet.yaml permissions and correct the reported field. Rerun `keel doctor` with the same config."
            };
            checks.push(Check::issue(
                "fleet_config",
                Outcome::Fail,
                format!("{error:#}"),
                hint,
            ));
            if diagnostic {
                return render_doctor(out, options.json, local_host(None).id, &checks, &[]);
            }
            // Never probe peers or check pins from a rejected manifest.
            None
        }
    };
    let host = local_host(fleet.as_ref());
    let defaults = Resources::default();
    let resources = host.model.map_or(&defaults, |host| &host.resources);
    let deadline = diagnostic_deadline();
    checks.extend(doctor::check(
        host.target.until(deadline),
        fleet.as_ref(),
        host.model,
        host.id,
        resources,
    ));
    let mut isolation = Vec::new();
    let reports;
    if !diagnostic {
        let tracing_port = fleet
            .as_ref()
            .and_then(|fleet| fleet.topology.tracing.as_ref())
            .map_or_else(schema::default_tracing_port, |tracing| tracing.port);
        checks.push(doctor::tailnet_listeners(
            Target::local().until(deadline),
            tracing_port,
        ));
        reports = bounded_host_reports_until(
            fleet.as_ref(),
            deadline,
            |_, target| doctor::isolation_posture(target),
            |_| "measured",
        );
        isolation = reports
            .iter()
            .map(|report| {
                let posture = match &report.result {
                    ProbeResult::Available { data } => Some(*data),
                    ProbeResult::Unavailable { .. } => None,
                };
                doctor::isolation_report(&report.id, posture, report.diagnostic_status)
            })
            .collect();
        if let Some(report) = isolation.iter().find(|report| report.host == host.id) {
            checks.push(report.check());
        }
        if isolation
            .iter()
            .any(|report| report.status != Some("measured"))
        {
            checks.push(Check::issue(
                "isolation_coverage",
                Outcome::Warn,
                "Isolation posture is missing for one or more hosts.",
                "Check reachability and rerun doctor.",
            ));
        }
    }
    if let Some(lock) = lock
        && config_valid
    {
        let command = format!(
            "keel component check-pins --lock {}{} --json",
            process::shell_word(&lock.to_string_lossy()),
            options
                .config
                .as_ref()
                .map_or_else(String::new, |config| format!(
                    " --config {}",
                    process::shell_word(&config.to_string_lossy())
                ))
        );
        let check = match component::pins_clean(lock, options.config.clone()) {
            Ok(true) => Check::pass("component_pins", "component pins are valid and aligned"),
            Ok(false) => Check::issue(
                "component_pins",
                Outcome::Fail,
                "component pins have drifted",
                command,
            ),
            Err(error) => Check::issue(
                "component_pins",
                Outcome::Fail,
                format!("{error:#}"),
                command,
            ),
        };
        checks.push(check);
    }
    render_doctor(out, options.json, host.id, &checks, &isolation)
}

fn render_doctor(
    out: &mut impl Write,
    as_json: bool,
    host_id: &str,
    checks: &[Check],
    isolation: &[doctor::IsolationReport<'_>],
) -> Result<ExitCode> {
    let failure = checks.iter().any(|check| check.outcome == Outcome::Fail);
    let outcome = if failure {
        Outcome::Fail
    } else if checks.iter().any(|check| check.outcome == Outcome::Warn) {
        Outcome::Warn
    } else {
        Outcome::Pass
    };
    if as_json {
        keel::json_value(
            out,
            &serde_json::json!({
                "host": host_id, "outcome": outcome, "checks": checks, "host_checks": isolation
            }),
        )?;
    } else {
        let width = checks
            .iter()
            .map(|check| check.id.len())
            .max()
            .unwrap_or(0)
            .max(18);
        let indent = width + 8;
        writeln!(
            out,
            "{}",
            heading(&format!("{:<width$} RESULT DETAIL", "CHECK"))
        )?;
        for check in checks {
            let result = format!("{:<6}", format!("{:?}", check.outcome));
            writeln!(
                out,
                "{:<width$} {} {}",
                check.id,
                badge(&result),
                wrap(&terminal(&check.detail), indent)
            )?;
            if let Some(fix) = &check.fix_hint {
                writeln!(out, "{:indent$}{}", "", hint(fix, indent))?;
            }
        }
        for report in isolation.iter().filter(|report| report.host != host_id) {
            writeln!(
                out,
                "{} isolation_posture {} ({})\n  {}",
                terminal(report.host),
                report.isolation_posture,
                report.status.unwrap_or("unavailable"),
                report.remediation
            )?;
        }
    }
    Ok(exit(failure))
}

fn inspect_reports(fleet: Option<&Fleet>, detailed: bool) -> Vec<HostReport<inspect::Audit>> {
    host_reports(fleet, |host| {
        let markers = host
            .model
            .is_none_or(|host| host.resources.spotlight_exclude_managed_dirs);
        inspect::audit(host.target, markers, detailed)
    })
}

fn diagnostic_inspect_reports(fleet: Option<&Fleet>) -> Vec<HostReport<inspect::Audit>> {
    diagnostic_inspect_until(fleet, diagnostic_deadline())
}

fn diagnostic_inspect_until(
    fleet: Option<&Fleet>,
    deadline: std::time::Instant,
) -> Vec<HostReport<inspect::Audit>> {
    bounded_host_reports_until(
        fleet,
        deadline,
        |host, target| {
            let markers = host
                .model
                .is_none_or(|host| host.resources.spotlight_exclude_managed_dirs);
            inspect::diagnostic_audit(target, markers)
        },
        |audit| {
            if audit.errors.is_empty() {
                "measured"
            } else {
                "partial"
            }
        },
    )
}

fn run_inspect(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let fleet = load(&options)?;
    render_inspect(fleet.as_ref(), options.json, false, out)
}

fn render_inspect(
    fleet: Option<&Fleet>,
    as_json: bool,
    full: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let reports = if full {
        inspect_reports(fleet, true)
    } else {
        diagnostic_inspect_reports(fleet)
    };
    let estimated = reports
        .iter()
        .filter_map(|report| match &report.result {
            ProbeResult::Available { data } => Some(data.estimated_reclaimable_bytes),
            ProbeResult::Unavailable { .. } => None,
        })
        .fold(0, u64::saturating_add);
    if as_json {
        keel::json_value(
            out,
            &serde_json::json!({ "estimated_reclaimable_bytes": estimated, "hosts": reports }),
        )?;
    } else {
        writeln!(out, "Estimated reclaimable: {estimated} bytes")?;
        writeln!(
            out,
            "{:<16} {:<28} {:>13} PATH / DETAIL",
            "HOST", "FINDING", "BYTES"
        )?;
        for report in &reports {
            match &report.result {
                ProbeResult::Available { data } => {
                    if let Some(status) = report
                        .diagnostic_status
                        .filter(|status| *status != "measured")
                    {
                        writeln!(
                            out,
                            "  {} inspection coverage: {status}",
                            terminal(&report.id)
                        )?;
                    }
                    if data.findings.is_empty() && data.errors.is_empty() {
                        writeln!(out, "{:<16} no findings", report.id)?;
                    }
                    for finding in &data.findings {
                        let bytes = finding
                            .estimated_reclaimable_bytes
                            .map_or("—".into(), |bytes| bytes.to_string());
                        writeln!(
                            out,
                            "{:<16} {:<28} {:>13} {}  {}",
                            report.id,
                            finding.kind,
                            bytes,
                            terminal(&finding.path),
                            terminal(&finding.detail)
                        )?;
                    }
                    for error in &data.errors {
                        writeln!(
                            out,
                            "{:<16} inspection incomplete: {}",
                            report.id,
                            terminal(error)
                        )?;
                    }
                }
                ProbeResult::Unavailable { error } => {
                    writeln!(out, "{:<16} {}", report.id, terminal(error))?
                }
            }
        }
    }
    Ok(exit(reports.iter().any(HostReport::unavailable)))
}

fn run_decisions(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    render_decisions(options, false, out)
}

fn render_decisions(
    options: Options,
    operator_evidence: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let fleet = load(&options)?;
    let mut report = decisions::collect(fleet.as_ref());
    if operator_evidence {
        let accounts = accounts::collect(fleet.as_ref());
        let coordinators = coordinators::collect_with_accounts(fleet.as_ref(), &accounts);
        decisions::add_operator_evidence(&mut report, Some(&accounts), Some(&coordinators));
    }
    if options.json {
        json(out, &report)?;
    } else {
        let measured = report
            .pressure_coverage
            .iter()
            .filter(|row| row.status == "measured")
            .count();
        writeln!(
            out,
            "{} decision{} · {} urgent · pressure coverage {measured}/{} complete",
            report.total,
            if report.total == 1 { "" } else { "s" },
            report.urgent,
            report.pressure_coverage.len()
        )?;
        for item in &report.items {
            writeln!(
                out,
                "\n{} {}",
                badge(&format!("[{}]", item.severity)),
                terminal(&item.id)
            )?;
            writeln!(out, "  {}", heading(&wrap(&terminal(&item.title), 2)))?;
            writeln!(out, "  Why   {}", wrap(&terminal(&item.why), 8))?;
            if let Some(command) = &item.command_hint {
                writeln!(out, "  Next  {}", hint(command, 8))?;
            }
        }
        if !report.items.is_empty() {
            writeln!(out)?;
        }
        for row in report
            .pressure_coverage
            .iter()
            .filter(|row| row.status != "measured")
        {
            writeln!(out, "  {}: {}", terminal(&row.host), row.status)?;
        }
        writeln!(
            out,
            "Account evidence: {}. Coordinator evidence: {}.",
            report.account_evidence, report.coordinator_evidence
        )?;
    }
    Ok(exit(
        !operator_evidence
            && !report
                .pressure_coverage
                .iter()
                .any(|row| matches!(row.status, "measured" | "partial")),
    ))
}

fn run_governor(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let fleet = load(&options)?;
    let system = probe::local_snapshot(true);
    let unavailable = probe::Metrics::default();
    let report = local_governor(&system, &unavailable, fleet.as_ref());
    let metrics = report.metrics;
    if options.json {
        json(out, &report)?;
    } else {
        writeln!(out, "{:<23} {:>10}", "METRIC", "GiB")?;
        writeln!(
            out,
            "{:<23} {:>10}",
            "RAM total",
            gib(metrics.ram_total_bytes)
        )?;
        writeln!(
            out,
            "{:<23} {:>10}",
            "RAM used",
            gib(metrics.ram_used_bytes)
        )?;
        writeln!(
            out,
            "{:<23} {:>10}",
            "Swap used",
            gib(metrics.swap_used_bytes)
        )?;
        writeln!(
            out,
            "{:<23} {:>10}",
            "Disk free",
            gib(metrics.free_disk_bytes)
        )?;
        writeln!(
            out,
            "\n{}   idle timeout {} s   background spawns {}",
            badge(&report.state.to_string()),
            report.recommended_worker_idle_timeout_s,
            if report.allow_background_spawns {
                "allowed"
            } else {
                "paused"
            }
        )?;
        for reason in &report.reasons {
            writeln!(out, "- {}", terminal(reason))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn run_housekeep(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let _fleet = load(&options)?;
    let opts = housekeep::Options {
        config: options.config,
        ..housekeep::dry_run_options()
    };
    housekeep::run(opts, out)
}

pub(crate) fn run_proposals_mcp(_options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let evidence = ui::load_method_evidence_default();
    json(out, &evidence)?;
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn load_admission_fleet(explicit_config: Option<&Path>) -> Result<Option<Fleet>> {
    let resolved = match explicit_config {
        Some(path) => {
            let abs = managed_fs::absolute(path).map_err(|_| {
                anyhow::anyhow!(
                    "invalid_fleet_config: configured fleet manifest path is invalid; check --config or run `keel doctor`"
                )
            })?;
            let exists = managed_fs::regular_file(&abs).map_err(|_| {
                anyhow::anyhow!(
                    "invalid_fleet_config: configured fleet manifest is not a readable regular file; check --config or run `keel doctor`"
                )
            })?;
            if exists.is_none() {
                anyhow::bail!(
                    "missing_fleet_config: configured fleet manifest was not found; check --config or run `keel init --write`"
                );
            }
            Some(abs)
        }
        None => discover_config().map_err(|_| {
            anyhow::anyhow!(
                "invalid_fleet_config: default fleet manifest failed ownership or permission checks; run `keel doctor` to diagnose"
            )
        })?,
    };
    match resolved {
        Some(path) => schema::load(&path).map(Some).map_err(|_| {
            anyhow::anyhow!(
                "invalid_fleet_config: fleet manifest could not be parsed or failed schema validation; run `keel doctor` to diagnose"
            )
        }),
        None => Ok(None),
    }
}

pub(crate) fn evaluate_admission_readiness(
    state_dir: &Path,
    explicit_config: Option<&Path>,
    system: &Result<probe::System>,
) -> Result<mcp_write::ReadinessSnapshot> {
    let ctrl = control::read(state_dir)?;
    let fleet = load_admission_fleet(explicit_config)?;
    let fallback = probe::Metrics::default();
    let gov = local_governor(system, &fallback, fleet.as_ref());
    Ok(mcp_write::ReadinessSnapshot {
        governor_state: gov.state.to_string(),
        allow_background_spawns: gov.allow_background_spawns,
        control_paused: ctrl.paused,
        control_block_new: ctrl.block_new,
        control_revoke_l3: ctrl.revoke_l3,
        reasons: gov.reasons,
    })
}

pub(crate) fn read_admission_readiness(
    state_dir: &Path,
    explicit_config: Option<&Path>,
) -> Result<mcp_write::ReadinessSnapshot> {
    let system = probe::local_snapshot(true);
    evaluate_admission_readiness(state_dir, explicit_config, &system)
}

pub(crate) fn experiment_context() -> Result<keel::experiment::runner::ExecutionContext<'static>> {
    experiment_context_for(jobs::state_dir()?, None)
}

pub(crate) fn experiment_context_for(
    state_dir: PathBuf,
    config: Option<PathBuf>,
) -> Result<keel::experiment::runner::ExecutionContext<'static>> {
    let state_for_ready = state_dir.clone();
    Ok(keel::experiment::runner::ExecutionContext {
        state_dir,
        check_readiness: Box::new(move || {
            let snap = read_admission_readiness(&state_for_ready, config.as_deref())?;
            Ok(keel::experiment::runner::ReadinessCheck {
                governor_state: snap.governor_state,
                allow_background_spawns: snap.allow_background_spawns,
                control_paused: snap.control_paused,
                control_block_new: snap.control_block_new,
                reason: snap.reasons.first().cloned(),
            })
        }),
        redact: Box::new(jobs::redact),
    })
}

fn local_governor<'a>(
    system: &'a Result<probe::System>,
    fallback: &'a probe::Metrics,
    fleet: Option<&Fleet>,
) -> governor::Governor<'a> {
    let defaults = Resources::default();
    let resources = local_host(fleet)
        .model
        .map_or(&defaults, |host| &host.resources);
    governor_report(system, fallback, resources)
}

fn governor_report<'a>(
    system: &'a Result<probe::System>,
    fallback: &'a probe::Metrics,
    resources: &Resources,
) -> governor::Governor<'a> {
    let metrics = system.as_ref().map_or(fallback, |system| &system.metrics);
    let mut report = governor::effective_admission(
        &control::admission_state(),
        governor::evaluate(metrics, resources),
    );
    if let Err(error) = system {
        report.reasons.push(format!("host probe failed: {error:#}"));
    }
    report
}

fn run_adapter(command: AdapterCommand, out: &mut impl Write) -> Result<ExitCode> {
    let options = command.options();
    let fleet = schema::load(&options.config)?;
    let (mode, lock) = match &command {
        AdapterCommand::List(_) => (adapters::Mode::List, None),
        AdapterCommand::Check { lock, .. } => (adapters::Mode::Check, lock.as_deref()),
        AdapterCommand::Render(_) => (adapters::Mode::Render, None),
        AdapterCommand::PreviewRoute { branch, port, .. } => {
            let route = adapters::preview_route(&fleet, branch, *port)?;
            if options.json {
                json(out, &route)?;
            } else {
                writeln!(out, "{}", route.command)?;
            }
            return Ok(ExitCode::SUCCESS);
        }
    };
    let mut report = adapters::report(&fleet, &options.config, mode);
    if mode == adapters::Mode::Check
        && let Some(lock_path) = lock
    {
        report.adapter_alignment = component::check_adapter_alignment(&fleet, &report, lock_path)?;
    }
    if options.json {
        json(out, &report)?;
    } else {
        for adapter in &report.adapters {
            writeln!(
                out,
                "{} ({}) [{}] — {}. {}.",
                adapter.slot,
                adapter.choice.unwrap_or("none"),
                adapter.status.label(),
                adapter.detail,
                adapter.safety_invariant,
            )?;
            if mode != adapters::Mode::List && !adapter.descriptor.is_null() {
                writeln!(
                    out,
                    "  {}",
                    terminal(&serde_json::to_string(&adapter.descriptor)?)
                )?;
            }
        }
        for alignment in &report.adapter_alignment {
            writeln!(
                out,
                "pin_alignment {} ({}) [{}] — {}",
                alignment.slot, alignment.choice, alignment.status, alignment.detail,
            )?;
        }
    }
    Ok(exit(
        mode != adapters::Mode::List && report.violates_policy(),
    ))
}

fn exit(failure: bool) -> ExitCode {
    if failure {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[derive(Subcommand, Debug)]
enum WorkersCommand {
    /// Preview or apply bounded lease expiry on this host.
    Reap {
        /// Read host policy from this fleet YAML.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Preview expired leases without reclaiming them.
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
        /// Apply the previewed change.
        #[arg(long)]
        apply: bool,
        /// Set the grace period after lease expiry.
        #[arg(long)]
        grace_secs: Option<u64>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Detect session backends locally or on configured hosts.
    Backends {
        /// Read host policy from this fleet YAML.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Return control or recover an interrupted handback.
    #[command(
        override_usage = "keel workers handback [OPTIONS] --milestone <ID>\n       --worker-id <ID> --reason <REASON>"
    )]
    Handback {
        /// Select the milestone that owns this worker.
        #[arg(long)]
        milestone: String,
        /// Select the worker to hand back.
        #[arg(long)]
        worker_id: String,
        /// Record why control is returning.
        #[arg(long)]
        reason: String,
        /// Describe how to continue the work.
        #[arg(long)]
        continuation: Option<String>,
        /// Recover an interrupted handback.
        #[arg(long)]
        force: bool,
        /// Apply the previewed change.
        #[arg(long)]
        apply: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Serialize)]
struct BackendReport<'a> {
    host: &'a str,
    detected: Option<BackendAvailability>,
    resolved: session_backend::ResolvedBackend,
    idle_detach_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_class: Option<&'static str>,
}

fn detect_backends<'a>(
    id: &'a str,
    target: Target<'_>,
    config: &schema::SessionBackendConfig,
) -> BackendReport<'a> {
    // Allow SSH negotiation and a two-second loopback WebSocket handshake.
    const DETECTION_SECONDS: u64 = 8;
    const SCRIPT: &str = concat!(
        "(\n",
        probe::tool_paths!(),
        r#"
        if [ -n "$1" ] && command -v "$1" >/dev/null 2>&1; then printf '%s\n' herdr; fi
        if command -v tmux >/dev/null 2>&1; then printf '%s\n' tmux; fi
        )
        if [ -z "$2" ]; then
            # A stale socket still passes -S. A nonblocking connect checks
            # the listener without sending input, starting Rex or waiting
            # for a full accept queue. Use the same probe over SSH.
            rex_socket() {
                case "$1" in
                    /*) [ ! -L "$1" ] && [ -S "$1" ] && [ -O "$1" ] || return 1 ;;
                    *) return 1 ;;
                esac
                python3 -IBS -c '
import socket, sys
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
    client.setblocking(False)
    sys.exit(client.connect_ex(sys.argv[1]) != 0)
' "$1" >/dev/null 2>&1
            }
            REX_SERVER=${REX_SERVER:-}
            if { [ -n "${XDG_RUNTIME_DIR:-}" ] && rex_socket "$XDG_RUNTIME_DIR/rex/control.sock"; } ||
               { [ -n "${HOME:-}" ] && rex_socket "$HOME/Library/Application Support/rex/server.sock"; } ||
               { [ "${REX_SERVER#unix://}" != "${REX_SERVER:-}" ] && rex_socket "${REX_SERVER#unix://}"; }; then
                printf '%s\n' rex
            fi
        elif command -v curl >/dev/null 2>&1; then
            status=$(curl -q --globoff --silent --noproxy '*' --http1.1 --max-time 2 \
                --output /dev/null --write-out '%{http_code}' \
                -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
                -H 'Sec-WebSocket-Version: 13' \
                -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
                -H "Sec-WebSocket-Protocol: $3" "$2")
            if [ "$status" = 101 ]; then printf '%s\n' rex; fi
        fi
    "#
    );

    let endpoint = config.rex_url.as_deref().map_or_else(String::new, |url| {
        let url = if let Some(rest) = url.strip_prefix("ws://") {
            format!("http://{rest}")
        } else if let Some(rest) = url.strip_prefix("wss://") {
            format!("https://{rest}")
        } else {
            url.to_owned()
        };
        format!("{}{}", url.trim_end_matches('/'), REX_CONTROL.0)
    });
    let (detected, error_class) = if config.default == session_backend::SessionBackendKind::None {
        (None, None)
    } else {
        match target.shell_status(
            SCRIPT,
            &[
                config.herdr_bin.as_deref().unwrap_or(""),
                &endpoint,
                REX_CONTROL.1,
            ],
            DETECTION_SECONDS,
        ) {
            Ok((status, output)) if status.success() => match String::from_utf8(output) {
                Ok(text) => (
                    Some(BackendAvailability {
                        herdr: text.lines().any(|line| line == "herdr"),
                        rex: text.lines().any(|line| line == "rex"),
                        tmux: text.lines().any(|line| line == "tmux"),
                    }),
                    None,
                ),
                Err(_) => (None, Some("invalid_probe_response")),
            },
            Ok((status, _)) if status.code() == Some(255) && !target.is_local() => {
                (None, Some("host_unreachable"))
            }
            Ok(_) | Err(_) => (None, Some("backend_probe_failed")),
        }
    };
    let resolved = resolve_backend(config.default, &detected.unwrap_or_default());

    BackendReport {
        host: id,
        detected,
        resolved,
        idle_detach_secs: config.idle_detach_secs,
        error_class,
    }
}

fn local_backends(fleet: Option<&Fleet>) -> BackendReport<'_> {
    let host = local_host(fleet);
    let defaults = schema::SessionBackendConfig::default();
    let config = host
        .model
        .and_then(|h| h.session_backend.as_ref())
        .or_else(|| fleet.and_then(|f| f.session_backend.as_ref()))
        .unwrap_or(&defaults);
    detect_backends(host.id, host.target, config)
}

fn worker_backends(
    config_path: Option<&Path>,
    json_output: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let fleet = worker_fleet(config_path)?;
    let reports = if let Some(fleet) = &fleet {
        let defaults = schema::SessionBackendConfig::default();
        fleet
            .hosts
            .iter()
            .map(|(id, host)| {
                let config = host
                    .session_backend
                    .as_ref()
                    .or(fleet.session_backend.as_ref())
                    .unwrap_or(&defaults);
                let target = match &host.connection {
                    Connection::Local {} => Target::local(),
                    Connection::Ssh { identity } => Target::ssh(identity),
                };
                detect_backends(id, target, config)
            })
            .collect::<Vec<_>>()
    } else {
        vec![local_backends(None)]
    };
    if !json_output {
        for report in &reports {
            write!(out, "{}  {:?}", report.host, report.resolved.kind)?;
            if let Some(error_class) = report.error_class {
                write!(out, " ({error_class})")?;
            }
            writeln!(out)?;
        }
    }
    if json_output {
        json(out, &reports)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn print_backends(fleet: Option<&Fleet>, out: &mut impl Write) -> io::Result<()> {
    let backends = local_backends(fleet);
    let detected = backends.detected.unwrap_or_default();
    let names = [
        ("Herdr", detected.herdr),
        ("Rex", detected.rex),
        ("tmux", detected.tmux),
    ]
    .into_iter()
    .filter_map(|(name, present)| present.then_some(name))
    .collect::<Vec<_>>();
    let summary = if backends.error_class.is_some() {
        "probe unavailable".into()
    } else if names.is_empty() {
        "none detected".into()
    } else {
        names.join(", ")
    };
    writeln!(out, "Session backends   {summary}")
}

fn readiness(out: &mut impl Write) -> Result<()> {
    let discovered = discover_for_recovery();
    let fleet = discovered.as_ref().ok().and_then(Option::as_ref);
    let system = probe::local_snapshot(true);
    let fallback = probe::Metrics::default();
    let report = local_governor(&system, &fallback, fleet);
    let host = local_host(fleet);
    writeln!(out, "keel {}", env!("KEEL_BUILD_VERSION"))?;
    writeln!(
        out,
        "Host {}   {}",
        host.id,
        badge(&report.state.to_string())
    )?;
    for reason in &report.reasons {
        writeln!(out, "  {}", terminal(reason))?;
    }
    match control::state() {
        Ok(flags) if flags.blocks_new_dispatch() => {
            writeln!(out, "Dispatch stopped — check keel stop --status")?
        }
        Err(_) => writeln!(out, "Stop flags unavailable — check keel stop --status")?,
        _ => {}
    }
    print_backends(fleet, out)?;
    match fleet.and_then(|f| f.config_path.as_deref()) {
        Some(path) => writeln!(out, "Config   {}", terminal(&path.to_string_lossy()))?,
        None if discovered.is_err() => writeln!(out, "Config   unavailable — run keel doctor")?,
        None => {
            writeln!(out, "Config   none")?;
            writeln!(
                out,
                "  {}",
                hint("keel init --write   Create a laptop config (optional)", 2)
            )?;
        }
    }
    writeln!(out, "\n{}", heading("Next steps"))?;
    if report.state != governor::State::Green {
        writeln!(out, "  keel governor status   Review pressure and capacity")?;
        writeln!(out, "  keel workers           Inspect work before retrying")?;
    }
    writeln!(
        out,
        "  keel status            Inspect this host and its tools"
    )?;
    #[cfg(feature = "ui")]
    writeln!(out, "  keel ui                Open Keel Studio")?;
    writeln!(
        out,
        "  keel run -- ...        Check capacity and run a command"
    )?;
    writeln!(
        out,
        "  keel doctor            Diagnose setup and resource issues"
    )?;
    Ok(())
}

// The first nine display slots are reserved for the short help. Keep the
// underlying command metadata visible for completions and the full catalog.
fn core_command(cmd: &clap::Command) -> bool {
    (1..=9).contains(&cmd.get_display_order())
}

fn help_all(out: &mut impl Write) -> Result<ExitCode> {
    let cli = Cli::command();
    let mut groups = std::collections::BTreeMap::new();
    for command in cli.get_subcommands().filter(|cmd| !cmd.is_hide_set()) {
        let group = match command.get_name() {
            _ if core_command(command) => "Day 0",
            "accounts" | "apply" | "backup" | "component" | "eject" | "export" | "fleet"
            | "host" | "network" | "onboard" | "plan" | "upgrade" => "Fleet management",
            "ci" | "governor" | "inspect" | "patch-loops" | "report" | "security" | "slo"
            | "traces" | "tracing" | "watch" => "Health and diagnostics",
            "benchmark" | "effectiveness" | "experiment" | "proposals" | "rollback" | "replay"
            | "retro" | "backpass" => "Evaluation and proposals",
            "coordinators" | "dispatch" | "factory" | "front-door" | "jobs" | "loop"
            | "pipeline" | "route" | "schedule" | "sessions" | "worktree" => {
                "Workers and automation"
            }
            _ => "Projects and integrations",
        };
        groups.entry(group).or_insert_with(Vec::new).push(command);
    }
    writeln!(out, "Run keel <command> --help for options.")?;
    for (group, mut commands) in groups {
        writeln!(out, "\n{}", heading(group))?;
        commands.sort_by_key(|cmd| (cmd.get_display_order(), cmd.get_name()));
        for cmd in commands {
            let mut description = cmd.get_about().map(ToString::to_string).unwrap_or_default();
            for alias in cmd.get_visible_aliases() {
                description.push_str(&format!(" [alias: {alias}]"));
            }
            writeln!(out, "  {:<14} {}", cmd.get_name(), wrap(&description, 17))?;
            // Older clients enumerate the first column of help-all.
            if cmd.get_name() == "retro" {
                writeln!(out, "  {:<14} Alias for retro", "backpass")?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run(mut command: Command, out: &mut impl Write) -> Result<ExitCode> {
    discover_for_command(&mut command)?;
    match command {
        Command::HelpAll => help_all(out),
        Command::Validate(options) => {
            let fleet = schema::load(&options.config)?;
            let warnings: Vec<_> = fleet
                .schedules
                .iter()
                .filter(|schedule| !schedule.kind.implemented())
                .map(|schedule| {
                    format!(
                        "Schedule {} kind {:?} is unimplemented",
                        schedule.id, schedule.kind
                    )
                })
                .collect();
            if options.json {
                json(out, &serde_json::json!({"valid":true,"warnings":warnings}))?;
            } else {
                writeln!(out, "Configuration is valid")?;
                for warning in warnings {
                    writeln!(out, "Warning: {warning}")?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Run(options) => run::execute(options, out),
        Command::Plan { options, state_dir } => {
            reconcile::run(&options.config, &state_dir, true, options.json, out)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Apply {
            options,
            state_dir,
            apply,
            ..
        } => {
            reconcile::run(&options.config, &state_dir, !apply, options.json, out)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Host { command } => command.run(out),
        Command::Tracing { command } => tracing::run(command, out),
        Command::Security { command } => command.run(out),
        Command::Notify { command } => notify_cli::run(command, out),
        Command::Traces { command } => {
            command.run(out)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Context { command } => command.run(&jobs::state_dir()?, out),
        Command::Projects(options) => {
            projects::run(options, out)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::ContextHub { command } => command.run(&jobs::state_dir()?, out),
        Command::Accounts(options) => {
            let fleet = load(&options)?;
            let report = accounts::collect(fleet.as_ref());
            if options.json {
                json(out, &report)?;
            } else {
                writeln!(
                    out,
                    "{} profile checks; {} sign-ins required",
                    report.summary.total_checks, report.summary.sign_in_required
                )?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Workers {
            command:
                Some(WorkersCommand::Reap {
                    config,
                    grace_secs,
                    apply,
                    json: machine,
                    ..
                }),
            options,
            host,
        } => {
            let fleet = worker_fleet(config.as_deref().or(options.config.as_deref()))?;
            let local = local_host(fleet.as_ref());
            anyhow::ensure!(
                host.as_deref().is_none_or(|id| id == local.id),
                "reap requires the local worker host"
            );
            let report = worker_leases::reap(&jobs::state_dir()?, None, grace_secs, apply)?;
            if machine || options.json || apply {
                json(out, &report)?;
            } else {
                writeln!(
                    out,
                    "{} local worker lease(s) eligible for teardown",
                    report.actions.len()
                )?;
                for action in &report.actions {
                    writeln!(
                        out,
                        "{}  {}  {}",
                        action.task_id,
                        action.reason,
                        report
                            .errors
                            .get(&action.task_id)
                            .map_or("planned", String::as_str)
                    )?;
                }
            }
            Ok(exit(!report.errors.is_empty()))
        }
        Command::Workers {
            command: Some(WorkersCommand::Backends { config, json }),
            options,
            ..
        } => worker_backends(
            config.or(options.config).as_deref(),
            json || options.json,
            out,
        ),
        Command::Workers {
            command:
                Some(WorkersCommand::Handback {
                    milestone,
                    worker_id,
                    reason,
                    continuation,
                    force,
                    apply,
                    json: json_output,
                }),
            ..
        } => {
            let gate = keel::takeover::TakeoverGate::for_milestone(&milestone)?;
            if apply {
                let receipt = gate.handback(&worker_id, &reason, continuation, force)?;
                json(out, &receipt)?;
            } else if json_output {
                json(
                    out,
                    &serde_json::json!({
                        "status": "planned", "milestone": milestone, "worker_id": worker_id,
                        "force": force, "continuation": continuation,
                    }),
                )?;
            } else {
                writeln!(
                    out,
                    "Handback planned for {}. Pass --apply to proceed.",
                    terminal(&worker_id)
                )?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Workers {
            options,
            host,
            command: None,
        } => {
            let fleet = load(&options)?;
            let roster = worker_roster(fleet.as_ref(), host.as_deref())?;
            if options.json {
                json(out, &roster)?;
            } else {
                writeln!(
                    out,
                    "{} workers ({} working, {} idle) across {} hosts probed",
                    roster.total_workers, roster.working, roster.idle, roster.hosts_probed
                )?;
                writeln!(
                    out,
                    "{}",
                    heading(&format!(
                        "{:<12} {:>7}  {:<18} {:<7} {:>11} {:>7} {:>8}",
                        "HOST", "PID", "WORKER", "STATE", "ELAPSED", "CPU %", "MEM MiB"
                    ))
                )?;
                for worker in &roster.workers {
                    let host = if worker.host.len() > 12 {
                        writeln!(out, "{}", wrap(&terminal(&worker.host), 0))?;
                        ""
                    } else {
                        &worker.host
                    };
                    writeln!(
                        out,
                        "{host:<12} {:>7}  {:<18} {:<7} {:>11} {:>7.1} {:>8}",
                        worker.pid,
                        worker.summary,
                        worker.state.as_str(),
                        worker.elapsed,
                        worker.cpu_percent,
                        worker.rss_mb
                    )?;
                    let context = format!(
                        "REPO  {}    BRANCH  {}",
                        worker.worktree.as_deref().unwrap_or("-"),
                        worker.branch.as_deref().unwrap_or("-")
                    );
                    writeln!(out, "  {}", wrap(&terminal(&context), 2))?;
                }
                if !roster.hosts_unavailable.is_empty() {
                    writeln!(
                        out,
                        "Unavailable hosts: {}",
                        roster.hosts_unavailable.join(", ")
                    )?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Fleet { command } => command.run(out),
        Command::Factory { command } => command.run(out),
        Command::Stop(options) => control::run(options, out),
        Command::Slo { command } => command.run(out),
        Command::FrontDoor { command } => command.run(out),
        Command::Coordinators(options) => {
            let fleet = load(&options)?;
            let report = coordinators::collect(fleet.as_ref());
            if options.json {
                json(out, &report)?;
            } else {
                writeln!(
                    out,
                    "{} mates; {} recommendations",
                    report.hosts.len(),
                    report.recommendations.len()
                )?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Decisions(options)
        | Command::Proposals {
            options,
            command: None,
        } => render_decisions(options.options, options.operator_evidence, out),
        Command::Loop { command } => loop_engine::run(command, out),
        Command::Status(options) => run_status(options, out),
        Command::Network(options) => {
            let fleet = load(&options)?;
            let reports = network::collect(fleet.as_ref());
            if options.json {
                keel::json_value(out, &serde_json::json!({"hosts": reports}))?;
            } else {
                for report in &reports {
                    writeln!(
                        out,
                        "{}\t{}",
                        terminal(&report.id),
                        if report.unavailable() {
                            "unavailable"
                        } else {
                            "receipt available (use --json for samples)"
                        }
                    )?;
                }
            }
            Ok(exit(reports.iter().any(|report| report.unavailable())))
        }
        Command::Doctor(options) => run_doctor(options, out),
        Command::Inspect(options) if options.clean => {
            let fleet = load(&options.options)?;
            inspect::clean(fleet.as_ref(), options.apply, options.options.json, out)
        }
        Command::Inspect(options) if options.full => {
            let fleet = load(&options.options)?;
            render_inspect(fleet.as_ref(), options.options.json, true, out)
        }
        Command::Inspect(options) => run_inspect(options.options, out),
        Command::Housekeep(options) => housekeep::run(options, out),
        Command::Schedule(options) => schedule::run(options, out),
        Command::Report(options) => report::run(options, out),
        Command::Export(options) => export::run(options, out),
        Command::Eject(options) => eject::run(options, out),
        Command::Upgrade(options) => upgrade::run(options, out),
        Command::Governor {
            command: GovernorCommand::Status(options),
        } => run_governor(options, out),
        Command::PatchLoops(options) => keel::patch_loop::run(options, out),
        Command::Kb { command } => {
            command.run(out)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Retro(options) => {
            backpass::run(options, out)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Method {
            command: Some(MethodCommand::Sync(options)),
            ..
        } => method_sync::run(options, out),
        Command::Method {
            command: Some(MethodCommand::Telemetry { config, json, .. }),
            ..
        } => {
            let fleet = load_fleet(config.as_deref())?;
            method::run_host_telemetry(fleet.as_ref(), json, out)
        }
        Command::Method { options, .. } => {
            let fleet = load(&options)?;
            let summary = method::discover_method(fleet.as_ref());
            if options.json {
                json(out, &summary)?;
            } else {
                method::print(&summary, out)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Advise(options) => advise::run(
            options.options,
            options.local_only,
            options.operator_evidence,
            out,
        ),
        Command::Hook(options) => hook::run(options, io::stdin().lock(), out),
        Command::Replay { command } => replay::run(command, out),
        Command::Init(options) => init::run(options, out),
        Command::Onboard(options) => onboard::run(options, out),
        Command::Benchmark { command } => {
            let ctx = match &command {
                benchmark::Command::Run { apply: true, .. } => Some(experiment_context()?),
                _ => experiment_context().ok(),
            };
            command.run_with_context(ctx.as_ref(), out)
        }
        Command::Effectiveness { command } => command.run(out),
        Command::Proposals {
            command: Some(command),
            ..
        } => command.run(out),
        Command::Rollback(options) => proposals::Command::Rollback(options).run(out),
        Command::Experiment { command } => {
            let ctx = match &command {
                experiment::Command::Run { apply: true, .. } => Some(experiment_context()?),
                _ => experiment_context().ok(),
            };
            command.run_with_context(ctx.as_ref(), out)
        }
        Command::Catalog { command } => command.run(out),
        Command::Completions { shell } => {
            out.write_all(worktree::completions::render_completions(shell).as_bytes())?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Worktree { command } => command.run(out),
        Command::Mcp(options) => mcp::run(options, io::stdin().lock(), out),
        Command::Sessions { command } => {
            command.run(out)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(feature = "ui")]
        Command::Ui(options) => ui::run(options, out),
        Command::Jobs { command } => command.run(out),
        Command::Dispatch(options) => dispatch_envelope(options, out),
        Command::Pipeline { command } => command.run(out),
        Command::Route(options) => router::run(options, out),
        Command::Ci { command } => command.run(out),
        Command::RunJob { job_id } => jobs::run_job(&job_id),
        Command::ExecWorker { job_id, scope } => jobs::exec_worker(&job_id, scope),
        Command::Component { command } => command.run(out),
        Command::Backup(options) => backup::run(options, out),
        Command::Watch(options) => watch::run(options, out),
        Command::Demo(options) => demo::run(options, out),
        Command::Adapter { command } => run_adapter(command, out),
        Command::Schema { output } => {
            let schema = schema::canonical_schema()?;
            if let Some(path) = output {
                std::fs::write(path, schema)?;
            } else {
                out.write_all(schema.as_bytes())?;
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[derive(clap::Args)]
#[group(id = "task_source", required = true, multiple = false)]
struct TaskSource {
    /// Markdown task with YAML frontmatter.
    path: Option<PathBuf>,
    /// JSON task envelope.
    #[arg(long)]
    envelope: Option<PathBuf>,
}

#[derive(clap::Args)]
struct EnvelopeOptions {
    #[command(flatten)]
    source: TaskSource,
    #[arg(long)]
    config: PathBuf,
    /// Preview admission (the default).
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    /// Record an admitted dispatch in the repository ledger.
    #[arg(long)]
    apply: bool,
    /// Emit JSON (also the default).
    #[arg(long)]
    json: bool,
}

fn dispatch_envelope(options: EnvelopeOptions, out: &mut impl Write) -> Result<ExitCode> {
    let (path, markdown) = match (&options.source.path, &options.source.envelope) {
        (Some(path), None) => (path, true),
        (None, Some(path)) => (path, false),
        _ => anyhow::bail!("provide one task source"),
    };
    let envelope = dispatch::TaskEnvelope::load(path, markdown)?;
    managed_fs::check_directory(&envelope.repo)?;
    let repo = envelope
        .repo
        .canonicalize()
        .context("resolve task repository")?;
    let fleet = schema::load(&options.config)?;
    let mut factories = fleet.factories.iter().filter(|factory| {
        factory.repos.iter().any(|path| {
            factory
                .declared_path(path)
                .canonicalize()
                .is_ok_and(|candidate| candidate == repo)
        })
    });
    let factory = factories.next();
    anyhow::ensure!(
        factory.is_some() || fleet.factories.is_empty(),
        "task repository is outside the configured factories"
    );
    anyhow::ensure!(
        factories.next().is_none(),
        "task repository matches multiple factories"
    );
    let provider = if let Some(name) = envelope.harness.as_deref() {
        match dispatch::resolve_harness(&fleet, name) {
            Ok(harness) => harness.provider,
            Err(reason) => {
                let admission = router::RouteDecision::blocked(reason);
                json(
                    out,
                    &envelope.receipt(&fleet, admission, None, options.apply)?,
                )?;
                return Ok(ExitCode::FAILURE);
            }
        }
    } else {
        None
    };
    let mut request = router::RouteRequest {
        priority: Some(envelope.priority.route_key().into()),
        ci_preempt: false,
        provider,
        workload: factory.map_or("normal", |f| f.workload.as_str()).into(),
        floor: router::DEFAULT_FLOOR,
        allowed_profiles: factory
            .into_iter()
            .flat_map(|f| [&f.coder_profile, &f.reviewer_profile])
            .flatten()
            .cloned()
            .collect(),
        allowed_providers: Vec::new(),
        preferred_profile: None,
        host_affinity: None,
    };
    if let Some(factory) = factory {
        request = request.with_factory(factory);
    }
    let mut checks = accounts::collect(Some(&fleet));
    for check in &mut checks.profiles {
        if check.floor_untrusted {
            check.remaining_percent = None;
        }
    }
    let admission = router::route_with_accounts(&fleet, &request, checks)?;
    let admission = router::check_ci_budget(&fleet, &mut request, admission)?;
    // Check again after the probes, before recording the dispatch.
    if options.apply && dispatch::TaskEnvelope::load(path, markdown)? != envelope {
        return Err(dispatch::EnvelopeError::EnvelopeTampered.into());
    }
    let provider = admission.provider.clone();
    let receipt = envelope.receipt(&fleet, admission, provider.as_deref(), options.apply)?;
    json(out, &receipt)?;
    Ok(if receipt.decision == "admitted" {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[derive(Subcommand)]
enum PipelineCommand {
    /// List the embedded methodologies.
    Presets {
        #[arg(long)]
        json: bool,
    },
    /// Resolve and show the stages for a methodology.
    Inspect {
        mechanism: String,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

impl PipelineCommand {
    fn json_requested(&self) -> bool {
        match self {
            Self::Presets { json } | Self::Inspect { json, .. } => *json,
        }
    }

    fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let presets = pipeline::Mechanism::PRESETS.map(pipeline::Mechanism::name);
        match self {
            Self::Presets { json: true } => json(out, &presets)?,
            Self::Presets { json: false } => {
                for preset in presets {
                    writeln!(out, "{preset}")?;
                }
            }
            Self::Inspect {
                mechanism,
                config,
                json: as_json,
            } => {
                let mechanism = pipeline::Mechanism::PRESETS
                    .into_iter()
                    .chain([pipeline::Mechanism::Custom])
                    .find(|entry| entry.matches(&mechanism))
                    .context("unknown pipeline mechanism")?;
                let fleet = config.as_deref().map(schema::load).transpose()?;
                let pipeline = pipeline::StagePipeline::resolve(
                    mechanism,
                    fleet.as_ref(),
                    Some(&std::env::current_dir()?),
                )?;
                if as_json {
                    json(out, &pipeline)?;
                } else {
                    writeln!(out, "{}", serde_yaml_ng::to_string(&pipeline)?.trim_end())?;
                }
            }
        }
        Ok(ExitCode::SUCCESS)
    }
}

fn main() -> ExitCode {
    // Keep `keel help <command>` available without a tenth entry in the short list.
    let mut parser = Cli::command();
    parser.build();
    let mut parser = parser.mut_subcommands(|cmd| {
        let hide = cmd.is_hide_set() || !core_command(&cmd);
        cmd.hide(hide)
    });
    let cli = match parser
        .try_get_matches_from_mut(std::env::args_os())
        .and_then(|mut matches| Cli::from_arg_matches_mut(&mut matches))
    {
        Ok(cli) => cli,
        Err(error) => {
            // Clap can echo a private path before the comparison or share reader runs.
            // Preserve its normal help, version and unrelated command behavior.
            let mut args = std::env::args_os().skip(1);
            let command = args.next();
            if error.use_stderr()
                && command.as_deref() == Some(std::ffi::OsStr::new("run"))
                && !args.any(|arg| arg == "--")
            {
                let _ = error.print();
                eprintln!("Hint: pass '--' before your command, e.g. keel run -- echo ready");
                return ExitCode::from(2);
            }
            if !error.use_stderr() {
                error.exit();
            }
            let message = match command.as_ref().and_then(|name| name.to_str()) {
                Some("security") => "invalid security arguments. See keel security --help",
                Some("report") if std::env::args_os().any(|arg| arg == "--share") => {
                    "invalid report --share arguments. See keel report --help"
                }
                Some("fleet")
                    if args.next().as_deref() == Some(std::ffi::OsStr::new("compare")) =>
                {
                    "invalid fleet comparison arguments"
                }
                _ => error.exit(),
            };
            let raw: Vec<_> = args.collect();
            let json_error = raw
                .iter()
                .any(|arg| arg == "--json" || arg == "--format=json")
                || raw
                    .windows(2)
                    .any(|pair| pair[0] == "--format" && pair[1] == "json");
            if json_error {
                let _ = json(
                    &mut io::stdout().lock(),
                    &serde_json::json!({"error":message}),
                );
            } else {
                eprintln!("keel: {message}");
            }
            return ExitCode::from(2);
        }
    };
    let Some(command) = cli.command else {
        return match readiness(&mut io::stdout().lock()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("keel: {}", terminal(&format!("{error:#}")));
                ExitCode::FAILURE
            }
        };
    };
    let json_requested = match &command {
        Command::HelpAll => false,
        Command::Validate(options) => options.json,
        Command::Run(options) => options.json,
        Command::Plan { options, .. } | Command::Apply { options, .. } => options.json,
        Command::Host { command } => command.json_requested(),
        Command::Tracing { command } => command.json_requested(),
        Command::Security { command } => command.json_requested(),
        Command::Notify { command } => command.json_requested(),
        Command::Traces { command } => command.json_requested(),
        Command::Context { command } => command.json_requested(),
        Command::Projects(options) => options.json_requested(),
        Command::ContextHub { command } => command.json_requested(),
        Command::Loop { command } => command.json_requested(),
        Command::Workers {
            command: Some(WorkersCommand::Reap { json, apply, .. }),
            options,
            ..
        } => *json || *apply || options.json,
        Command::Workers {
            command:
                Some(WorkersCommand::Backends { json, .. } | WorkersCommand::Handback { json, .. }),
            options,
            ..
        } => *json || options.json,
        Command::Workers { options, .. }
        | Command::Accounts(options)
        | Command::Coordinators(options) => options.json,
        Command::Decisions(options) => options.options.json,
        Command::Fleet { command } => command.json_requested(),
        Command::Factory { command } => command.json_requested(),
        Command::Stop(options) => options.json,
        Command::Slo { command } => command.json_requested(),
        Command::FrontDoor { command } => command.json_requested(),
        Command::Doctor(options) => options.options.json,
        Command::Status(options)
        | Command::Network(options)
        | Command::Governor {
            command: GovernorCommand::Status(options),
        } => options.json,
        Command::Method { options, command } => match command {
            Some(MethodCommand::Sync(sync)) => sync.json,
            Some(MethodCommand::Telemetry { json, .. }) => *json,
            None => options.json,
        },
        Command::Adapter { command } => command.options().json,
        #[cfg(feature = "ui")]
        Command::Ui(options) => options.once_json,
        Command::Jobs { command } => command.json_requested(),
        Command::Dispatch(_) => true,
        Command::RunJob { .. } | Command::ExecWorker { .. } => false,
        Command::Pipeline { command } => command.json_requested(),
        Command::Route(options) => options.json,
        Command::Ci { command } => command.json_requested(),
        Command::Component { command } => command.json_requested(),
        Command::Backup(options) => options.json_requested(),
        Command::Watch(options) => options.json,
        Command::Demo(options) => options.json,
        Command::Upgrade(options) => options.json,
        Command::Kb { command } => command.json_requested(),
        Command::Sessions { command } => command.json_requested(),
        Command::Retro(options) => options.json_requested(),
        Command::PatchLoops(options) => options.json_requested(),
        Command::Advise(options) => options.options.json,
        Command::Inspect(options) => options.options.json,
        Command::Housekeep(options) => options.json,
        Command::Schedule(options) => options.json,
        Command::Report(options) => options.json_requested(),
        Command::Export(options) => options.json,
        Command::Eject(options) => options.json,
        Command::Replay {
            command: replay::Replay::Hooks(options),
        } => options.json,
        Command::Init(options) => options.json,
        Command::Onboard(options) => options.json || options.init_json(),
        Command::Worktree { command } => command.json_requested(),
        Command::Benchmark { command } => command.json_requested(),
        Command::Effectiveness { command } => command.json_requested(),
        Command::Proposals {
            command: Some(command),
            ..
        } => command.json_requested(),
        Command::Proposals {
            command: None,
            options,
        } => options.options.json,
        Command::Rollback(options) => options.json_requested(),
        Command::Experiment { command } => command.json_requested(),
        Command::Catalog { command } => command.json_requested(),
        Command::Completions { .. }
        | Command::Hook(_)
        | Command::Mcp(_)
        | Command::Schema { .. } => false,
    };
    let mut out = io::stdout().lock();
    match run(command, &mut out) {
        Ok(code) => code,
        Err(error) => {
            if json_requested {
                let _ = json(
                    &mut out,
                    &match error.downcast_ref::<dispatch::EnvelopeError>() {
                        Some(dispatch::EnvelopeError::EnvelopeTampered) => serde_json::json!({
                            "error": error.to_string(),
                            "code": "EnvelopeTampered",
                        }),
                        _ => serde_json::json!({ "error": format!("{error:#}") }),
                    },
                );
            } else {
                eprintln!("keel: {}", terminal(&format!("{error:#}")));
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod lane_c_tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::fs;

    fn sample_system(ram_pct: u64) -> Result<probe::System> {
        let total = 16 * schema::GIB;
        Ok(probe::System {
            hostname: "fixture".into(),
            os: "Linux".into(),
            arch: "x86_64".into(),
            metrics: probe::Metrics {
                ram_total_bytes: Some(total),
                ram_used_bytes: Some(total * ram_pct / 100),
                swap_used_bytes: Some(0),
                free_disk_bytes: Some(40 * schema::GIB),
                load_1m: Some(0.1),
                cpu_cores: Some(8),
                active_workers: Some(0),
                active_memory_pressure: Some(false),
                swap_attribution: None,
                ..probe::Metrics::default()
            },
            tools: None,
            extra_tools: None,
            tailscale: None,
        })
    }

    fn fleet_yaml(max_ram: u8, red_ram: u8) -> String {
        format!(
            "schema_version: '2'\nrung: 1\nhosts:\n  local:\n    profile: laptop\n    connection: {{kind: local}}\n    resources:\n      max_ram_used_percent: {max_ram}\n      red_ram_used_percent: {red_ram}\n"
        )
    }

    fn new_state_dir(tag: &str) -> Result<PathBuf> {
        let dir = managed_fs::absolute(&std::env::temp_dir().join(format!(
            "keel-r01-{tag}-{}-{}",
            std::process::id(),
            jobs::new_id()?
        )))?;
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn r01_admission_config_matrix_and_fail_closed_refusals() -> Result<()> {
        let state = new_state_dir("matrix")?;
        let strict_cfg = state.join("strict-fleet.yaml");
        let permissive_cfg = state.join("permissive-fleet.yaml");
        let corrupt_cfg = state.join("corrupt-fleet.yaml");
        let missing_cfg = state.join("does-not-exist.yaml");
        fs::write(&strict_cfg, fleet_yaml(40, 45))?;
        fs::write(&permissive_cfg, fleet_yaml(92, 98))?;
        fs::write(&corrupt_cfg, "schema_version: [not-valid-yaml")?;

        // 1. Explicit strict config vs permissive default (50% RAM).
        let sys_50 = sample_system(50);
        let fallback = probe::Metrics::default();
        let default_50 = local_governor(&sys_50, &fallback, None);
        assert_eq!(default_50.state, governor::State::Green);
        assert!(default_50.allow_background_spawns);
        let strict_50 = evaluate_admission_readiness(&state, Some(&strict_cfg), &sys_50)?;
        assert_eq!(strict_50.governor_state, "RED");
        assert!(!strict_50.allow_background_spawns);

        // 2. Explicit permissive config vs strict default (88% RAM, inverted policy).
        let sys_88 = sample_system(88);
        let default_88 = local_governor(&sys_88, &fallback, None);
        assert_eq!(default_88.state, governor::State::Yellow);
        assert!(!default_88.allow_background_spawns);
        let perm_88 = evaluate_admission_readiness(&state, Some(&permissive_cfg), &sys_88)?;
        assert_eq!(perm_88.governor_state, "GREEN");
        assert!(perm_88.allow_background_spawns);

        // Verify MCP write gate honors the strict snapshot without launching.
        let calls = Cell::new(0usize);
        let snap = RefCell::new(perm_88);
        let ctx = mcp_write::WriteContext {
            state_dir: state.clone(),
            read_readiness: Box::new(|| Ok(snap.borrow().clone())),
            list_actions: Box::new(|| Ok(serde_json::json!([]))),
            plan_action: Box::new(|_, _| {
                Ok(serde_json::json!({
                    "plan_id": "plan-r01",
                    "confirm_label": "Run",
                    "expires_utc": "2099-01-01T00:00:00Z",
                    "preview": {}
                }))
            }),
            confirm_action: Box::new(|_| {
                calls.set(calls.get() + 1);
                Ok(serde_json::json!({"ok": true}))
            }),
            redact: Box::new(|s| s.to_owned()),
        };
        let planned = mcp_write::dispatch(
            &ctx,
            "keel_action_plan",
            &serde_json::json!({"action_id": "fleet.sync"}),
        )?;
        *snap.borrow_mut() = strict_50;
        let err = mcp_write::dispatch(
            &ctx,
            "keel_action_apply",
            &serde_json::json!({
                "plan_id": planned["plan_id"],
                "apply": true,
                "confirm_digest": planned["digest"]
            }),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "readiness_blocked");
        assert_eq!(calls.get(), 0);

        // 3 & 4 & 6. Missing and corrupted explicit config fail closed without leaking paths.
        let state_str = state.to_string_lossy().into_owned();
        for (path, expected_code, filename) in [
            (&missing_cfg, "missing_fleet_config", "does-not-exist.yaml"),
            (&corrupt_cfg, "invalid_fleet_config", "corrupt-fleet.yaml"),
        ] {
            let err = evaluate_admission_readiness(&state, Some(path), &sys_50)
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected_code), "{err}");
            assert!(!err.contains(&state_str), "leaked dir path: {err}");
            assert!(!err.contains(filename), "leaked filename: {err}");
            assert!(
                err.contains("--config") || err.contains("keel doctor"),
                "error not actionable: {err}"
            );
        }

        // 5. Pause or policy change after preview is re-evaluated at execution.
        let live_cfg = state.join("live-fleet.yaml");
        fs::write(&live_cfg, fleet_yaml(92, 98))?;
        assert!(
            evaluate_admission_readiness(&state, Some(&live_cfg), &sys_88)?.allow_background_spawns
        );

        fs::write(
            state.join("control.json"),
            br#"{"paused":true,"block_new":false,"revoke_l3":false}"#,
        )?;
        let paused = evaluate_admission_readiness(&state, Some(&live_cfg), &sys_88)?;
        assert!(paused.control_paused);

        fs::write(
            state.join("control.json"),
            br#"{"paused":false,"block_new":false,"revoke_l3":false}"#,
        )?;
        fs::write(&live_cfg, fleet_yaml(40, 45))?;
        let tightened = evaluate_admission_readiness(&state, Some(&live_cfg), &sys_88)?;
        assert_eq!(tightened.governor_state, "RED");
        assert!(!tightened.allow_background_spawns);

        fs::write(&live_cfg, "not: [valid")?;
        let broken = evaluate_admission_readiness(&state, Some(&live_cfg), &sys_88).unwrap_err();
        assert!(broken.to_string().contains("invalid_fleet_config"));
        assert!(!broken.to_string().contains(&state_str));

        fs::remove_dir_all(state)?;
        Ok(())
    }

    #[test]
    fn k10_documented_cli_commands_parse_cleanly() {
        let valid: &[&[&str]] = &[
            &["keel", "ui"],
            &["keel", "ui", "--demo"],
            &["keel", "ui", "--demo", "--once-json"],
            &["keel", "ui", "--read-only"],
            &["keel", "init"],
            &["keel", "init", "--write"],
            &[
                "keel",
                "init",
                "--profile",
                "laptop",
                "--output",
                "fleet.yaml",
                "--apply",
            ],
            &["keel", "init", "--json"],
            &["keel", "doctor"],
            &["keel", "status"],
            &["keel", "governor", "status"],
            &["keel", "host", "discover"],
            &["keel", "host", "add", "target", "--apply"],
            &[
                "keel",
                "fleet",
                "sync",
                "--include-profiles",
                "--dry-run",
                "--json",
            ],
            &["keel", "tracing", "backends"],
            &[
                "keel",
                "tracing",
                "bootstrap",
                "--backend",
                "local",
                "--host",
                "local",
                "--config",
                "fleet.yaml",
                "--dry-run",
            ],
            &["keel", "retro", "eval", "--json"],
            &["keel", "retro", "ratchet", "--json"],
            &["keel", "retro", "hygiene", "--config", "fleet.yaml"],
            &["keel", "security", "scan", "--json"],
            &["keel", "security", "sensors"],
            &[
                "keel",
                "security",
                "bootstrap",
                "--sensor",
                "osquery",
                "--dry-run",
            ],
            &["keel", "security", "watchdog", "--enable", "--dry-run"],
            &["keel", "housekeep", "--dry-run"],
            &["keel", "cleanup", "--dry-run"],
            &["keel", "network", "--json"],
            &["keel", "mcp"],
        ];
        for argv in valid {
            assert!(
                Cli::try_parse_from(*argv).is_ok(),
                "documented command failed to parse: {argv:?}"
            );
        }

        // Stale or invalid flag combinations must be rejected.
        for invalid in [
            &["keel", "init", "--non-interactive"][..],
            &["keel", "init", "--apply"][..],
        ] {
            assert!(
                Cli::try_parse_from(invalid).is_err(),
                "invalid command unexpectedly parsed: {invalid:?}"
            );
        }
    }
}
