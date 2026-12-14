use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode, Stdio};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    ConfigOptions, ProbeResult, managed_fs, probe, process::display_command, schema, upgrade,
};

const LOCK_LIMIT: u64 = 1024 * 1024;
const BINARY_LIMIT: u64 = 1024 * 1024 * 1024;

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    lock: PathBuf,
    #[arg(long, default_value = ".")]
    bin_dir: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
pub enum Command {
    List(Options),
    Verify(Options),
    CheckPins(CheckPinsOptions),
    Install(InstallOptions),
    Sync(SyncOptions),
}

#[derive(Args)]
pub struct CheckPinsOptions {
    #[arg(long)]
    lock: PathBuf,
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct InstallOptions {
    #[arg(long)]
    lock: Option<PathBuf>,
    #[arg(long)]
    tool: Option<String>,
    #[arg(long, conflicts_with = "dry_run")]
    apply: bool,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    bin_dir: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct SyncOptions {
    #[command(flatten)]
    options: ConfigOptions,
    #[arg(long)]
    tool: Option<String>,
    #[arg(long)]
    lock: Option<PathBuf>,
    #[arg(long, default_value = ".keel")]
    state_dir: PathBuf,
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    /// Write a local receipt containing the proposed actions.
    #[arg(long)]
    apply: bool,
}

impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::List(options) | Self::Verify(options) => options.json,
            Self::CheckPins(options) => options.json,
            Self::Install(options) => options.json,
            Self::Sync(options) => options.options.json,
        }
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        match self {
            Self::List(options) => run_lock(options, true, out),
            Self::Verify(options) => run_lock(options, false, out),
            Self::CheckPins(options) => check_pins(options, out),
            Self::Install(options) => install(options, out),
            Self::Sync(options) => sync(options, out),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Lock {
    schema_version: String,
    #[serde(deserialize_with = "unique_components")]
    components: BTreeMap<String, Pin>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    version: String,
    sha256: String,
    source: String,
    binary_name: String,
    optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive: Option<Archive>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    sha256: String,
    member: String,
}

#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Ok,
    Missing,
    DigestMismatch,
}

#[derive(Serialize)]
struct Verification<'a> {
    #[serde(flatten)]
    pin: &'a Pin,
    status: Status,
    actual_sha256: Option<String>,
}

fn unique_components<'de, D>(deserializer: D) -> Result<BTreeMap<String, Pin>, D::Error>
where
    D: Deserializer<'de>,
{
    struct Components;

    impl<'de> Visitor<'de> for Components {
        type Value = BTreeMap<String, Pin>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a map of unique component names")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut components = BTreeMap::new();
            while let Some((name, pin)) = map.next_entry::<String, Pin>()? {
                match components.entry(name) {
                    std::collections::btree_map::Entry::Occupied(entry) => {
                        return Err(M::Error::custom(format!(
                            "duplicate component: {}",
                            entry.key()
                        )));
                    }
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(pin);
                    }
                }
            }
            Ok(components)
        }
    }

    deserializer.deserialize_map(Components)
}

fn load(path: &Path) -> Result<Lock> {
    let mut bytes = Vec::new();
    crate::input::open_regular(path, std::fs::OpenOptions::new().read(true), false)
        .with_context(|| format!("open component lock {}", path.display()))?
        .take(LOCK_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= LOCK_LIMIT,
        "component lock exceeds 1 MiB"
    );
    let text = std::str::from_utf8(&bytes).context("component lock must be UTF-8")?;
    let lock: Lock = if path
        .extension()
        .is_some_and(|extension| extension == "json")
    {
        serde_json::from_str(text).context("parse component lock")?
    } else {
        serde_yaml_ng::from_str(text).context("parse component lock")?
    };
    ensure!(
        lock.schema_version == "1",
        "component schema_version must be the string \"1\""
    );
    for (name, pin) in &lock.components {
        ensure!(
            [name, &pin.version, &pin.source]
                .iter()
                .all(|field| !field.trim().is_empty() && !field.chars().any(char::is_control)),
            "component name, version and source must be nonempty printable text"
        );
        ensure!(
            !pin.binary_name.is_empty()
                && !matches!(pin.binary_name.as_str(), "." | "..")
                && !pin.binary_name.contains(['/', '\\'])
                && !pin.binary_name.chars().any(char::is_control),
            "component {name}: binary_name must be a single filename"
        );
        ensure!(
            pin.sha256.len() == 64 && pin.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "component {name}: sha256 must contain 64 hexadecimal digits"
        );
    }
    Ok(lock)
}

