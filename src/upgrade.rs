//! Ordered, SHA-pinned component upgrades driven by descriptors in the
//! component lock. Keel owns ordering, consent and SHA checks. Each host's
//! existing owner performs the change.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{ExitCode, ExitStatus};

use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::component::{self, ResolvedPin};
use crate::process::{Target, display_command};
use crate::schema::{self, Connection, Fleet, GIB, Host, Profile};

// Read-only checks should complete within a single SSH session. Apply allows
// two hours for cold builds, service drain and health checks.
const PREFLIGHT_SECONDS: u64 = 30;
const APPLY_SECONDS: u64 = 7200;
const MAX_ARGS: usize = 32;
const MAX_ARG_BYTES: usize = 512;

/// How one host class upgrades a component. Declare exactly one of `apply`,
/// `checkout` or `wrapper`. Commands are argument lists, never shell text.
/// `{ref}` and `{component}` expand in any command, `{old_ref}` in `rollback`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Descriptor {
    /// Read-only check that must succeed on every host before any apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight: Option<Vec<String>>,
    /// Mutating command. It must pass `{ref}` to the owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply: Option<Vec<String>>,
    /// Read-only command that prints the installed commit, bare or as JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<Vec<String>>,
    /// Operator hint for failures. Keel prints it and never runs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<Vec<String>>,
    /// Git checkout that fast-forwards to the requested commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    /// Privileged wrapper that `sudo -n` permits for one commit argument.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapper: Option<String>,
    /// File holding the installed commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_path: Option<String>,
    /// Directory where a queued apply publishes `<job>/result.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_path: Option<String>,
}

fn valid_path(path: &str, home_relative: bool) -> bool {
    (path.starts_with('/') || (home_relative && path.starts_with("~/")))
        && (3..=MAX_ARG_BYTES).contains(&path.len())
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| part == "..")
}

fn valid_command(argv: &[String], placeholders: &[&str]) -> bool {
    let Some(program) = argv.first() else {
        return false;
    };
    let name = program.rsplit('/').next().unwrap_or_default();
    argv.len() <= MAX_ARGS
        && !program.starts_with('-')
        && !name.is_empty()
        && !program.contains(['{', '}'])
        && (!program.contains('/') || valid_path(program, true))
        && !program.chars().any(char::is_whitespace)
        && !component::FORBIDDEN_PROGRAMS.contains(&name)
        && argv.iter().all(|arg| {
            let literal = placeholders
                .iter()
                .fold(arg.clone(), |arg, name| arg.replace(name, ""));
            !arg.is_empty()
                && arg.len() <= MAX_ARG_BYTES
                && !arg.chars().any(char::is_control)
                && !literal.contains(['{', '}'])
        })
}

impl Descriptor {
    pub fn validate(&self, component: &str, target: &str) -> Result<()> {
        let owner = format!("component {component}: upgrade.{target}");
        let methods = [
            self.apply.is_some(),
            self.checkout.is_some(),
            self.wrapper.is_some(),
        ];
        ensure!(
            methods.into_iter().filter(|set| *set).count() == 1,
            "{owner} must declare exactly one of apply, checkout or wrapper"
        );
        for (field, command) in [
            ("preflight", &self.preflight),
            ("apply", &self.apply),
            ("verify", &self.verify),
        ] {
            ensure!(
                command
                    .as_ref()
                    .is_none_or(|argv| valid_command(argv, &["{ref}", "{component}"])),
                "{owner}.{field} must be a direct command without a shell or unknown placeholder"
            );
        }
        ensure!(
            self.rollback
                .as_ref()
                .is_none_or(|argv| valid_command(argv, &["{ref}", "{component}", "{old_ref}"])),
            "{owner}.rollback must be a direct command without a shell or unknown placeholder"
        );
        if let Some(apply) = &self.apply {
            ensure!(
                apply.iter().any(|arg| arg.contains("{ref}")),
                "{owner}.apply must pass {{ref}} so the pinned commit is explicit"
            );
        }
        ensure!(
            self.apply.is_some() || (self.preflight.is_none() && self.state_path.is_none()),
            "{owner}: preflight and state_path require apply"
        );
        ensure!(
            self.checkout.is_none() || (self.verify.is_none() && self.commit_path.is_none()),
            "{owner}: checkout reads its commit from Git"
        );
        for (field, path) in [
            ("checkout", &self.checkout),
            ("commit_path", &self.commit_path),
            ("state_path", &self.state_path),
        ] {
            ensure!(
                path.as_ref().is_none_or(|path| valid_path(path, true)),
                "{owner}.{field} must be an absolute or home-relative path"
            );
        }
        ensure!(
            self.wrapper.as_ref().is_none_or(|path| {
                valid_path(path, false) && !path.chars().any(char::is_whitespace)
            }),
            "{owner}.wrapper must be an absolute path"
        );
        Ok(())
    }

