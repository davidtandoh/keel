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
mod init;
mod inspect;
mod jobs;
mod kb;
mod loop_engine;
#[cfg(not(test))]
mod loop_runner;

mod mcp;
mod method;
mod method_sync;
mod network;
mod onboard;
mod ops_files;
mod probe;
mod process;
mod projects;
#[cfg(test)]
mod public_tree;
mod quota;
mod ratchet;
mod reconcile;
mod replay;
mod report;
mod router;
mod schedule;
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
mod worktree;

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use serde::Serialize;

use crate::doctor::{Check, Outcome};
use crate::process::Target;
use keel::schema::{self, Connection, Fleet, Host, Resources};
use keel::{benchmark, experiment, json, local_file, proposals, workers};
use keel::{dispatch, input, managed_fs, pipeline, session_backend};

#[derive(Parser)]
#[command(
    version,
    about = "Stop your agent fleet from overloading your machines",
    after_help = "Start here:\n  keel init             Preview or write fleet.yaml for this machine\n  keel governor status  Check machine readiness (green / yellow / red)\n  keel ui               Open Keel Studio in your browser\n  keel workers          See live coding workers\n  keel doctor           Run prerequisites and pressure checks\n  keel cleanup          Preview bounded disk and worktree cleanup (alias: housekeep)\n  keel proposals        Review pending proposals\n  keel mcp              Start read-only MCP diagnostics server"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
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
    #[command(display_order = 50)]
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
    /// Explore MLflow trace stories.
    #[command(display_order = 50)]
    Traces {
        #[command(subcommand)]
        command: traces::Command,
    },
    /// Check repository decision records without reading external indexes.
    #[command(display_order = 50)]
    Context {
        #[command(subcommand)]
        command: projects::ContextCommand,
    },
    /// Audit repositories in the local workshop.
    #[command(display_order = 50)]
    Projects(projects::Options),
    /// Inspect scoped project factories.
    #[command(display_order = 50)]
    Factory {
        #[command(subcommand)]
        command: factory::Command,
    },
    /// Read or change emergency stop flags.
    #[command(display_order = 50)]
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
    /// Show live coding workers on this host or across the configured fleet.
    #[command(display_order = 4)]
    Workers {
        #[command(flatten)]
        options: Options,
        /// Probe only this fleet host ID (local when no config is supplied).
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
    /// Inspect coordinator and mate hygiene.
    #[command(display_order = 50)]
    Coordinators(Options),
    /// Show all open operator decisions.
    #[command(display_order = 7)]
    Decisions(DecisionOptions),
    /// Reconcile a durable milestone loop.
    #[command(display_order = 50)]
    Loop {
        #[command(subcommand)]
        command: loop_engine::LoopCommand,
    },
    /// Show hardware and tools on this host and configured SSH hosts.
    #[command(display_order = 50)]
    Status(Options),
    /// Read saved network connectivity samples on declared hosts.
    #[command(display_order = 50)]
    Network(Options),
    /// Check local prerequisites, resource pressure and config validity.
    #[command(display_order = 5)]
    Doctor(DoctorOptions),
    /// Audit local and configured SSH hosts for hygiene findings.
    #[command(display_order = 50)]
    Inspect(InspectOptions),
    /// Inspect or safely reclaim bounded host housekeeping candidates.
    #[command(display_order = 6, visible_alias = "cleanup")]
    Housekeep(housekeep::Options),
    /// List, render or calculate the next local execution of fleet schedules.
    #[command(display_order = 50)]
    Schedule(schedule::Options),
    /// Summarize recorded delivery, hygiene and maintenance outcomes.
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
    #[command(display_order = 2)]
    Governor {
        #[command(subcommand)]
        command: GovernorCommand,
    },
    /// Search, propose, approve, and curate repository knowledge.
    #[command(display_order = 50)]
    Kb {
        #[command(subcommand)]
        command: kb::Command,
    },
    /// Analyze offline receipts for skill decay and knowledge candidates.
    #[command(display_order = 50, visible_alias = "skill-review")]
    Backpass(backpass::Options),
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
    /// Plan a model comparison or score supplied attempts offline.
    #[command(display_order = 50)]
    Benchmark {
        #[command(subcommand)]
        command: benchmark::Command,
    },
    /// Review cost-bounded benchmark changes for an isolated local config.
    #[command(display_order = 8)]
    Proposals {
        #[command(subcommand)]
        command: proposals::Command,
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
    /// Serve read-only diagnostics over MCP on stdin and stdout.
    #[command(display_order = 9)]
    Mcp(mcp::Options),
    /// Search local harness session transcripts.
    #[command(display_order = 50)]
    Sessions {
        #[command(subcommand)]
        command: sessions::Command,
    },
    /// Serve Keel Studio locally (read-only by default).
    #[cfg(feature = "ui")]
    #[command(display_order = 3)]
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
    #[command(display_order = 10)]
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
        #[arg(long, required = true)]
        local: bool,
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
    /// Collect live account and coordinator evidence for the operator queue.
    #[arg(long)]
    operator_evidence: bool,
}

#[derive(Args)]
struct DoctorOptions {
    #[command(flatten)]
    options: Options,
    /// Also validate component pins and compare configured hosts.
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

fn load(options: &Options) -> Result<Option<Fleet>> {
    load_fleet(options.config.as_deref())
}

fn load_fleet(path: Option<&std::path::Path>) -> Result<Option<Fleet>> {
    path.map(schema::load).transpose()
}

fn worker_roster(fleet: Option<&Fleet>, host: Option<&str>) -> Result<workers::Roster> {
    workers::collect(fleet, host, |connection| {
        let target = match connection {
            Connection::Local {} => Target::local(),
            Connection::Ssh { identity } => Target::ssh(identity),
        };
        target.shell(
            workers::PROBE_SHELL,
            workers::PROBE_ARGS,
            workers::PROBE_SECONDS,
        )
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
                        .and_then(|model| model.firstmate_checkout.as_deref()),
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
                .and_then(|model| model.firstmate_checkout.as_deref()),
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
                .and_then(|model| model.firstmate_checkout.as_deref()),
            extra_tools,
        )
    })
}

fn run_status(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let fleet = load(&options)?;
    let reports = diagnostic_reports(fleet.as_ref(), true);
    if options.json {
        json(out, &serde_json::json!({ "hosts": reports }))?;
    } else {
        writeln!(
            out,
            "{:<16} {:<5} {:<22} {:<15} {:>17} {:>10} {:>10}",
            "HOST", "VIA", "HOSTNAME", "OS / ARCH", "RAM USED / GiB", "SWAP GiB", "FREE GiB"
        )?;
        for report in &reports {
            match &report.result {
                ProbeResult::Available { data } => {
                    let metrics = &data.metrics;
                    writeln!(
                        out,
                        "{:<16} {:<5} {:<22} {:<15} {:>17} {:>10} {:>10}",
                        report.id,
                        report.connection,
                        terminal(&data.hostname),
                        terminal(&format!("{} / {}", data.os, data.arch)),
                        format!(
                            "{} / {}",
                            gib(metrics.ram_used_bytes),
                            gib(metrics.ram_total_bytes)
                        ),
                        gib(metrics.swap_used_bytes),
                        gib(metrics.free_disk_bytes),
                    )?;
                    if let Some(status) = report
                        .diagnostic_status
                        .filter(|status| *status != "measured")
                    {
                        writeln!(out, "  Pressure coverage: {status}")?;
                    }
                }
                ProbeResult::Unavailable { error } => writeln!(
                    out,
                    "{:<16} {:<5} {}",
                    report.id,
                    report.connection,
                    terminal(error)
                )?,
            }
        }
        writeln!(out, "\n{:<16} {:<15} VERSION", "HOST", "TOOL")?;
        for report in &reports {
            if let ProbeResult::Available { data } = &report.result
                && let Some(tools) = &data.tools
            {
                for (name, tool) in tools {
                    let version = tool.version.as_deref().unwrap_or(if tool.present {
                        "unavailable"
                    } else {
                        "missing"
                    });
                    writeln!(out, "{:<16} {:<15} {}", report.id, name, terminal(version))?;
                }
            }
        }
    }
    Ok(exit(reports.iter().any(HostReport::unavailable)))
}

fn run_doctor(doctor: DoctorOptions, out: &mut impl Write) -> Result<ExitCode> {
    render_doctor_checks(doctor, false, out)
}

fn render_doctor_checks(
    doctor: DoctorOptions,
    diagnostic: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let DoctorOptions { options, lock } = doctor;
    let mut checks = Vec::new();
    let fleet = match load(&options) {
        Ok(fleet) => {
            if fleet.is_some() {
                checks.push(Check::pass("fleet_config", "fleet-v2 config is valid"));
            }
            fleet
        }
        Err(error) => {
            checks.push(Check::issue("fleet_config", Outcome::Fail, format!("{error:#}"), "Correct the reported field in fleet.yaml and rerun `keel doctor --config fleet.yaml`."));
            // A rejected manifest is not a request to probe the default host.
            return render_doctor(out, options.json, local_host(None).id, &checks, &[]);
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
    if let Some(lock) = lock {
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
        json(
            out,
            &serde_json::json!({
                "host": host_id, "outcome": outcome, "checks": checks, "host_checks": isolation
            }),
        )?;
    } else {
        writeln!(out, "{:<16} {:<6} DETAIL", "CHECK", "RESULT")?;
        for check in checks {
            writeln!(
                out,
                "{:<16} {:<6?} {}",
                check.id,
                check.outcome,
                terminal(&check.detail)
            )?;
            if let Some(hint) = &check.fix_hint {
                writeln!(out, "                        {}", terminal(hint))?;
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
        json(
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
            "{} decisions; {} urgent; pressure coverage {measured}/{} complete",
            report.total,
            report.urgent,
            report.pressure_coverage.len()
        )?;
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
    let host = local_host(fleet.as_ref());
    let defaults = Resources::default();
    let resources = host.model.map_or(&defaults, |host| &host.resources);
    let system = probe::system(host.target, false);
    let unavailable = probe::Metrics::default();
    let metrics = system
        .as_ref()
        .map_or(&unavailable, |system| &system.metrics);
    let report = governor_report(&system, &unavailable, resources);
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
            format!("{:?}", report.state).to_uppercase(),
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
        host: None,
        all_hosts: false,
        dry_run: true,
        apply: false,
        tier: housekeep::Tier::Observe,
        json: true,
        root: None,
        state_dir: None,
        max_entries: 4096,
        deadline_ms: 2000,
        max_depth: 6,
    };
    housekeep::run(opts, out)
}

pub(crate) fn run_workers_mcp(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let fleet = load(&options)?;
    let roster = worker_roster(fleet.as_ref(), None)?;
    json(out, &roster)?;
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn run_proposals_mcp(_options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let evidence = ui::load_method_evidence_default();
    json(out, &evidence)?;
    Ok(ExitCode::SUCCESS)
}

fn governor_report<'a>(
    system: &'a Result<probe::System>,
    fallback: &'a probe::Metrics,
    resources: &Resources,
) -> governor::Governor<'a> {
    let metrics = system.as_ref().map_or(fallback, |system| &system.metrics);
    let mut report = governor::evaluate(metrics, resources);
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
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
        #[arg(long)]
        apply: bool,
        /// Override the grace interval after lease expiry for this pass.
        #[arg(long)]
        grace_secs: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    /// Detect session backends on configured hosts without changing them.
    Backends {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// End a worker takeover or recover an interrupted takeover ledger write.
    Handback {
        #[arg(long)]
        milestone: String,
        #[arg(long)]
        worker_id: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        continuation: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        json: bool,
    },
}

fn worker_backends(
    config_path: &Path,
    json_output: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    use session_backend::{BackendAvailability, REX_CONTROL, resolve_backend};

    // Allow SSH negotiation and a two-second loopback WebSocket handshake.
    const DETECTION_SECONDS: u64 = 8;
    const SCRIPT: &str = r#"
        if [ -n "$1" ] && command -v "$1" >/dev/null 2>&1; then printf '%s\n' herdr; fi
        if command -v tmux >/dev/null 2>&1; then printf '%s\n' tmux; fi
        if [ -n "$2" ] && command -v curl >/dev/null 2>&1; then
            status=$(curl -q --silent --noproxy '*' --http1.1 --max-time 2 \
                --output /dev/null --write-out '%{http_code}' \
                -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
                -H 'Sec-WebSocket-Version: 13' \
                -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
                -H "Sec-WebSocket-Protocol: $3" "$2")
            if [ "$status" = 101 ]; then printf '%s\n' rex; fi
        fi
    "#;

    #[derive(Serialize)]
    struct BackendReport<'a> {
        host: &'a str,
        detected: Option<BackendAvailability>,
        resolved: session_backend::ResolvedBackend,
        idle_detach_secs: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_class: Option<&'static str>,
    }

    let fleet = schema::load(config_path)?;
    let defaults = schema::SessionBackendConfig::default();
    let mut reports = Vec::new();
    for (id, host) in &fleet.hosts {
        let config = host
            .session_backend
            .as_ref()
            .or(fleet.session_backend.as_ref())
            .unwrap_or(&defaults);
        let target = match &host.connection {
            Connection::Local {} => process::Target::local(),
            Connection::Ssh { identity } => process::Target::ssh(identity),
        };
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
        let (detected, error_class) = if config.default == session_backend::SessionBackendKind::None
        {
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
                Ok((status, _))
                    if status.code() == Some(255)
                        && matches!(host.connection, Connection::Ssh { .. }) =>
                {
                    (None, Some("host_unreachable"))
                }
                Ok(_) | Err(_) => (None, Some("backend_probe_failed")),
            }
        };
        let resolved = resolve_backend(config.default, &detected.unwrap_or_default());
        if !json_output {
            write!(out, "{id}  {:?}", resolved.kind)?;
            if let Some(error_class) = error_class {
                write!(out, " ({error_class})")?;
            }
            writeln!(out)?;
        }
        reports.push(BackendReport {
            host: id,
            detected,
            resolved,
            idle_detach_secs: config.idle_detach_secs,
            error_class,
        });
    }
    if json_output {
        json(out, &reports)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn run(cli: Cli, out: &mut impl Write) -> Result<ExitCode> {
    match cli.command {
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
        Command::Traces { command } => {
            command.run(out)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Context { command } => command.run(out),
        Command::Projects(options) => {
            projects::run(options, out)?;
            Ok(ExitCode::SUCCESS)
        }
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
            let fleet = load_fleet(config.as_deref().or(options.config.as_deref()))?;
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
            ..
        } => worker_backends(&config, json, out),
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
                for worker in &roster.workers {
                    writeln!(
                        out,
                        "{}  {}  {}  {}  {}  {:.1}% CPU  {} MiB  {}  {}",
                        worker.host,
                        worker.pid,
                        worker.summary,
                        worker.state.as_str(),
                        worker.elapsed,
                        worker.cpu_percent,
                        worker.rss_mb,
                        worker.worktree.as_deref().unwrap_or("-"),
                        worker.branch.as_deref().unwrap_or("-"),
                    )?;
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
        Command::Decisions(options) => {
            render_decisions(options.options, options.operator_evidence, out)
        }
        Command::Loop { command } => loop_engine::run(command, out),
        Command::Status(options) => run_status(options, out),
        Command::Network(options) => {
            let fleet = load(&options)?;
            let reports = network::collect(fleet.as_ref());
            if options.json {
                json(out, &serde_json::json!({"hosts": reports}))?;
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
        Command::Kb { command } => {
            command.run(out)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Backpass(options) => {
            backpass::run(options, out)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Method {
            command: Some(MethodCommand::Sync(options)),
            ..
        } => method_sync::run(options, out),
        Command::Method {
            command: Some(MethodCommand::Telemetry { json, .. }),
            ..
        } => method::run_local_telemetry(json, out),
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
        Command::Benchmark { command } => command.run(out),
        Command::Proposals { command } => command.run(out),
        Command::Rollback(options) => proposals::Command::Rollback(options).run(out),
        Command::Experiment { command } => command.run(out),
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
                    .find(|entry| entry.name() == mechanism)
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
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            // Clap can echo a private path before the comparison reader runs.
            // Preserve its normal help, version and unrelated command behavior.
            let mut args = std::env::args_os().skip(1);
            if !error.use_stderr()
                || args.next().as_deref() != Some(std::ffi::OsStr::new("fleet"))
                || args.next().as_deref() != Some(std::ffi::OsStr::new("compare"))
            {
                error.exit();
            }
            let message = "invalid fleet comparison arguments";
            if args.any(|arg| arg == "--json") {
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
    let json_requested = match &cli.command {
        Command::Plan { options, .. } | Command::Apply { options, .. } => options.json,
        Command::Host { command } => command.json_requested(),
        Command::Tracing { command } => command.json_requested(),
        Command::Traces { command } => command.json_requested(),
        Command::Context {
            command: projects::ContextCommand::Audit { json, .. },
        } => *json,
        Command::Projects(options) => options.json_requested(),
        Command::Loop { command } => command.json_requested(),
        Command::Workers {
            command: Some(WorkersCommand::Reap { json, apply, .. }),
            options,
            ..
        } => *json || *apply || options.json,
        Command::Workers {
            command:
                Some(WorkersCommand::Backends { json, .. } | WorkersCommand::Handback { json, .. }),
            ..
        } => *json,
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
        Command::Backpass(options) => options.json_requested(),
        Command::Advise(options) => options.options.json,
        Command::Inspect(options) => options.options.json,
        Command::Housekeep(options) => options.json,
        Command::Schedule(options) => options.json,
        Command::Report(options) => options.json,
        Command::Export(options) => options.json,
        Command::Eject(options) => options.json,
        Command::Replay {
            command: replay::Replay::Hooks(options),
        } => options.json,
        Command::Init(options) => options.json,
        Command::Onboard(options) => options.json || options.init_json(),
        Command::Worktree { command } => command.json_requested(),
        Command::Benchmark { command } => command.json_requested(),
        Command::Proposals { command } => command.json_requested(),
        Command::Rollback(options) => options.json_requested(),
        Command::Experiment { command } => command.json_requested(),
        Command::Catalog { command } => command.json_requested(),
        Command::Completions { .. }
        | Command::Hook(_)
        | Command::Mcp(_)
        | Command::Schema { .. } => false,
    };
    let mut out = io::stdout().lock();
    match run(cli, &mut out) {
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