fn verify<'a>(path: &Path, pin: &'a Pin) -> Result<Verification<'a>> {
    let actual_sha256 =
        match crate::input::open_regular(path, std::fs::OpenOptions::new().read(true), false) {
            Ok(file) => Some(digest(BufReader::new(file), BINARY_LIMIT)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
    let status = match &actual_sha256 {
        Some(actual) if actual.eq_ignore_ascii_case(&pin.sha256) => Status::Ok,
        Some(_) => Status::DigestMismatch,
        None => Status::Missing,
    };
    Ok(Verification {
        pin,
        status,
        actual_sha256,
    })
}

fn run_lock(options: Options, list: bool, out: &mut impl Write) -> Result<ExitCode> {
    let lock = load(&options.lock)?;
    if list {
        if options.json {
            crate::json(out, &lock)?;
        } else {
            for (name, pin) in &lock.components {
                writeln!(
                    out,
                    "{name}\t{}\t{}\t{}\t{}\t{}",
                    pin.version,
                    pin.sha256,
                    pin.source,
                    pin.binary_name,
                    if pin.optional { "optional" } else { "required" }
                )?;
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    let mut report = BTreeMap::new();
    let mut failed = false;
    for (name, pin) in &lock.components {
        let path = options.bin_dir.join(&pin.binary_name);
        let checked = verify(&path, pin).with_context(|| format!("verify {}", path.display()))?;
        failed |= checked.status == Status::DigestMismatch
            || (checked.status == Status::Missing && !pin.optional);
        report.insert(name, checked);
    }
    if options.json {
        crate::json(
            out,
            &serde_json::json!({"schema_version": lock.schema_version, "components": report}),
        )?;
    } else {
        for (name, checked) in report {
            let status = match checked.status {
                Status::Ok => "ok",
                Status::Missing => "missing",
                Status::DigestMismatch => "digest_mismatch",
            };
            writeln!(out, "{name}\t{status}")?;
        }
    }
    Ok(crate::exit(failed))
}

#[derive(Serialize)]
struct DriftRemediationPlan<'a> {
    status: &'static str,
    receipt_path: PathBuf,
    tools: BTreeMap<&'a str, ToolDrift<'a>>,
    unavailable_hosts: Vec<&'a str>,
    check_pins_command: String,
}

#[derive(Serialize)]
struct PinHostDrift {
    host: String,
    tool: String,
    expected_pin: String,
    observed: String,
    remediation_command: String,
}

#[derive(Serialize)]
struct CrossHostDrift {
    tool: String,
    versions_by_host: BTreeMap<String, String>,
}

fn check_pins(options: CheckPinsOptions, out: &mut impl Write) -> Result<ExitCode> {
    let lock = load(&options.lock)?;
    ensure!(!lock.components.is_empty(), "component lock has no pins");
    for (name, pin) in &lock.components {
        ensure!(
            version_key(&pin.version).is_some() || upgrade::valid_sha(&pin.version),
            "component {name}: version must be a version or commit SHA"
        );
        validate_release(pin)?;
    }
    let mut host_drift = Vec::new();
    let mut cross_host_drift = Vec::new();
    if let Some(config) = &options.config {
        let fleet = schema::load(config)?;
        let reports = crate::status_reports(Some(&fleet));
        for (tool, pin) in &lock.components {
            let mut versions_by_host = BTreeMap::new();
            for report in &reports {
                let observed = match &report.result {
                    ProbeResult::Available { data } => data
                        .tools
                        .as_ref()
                        .and_then(|tools| tools.get(tool))
                        .and_then(|tool| tool.commit.as_deref().or(tool.version.as_deref()))
                        .map_or_else(
                            || "missing".to_owned(),
                            |value| observed_version(value).0.to_owned(),
                        ),
                    ProbeResult::Unavailable { .. } => "unavailable".to_owned(),
                };
                if observed != pin.version {
                    let command = [
                        "keel",
                        "component",
                        "sync",
                        "--config",
                        &config.to_string_lossy(),
                        "--lock",
                        &options.lock.to_string_lossy(),
                        "--tool",
                        tool,
                    ]
                    .into_iter()
                    .map(crate::process::shell_word)
                    .collect::<Vec<_>>()
                    .join(" ");
                    host_drift.push(PinHostDrift {
                        host: report.id.clone(),
                        tool: tool.clone(),
                        expected_pin: pin.version.clone(),
                        observed: observed.clone(),
                        remediation_command: command,
                    });
                }
                versions_by_host.insert(report.id.clone(), observed);
            }
            let distinct: std::collections::BTreeSet<_> = versions_by_host.values().collect();
            if distinct.len() > 1 {
                cross_host_drift.push(CrossHostDrift {
                    tool: tool.clone(),
                    versions_by_host,
                });
            }
        }
    }
    let drifted = !host_drift.is_empty() || !cross_host_drift.is_empty();
    let status = if drifted { "drifted" } else { "ok" };
    if options.json {
        crate::json(
            out,
            &serde_json::json!({
                "status": status, "pins_checked": lock.components.len(),
                "host_drift": host_drift, "cross_host_drift": cross_host_drift,
            }),
        )?;
    } else {
        writeln!(
            out,
            "{status}: {} pins checked, {} host differences, {} cross-host differences",
            lock.components.len(),
            host_drift.len(),
            cross_host_drift.len()
        )?;
    }
    Ok(crate::exit(drifted))
}

pub fn pins_clean(lock: PathBuf, config: Option<PathBuf>) -> Result<bool> {
    let mut output = Vec::new();
    let result = check_pins(
        CheckPinsOptions {
            lock,
            config,
            json: true,
        },
        &mut output,
    )?;
    Ok(result == ExitCode::SUCCESS)
}

#[derive(Serialize)]
pub struct ToolDrift<'a> {
    target_version: Option<&'a str>,
    pub argv: Option<Vec<String>>,
    pub hosts: BTreeMap<&'a str, HostAction<'a>>,
}

#[derive(Serialize)]
pub struct HostAction<'a> {
    current_version: &'a str,
    os: &'a str,
    action: &'static str,
    pub argv: Option<Vec<String>>,
}

// Compare numeric fields as integers. Releases sort above their prereleases.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Version {
    numbers: [u64; 4],
    release: bool,
    prerelease: Vec<Identifier>,
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
enum Identifier {
    Number(u64),
    Label(String),
}

fn version_key(token: &str) -> Option<Version> {
    let mut token = token.trim_start_matches('v');
    let ssh_version;
    if let Some(ssh) = token.strip_prefix("OpenSSH_") {
        ssh_version = ssh.replace('p', ".");
        token = &ssh_version;
    }
    let token = token.split_once('+').map_or(token, |(version, _)| version);
    let (core, suffix) = token
        .split_once('-')
        .map_or((token, None), |(core, suffix)| (core, Some(suffix)));
    if !core.contains('.') {
        return None;
    }
    let mut numbers = [0; 4];
    for (index, number) in core.split('.').enumerate() {
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *numbers.get_mut(index)? = number.parse().ok()?;
    }
    let prerelease = suffix
        .into_iter()
        .flat_map(|value| value.split('.'))
        .map(|part| {
            if part.is_empty()
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            {
                return None;
            }
            if part.bytes().all(|byte| byte.is_ascii_digit()) {
                return Some(Identifier::Number(part.parse().ok()?));
            }
            Some(Identifier::Label(part.to_owned()))
        })
        .collect::<Option<_>>()?;
    Some(Version {
        numbers,
        release: suffix.is_none(),
        prerelease,
    })
}

fn package_command(tool: &str, os: &str, target: &str) -> Option<Vec<String>> {
    let args: &[&str] = match (os, tool) {
        ("Darwin", "codex") => &["brew", "upgrade", "--cask", "codex"],
        ("Darwin", "claude") => &["brew", "upgrade", "--cask", "claude-code"],
        ("Darwin", "gh" | "git" | "tailscale") => &["brew", "upgrade", tool],
        ("Darwin", "ssh") => &["brew", "upgrade", "openssh"],
        ("Linux", "gh" | "git" | "tailscale") => &["apt-get", "install", "--only-upgrade", tool],
        ("Linux", "ssh") => &["apt-get", "install", "--only-upgrade", "openssh-client"],
        ("Linux", "codex") => {
            let version = target.trim_start_matches('v');
            // Accept only a validated package version as an installer argument.
            if !version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
            {
                return None;
            }
            return Some(vec![
                "npm".into(),
                "install".into(),
                "-g".into(),
                format!("@openai/codex@{version}"),
            ]);
        }
        ("Linux", "claude") => &["claude", "update"],
        ("Darwin" | "Linux", "treehouse" | "no-mistakes" | "herdr") => {
            &["agent-kit", "tool-update", "run", "--dry-run", "--json"]
        }
        _ => return None,
    };
    Some(args.iter().map(|arg| (*arg).to_owned()).collect())
}

struct Observation<'a> {
    id: &'a str,
    os: &'a str,
    version: &'a str,
    key: Option<Version>,
}