    /// Fallback for a `wrapper` owner that declares no descriptor.
    pub fn conventional_wrapper(component: &str) -> Self {
        Self {
            wrapper: Some(format!("/usr/local/sbin/fleet-upgrade-{component}")),
            ..Self::default()
        }
    }

    pub fn rollback_hint(&self, component: &str, sha: &str, old: Option<&str>) -> Option<String> {
        let old = old.unwrap_or("<previous_ref>");
        if let Some(argv) = &self.rollback {
            let argv: Vec<_> = expand(argv, component, sha)
                .into_iter()
                .map(|arg| arg.replace("{old_ref}", old))
                .collect();
            return Some(display_command(&argv));
        }
        self.wrapper.as_ref().map(|path| format!("{path} {old}"))
    }
}

pub fn expand(argv: &[String], component: &str, sha: &str) -> Vec<String> {
    argv.iter()
        .map(|arg| arg.replace("{ref}", sha).replace("{component}", component))
        .collect()
}

/// Select a per-host entry. A profile key wins over an operating system key.
pub fn for_host<'a, T>(
    entries: &'a BTreeMap<String, T>,
    profile: Profile,
    os: Option<&str>,
) -> Option<&'a T> {
    let names: &[&str] = match profile {
        Profile::Station => &["station"],
        Profile::Laptop => &["laptop"],
        Profile::LinuxWorker => &["linux_worker", "linux-worker"],
    };
    names
        .iter()
        .find_map(|name| entries.get(*name))
        .or_else(|| entries.get(&os?.to_ascii_lowercase()))
}

#[derive(Args)]
pub struct Options {
    /// Component name from the component lock.
    component: String,
    #[arg(long)]
    config: PathBuf,
    /// Component lock (default: components.lock.yaml beside the fleet config).
    #[arg(long)]
    lock: Option<PathBuf>,
    #[arg(long = "ref", value_name = "SHA")]
    sha: String,
    /// Apply the upgrade after all hosts pass preflight.
    #[arg(long)]
    apply: bool,
    /// Emit a single machine-readable receipt.
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    DryRun,
    Apply,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Ready,
    PreflightFailed,
    ApplyFailed,
    Upgraded,
}

#[derive(Serialize)]
struct UpgradeReceipt<'a> {
    component: &'a str,
    target_sha: &'a str,
    mode: Mode,
    status: Status,
    hosts: Vec<HostStep<'a>>,
}

#[derive(Serialize)]
struct HostStep<'a> {
    id: &'a str,
    preflight: &'static str,
    old_sha: Option<String>,
    new_sha: Option<String>,
    status: &'static str,
    detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rollback_hint: Option<String>,
}

impl<'a> HostStep<'a> {
    fn new(id: &'a str) -> Self {
        Self {
            id,
            preflight: "pending",
            old_sha: None,
            new_sha: None,
            status: "skipped",
            detail: "apply not started".into(),
            rollback_hint: None,
        }
    }
}

pub fn valid_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Hosts the component applies to: control plane first, then stations,
/// workers and laptops.
pub fn ordered_hosts<'a>(fleet: &'a Fleet, component: &ResolvedPin) -> Vec<(&'a str, &'a Host)> {
    let control = fleet.topology.control_plane.as_ref();
    let mut hosts: Vec<_> = fleet
        .hosts
        .iter()
        .filter(|(_, host)| component.applies_to_host(fleet, host))
        .map(|(id, host)| (id.as_str(), host))
        .collect();
    // Stable sort preserves the manifest's BTreeMap order within each tier.
    hosts.sort_by_key(|(id, host)| {
        if control.is_some_and(|control| control.host == *id) {
            return 0;
        }
        match host.profile {
            Profile::Station => 1,
            Profile::LinuxWorker => 2,
            Profile::Laptop => 3,
        }
    });
    hosts
}

fn target(host: &Host) -> Target<'_> {
    match &host.connection {
        Connection::Local {} => Target::local(),
        Connection::Ssh { identity } => Target::ssh(identity),
    }
}

fn refs(argv: &[String]) -> Vec<&str> {
    argv.iter().map(String::as_str).collect()
}

fn command_failure(field: &str, status: ExitStatus, bytes: &[u8]) -> anyhow::Error {
    if status.code() == Some(127) {
        return anyhow::anyhow!("upgrade_command_missing: {field}");
    }
    let receipt = parse_json(bytes).unwrap_or(Value::Null);
    let reason = receipt["reason"].as_str().unwrap_or("no reason reported");
    anyhow::anyhow!("upgrade_{field}_failed: {reason} ({status})")
}

fn preflight(
    target: Target<'_>,
    host: &Host,
    component: &ResolvedPin,
    sha: &str,
) -> Result<(Descriptor, Option<String>)> {
    let system = crate::probe::system(target, false).context("host_probe_failed")?;
    let free = system
        .metrics
        .free_disk_bytes
        .context("disk_probe_missing")?;
    let required = u64::from(host.resources.min_free_disk_gb) * GIB;
    ensure!(
        free >= required,
        "insufficient_disk: {free} bytes free, {required} required"
    );
    let descriptor = component
        .descriptor(host, Some(&system.os))
        .with_context(|| {
            format!(
                "upgrade_descriptor_missing: declare components.{}.upgrade for this host",
                component.name()
            )
        })?;
    let old_sha = if let Some(checkout) = &descriptor.checkout {
        Some(git(target, checkout, sha, None)?)
    } else if let Some(wrapper) = &descriptor.wrapper {
        let (status, _) =
            target.shell_status(WRAPPER_PREFLIGHT, &[wrapper, sha], PREFLIGHT_SECONDS)?;
        match status.code() {
            Some(0) => (),
            Some(10) => bail!("sudo_wrapper_missing"),
            Some(11) => bail!("sudo_wrapper_not_permitted"),
            _ => bail!("wrapper_preflight_failed: {status}"),
        }
        installed_sha(target, &descriptor, component.name(), sha)
    } else {
        let apply = descriptor.apply.as_deref().unwrap_or_default();
        let program = apply.first().map(String::as_str).unwrap_or_default();
        let (status, _) = target.shell_status(COMMAND_PRESENT, &[program], PREFLIGHT_SECONDS)?;
        ensure!(status.success(), "upgrade_command_missing: apply");
        if let Some(argv) = &descriptor.preflight {
            let argv = expand(argv, component.name(), sha);
            let (status, bytes) = target.shell_status(COMMAND, &refs(&argv), PREFLIGHT_SECONDS)?;
            if !status.success() {
                return Err(command_failure("preflight", status, &bytes));
            }
        }
        installed_sha(target, &descriptor, component.name(), sha)
    };
    Ok((descriptor, old_sha))
}

/// Read the installed commit through `verify` or `commit_path`, if declared.
fn installed_sha(
    target: Target<'_>,
    descriptor: &Descriptor,
    component: &str,
    sha: &str,
) -> Option<String> {
    let bytes = if let Some(argv) = &descriptor.verify {
        let argv = expand(argv, component, sha);
        target
            .shell(COMMAND, &refs(&argv), PREFLIGHT_SECONDS)
            .ok()?
    } else {
        let path = descriptor.commit_path.as_deref()?;
        target.shell(READ_COMMIT, &[path], PREFLIGHT_SECONDS).ok()?
    };
    let text = std::str::from_utf8(&bytes).ok()?.trim();
    if valid_sha(text) {
        return Some(text.to_owned());
    }
    let receipt = parse_json(&bytes).ok().filter(accepted)?;
    sha_field(&receipt, "commit").or_else(|| sha_field(&receipt["first"], "commit"))
}