fn observed_version(value: &str) -> (&str, Option<Version>) {
    for token in value.split_ascii_whitespace() {
        if let Some(key) = version_key(token) {
            return (token, Some(key));
        }
    }
    (value, None)
}

fn same_version(left: &Observation<'_>, right: &Observation<'_>) -> bool {
    match (&left.key, &right.key) {
        (Some(left), Some(right)) => left == right,
        _ => left.version == right.version,
    }
}

fn tool_drift<'a>(
    tool: &str,
    fleet: &schema::Fleet,
    systems: &[(&'a str, &'a probe::System)],
    config: &str,
) -> Option<ToolDrift<'a>> {
    let managed = match tool {
        "omnigent" => Some(upgrade::Component::Omnigent),
        "firstmate" => Some(upgrade::Component::Firstmate),
        _ => None,
    };
    let observations: Vec<_> = systems
        .iter()
        .filter_map(|&(id, system)| {
            let entry = system.tools.as_ref()?.get(tool)?;
            let version = entry.commit.as_deref().or(entry.version.as_deref())?;
            let (version, key) = observed_version(version);
            Some(Observation {
                id,
                os: &system.os,
                version,
                key,
            })
        })
        .collect();
    let (first, rest) = observations.split_first()?;
    if rest.iter().all(|host| same_version(first, host)) {
        return None;
    }
    let target = if let Some(component) = managed {
        let control = fleet
            .topology
            .control_plane
            .as_ref()
            .map(|control| control.omnigent_host.as_str())
            .or_else(|| {
                upgrade::ordered_hosts(fleet, component)
                    .first()
                    .map(|&(id, _)| id)
            });
        observations.iter().find(|host| Some(host.id) == control)
    } else if observations.iter().all(|host| host.key.is_some()) {
        observations
            .iter()
            .max_by(|left, right| left.key.cmp(&right.key).then_with(|| right.id.cmp(left.id)))
    } else {
        None
    };

    let mut fleet_upgrade = false;
    let hosts = observations
        .iter()
        .filter(|host| target.is_none_or(|target| !same_version(host, target)))
        .map(|host| {
            let (action, argv) = match (managed, target) {
                (Some(component), Some(target))
                    if upgrade::valid_sha(target.version)
                        && upgrade::valid_sha(host.version)
                        && fleet.hosts[host.id]
                            .capabilities
                            .contains(&component.capability()) =>
                {
                    fleet_upgrade = true;
                    ("fleet_upgrade", None)
                }
                (None, Some(target)) => match package_command(tool, host.os, target.version) {
                    Some(argv) => ("host_command", Some(argv)),
                    None => ("review", None),
                },
                _ => ("review", None),
            };
            (
                host.id,
                HostAction {
                    current_version: host.version,
                    os: host.os,
                    action,
                    argv,
                },
            )
        })
        .collect();
    let argv = target.filter(|_| fleet_upgrade).map(|target| {
        [
            "keel",
            "upgrade",
            tool,
            "--config",
            config,
            "--ref",
            target.version,
            "--apply",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    });
    Some(ToolDrift {
        target_version: target.map(|target| target.version),
        argv,
        hosts,
    })
}

pub fn fleet_tool_drift<'a>(
    fleet: &schema::Fleet,
    reports: &'a [crate::HostReport<probe::System>],
    config: &str,
    tool: Option<&str>,
) -> (BTreeMap<&'static str, ToolDrift<'a>>, Vec<&'a str>) {
    let mut systems = Vec::new();
    let mut unavailable_hosts = Vec::new();
    for report in reports {
        if !fleet.hosts.get(&report.id).is_some_and(|host| {
            matches!(host.connection, schema::Connection::Local {})
                == (report.connection == "local")
        }) {
            continue;
        }
        match &report.result {
            ProbeResult::Available { data } => systems.push((report.id.as_str(), data)),
            ProbeResult::Unavailable { .. } => unavailable_hosts.push(report.id.as_str()),
        }
    }
    let tools = probe::TOOLS
        .iter()
        .copied()
        .filter(|name| tool.is_none_or(|tool| tool == *name))
        .filter_map(|name| Some((name, tool_drift(name, fleet, &systems, config)?)))
        .collect();
    (tools, unavailable_hosts)
}

fn sync(options: SyncOptions, out: &mut impl Write) -> Result<ExitCode> {
    let tool = options.tool.as_deref();
    ensure!(
        tool.is_none_or(|tool| probe::TOOLS.contains(&tool)),
        "unknown tool name"
    );
    let config = managed_fs::absolute(&options.options.config)?;
    let config_arg = config.to_str().context("config path must be UTF-8")?;
    let lock = options.lock.unwrap_or_else(|| {
        config
            .parent()
            .unwrap_or(Path::new("."))
            .join("components.lock.yaml")
    });
    let lock = managed_fs::absolute(&lock)?;
    let check_pins_command = [
        "keel",
        "component",
        "check-pins",
        "--lock",
        lock.to_str().context("lock path must be UTF-8")?,
        "--config",
        config_arg,
    ]
    .into_iter()
    .map(crate::process::shell_word)
    .collect::<Vec<_>>()
    .join(" ");
    let fleet = schema::load(&config)?;
    let reports = crate::status_reports(Some(&fleet));
    let (tools, unavailable_hosts) = fleet_tool_drift(&fleet, &reports, config_arg, tool);
    let state_dir = managed_fs::absolute(&options.state_dir)?;
    let plan = DriftRemediationPlan {
        status: if options.apply { "recorded" } else { "planned" },
        receipt_path: state_dir.join("drift-remediation-latest.json"),
        tools,
        unavailable_hosts,
        check_pins_command,
    };
    if options.apply {
        let directory = managed_fs::lock_directory(&state_dir, true)?;
        let mut bytes = Vec::new();
        crate::json(&mut bytes, &plan)?;
        managed_fs::atomic_write(&plan.receipt_path, &bytes, None)?;
        directory.sync_all()?;
    }
    if options.options.json {
        crate::json(out, &plan)?;
    } else {
        writeln!(
            out,
            "{}: {} tools with version drift",
            plan.status,
            plan.tools.len()
        )?;
        for (name, drift) in &plan.tools {
            writeln!(
                out,
                "{name}: target {}",
                drift
                    .target_version
                    .map_or_else(|| "unknown".into(), crate::terminal)
            )?;
            if let Some(argv) = &drift.argv {
                writeln!(out, "  fleet rollout: {}", display_command(argv))?;
            }
            for (id, action) in &drift.hosts {
                writeln!(
                    out,
                    "  {id} ({}): {} — {}",
                    crate::terminal(action.os),
                    crate::terminal(action.current_version),
                    action
                        .argv
                        .as_deref()
                        .map_or_else(|| action.action.into(), display_command)
                )?;
            }
        }
        for id in &plan.unavailable_hosts {
            writeln!(out, "  {id}: probe unavailable")?;
        }
        writeln!(out, "Check pins: {}", plan.check_pins_command)?;
        if options.apply {
            writeln!(out, "Receipt: {}", plan.receipt_path.display())?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

const NATIVE: &[(&str, &str, &str)] = &[
    ("git", "git", "git"),
    ("gh", "gh", "gh"),
    ("ssh", "openssh", "openssh-client"),
    ("tailscale", "tailscale", "tailscale"),
];

#[derive(Serialize)]
pub struct InstallStep {
    pub(crate) tool: String,
    pub command: String,
    pub(crate) argv: Vec<String>,
}

pub fn native_steps(
    macos: bool,
    selected: Option<&str>,
    present: impl Fn(&str) -> bool,
) -> Vec<InstallStep> {
    NATIVE
        .iter()
        .filter(|(name, _, _)| selected.map_or_else(|| !present(name), |value| value == *name))
        .map(|(tool, brew, apt)| {
            let args = if macos {
                vec!["brew", "install", brew]
            } else {
                vec!["sudo", "apt-get", "install", "--", apt]
            };
            InstallStep {
                tool: (*tool).into(),
                command: args.join(" "),
                argv: args.into_iter().map(str::to_owned).collect(),
            }
        })
        .collect()
}

fn install(options: InstallOptions, out: &mut impl Write) -> Result<ExitCode> {
    let steps = if let Some(path) = &options.lock {
        let bin_dir = match options.bin_dir {
            Some(ref path) => path.clone(),
            None => PathBuf::from(
                std::env::var_os("HOME").context("HOME is required without --bin-dir")?,
            )
            .join(".local/bin"),
        };
        let destination = crate::managed_fs::absolute(&bin_dir)?;
        let lock = load(path)?;
        if let Some(name) = &options.tool {
            ensure!(
                lock.components.contains_key(name),
                "tool is not in the component lock"
            );
        }
        let mut steps = Vec::new();
        let mut pending = Vec::new();
        let mut destinations = std::collections::BTreeSet::new();
        for (name, pin) in lock.components.iter().filter(|(name, _)| {
            options
                .tool
                .as_ref()
                .is_none_or(|selected| selected == *name)
        }) {
            let target = destination.join(&pin.binary_name);
            ensure!(
                destinations.insert(target.clone()),
                "multiple components target the same binary"
            );
            validate_release(pin)?;
            crate::managed_fs::regular_file(&target)?;
            let checked = verify(&target, pin)?;
            if checked.status == Status::Ok && options.tool.is_none() {
                continue;
            }
            if options.apply && checked.status != Status::Ok {
                pending.push((target.clone(), pin));
            }
            let argv = vec![
                "keel".into(),
                "component".into(),
                "install".into(),
                "--tool".into(),
                name.clone(),
                "--lock".into(),
                path.to_str().context("lock path must be UTF-8")?.into(),
                "--bin-dir".into(),
                destination
                    .to_str()
                    .context("bin directory must be UTF-8")?
                    .into(),
                "--apply".into(),
            ];
            let command = argv
                .iter()
                .map(|word| crate::process::shell_word(word))
                .collect::<Vec<_>>()
                .join(" ");
            steps.push(serde_json::json!({
                "tool": name, "command": command, "source": pin.source,
                "sha256": pin.sha256, "archive": pin.archive, "destination": target,
            }));
        }
        for (target, pin) in pending {
            ensure!(
                !destinations.contains(&crate::managed_fs::backup_path(&target)?),
                "release backup would overwrite another component"
            );
            install_release(&target, pin)?;
        }
        steps
    } else {
        let steps = native_steps(cfg!(target_os = "macos"), options.tool.as_deref(), |tool| {
            crate::probe::local_executable(tool).is_some()
        });
        ensure!(
            options.tool.is_none() || !steps.is_empty(),
            "unknown native tool; supply a verified component lock"
        );
        for step in &steps {
            if options.apply && crate::probe::local_executable(&step.tool).is_none() {
                let (program, args) = step
                    .argv
                    .split_first()
                    .context("empty package install command")?;
                ensure!(
                    ProcessCommand::new(program)
                        .args(args)
                        .stdout(Stdio::from(io::stderr().as_fd().try_clone_to_owned()?))
                        .status()?
                        .success(),
                    "native installation failed for {}",
                    step.tool
                );
            }
        }
        steps
            .into_iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()?
    };
    if options.json {
        crate::json(
            out,
            &serde_json::json!({"applied": options.apply, "steps": steps}),
        )?;
    } else {
        for step in &steps {
            if let Some(command) = step["command"].as_str() {
                writeln!(out, "{}", crate::terminal(command))?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn validate_release(pin: &Pin) -> Result<()> {
    let authority = pin
        .source
        .strip_prefix("https://")
        .and_then(|url| url.split_once('/'));
    ensure!(
        authority.is_some_and(|(host, path)| {
            host.contains('.')
                && host.split('.').all(|label| {
                    !label.is_empty()
                        && label
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                })
                && !path.is_empty()
                && path.split('/').all(|part| {
                    !matches!(part, "" | "." | "..")
                        && part
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
                })
        }),
        "component source must be a plain HTTPS release URL"
    );
    let valid_hash = |hash: &str| {
        hash.len() == 64
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            && hash.bytes().any(|byte| byte != b'0')
    };
    ensure!(
        valid_hash(&pin.sha256),
        "a non-placeholder SHA-256 is required"
    );
    if let Some(archive) = &pin.archive {
        ensure!(valid_hash(&archive.sha256), "archive SHA-256 is required");
        ensure!(
            archive.member.split('/').all(|part| {
                !matches!(part, "" | "." | "..")
                    && !part.starts_with('-')
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
            }),
            "archive member must be a safe relative filename"
        );
    }
    Ok(())
}

fn install_release(target: &Path, pin: &Pin) -> Result<()> {
    use crate::managed_fs::{self, open_regular};
    use crate::process::{Target, bounded_output};

    let parent = target
        .parent()
        .context("release destination has no parent")?;
    let _lock = managed_fs::lock_directory(parent, true)?;
    if verify(target, pin)?.status == Status::Ok {
        return Ok(());
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let stage = parent.join(format!(".keel-release-{}-{stamp}", std::process::id()));
    // Keep unverified payloads private and outside the executable search path.
    std::fs::DirBuilder::new().mode(0o700).create(&stage)?;
    let download = stage.join("download");
    bounded_output(
        ProcessCommand::new("curl")
            .args([
                "--disable",
                "--fail",
                "--silent",
                "--location",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-filesize",
                &BINARY_LIMIT.to_string(),
                "--output",
            ])
            .arg(&download)
            .arg("--")
            .arg(&pin.source),
        300, // Allow bounded release downloads on slower connections.
    )
    .with_context(|| format!("download component into {}", stage.display()))?;
    let staged = if let Some(archive) = &pin.archive {
        ensure!(
            digest(BufReader::new(open_regular(&download)?), BINARY_LIMIT)?
                .eq_ignore_ascii_case(&archive.sha256),
            "archive SHA-256 mismatch"
        );
        let extracted = stage.join("binary");
        Target::local().shell(
            r#"ulimit -f 1048576 && exec tar -xOf "$1" -- "$2" > "$3""#,
            &[
                download.to_str().context("non-UTF-8 download path")?,
                &archive.member,
                extracted.to_str().context("non-UTF-8 extraction path")?,
            ],
            120, // Bound extraction of a pinned single archive member.
        )?;
        extracted
    } else {
        download
    };
    ensure!(
        verify(&staged, pin)?.status == Status::Ok,
        "release binary SHA-256 mismatch"
    );
    let file = File::open(&staged)?;
    file.set_permissions(fs::Permissions::from_mode(0o755))?;
    file.sync_all()?;
    if let Some(metadata) = managed_fs::regular_file(target)? {
        // A hard link records the original inode before the atomic replacement.
        // Keep existing backups intact if an earlier repair used this slot.
        let backup = managed_fs::backup_path(target)?;
        managed_fs::regular_file(&backup)?;
        ensure!(
            metadata.len() <= BINARY_LIMIT,
            "installed binary exceeds backup size limit"
        );
        let previous = open_regular(target)?;
        if managed_fs::regular_file(&backup)?.is_some() {
            ensure!(
                digest(BufReader::new(open_regular(&backup)?), BINARY_LIMIT)?
                    == digest(BufReader::new(previous), BINARY_LIMIT)?,
                "existing backup differs from the installed binary"
            );
        } else {
            fs::hard_link(target, backup)?;
        }
    }
    fs::rename(&staged, target)?;
    Ok(())
}

// SHA-256, RFC 6234 sections 4.1 and 6.2. Read full blocks and append the
// 0x80 marker, zero padding and big-endian bit length to the final block(s).
pub fn digest(reader: impl Read, limit: u64) -> Result<String> {
    let mut reader = reader.take(limit + 1);
    let mut state = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut total = 0;
    let mut block = [0; 64];
    loop {
        let mut used = 0;
        while used < block.len() {
            match reader.read(&mut block[used..]) {
                Ok(0) => break,
                Ok(read) => used += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
        total += used as u64;
        ensure!(total <= limit, "SHA-256 input exceeds {limit} bytes");
        if used != block.len() {
            block[used..].fill(0);
            block[used] = 0x80;
            if used >= 56 {
                compress(&mut state, &block);
                block.fill(0);
            }
            block[56..].copy_from_slice(&(total * 8).to_be_bytes());
            compress(&mut state, &block);
            break;
        }
        compress(&mut state, &block);
    }
    Ok(state.iter().map(|word| format!("{word:08x}")).collect())
}

fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut words = [0; 64];
    for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(*bytes);
    }
    for i in 16..64 {
        let x = words[i - 15];
        let y = words[i - 2];
        let small0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
        let small1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
        words[i] = words[i - 16]
            .wrapping_add(small0)
            .wrapping_add(words[i - 7])
            .wrapping_add(small1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for (constant, word) in K.into_iter().zip(words) {
        let large1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choose = (e & f) ^ (!e & g);
        let t1 = h
            .wrapping_add(large1)
            .wrapping_add(choose)
            .wrapping_add(constant)
            .wrapping_add(word);
        let large0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let t2 = large0.wrapping_add(majority);
        [a, b, c, d, e, f, g, h] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
    }
    for (word, update) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *word = word.wrapping_add(update);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_lock_uses_a_closed_schema() {
        let example = include_str!("../examples/fleet.lock.example.json");
        assert!(serde_json::from_str::<Lock>(example).is_ok());
        for invalid in [
            example.replace("\"optional\": true", "\"optional\": true, \"unknown\": true"),
            example.replace("\"optional\": true", "\"optional\": true, \"optional\": false"),
            example.replace("\"components\": {", "\"components\": {}, \"components\": {"),
            r#"{"schema_version":"1","components":{"same":{"version":"1","source":"fixture","sha256":"00","binary_name":"tool","optional":true},"same":{"version":"1","source":"fixture","sha256":"00","binary_name":"tool","optional":true}}}"#.into(),
        ] {
            assert!(serde_json::from_str::<Lock>(&invalid).is_err());
        }
    }

    #[test]
    fn sha256_matches_nist_vectors() -> Result<()> {
        for (input, expected) in [
            (
                "",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                "abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                "abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
                "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
            ),
        ] {
            assert_eq!(digest(input.as_bytes(), BINARY_LIMIT)?, expected);
        }
        Ok(())
    }
}