fn git(target: Target<'_>, checkout: &str, sha: &str, old_sha: Option<&str>) -> Result<String> {
    let seconds = if old_sha.is_some() {
        APPLY_SECONDS
    } else {
        PREFLIGHT_SECONDS
    };
    let (status, bytes) =
        target.shell_status(CHECKOUT, &[checkout, sha, old_sha.unwrap_or("")], seconds)?;
    let output = std::str::from_utf8(&bytes)?.trim_end();
    ensure!(status.success(), "{output} ({checkout})");
    ensure!(valid_sha(output), "checkout_head_invalid ({checkout})");
    Ok(output.to_owned())
}

fn parse_json(bytes: &[u8]) -> Result<Value> {
    let receipt: Value = serde_json::from_slice(bytes).context("invalid component receipt")?;
    ensure!(
        receipt.is_object(),
        "component receipt must be a JSON object"
    );
    Ok(receipt)
}

fn sha_field(receipt: &Value, field: &str) -> Option<String> {
    receipt[field]
        .as_str()
        .filter(|sha| valid_sha(sha))
        .map(str::to_owned)
}

/// Run a declared apply command and wait for a queued job to finish. The
/// receipt is `None` when the owner does not print a JSON object.
pub fn run_apply(
    target: Target<'_>,
    descriptor: &Descriptor,
    component: &str,
    sha: &str,
    seconds: u64,
) -> Result<Option<Value>> {
    let argv = descriptor.apply.as_ref().context("upgrade_apply_missing")?;
    let argv = expand(argv, component, sha);
    let (status, bytes) = target.shell_status(COMMAND, &refs(&argv), seconds)?;
    let receipt = parse_json(&bytes).ok();
    let queued = receipt.as_ref().is_some_and(|receipt| {
        matches!(
            receipt["status"].as_str(),
            Some("queued" | "building" | "switching")
        )
    });
    if !status.success() || !queued {
        if !status.success() && receipt.as_ref().is_none_or(|r| r["status"].is_null()) {
            return Err(command_failure("apply", status, &bytes));
        }
        return check_outcome(status.success(), receipt);
    }
    let state = descriptor
        .state_path
        .as_deref()
        .context("queued_apply_requires_state_path")?;
    let receipt = receipt.unwrap_or(Value::Null);
    let job = receipt["job"]
        .as_str()
        .filter(|job| {
            (8..=64).contains(&job.len())
                && job
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        .context("upgrade_job_id_invalid")?;
    let (status, bytes) = target
        .shell_status(JOB_WAIT, &[state, job], seconds)
        .with_context(|| format!("waiting for upgrade job {job}"))?;
    let result =
        parse_json(&bytes).with_context(|| format!("upgrade job {job} exited with {status}"))?;
    ensure!(result["job"] == job, "upgrade_job_id_mismatch");
    check_outcome(status.success(), Some(result))
}

/// A failed owner that reports a healthy rollback still names the live commit.
#[derive(Debug)]
struct OwnerFailure {
    receipt: Value,
}

impl std::fmt::Display for OwnerFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let field = |name: &str, fallback| self.receipt[name].as_str().unwrap_or(fallback);
        write!(
            formatter,
            "{}: {} (rollback: {})",
            field("status", "unknown"),
            field("reason", "no reason reported"),
            field("rollback", "unreported")
        )
    }
}

impl std::error::Error for OwnerFailure {}

/// Owners that report no status are judged by exit code and verification.
fn accepted(receipt: &Value) -> bool {
    receipt["status"].is_null()
        || matches!(
            receipt["status"].as_str(),
            Some("upgraded" | "current" | "ok" | "unchanged")
        )
}

fn check_outcome(success: bool, receipt: Option<Value>) -> Result<Option<Value>> {
    let Some(receipt) = receipt else {
        return Ok(None);
    };
    if success && accepted(&receipt) {
        return Ok(Some(receipt));
    }
    Err(OwnerFailure { receipt }.into())
}

fn apply(
    target: Target<'_>,
    descriptor: &Descriptor,
    component: &str,
    sha: &str,
    step: &mut HostStep<'_>,
) -> Result<()> {
    if let Some(checkout) = &descriptor.checkout {
        let old_sha = step.old_sha.as_deref().context("checkout_head_missing")?;
        step.new_sha = Some(git(target, checkout, sha, Some(old_sha))?);
        return Ok(());
    }
    let outcome = if let Some(wrapper) = &descriptor.wrapper {
        let (status, bytes) = target.shell_status(WRAPPER_APPLY, &[wrapper, sha], APPLY_SECONDS)?;
        let receipt =
            parse_json(&bytes).with_context(|| format!("wrapper upgrade exited with {status}"))?;
        check_outcome(status.success(), Some(receipt))
    } else {
        run_apply(target, descriptor, component, sha, APPLY_SECONDS)
    };
    let failed = outcome
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<OwnerFailure>())
        .map(|failure| &failure.receipt);
    let receipt = failed.or(outcome.as_ref().ok().and_then(Option::as_ref));
    if let Some(receipt) = receipt {
        if let Some(old_sha) = sha_field(receipt, "old_sha") {
            step.old_sha = Some(old_sha);
        }
        if receipt["status"] == "rolled_back" && receipt["rollback"] == "healthy" {
            step.new_sha = step.old_sha.clone();
        }
    }
    let receipt = outcome?.unwrap_or(Value::Null);
    let reported = sha_field(&receipt, "new_sha").or_else(|| sha_field(&receipt, "commit"));
    // Independent evidence wins over the owner's own receipt.
    let verifiable = descriptor.verify.is_some() || descriptor.commit_path.is_some();
    step.new_sha = if verifiable {
        installed_sha(target, descriptor, component, sha)
    } else {
        reported
    };
    ensure!(step.new_sha.as_deref() == Some(sha), "upgrade_sha_mismatch");
    if let Some(health) = receipt.get("health") {
        step.detail = format!("health {health}");
    }
    Ok(())
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    ensure!(
        valid_sha(&options.sha),
        "--ref must be a lowercase 40-character commit SHA"
    );
    let fleet = schema::load(&options.config)?;
    let lock = options
        .lock
        .unwrap_or_else(|| options.config.with_file_name(component::DEFAULT_LOCK_NAME));
    let component = component::load_component(&lock, &fleet, &options.component)?;
    let plan = ordered_hosts(&fleet, &component);
    ensure!(
        !plan.is_empty(),
        "no hosts match applies_to for component {}",
        options.component
    );
    let mut receipt = UpgradeReceipt {
        component: &options.component,
        target_sha: &options.sha,
        mode: if options.apply {
            Mode::Apply
        } else {
            Mode::DryRun
        },
        status: Status::Ready,
        hosts: plan.iter().map(|(id, _)| HostStep::new(id)).collect(),
    };

    let actions = plan
        .iter()
        .zip(&mut receipt.hosts)
        .map(|((_, host), step)| {
            let target = target(host);
            match preflight(target, host, &component, &options.sha) {
                Ok((descriptor, old_sha)) => {
                    step.preflight = "passed";
                    step.old_sha = old_sha;
                    Some((target, descriptor))
                }
                Err(error) => {
                    step.preflight = "failed";
                    step.status = "failed";
                    step.detail = format!("{error:#}");
                    None
                }
            }
        })
        .collect::<Vec<_>>();

    if actions.iter().any(Option::is_none) {
        receipt.status = Status::PreflightFailed;
    } else if options.apply {
        receipt.status = Status::Upgraded;
        for ((target, descriptor), step) in actions.into_iter().flatten().zip(&mut receipt.hosts) {
            step.detail = "selected requested commit".into();
            if let Err(error) = apply(target, &descriptor, &options.component, &options.sha, step) {
                step.status = "failed";
                step.detail = format!("{error:#}");
                step.rollback_hint = descriptor.rollback_hint(
                    &options.component,
                    &options.sha,
                    step.old_sha.as_deref(),
                );
                receipt.status = Status::ApplyFailed;
                break;
            }
            step.status = "upgraded";
        }
    } else {
        for step in &mut receipt.hosts {
            step.status = "planned";
            step.detail = "preflight passed".into();
        }
    }

    if options.json {
        crate::json(out, &receipt)?;
    } else {
        writeln!(
            out,
            "{} {}   {:?}   {:?}",
            receipt.component, receipt.target_sha, receipt.mode, receipt.status
        )?;
        writeln!(
            out,
            "{:<18} {:<11} {:<9} {:<40} {:<40} DETAIL",
            "HOST", "PREFLIGHT", "STATUS", "OLD SHA", "NEW SHA"
        )?;
        for step in &receipt.hosts {
            writeln!(
                out,
                "{:<18} {:<11} {:<9} {:<40} {:<40} {}",
                step.id,
                step.preflight,
                step.status,
                step.old_sha.as_deref().unwrap_or("—"),
                step.new_sha.as_deref().unwrap_or("—"),
                crate::terminal(&step.detail)
            )?;
            if let Some(hint) = &step.rollback_hint {
                writeln!(out, "  Roll back: {}", crate::terminal(hint))?;
            }
        }
    }
    Ok(crate::exit(matches!(
        receipt.status,
        Status::PreflightFailed | Status::ApplyFailed
    )))
}

// Expand a leading `~/` per argument without evaluating any shell text.
const COMMAND: &str = r#"
count=$#
while [ "$count" -gt 0 ]; do
  arg=$1
  shift
  case "$arg" in '~/'*) arg="$HOME/${arg#\~/}" ;; esac
  set -- "$@" "$arg"
  count=$((count - 1))
done
exec "$@"
"#;

const COMMAND_PRESENT: &str = r#"
case "$1" in '~/'*) set -- "$HOME/${1#\~/}" ;; esac
command -v "$1" >/dev/null
"#;

const READ_COMMIT: &str = r#"
case "$1" in '~/'*) set -- "$HOME/${1#\~/}" ;; esac
[ -f "$1" ] && head -c 42 "$1"
"#;

const WRAPPER_PREFLIGHT: &str = r#"
[ -f "$1" ] && [ -x "$1" ] || exit 10
sudo -n -l "$1" "$2" >/dev/null || exit 11
"#;

const WRAPPER_APPLY: &str = r#"
exec sudo -n "$1" "$2"
"#;

// The owner publishes result.json by atomic rename. Watch the job directory and
// read the snapshot again after registering to cover a fast job or rename.
// macOS provides kqueue and Linux provides inotify; both block until an event.
const JOB_WAIT: &str = r#"
case "$1" in '~/'*) set -- "$HOME/${1#\~/}" "$2" ;; esac
exec python3 -IBS - "$1/$2" <<'PY'
import ctypes
import json
import os
import select
import sys

directory = sys.argv[1]

def terminal_result():
    try:
        with open(os.path.join(directory, "result.json"), "rb") as result:
            data = result.read(1024 * 1024 + 1)
    except FileNotFoundError:
        return False
    if len(data) > 1024 * 1024:
        raise ValueError("oversized upgrade result")
    if json.loads(data)["status"] not in {"queued", "building", "switching"}:
        sys.stdout.buffer.write(data)
        return True
    return False

def watch_kqueue():
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
    queue = select.kqueue()
    event = select.kevent(fd, filter=select.KQ_FILTER_VNODE,
                          flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                          fflags=select.KQ_NOTE_WRITE)
    queue.control([event], 0)
    return lambda: queue.control(None, 1)

def watch_inotify():
    IN_CLOSE_WRITE, IN_MOVED_TO = 0x8, 0x80
    libc = ctypes.CDLL(None, use_errno=True)
    fd = libc.inotify_init1(os.O_CLOEXEC)
    if fd < 0 or libc.inotify_add_watch(
            fd, os.fsencode(directory), IN_CLOSE_WRITE | IN_MOVED_TO) < 0:
        raise OSError(ctypes.get_errno(), "inotify unavailable")
    return lambda: os.read(fd, 65536)

if not terminal_result():
    wait = watch_kqueue() if hasattr(select, "kqueue") else watch_inotify()
    while not terminal_result():
        wait()
PY
"#;

const CHECKOUT: &str = r#"
set -eu
fail() { printf '%s\n' "$1"; exit 1; }
case "$1" in '~/'*) path="$HOME/${1#\~/}" ;; *) path=$1 ;; esac
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY
export GIT_OPTIONAL_LOCKS=0 GIT_TERMINAL_PROMPT=0 GIT_NO_REPLACE_OBJECTS=1
cd "$path" || fail checkout_missing
[ "$(git rev-parse --is-inside-work-tree)" = true ] &&
    [ "$(git rev-parse --show-prefix)" = '' ] || fail checkout_invalid_worktree
git remote get-url origin >/dev/null || fail checkout_origin_missing
check_clean() {
    result=$(
        { git -c core.fsmonitor=false -c core.untrackedCache=false status --porcelain \
            --untracked-files=all --ignore-submodules=none ||
          printf '\ncheckout_status_failed\n'; } |
        awk '
            $0 == "checkout_status_failed" { failed = 1 }
            NF { dirty = 1 }
            END {
                if (failed) print "checkout_status_failed"
                else if (dirty) print "checkout_dirty_worktree"
            }'
    ) || fail checkout_status_failed
    [ -z "$result" ] || fail "$result"
}
check_clean
head=$(git rev-parse --verify HEAD) || fail checkout_head_missing
if [ -n "$3" ]; then
    [ "$head" = "$3" ] || fail checkout_head_changed
    git fetch --no-recurse-submodules --no-auto-maintenance origin >&2 || fail checkout_fetch_failed
    check_clean
    [ "$(git rev-parse --verify HEAD)" = "$3" ] || fail checkout_head_changed
    [ "$(git cat-file -t "$2")" = commit ] &&
        git merge-base --is-ancestor HEAD "$2" || fail checkout_not_fast_forward
    git merge --ff-only --no-overwrite-ignore "$2" >&2 || fail checkout_merge_failed
    head=$(git rev-parse --verify HEAD) || fail checkout_head_missing
    [ "$head" = "$2" ] || fail checkout_sha_mismatch
fi
printf '%s\n' "$head"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_lowercase_sha_only() {
        assert!(valid_sha("1234567890abcdef1234567890abcdef12345678"));
        for value in [
            "123",
            "--flag",
            "$(cmd)",
            " main ",
            "Abcdef1234567890abcdef1234567890abcdef12",
        ] {
            assert!(!valid_sha(value));
        }
    }

    #[test]
    fn host_order_uses_topology_then_profile_with_capability_filtering() -> Result<()> {
        let mut fleet = schema::parse(
            r#"
schema_version: "2"
rung: 3
hosts:
  a-laptop: {profile: laptop, connection: {kind: local}, capabilities: [coordinator]}
  b-worker: {profile: linux-worker, connection: {kind: ssh, identity: worker.example}, capabilities: [coordinator]}
  c-station: {profile: station, connection: {kind: ssh, identity: station.example}, capabilities: [coordinator], coordinator_checkout: /srv/lead}
  d-control: {profile: station, connection: {kind: ssh, identity: control.example}, capabilities: [coordinator, control-plane]}
  e-skip: {profile: linux-worker, connection: {kind: ssh, identity: skip.example}, capabilities: [core]}
topology:
  control_plane: {host: d-control, exposure: localhost}
"#,
        )?;
        let lock = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("examples/components.lock.example.yaml");
        let lead = component::load_component(&lock, &fleet, "coordinator")?;
        let console = component::load_component(&lock, &fleet, "console")?;
        let ids = |fleet: &Fleet, component: &ResolvedPin| {
            ordered_hosts(fleet, component)
                .iter()
                .map(|(id, _)| id.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(&fleet, &lead),
            ["d-control", "c-station", "b-worker", "a-laptop"]
        );
        assert_eq!(ids(&fleet, &console), ["d-control"]);
        let checkout = |id: &str| {
            lead.descriptor(&fleet.hosts[id], Some("Linux"))
                .and_then(|descriptor| descriptor.checkout)
        };
        assert_eq!(checkout("c-station").as_deref(), Some("/srv/lead"));
        assert_eq!(
            checkout("d-control").as_deref(),
            Some("~/workspace/coordinator")
        );
        fleet.topology.control_plane = None;
        assert_eq!(
            ids(&fleet, &lead),
            ["c-station", "d-control", "b-worker", "a-laptop"]
        );
        Ok(())
    }
}
