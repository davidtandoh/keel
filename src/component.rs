use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use keel::reaper::{LeaseRecord, LeaseState};
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    ConfigOptions, HostReport, ProbeResult, adapters, decisions, governor, jobs, managed_fs, probe,
    process::{Target, display_command, shell_word},
    schema, upgrade,
};

/// Component lock file name beside the fleet config.
pub const DEFAULT_LOCK_NAME: &str = "components.lock.yaml";
const LOCK_LIMIT: u64 = 1024 * 1024;
const BINARY_LIMIT: u64 = 1024 * 1024 * 1024;
const MAX_PROBE_TIMEOUT_S: u64 = 5;
const DEFAULT_PROBE_TIMEOUT_S: u64 = 3;
const OWNER_TIMEOUT_S: u64 = 900;
const WRAPPER_TIMEOUT_S: u64 = 7200;
const PROBE_BIN_ALLOWLIST: &[&str] = &[
    "keel",
    "t3",
    "codex",
    "claude",
    "git",
    "gh",
    "tailscale",
    "ssh",
    "uv",
    "mlflow",
    "mise",
    "agy",
    "kiro-cli",
];
/// Shells, interpreters and escalation tools never run from a lockfile.
pub const FORBIDDEN_PROGRAMS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "fish", "ksh", "python", "python3", "perl", "ruby", "node", "env",
    "awk", "sed", "curl", "wget", "rm", "sudo",
];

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
    #[arg(long, conflicts_with_all = ["apply", "execute"])]
    dry_run: bool,
    /// Write a local receipt containing the proposed actions.
    #[arg(long, conflicts_with = "execute")]
    apply: bool,
    /// Enforce all-host safety preflight and delegate upgrades to host owners.
    #[arg(long)]
    execute: bool,
    /// Expected plan_sha256 from the dry-run preview (required with --execute).
    #[arg(long, requires = "execute")]
    plan_hash: Option<String>,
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

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    sha256: String,
    member: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Track {
    #[default]
    Upstream,
    Fork,
}

impl Track {
    fn as_str(self) -> &'static str {
        match self {
            Self::Upstream => "upstream",
            Self::Fork => "fork",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OwnerKind {
    ReleaseArchive,
    Mise,
    /// Method kit that manages its own components through declared commands.
    #[serde(alias = "agent-kit")]
    MethodKit,
    /// Any other host CLI that manages the component through declared commands.
    ExternalCli,
    Wrapper,
}

impl OwnerKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::ReleaseArchive => "release_archive",
            Self::Mise => "mise",
            Self::MethodKit => "method_kit",
            Self::ExternalCli => "external_cli",
            Self::Wrapper => "wrapper",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct AppliesTo {
    #[serde(default)]
    profiles: Vec<String>,
    #[serde(default)]
    os: Vec<String>,
    #[serde(default)]
    capabilities: Vec<schema::Capability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adapter: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ProbeSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    http_health: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout_s: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PinV2 {
    #[serde(default)]
    track: Track,
    version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upstream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fork: Option<String>,
    binary_name: String,
    #[serde(default)]
    optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive: Option<Archive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    applies_to: Option<AppliesTo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    probe: Option<ProbeSpec>,
    #[serde(default)]
    owners: BTreeMap<String, OwnerKind>,
    /// Upgrade steps by host profile or operating system, keyed like `owners`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    upgrade: BTreeMap<String, upgrade::Descriptor>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LockV2 {
    schema_version: String,
    #[serde(deserialize_with = "unique_components_v2")]
    components: BTreeMap<String, PinV2>,
}

enum AnyLock {
    V1(Lock),
    V2(LockV2),
}

#[derive(Deserialize)]
struct VersionHeader {
    schema_version: String,
}

#[derive(Clone)]
pub struct ResolvedPin {
    name: String,
    pin: PinV2,
    effective_track: Track,
    effective_url: String,
}

impl ResolvedPin {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn applies_to_host(&self, fleet: &schema::Fleet, host: &schema::Host) -> bool {
        host_applies(self, fleet, host, None)
    }

    /// Upgrade steps for one host. The host's own checkout path wins for a
    /// component that is scoped to coordinators.
    pub fn descriptor(&self, host: &schema::Host, os: Option<&str>) -> Option<upgrade::Descriptor> {
        let mut descriptor = self.pin.descriptor(&self.name, host.profile, os)?;
        let coordinator = self.pin.applies_to.as_ref().is_some_and(|applies| {
            applies
                .capabilities
                .contains(&schema::Capability::Coordinator)
        });
        if coordinator
            && descriptor.checkout.is_some()
            && let Some(checkout) = &host.coordinator_checkout
        {
            descriptor.checkout = Some(checkout.clone());
        }
        Some(descriptor)
    }

    fn upgradable(&self) -> bool {
        !self.pin.upgrade.is_empty() || self.pin.owners.values().any(|o| *o == OwnerKind::Wrapper)
    }
}

impl PinV2 {
    fn descriptor(
        &self,
        name: &str,
        profile: schema::Profile,
        os: Option<&str>,
    ) -> Option<upgrade::Descriptor> {
        upgrade::for_host(&self.upgrade, profile, os)
            .cloned()
            .or_else(|| {
                (resolve_owner(self, profile, os) == Some(OwnerKind::Wrapper))
                    .then(|| upgrade::Descriptor::conventional_wrapper(name))
            })
    }
}

/// Load one component from a version 2 lock for `keel upgrade`.
pub fn load_component(lock: &Path, fleet: &schema::Fleet, name: &str) -> Result<ResolvedPin> {
    let AnyLock::V2(lock_v2) = load_any(lock)? else {
        bail!("keel upgrade requires a schema_version \"2\" component lockfile");
    };
    resolve_v2(&lock_v2, Some(fleet))?
        .remove(name)
        .with_context(|| format!("component {name} is not declared in {}", lock.display()))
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum DriftStatus {
    InSync,
    VersionDrift,
    CommitDrift,
    SourceDrift,
    UnmanagedHotfix,
    Missing,
    UnavailableHost,
}

impl DriftStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::InSync => "in_sync",
            Self::VersionDrift => "version_drift",
            Self::CommitDrift => "commit_drift",
            Self::SourceDrift => "source_drift",
            Self::UnmanagedHotfix => "unmanaged_hotfix",
            Self::Missing => "missing",
            Self::UnavailableHost => "unavailable_host",
        }
    }
}

#[derive(Clone, Serialize)]
pub struct AdapterAlignment {
    pub slot: String,
    pub choice: String,
    pub component: Option<String>,
    pub aligned: bool,
    pub status: &'static str,
    pub detail: String,
}

fn unique_components<'de, D>(deserializer: D) -> Result<BTreeMap<String, Pin>, D::Error>
where
    D: Deserializer<'de>,
{
    unique_map(deserializer)
}

fn unique_components_v2<'de, D>(deserializer: D) -> Result<BTreeMap<String, PinV2>, D::Error>
where
    D: Deserializer<'de>,
{
    unique_map(deserializer)
}

fn unique_map<'de, D, V>(deserializer: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct Components<V>(std::marker::PhantomData<V>);

    impl<'de, V: Deserialize<'de>> Visitor<'de> for Components<V> {
        type Value = BTreeMap<String, V>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a map of unique component names")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut components = BTreeMap::new();
            while let Some((name, pin)) = map.next_entry::<String, V>()? {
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

    deserializer.deserialize_map(Components(std::marker::PhantomData))
}

fn read_lock_text(path: &Path) -> Result<(String, bool)> {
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
    let is_json = path
        .extension()
        .is_some_and(|extension| extension == "json");
    if !is_json {
        schema::check_yaml_structure(text, true)?;
    }
    Ok((text.to_owned(), is_json))
}

fn valid_binary_name(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn valid_hex_64(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_non_placeholder_hex_64(hash: &str) -> bool {
    valid_hex_64(hash) && hash.bytes().any(|byte| byte != b'0')
}

fn valid_profile_token(profile: &str) -> bool {
    matches!(
        profile,
        "station" | "laptop" | "linux_worker" | "linux-worker"
    )
}

fn valid_owner_key(key: &str) -> bool {
    valid_profile_token(key) || matches!(key, "darwin" | "linux")
}

fn valid_loopback_http(url: &str) -> bool {
    if url.len() > 512
        || url.contains(['@', '\\', '?', '#'])
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
        || url.split('/').any(|part| part == "..")
    {
        return false;
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host_port = authority
        .strip_prefix("127.0.0.1:")
        .or_else(|| authority.strip_prefix("localhost:"));
    let Some(port) = host_port else {
        return false;
    };
    let valid_port = !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p != 0);
    let valid_path = path.is_empty()
        || path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_'));
    valid_port && valid_path
}

fn valid_probe_command(argv: &[String], binary_name: &str) -> bool {
    if argv.is_empty() || argv.len() > 8 {
        return false;
    }
    let bin = &argv[0];
    if !valid_binary_name(bin) || bin.starts_with('-') {
        return false;
    }
    if FORBIDDEN_PROGRAMS.contains(&bin.as_str()) {
        return false;
    }
    if bin != binary_name && !PROBE_BIN_ALLOWLIST.contains(&bin.as_str()) {
        return false;
    }
    argv[1..].iter().all(|arg| {
        !arg.is_empty()
            && arg.len() <= 256
            && !arg.chars().any(char::is_control)
            && !arg.contains([';', '&', '|', '$', '`', '>', '<', '\n', '\r'])
    })
}

fn validate_v1_lock(lock: &Lock) -> Result<()> {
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
            valid_binary_name(&pin.binary_name),
            "component {name}: binary_name must be a single filename"
        );
        ensure!(
            valid_hex_64(&pin.sha256),
            "component {name}: sha256 must contain 64 hexadecimal digits"
        );
    }
    Ok(())
}

fn validate_v2_lock_structure(lock: &LockV2) -> Result<()> {
    ensure!(
        lock.schema_version == "2",
        "component schema_version must be \"2\""
    );
    ensure!(!lock.components.is_empty(), "component lock has no pins");
    for (name, pin) in &lock.components {
        ensure!(
            schema::valid_agent_profile_id(name)
                && !name.starts_with('.')
                && !name.starts_with('-'),
            "component {name}: invalid component name"
        );
        ensure!(
            !pin.version.trim().is_empty()
                && !pin.version.chars().any(char::is_control)
                && (version_key(&pin.version).is_some() || upgrade::valid_sha(&pin.version)),
            "component {name}: version must be a version or commit SHA"
        );
        if let Some(commit) = &pin.commit {
            ensure!(
                upgrade::valid_sha(commit),
                "component {name}: commit must be a 40-character lowercase SHA"
            );
        }
        if let Some(sha256) = &pin.sha256 {
            ensure!(
                valid_hex_64(sha256),
                "component {name}: sha256 must contain 64 hexadecimal digits"
            );
        }
        if pin
            .owners
            .values()
            .any(|owner| *owner == OwnerKind::ReleaseArchive)
        {
            let sha256 = pin.sha256.as_deref().with_context(|| {
                format!("component {name}: release_archive owner requires sha256")
            })?;
            ensure!(
                valid_non_placeholder_hex_64(sha256),
                "component {name}: release_archive requires a non-placeholder sha256"
            );
        }
        if let Some(upstream) = &pin.upstream {
            ensure!(
                schema::valid_source_url(upstream),
                "component {name}: upstream must be a valid URL without whitespace, control chars, or credentials"
            );
        }
        if let Some(fork) = &pin.fork {
            ensure!(
                schema::valid_source_url(fork),
                "component {name}: fork must be a valid URL without whitespace, control chars, or credentials"
            );
        }
        ensure!(
            valid_binary_name(&pin.binary_name),
            "component {name}: binary_name must be a single filename"
        );
        if let Some(archive) = &pin.archive {
            validate_archive(archive)?;
        }
        if let Some(applies) = &pin.applies_to {
            for profile in &applies.profiles {
                ensure!(
                    valid_profile_token(profile),
                    "component {name}: invalid applies_to profile {profile}"
                );
            }
            for os in &applies.os {
                ensure!(
                    matches!(os.to_ascii_lowercase().as_str(), "darwin" | "linux"),
                    "component {name}: invalid applies_to os {os}"
                );
            }
            if let Some(adapter) = &applies.adapter {
                let (slot, choice) = adapter.split_once('=').with_context(|| {
                    format!("component {name}: applies_to.adapter must use slot=choice format")
                })?;
                ensure!(
                    matches!(slot, "glass" | "session_backend" | "front_door" | "voice")
                        && schema::valid_agent_profile_id(choice),
                    "component {name}: invalid applies_to.adapter {adapter}"
                );
            }
        }
        if let Some(probe) = &pin.probe {
            if let Some(timeout) = probe.timeout_s {
                ensure!(
                    (1..=MAX_PROBE_TIMEOUT_S).contains(&timeout),
                    "component {name}: probe.timeout_s must be between 1 and {MAX_PROBE_TIMEOUT_S}"
                );
            }
            if let Some(command) = &probe.command {
                ensure!(
                    valid_probe_command(command, &pin.binary_name),
                    "component {name}: probe.command must use an allowlisted safe binary"
                );
            }
            if let Some(http_health) = &probe.http_health {
                ensure!(
                    valid_loopback_http(http_health),
                    "component {name}: probe.http_health must be a loopback http://127.0.0.1:<port> or http://localhost:<port> URL"
                );
            }
        }
        for key in pin.owners.keys() {
            ensure!(
                valid_owner_key(key),
                "component {name}: invalid owner target key {key}"
            );
        }
        for (key, descriptor) in &pin.upgrade {
            ensure!(
                valid_owner_key(key),
                "component {name}: invalid upgrade target key {key}"
            );
            descriptor.validate(name, key)?;
        }
    }
    Ok(())
}

fn resolve_v2(
    lock: &LockV2,
    fleet: Option<&schema::Fleet>,
) -> Result<BTreeMap<String, ResolvedPin>> {
    let mut resolved = BTreeMap::new();
    for (name, pin) in &lock.components {
        let override_entry = fleet.and_then(|f| f.source_override.get(name));
        let effective_track = match override_entry.and_then(|o| o.track.as_deref()) {
            Some("fork") => Track::Fork,
            Some("upstream") => Track::Upstream,
            Some(other) => bail!("component {name}: invalid source_override track {other}"),
            None => pin.track,
        };
        let effective_url = match effective_track {
            Track::Fork => {
                let fork = override_entry
                    .and_then(|o| o.fork.as_deref())
                    .or(pin.fork.as_deref())
                    .with_context(|| {
                        format!(
                            "component {name}: track is \"fork\" without a valid fork URL (never falling back to upstream)"
                        )
                    })?;
                ensure!(
                    schema::valid_source_url(fork),
                    "component {name}: invalid fork URL"
                );
                fork.to_owned()
            }
            Track::Upstream => {
                let upstream = pin.upstream.as_deref().with_context(|| {
                    format!("component {name}: track is \"upstream\" without an upstream URL")
                })?;
                ensure!(
                    schema::valid_source_url(upstream),
                    "component {name}: invalid upstream URL"
                );
                upstream.to_owned()
            }
        };
        resolved.insert(
            name.clone(),
            ResolvedPin {
                name: name.clone(),
                pin: pin.clone(),
                effective_track,
                effective_url,
            },
        );
    }
    Ok(resolved)
}

fn load_any(path: &Path) -> Result<AnyLock> {
    let (text, is_json) = read_lock_text(path)?;
    let header: VersionHeader = if is_json {
        serde_json::from_str(&text).context("parse component lock")?
    } else {
        serde_yaml_ng::from_str(&text).context("parse component lock")?
    };
    match header.schema_version.as_str() {
        "1" => {
            let lock: Lock = if is_json {
                serde_json::from_str(&text).context("parse component lock")?
            } else {
                serde_yaml_ng::from_str(&text).context("parse component lock")?
            };
            validate_v1_lock(&lock)?;
            Ok(AnyLock::V1(lock))
        }
        "2" => {
            let lock: LockV2 = if is_json {
                serde_json::from_str(&text).context("parse component lock")?
            } else {
                serde_yaml_ng::from_str(&text).context("parse component lock")?
            };
            validate_v2_lock_structure(&lock)?;
            Ok(AnyLock::V2(lock))
        }
        other => bail!("component schema_version must be \"1\" or \"2\" (got {other:?})"),
    }
}

fn load(path: &Path) -> Result<Lock> {
    match load_any(path)? {
        AnyLock::V1(lock) => Ok(lock),
        AnyLock::V2(_) => bail!("this operation requires a schema_version \"1\" lockfile"),
    }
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
    match load_any(&options.lock)? {
        AnyLock::V1(lock) => run_lock_v1(lock, options, list, out),
        AnyLock::V2(lock) => run_lock_v2(lock, options, list, out),
    }
}

fn run_lock_v1(lock: Lock, options: Options, list: bool, out: &mut impl Write) -> Result<ExitCode> {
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

fn run_lock_v2(
    lock: LockV2,
    options: Options,
    list: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let resolved = resolve_v2(&lock, None)?;
    if list {
        if options.json {
            crate::json(out, &lock)?;
        } else {
            for (name, item) in &resolved {
                writeln!(
                    out,
                    "{name}\t{}\t{}\t{}\t{}\t{}\t{}",
                    item.effective_track.as_str(),
                    item.pin.version,
                    item.pin.sha256.as_deref().unwrap_or("-"),
                    item.effective_url,
                    item.pin.binary_name,
                    if item.pin.optional {
                        "optional"
                    } else {
                        "required"
                    }
                )?;
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    let mut report = BTreeMap::new();
    let mut failed = false;
    for (name, item) in &resolved {
        let path = options.bin_dir.join(&item.pin.binary_name);
        let actual_sha256 = match crate::input::open_regular(
            &path,
            std::fs::OpenOptions::new().read(true),
            false,
        ) {
            Ok(file) => Some(digest(BufReader::new(file), BINARY_LIMIT)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let status = match (&actual_sha256, item.pin.sha256.as_deref()) {
            (Some(actual), Some(expected)) if actual.eq_ignore_ascii_case(expected) => Status::Ok,
            (Some(_), Some(_)) => Status::DigestMismatch,
            (Some(_), None) => Status::Ok,
            (None, _) => Status::Missing,
        };
        failed |=
            status == Status::DigestMismatch || (status == Status::Missing && !item.pin.optional);
        let status_label = match status {
            Status::Ok => "ok",
            Status::Missing => "missing",
            Status::DigestMismatch => "digest_mismatch",
        };
        report.insert(
            name.clone(),
            serde_json::json!({
                "track": item.effective_track,
                "version": item.pin.version,
                "commit": item.pin.commit,
                "sha256": item.pin.sha256,
                "source_url": item.effective_url,
                "binary_name": item.pin.binary_name,
                "optional": item.pin.optional,
                "status": status_label,
                "actual_sha256": actual_sha256,
            }),
        );
    }
    if options.json {
        crate::json(
            out,
            &serde_json::json!({"schema_version": lock.schema_version, "components": report}),
        )?;
    } else {
        for (name, entry) in &report {
            writeln!(
                out,
                "{name}\t{}",
                entry["status"].as_str().unwrap_or("unknown")
            )?;
        }
    }
    Ok(crate::exit(failed))
}

#[derive(Serialize)]
struct DriftRemediationPlan<'a> {
    status: &'static str,
    receipt_path: PathBuf,
    plan_sha256: String,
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
struct PinHostDriftV2 {
    host: String,
    tool: String,
    classification: &'static str,
    expected_pin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_commit: Option<String>,
    expected_track: &'static str,
    expected_source_url: String,
    observed: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    observed_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    observed_source_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner_command: Option<String>,
    remediation_command: String,
}

#[derive(Serialize)]
struct PinResultV2 {
    host: String,
    tool: String,
    classification: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<&'static str>,
}

#[derive(Serialize)]
struct CrossHostDrift {
    tool: String,
    versions_by_host: BTreeMap<String, String>,
}

fn check_pins(options: CheckPinsOptions, out: &mut impl Write) -> Result<ExitCode> {
    match load_any(&options.lock)? {
        AnyLock::V1(lock) => check_pins_v1(lock, options, out),
        AnyLock::V2(lock) => check_pins_v2(lock, options, out),
    }
}

fn check_pins_v1(lock: Lock, options: CheckPinsOptions, out: &mut impl Write) -> Result<ExitCode> {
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
                    let command = remediation_sync_command(config, &options.lock, tool);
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

fn remediation_sync_command(config: &Path, lock: &Path, tool: &str) -> String {
    [
        "keel",
        "component",
        "sync",
        "--config",
        &config.to_string_lossy(),
        "--lock",
        &lock.to_string_lossy(),
        "--tool",
        tool,
    ]
    .into_iter()
    .map(shell_word)
    .collect::<Vec<_>>()
    .join(" ")
}

fn extra_tool_names(resolved: &BTreeMap<String, ResolvedPin>) -> Vec<&str> {
    let mut names = BTreeSet::new();
    for item in resolved.values() {
        names.insert(item.pin.binary_name.as_str());
        if let Some(probe) = &item.pin.probe
            && let Some(command) = &probe.command
            && let Some(bin) = command.first()
        {
            names.insert(bin.as_str());
        }
    }
    names.into_iter().collect()
}

fn profile_label(profile: schema::Profile) -> &'static str {
    match profile {
        schema::Profile::Station => "station",
        schema::Profile::LinuxWorker => "linux_worker",
        schema::Profile::Laptop => "laptop",
    }
}

fn profile_matches(applies: Option<&AppliesTo>, profile: schema::Profile) -> bool {
    let Some(applies) = applies else {
        return true;
    };
    if applies.profiles.is_empty() {
        return true;
    }
    let normalized = profile_label(profile);
    let hyphenated = match profile {
        schema::Profile::LinuxWorker => "linux-worker",
        _ => normalized,
    };
    applies
        .profiles
        .iter()
        .any(|entry| entry == normalized || entry == hyphenated)
}

fn os_matches(applies: Option<&AppliesTo>, os: &str) -> bool {
    let Some(applies) = applies else {
        return true;
    };
    if applies.os.is_empty() {
        return true;
    }
    let os_lower = os.to_ascii_lowercase();
    applies
        .os
        .iter()
        .any(|entry| entry.to_ascii_lowercase() == os_lower)
}

fn capabilities_match(
    applies: Option<&AppliesTo>,
    capabilities: &BTreeSet<schema::Capability>,
) -> bool {
    let Some(applies) = applies else {
        return true;
    };
    applies
        .capabilities
        .iter()
        .all(|required| capabilities.contains(required))
}

fn effective_session_backend(
    fleet: &schema::Fleet,
    host: &schema::Host,
) -> schema::SessionBackendKind {
    host.session_backend
        .as_ref()
        .or(fleet.session_backend.as_ref())
        .map_or(schema::SessionBackendKind::Auto, |cfg| cfg.default)
}

fn canonical_choice<'a>(slot: &str, choice: &'a str) -> &'a str {
    match (slot, choice) {
        ("front_door", crate::front_door::LEGACY_PROGRAM) => {
            schema::FrontDoorAdapter::ExternalRelay.as_str()
        }
        _ => choice,
    }
}

fn adapter_selector_matches(adapter: &str, fleet: &schema::Fleet, host: &schema::Host) -> bool {
    let Some((slot, choice)) = adapter.split_once('=') else {
        return false;
    };
    match slot {
        "glass" => {
            let active = fleet
                .glass
                .as_ref()
                .map_or("terminal", |glass| match glass.adapter {
                    schema::GlassAdapter::Omnigent => "omnigent",
                    schema::GlassAdapter::T3code => "t3code",
                    schema::GlassAdapter::Herdr => "herdr",
                    schema::GlassAdapter::Terminal => "terminal",
                });
            active == choice
        }
        "session_backend" => match effective_session_backend(fleet, host) {
            schema::SessionBackendKind::Herdr => choice == "herdr",
            schema::SessionBackendKind::Rex => choice == "rex",
            schema::SessionBackendKind::Tmux => choice == "tmux",
            schema::SessionBackendKind::Auto | schema::SessionBackendKind::None => false,
        },
        "front_door" => fleet
            .front_door
            .as_ref()
            .is_some_and(|fd| fd.enabled && canonical_choice(slot, choice) == fd.adapter.as_str()),
        "voice" => fleet
            .voice
            .as_ref()
            .is_some_and(|voice| voice.enabled && choice == "keel-ui-webrtc"),
        _ => false,
    }
}

fn host_applies(
    item: &ResolvedPin,
    fleet: &schema::Fleet,
    host: &schema::Host,
    observed_os: Option<&str>,
) -> bool {
    let applies = item.pin.applies_to.as_ref();
    if !profile_matches(applies, host.profile) {
        return false;
    }
    if !capabilities_match(applies, &host.capabilities) {
        return false;
    }
    if let Some(os) = observed_os
        && !os_matches(applies, os)
    {
        return false;
    }
    if let Some(adapter) = applies.and_then(|a| a.adapter.as_deref()) {
        return adapter_selector_matches(adapter, fleet, host);
    }
    true
}

fn pin_required_on_host(item: &ResolvedPin, fleet: &schema::Fleet, host: &schema::Host) -> bool {
    if !item.pin.optional {
        return true;
    }
    item.pin
        .applies_to
        .as_ref()
        .and_then(|a| a.adapter.as_deref())
        .is_some_and(|adapter| adapter_selector_matches(adapter, fleet, host))
}

fn resolve_owner(pin: &PinV2, profile: schema::Profile, os: Option<&str>) -> Option<OwnerKind> {
    upgrade::for_host(&pin.owners, profile, os).copied()
}

fn target_ref(pin: &PinV2) -> &str {
    pin.commit.as_deref().unwrap_or(&pin.version)
}

/// The exact owner command for one host. It is empty when the owner needs a
/// declared upgrade command and the lock has none, which blocks `--execute`.
fn owner_command(
    owner: OwnerKind,
    tool: &str,
    pin: &PinV2,
    profile: schema::Profile,
    os: Option<&str>,
) -> Vec<String> {
    let descriptor = pin.descriptor(tool, profile, os);
    match owner {
        OwnerKind::Mise => vec![
            "mise".into(),
            "install".into(),
            format!("{tool}@{}", pin.version),
        ],
        OwnerKind::MethodKit | OwnerKind::ExternalCli => descriptor
            .and_then(|descriptor| descriptor.apply)
            .map(|argv| upgrade::expand(&argv, tool, target_ref(pin)))
            .unwrap_or_default(),
        OwnerKind::Wrapper => descriptor
            .and_then(|descriptor| descriptor.wrapper)
            .map(|wrapper| vec![wrapper, target_ref(pin).to_owned()])
            .unwrap_or_default(),
        OwnerKind::ReleaseArchive => vec![
            "keel".into(),
            "component".into(),
            "install".into(),
            "--tool".into(),
            tool.into(),
            "--apply".into(),
        ],
    }
}

fn owner_command_text(argv: &[String]) -> String {
    if argv.is_empty() {
        "unconfigured_owner".into()
    } else {
        display_command(argv)
    }
}

fn rollback_hint(
    owner: OwnerKind,
    tool: &str,
    pin: &PinV2,
    descriptor: Option<&upgrade::Descriptor>,
    old_ref: Option<&str>,
) -> String {
    match owner {
        OwnerKind::Mise => match old_ref {
            Some(prev) => format!("mise use {tool}@{prev}"),
            None => format!("mise install {tool}@<previous>"),
        },
        OwnerKind::MethodKit | OwnerKind::ExternalCli | OwnerKind::Wrapper => descriptor
            .and_then(|descriptor| descriptor.rollback_hint(tool, target_ref(pin), old_ref))
            .unwrap_or_else(|| "manual_rollback_required".into()),
        OwnerKind::ReleaseArchive => format!("restore {}.bak", pin.binary_name),
    }
}

fn normalize_source_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    trimmed
        .strip_suffix(".git")
        .unwrap_or(trimmed)
        .to_ascii_lowercase()
}

fn origin_matches(observed_origin: &str, expected_track: Track, expected_url: &str) -> bool {
    let trimmed = observed_origin.trim();
    if trimmed.eq_ignore_ascii_case("upstream") {
        return expected_track == Track::Upstream;
    }
    if trimmed.eq_ignore_ascii_case("fork") {
        return expected_track == Track::Fork;
    }
    normalize_source_url(trimmed) == normalize_source_url(expected_url)
}

fn versions_equal(expected: &str, observed: &str) -> bool {
    if expected == observed {
        return true;
    }
    match (version_key(expected), version_key(observed)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn find_tool<'a>(system: &'a probe::System, item: &ResolvedPin) -> Option<&'a probe::Tool> {
    let lookup = |name: &str| {
        system
            .tools
            .as_ref()
            .and_then(|tools| tools.get(name))
            .or_else(|| {
                system
                    .extra_tools
                    .as_ref()
                    .and_then(|tools| tools.get(name))
            })
    };
    lookup(&item.name)
        .filter(|tool| tool.present)
        .or_else(|| lookup(&item.pin.binary_name).filter(|tool| tool.present))
        .or_else(|| {
            item.pin
                .probe
                .as_ref()
                .and_then(|probe| probe.command.as_ref())
                .and_then(|cmd| cmd.first())
                .and_then(|bin| lookup(bin).filter(|tool| tool.present))
        })
}

fn classify_tool(
    item: &ResolvedPin,
    tool: Option<&probe::Tool>,
) -> (DriftStatus, String, Option<String>, Option<String>) {
    let Some(tool) = tool.filter(|tool| tool.present) else {
        return (DriftStatus::Missing, "missing".into(), None, None);
    };
    let obs_ver = tool
        .version
        .as_deref()
        .map(|value| observed_version(value).0.to_owned())
        .unwrap_or_else(|| "present".into());
    let obs_commit = tool.commit.clone();
    let obs_origin = tool.origin.clone();

    if tool.manifest_parity == Some(false) {
        return (
            DriftStatus::UnmanagedHotfix,
            obs_ver,
            obs_commit,
            obs_origin,
        );
    }
    if let Some(origin) = &obs_origin
        && !origin_matches(origin, item.effective_track, &item.effective_url)
    {
        return (DriftStatus::SourceDrift, obs_ver, obs_commit, obs_origin);
    }
    if let Some(expected_commit) = &item.pin.commit {
        match obs_commit.as_deref() {
            Some(actual) if actual == expected_commit => {}
            Some(actual) => {
                return (
                    DriftStatus::CommitDrift,
                    actual.to_owned(),
                    obs_commit,
                    obs_origin,
                );
            }
            None => {
                return (
                    DriftStatus::CommitDrift,
                    "unverified_commit".into(),
                    obs_commit,
                    obs_origin,
                );
            }
        }
    }
    if !versions_equal(&item.pin.version, &obs_ver) {
        return (DriftStatus::VersionDrift, obs_ver, obs_commit, obs_origin);
    }
    (DriftStatus::InSync, obs_ver, obs_commit, obs_origin)
}

fn compute_adapter_alignment(
    fleet: &schema::Fleet,
    resolved: &BTreeMap<String, ResolvedPin>,
    host_statuses: &[(String, String, DriftStatus)],
    local_report: Option<&adapters::Report>,
) -> Vec<AdapterAlignment> {
    let mut rows = Vec::new();
    let mut active_selectors: Vec<(&str, &str)> = Vec::new();
    if let Some(glass) = &fleet.glass
        && glass.adapter != schema::GlassAdapter::Terminal
    {
        let choice = match glass.adapter {
            schema::GlassAdapter::Omnigent => "omnigent",
            schema::GlassAdapter::T3code => "t3code",
            schema::GlassAdapter::Herdr => "herdr",
            schema::GlassAdapter::Terminal => "terminal",
        };
        active_selectors.push(("glass", choice));
    }
    if let Some(session_cfg) = &fleet.session_backend {
        match session_cfg.default {
            schema::SessionBackendKind::Herdr => {
                active_selectors.push(("session_backend", "herdr"))
            }
            schema::SessionBackendKind::Rex => active_selectors.push(("session_backend", "rex")),
            _ => {}
        }
    }
    if let Some(door) = fleet.front_door.as_ref().filter(|door| door.enabled) {
        active_selectors.push(("front_door", door.adapter.as_str()));
    }
    if fleet.voice.as_ref().is_some_and(|voice| voice.enabled) {
        active_selectors.push(("voice", "keel-ui-webrtc"));
    }

    for (slot, choice) in active_selectors {
        let matching_pin = resolved.values().find(|item| {
            item.pin
                .applies_to
                .as_ref()
                .and_then(|a| a.adapter.as_deref())
                .and_then(|selector| selector.split_once('='))
                .is_some_and(|(key, value)| key == slot && canonical_choice(key, value) == choice)
                || canonical_choice(slot, &item.name) == choice
        });
        let local_unavailable = local_report.is_some_and(|report| {
            report.adapters.iter().any(|adapter| {
                adapter.slot == slot
                    && adapter.choice == Some(choice)
                    && matches!(
                        adapter.status,
                        adapters::Status::Unavailable | adapters::Status::PolicyViolation
                    )
            })
        });
        let Some(pin) = matching_pin else {
            if matches!(slot, "glass" | "session_backend") {
                rows.push(AdapterAlignment {
                    slot: slot.into(),
                    choice: choice.into(),
                    component: None,
                    aligned: false,
                    status: "unpinned",
                    detail: format!(
                        "Selected {slot} adapter '{choice}' has no pin in component lockfile"
                    ),
                });
            }
            continue;
        };
        let drifted_hosts: Vec<_> = host_statuses
            .iter()
            .filter(|(_, tool, status)| tool == &pin.name && *status != DriftStatus::InSync)
            .map(|(host, _, status)| format!("{host}:{}", status.as_str()))
            .collect();
        if local_unavailable || !drifted_hosts.is_empty() {
            let detail = if local_unavailable && drifted_hosts.is_empty() {
                format!("Local executable for {slot} adapter '{choice}' is missing or failed probe")
            } else if local_unavailable {
                format!(
                    "Adapter '{choice}' local probe failed and fleet hosts drifted: {}",
                    drifted_hosts.join(", ")
                )
            } else {
                format!(
                    "Adapter '{choice}' drifted across fleet hosts: {}",
                    drifted_hosts.join(", ")
                )
            };
            rows.push(AdapterAlignment {
                slot: slot.into(),
                choice: choice.into(),
                component: Some(pin.name.clone()),
                aligned: false,
                status: "mismatch",
                detail,
            });
        } else {
            rows.push(AdapterAlignment {
                slot: slot.into(),
                choice: choice.into(),
                component: Some(pin.name.clone()),
                aligned: true,
                status: "aligned",
                detail: format!("Selected {slot} adapter '{choice}' matches pinned artifact"),
            });
        }
    }
    rows
}

pub fn check_adapter_alignment(
    fleet: &schema::Fleet,
    local_report: &adapters::Report,
    lock_path: &Path,
) -> Result<Vec<AdapterAlignment>> {
    let resolved = match load_any(lock_path)? {
        AnyLock::V2(lock) => resolve_v2(&lock, Some(fleet))?,
        AnyLock::V1(lock) => {
            let mut converted = BTreeMap::new();
            for (name, pin) in &lock.components {
                converted.insert(
                    name.clone(),
                    ResolvedPin {
                        name: name.clone(),
                        pin: PinV2 {
                            track: Track::Upstream,
                            version: pin.version.clone(),
                            commit: None,
                            sha256: Some(pin.sha256.clone()),
                            upstream: Some(pin.source.clone()),
                            fork: None,
                            binary_name: pin.binary_name.clone(),
                            optional: pin.optional,
                            archive: pin.archive.clone(),
                            applies_to: None,
                            probe: None,
                            owners: BTreeMap::new(),
                            upgrade: BTreeMap::new(),
                        },
                        effective_track: Track::Upstream,
                        effective_url: pin.source.clone(),
                    },
                );
            }
            converted
        }
    };
    Ok(compute_adapter_alignment(
        fleet,
        &resolved,
        &[],
        Some(local_report),
    ))
}

fn check_pins_v2(
    lock: LockV2,
    options: CheckPinsOptions,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let mut host_drift = Vec::new();
    let mut cross_host_drift = Vec::new();
    let mut unavailable_hosts = Vec::new();
    let mut results = Vec::new();
    let mut adapter_alignment = Vec::new();

    if let Some(config) = &options.config {
        let fleet = schema::load(config)?;
        let resolved = resolve_v2(&lock, Some(&fleet))?;
        let extra = extra_tool_names(&resolved);
        let reports = crate::status_reports_for_tools(Some(&fleet), &extra);
        let mut status_index = Vec::new();

        for report in &reports {
            if matches!(report.result, ProbeResult::Unavailable { .. }) {
                unavailable_hosts.push(report.id.clone());
            }
        }

        for (tool, item) in &resolved {
            let mut versions_by_host = BTreeMap::new();
            for report in &reports {
                let Some(host_cfg) = fleet.hosts.get(&report.id) else {
                    continue;
                };
                match &report.result {
                    ProbeResult::Unavailable { .. } => {
                        if host_applies(item, &fleet, host_cfg, None)
                            && pin_required_on_host(item, &fleet, host_cfg)
                        {
                            let owner = resolve_owner(&item.pin, host_cfg.profile, None);
                            let cmd = remediation_sync_command(config, &options.lock, tool);
                            host_drift.push(PinHostDriftV2 {
                                host: report.id.clone(),
                                tool: tool.clone(),
                                classification: DriftStatus::UnavailableHost.as_str(),
                                expected_pin: item.pin.version.clone(),
                                expected_commit: item.pin.commit.clone(),
                                expected_track: item.effective_track.as_str(),
                                expected_source_url: item.effective_url.clone(),
                                observed: "unavailable_host".into(),
                                observed_commit: None,
                                observed_source_url: None,
                                owner: owner.map(OwnerKind::as_str),
                                owner_command: owner.map(|o| {
                                    owner_command_text(&owner_command(
                                        o,
                                        tool,
                                        &item.pin,
                                        host_cfg.profile,
                                        None,
                                    ))
                                }),
                                remediation_command: cmd,
                            });
                            status_index.push((
                                report.id.clone(),
                                tool.clone(),
                                DriftStatus::UnavailableHost,
                            ));
                            results.push(PinResultV2 {
                                host: report.id.clone(),
                                tool: tool.clone(),
                                classification: DriftStatus::UnavailableHost.as_str(),
                                owner: owner.map(OwnerKind::as_str),
                            });
                        }
                    }
                    ProbeResult::Available { data } => {
                        if !host_applies(item, &fleet, host_cfg, Some(&data.os)) {
                            continue;
                        }
                        let owner = resolve_owner(&item.pin, host_cfg.profile, Some(&data.os));
                        let observed_tool = find_tool(data, item);
                        let (classification, obs_ver, obs_commit, obs_origin) =
                            classify_tool(item, observed_tool);
                        if classification == DriftStatus::Missing
                            && !pin_required_on_host(item, &fleet, host_cfg)
                        {
                            continue;
                        }
                        status_index.push((report.id.clone(), tool.clone(), classification));
                        results.push(PinResultV2 {
                            host: report.id.clone(),
                            tool: tool.clone(),
                            classification: classification.as_str(),
                            owner: owner.map(OwnerKind::as_str),
                        });
                        if classification != DriftStatus::InSync {
                            let cmd = remediation_sync_command(config, &options.lock, tool);
                            host_drift.push(PinHostDriftV2 {
                                host: report.id.clone(),
                                tool: tool.clone(),
                                classification: classification.as_str(),
                                expected_pin: item.pin.version.clone(),
                                expected_commit: item.pin.commit.clone(),
                                expected_track: item.effective_track.as_str(),
                                expected_source_url: item.effective_url.clone(),
                                observed: obs_ver.clone(),
                                observed_commit: obs_commit.clone(),
                                observed_source_url: obs_origin.clone(),
                                owner: owner.map(OwnerKind::as_str),
                                owner_command: owner.map(|o| {
                                    owner_command_text(&owner_command(
                                        o,
                                        tool,
                                        &item.pin,
                                        host_cfg.profile,
                                        Some(&data.os),
                                    ))
                                }),
                                remediation_command: cmd,
                            });
                        }
                        let fingerprint = format!(
                            "{}|{}|{}",
                            obs_ver,
                            obs_commit.as_deref().unwrap_or("-"),
                            obs_origin.as_deref().unwrap_or("-")
                        );
                        versions_by_host.insert(report.id.clone(), fingerprint);
                    }
                }
            }
            let distinct: BTreeSet<_> = versions_by_host.values().collect();
            if distinct.len() > 1 {
                cross_host_drift.push(CrossHostDrift {
                    tool: tool.clone(),
                    versions_by_host,
                });
            }
        }
        let local_report = adapters::report(&fleet, config, adapters::Mode::Check);
        adapter_alignment =
            compute_adapter_alignment(&fleet, &resolved, &status_index, Some(&local_report));
    } else {
        resolve_v2(&lock, None)?;
    }

    let drifted = !host_drift.is_empty()
        || !cross_host_drift.is_empty()
        || !unavailable_hosts.is_empty()
        || adapter_alignment.iter().any(|row| !row.aligned);
    let status = if drifted { "drifted" } else { "ok" };
    if options.json {
        crate::json(
            out,
            &serde_json::json!({
                "schema_version": "2",
                "status": status,
                "pins_checked": lock.components.len(),
                "host_drift": host_drift,
                "cross_host_drift": cross_host_drift,
                "adapter_alignment": adapter_alignment,
                "unavailable_hosts": unavailable_hosts,
                "results": results,
            }),
        )?;
    } else {
        writeln!(
            out,
            "{status}: {} pins checked, {} host differences, {} cross-host differences, {} adapter mismatches",
            lock.components.len(),
            host_drift.len(),
            cross_host_drift.len(),
            adapter_alignment.iter().filter(|row| !row.aligned).count(),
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
    let parts: Vec<_> = core.split('.').collect();
    let mut numbers = [0; 4];
    let mut dot_prerelease = None;
    let mut numeric_count = 0usize;
    for (index, number) in parts.iter().enumerate() {
        if number.is_empty() {
            return None;
        }
        if number.bytes().all(|byte| byte.is_ascii_digit()) {
            *numbers.get_mut(index)? = number.parse().ok()?;
            numeric_count += 1;
        } else if index + 1 == parts.len()
            && suffix.is_none()
            && numeric_count >= 2
            && number.bytes().all(|byte| byte.is_ascii_alphanumeric())
        {
            dot_prerelease = Some(Identifier::Label((*number).to_owned()));
        } else {
            return None;
        }
    }
    let mut prerelease: Vec<Identifier> = suffix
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
    if let Some(label) = dot_prerelease {
        prerelease.push(label);
    }
    Some(Version {
        numbers,
        release: suffix.is_none() && prerelease.is_empty(),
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
    managed: Option<&ResolvedPin>,
) -> Option<ToolDrift<'a>> {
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
            .map(|control| control.host.as_str())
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
                        && component.applies_to_host(fleet, &fleet.hosts[host.id]) =>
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
            managed.map_or(tool, ResolvedPin::name),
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
    reports: &'a [HostReport<probe::System>],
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
    // `keel upgrade` reads this lock by default, so its suggestions do too.
    let components = (!config.is_empty())
        .then(|| Path::new(config).with_file_name(DEFAULT_LOCK_NAME))
        .and_then(|lock| match load_any(&lock).ok()? {
            AnyLock::V2(lock) => resolve_v2(&lock, Some(fleet)).ok(),
            AnyLock::V1(_) => None,
        })
        .unwrap_or_default();
    let managed = |name: &str| {
        components
            .values()
            .find(|item| (item.name == name || item.pin.binary_name == name) && item.upgradable())
    };
    let tools = probe::TOOLS
        .iter()
        .copied()
        .filter(|name| tool.is_none_or(|tool| tool == *name))
        .filter_map(|name| {
            Some((
                name,
                tool_drift(name, fleet, &systems, config, managed(name))?,
            ))
        })
        .collect();
    (tools, unavailable_hosts)
}

#[derive(Clone, Serialize)]
struct PlannedHostStep {
    host: String,
    profile: &'static str,
    os: String,
    tool: String,
    classification: &'static str,
    effective_track: &'static str,
    effective_source_url: String,
    target_ref: String,
    old_ref: Option<String>,
    old_source_url: Option<String>,
    owner: Option<OwnerKind>,
    argv: Vec<String>,
    command: String,
    rollback_hint: String,
}

#[derive(Serialize)]
struct SyncPlanV2 {
    schema_version: &'static str,
    status: &'static str,
    receipt_path: PathBuf,
    plan_sha256: String,
    targets: Vec<PlannedHostStep>,
    unavailable_hosts: Vec<String>,
    check_pins_command: String,
}

#[derive(Clone, Serialize)]
struct SyncExecuteStep {
    host: String,
    profile: &'static str,
    tool: String,
    owner: Option<OwnerKind>,
    command: String,
    status: &'static str,
    probe_ok: Option<bool>,
    detail: String,
    old_ref: Option<String>,
    old_source_url: Option<String>,
    new_ref: String,
    new_source_url: String,
    rollback_hint: String,
}

#[derive(Clone, Serialize)]
struct SyncAuditEntry {
    host: String,
    tool: String,
    old_ref: Option<String>,
    old_source_url: Option<String>,
    owner: Option<OwnerKind>,
    rollback_hint: String,
}

#[derive(Serialize)]
struct SyncExecuteReceipt {
    schema_version: &'static str,
    status: &'static str,
    receipt_path: PathBuf,
    plan_sha256: String,
    executed_hosts: Vec<String>,
    halted_on: Option<String>,
    preflight_errors: Vec<String>,
    steps: Vec<SyncExecuteStep>,
    audit: Vec<SyncAuditEntry>,
}

fn canonical_plan_sha256(value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(&serde_json::to_value(value)?)?;
    digest(bytes.as_slice(), LOCK_LIMIT)
}

fn profile_rank(profile: schema::Profile) -> u8 {
    match profile {
        schema::Profile::Station => 0,
        schema::Profile::LinuxWorker => 1,
        schema::Profile::Laptop => 2,
    }
}

fn sync(options: SyncOptions, out: &mut impl Write) -> Result<ExitCode> {
    let config = managed_fs::absolute(&options.options.config)?;
    let config_arg = config.to_str().context("config path must be UTF-8")?;
    let explicit_lock = options.lock.is_some();
    let lock = options.lock.clone().unwrap_or_else(|| {
        config
            .parent()
            .unwrap_or(Path::new("."))
            .join(DEFAULT_LOCK_NAME)
    });
    let lock = managed_fs::absolute(&lock)?;
    let lock_exists = managed_fs::regular_file(&lock)?.is_some();

    if options.execute {
        ensure!(
            options.plan_hash.is_some(),
            "--execute requires --plan-hash <sha>"
        );
        ensure!(
            lock_exists,
            "component lock {} is required for --execute",
            lock.display()
        );
        return sync_execute_v2(&options, &config, &lock, out);
    }

    if explicit_lock || lock_exists {
        let loaded = load_any(&lock)?;
        if let AnyLock::V2(lock_v2) = loaded {
            return sync_plan_v2(&options, &config, config_arg, &lock, &lock_v2, out);
        }
    }

    let tool = options.tool.as_deref();
    ensure!(
        tool.is_none_or(|tool| probe::TOOLS.contains(&tool)),
        "unknown tool name"
    );
    let check_pins_command = check_pins_cli_command(&lock, config_arg)?;
    let fleet = schema::load(&config)?;
    let reports = crate::status_reports(Some(&fleet));
    let (tools, unavailable_hosts) = fleet_tool_drift(&fleet, &reports, config_arg, tool);
    let state_dir = managed_fs::absolute(&options.state_dir)?;
    let plan_sha256 = canonical_plan_sha256(&serde_json::json!({
        "tools": tools,
        "unavailable_hosts": unavailable_hosts,
    }))?;
    let plan = DriftRemediationPlan {
        status: if options.apply { "recorded" } else { "planned" },
        receipt_path: state_dir.join("drift-remediation-latest.json"),
        plan_sha256,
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
            "{}: {} tools with version drift (plan_sha256: {})",
            plan.status,
            plan.tools.len(),
            plan.plan_sha256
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

fn check_pins_cli_command(lock: &Path, config_arg: &str) -> Result<String> {
    Ok([
        "keel",
        "component",
        "check-pins",
        "--lock",
        lock.to_str().context("lock path must be UTF-8")?,
        "--config",
        config_arg,
    ]
    .into_iter()
    .map(shell_word)
    .collect::<Vec<_>>()
    .join(" "))
}

struct BuiltV2Plan {
    fleet: schema::Fleet,
    resolved: BTreeMap<String, ResolvedPin>,
    reports: Vec<HostReport<probe::System>>,
    targets: Vec<PlannedHostStep>,
    applicable_hosts: BTreeSet<String>,
    unavailable_hosts: Vec<String>,
    plan_sha256: String,
}

fn build_v2_plan(
    config: &Path,
    lock_v2: &LockV2,
    tool_filter: Option<&str>,
) -> Result<BuiltV2Plan> {
    let fleet = schema::load(config)?;
    let resolved = resolve_v2(lock_v2, Some(&fleet))?;
    ensure!(
        tool_filter.is_none_or(|tool| resolved.contains_key(tool)),
        "unknown tool name"
    );
    let extra = extra_tool_names(&resolved);
    let reports = crate::status_reports_for_tools(Some(&fleet), &extra);
    let report_by_id: BTreeMap<&str, &HostReport<probe::System>> = reports
        .iter()
        .map(|report| (report.id.as_str(), report))
        .collect();

    let mut ordered_hosts: Vec<(&str, &schema::Host)> = fleet
        .hosts
        .iter()
        .map(|(id, host)| (id.as_str(), host))
        .collect();
    ordered_hosts.sort_by_key(|(id, host)| (profile_rank(host.profile), *id));

    let mut targets = Vec::new();
    let mut applicable_hosts = BTreeSet::new();
    let mut unavailable_hosts = Vec::new();

    for (host_id, host_cfg) in ordered_hosts {
        let Some(report) = report_by_id.get(host_id) else {
            continue;
        };
        match &report.result {
            ProbeResult::Unavailable { .. } => {
                let any_applicable = resolved.iter().any(|(name, item)| {
                    tool_filter.is_none_or(|t| t == name)
                        && host_applies(item, &fleet, host_cfg, None)
                        && pin_required_on_host(item, &fleet, host_cfg)
                });
                if any_applicable {
                    applicable_hosts.insert(host_id.to_owned());
                    unavailable_hosts.push(host_id.to_owned());
                }
            }
            ProbeResult::Available { data } => {
                for (name, item) in &resolved {
                    if tool_filter.is_some_and(|t| t != name) {
                        continue;
                    }
                    if !host_applies(item, &fleet, host_cfg, Some(&data.os)) {
                        continue;
                    }
                    let observed_tool = find_tool(data, item);
                    let (classification, obs_ver, obs_commit, obs_origin) =
                        classify_tool(item, observed_tool);
                    if classification == DriftStatus::Missing
                        && !pin_required_on_host(item, &fleet, host_cfg)
                    {
                        continue;
                    }
                    applicable_hosts.insert(host_id.to_owned());
                    if classification == DriftStatus::InSync {
                        continue;
                    }
                    let owner = resolve_owner(&item.pin, host_cfg.profile, Some(&data.os));
                    let argv = owner
                        .map(|o| {
                            owner_command(o, name, &item.pin, host_cfg.profile, Some(&data.os))
                        })
                        .unwrap_or_default();
                    let command = owner_command_text(&argv);
                    let descriptor = item.descriptor(host_cfg, Some(&data.os));
                    let old_ref = obs_commit.or_else(|| {
                        (obs_ver != "missing" && obs_ver != "present").then_some(obs_ver)
                    });
                    let hint = owner.map_or_else(
                        || "manual_rollback_required".into(),
                        |o| {
                            rollback_hint(
                                o,
                                name,
                                &item.pin,
                                descriptor.as_ref(),
                                old_ref.as_deref(),
                            )
                        },
                    );
                    targets.push(PlannedHostStep {
                        host: host_id.to_owned(),
                        profile: profile_label(host_cfg.profile),
                        os: data.os.clone(),
                        tool: name.clone(),
                        classification: classification.as_str(),
                        effective_track: item.effective_track.as_str(),
                        effective_source_url: item.effective_url.clone(),
                        target_ref: item
                            .pin
                            .commit
                            .clone()
                            .unwrap_or_else(|| item.pin.version.clone()),
                        old_ref,
                        old_source_url: obs_origin,
                        owner,
                        argv,
                        command,
                        rollback_hint: hint,
                    });
                }
            }
        }
    }

    let plan_sha256 = canonical_plan_sha256(&serde_json::json!({
        "schema_version": "2",
        "targets": targets,
        "unavailable_hosts": unavailable_hosts,
    }))?;

    Ok(BuiltV2Plan {
        fleet,
        resolved,
        reports,
        targets,
        applicable_hosts,
        unavailable_hosts,
        plan_sha256,
    })
}

fn sync_plan_v2(
    options: &SyncOptions,
    config: &Path,
    config_arg: &str,
    lock: &Path,
    lock_v2: &LockV2,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let built = build_v2_plan(config, lock_v2, options.tool.as_deref())?;
    let state_dir = managed_fs::absolute(&options.state_dir)?;
    let check_pins_command = check_pins_cli_command(lock, config_arg)?;
    let plan = SyncPlanV2 {
        schema_version: "2",
        status: if options.apply { "recorded" } else { "planned" },
        receipt_path: state_dir.join("drift-remediation-latest.json"),
        plan_sha256: built.plan_sha256,
        targets: built.targets,
        unavailable_hosts: built.unavailable_hosts,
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
            "{}: {} host step(s) planned (plan_sha256: {})",
            plan.status,
            plan.targets.len(),
            plan.plan_sha256
        )?;
        for step in &plan.targets {
            writeln!(
                out,
                "  {} [{}] {}: {} -> {} via {} ({})",
                step.host,
                step.profile,
                step.tool,
                step.classification,
                step.target_ref,
                step.owner.map_or("none", OwnerKind::as_str),
                step.command
            )?;
        }
        for id in &plan.unavailable_hosts {
            writeln!(out, "  {id}: unavailable_host")?;
        }
        writeln!(out, "Check pins: {}", plan.check_pins_command)?;
        if options.apply {
            writeln!(out, "Receipt: {}", plan.receipt_path.display())?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn target_for_host(host: &schema::Host) -> Target<'_> {
    match &host.connection {
        schema::Connection::Local {} => Target::local(),
        schema::Connection::Ssh { identity } => Target::ssh(identity),
    }
}

fn local_active_worker_lease_error(state_dir: &Path) -> Option<String> {
    let mut dirs = vec![state_dir.join("worker-leases")];
    if let Ok(global_state) = jobs::state_dir()
        && global_state.join("worker-leases") != dirs[0]
    {
        dirs.push(global_state.join("worker-leases"));
    }
    for dir in dirs {
        let path = dir.join("leases.json");
        let Ok(Some(_)) = managed_fs::regular_file(&path) else {
            continue;
        };
        let Ok(bytes) = managed_fs::read_prefix(&path, 256 * 1024 + 1) else {
            return Some(format!("unreadable worker lease store {}", path.display()));
        };
        if bytes.len() > 256 * 1024 {
            return Some(format!("oversized worker lease store {}", path.display()));
        }
        let Ok(records) = serde_json::from_slice::<Vec<LeaseRecord>>(&bytes) else {
            return Some(format!("invalid worker lease store {}", path.display()));
        };
        if records.iter().any(|r| r.state != LeaseState::Reaped) {
            return Some("active worker lease blocks component sync".into());
        }
    }
    if let Ok(home) = crate::sessions::home() {
        let worktree_leases = home.join(".keel/worktrees/.leases");
        if let Ok(Some(_)) = managed_fs::directory(&worktree_leases)
            && let Ok(entries) = managed_fs::bounded_entries(&worktree_leases, 128)
            && entries
                .iter()
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        {
            return Some("active worktree lease blocks component sync".into());
        }
    }
    None
}

fn preflight_all_hosts(built: &BuiltV2Plan, state_dir: &Path) -> Vec<String> {
    let mut errors = Vec::new();
    for host in &built.unavailable_hosts {
        errors.push(format!("host {host}: unavailable_host"));
    }
    let report_by_id: BTreeMap<&str, &HostReport<probe::System>> = built
        .reports
        .iter()
        .map(|report| (report.id.as_str(), report))
        .collect();

    let mut target_hosts: BTreeSet<&str> = built
        .targets
        .iter()
        .map(|step| step.host.as_str())
        .collect();
    for host in &built.applicable_hosts {
        target_hosts.insert(host.as_str());
    }

    for host_id in &target_hosts {
        let Some(host_cfg) = built.fleet.hosts.get(*host_id) else {
            continue;
        };
        let Some(report) = report_by_id.get(host_id) else {
            errors.push(format!("host {host_id}: probe missing"));
            continue;
        };
        let ProbeResult::Available { data } = &report.result else {
            continue;
        };
        let gov = governor::evaluate(&data.metrics, &host_cfg.resources);
        if gov.state == governor::State::Red {
            errors.push(format!(
                "host {host_id}: governor state Red ({})",
                gov.reasons.join("; ")
            ));
        }
        let required_disk = u64::from(host_cfg.resources.min_free_disk_gb) * schema::GIB;
        match data.metrics.free_disk_bytes {
            Some(free) if free >= required_disk => {}
            Some(free) => errors.push(format!(
                "host {host_id}: free disk {free} bytes below min_free_disk_gb ({required_disk})"
            )),
            None => errors.push(format!("host {host_id}: free disk unavailable")),
        }
        if data.metrics.active_workers.is_some_and(|count| count > 0) {
            errors.push(format!("host {host_id}: active workers running"));
        }
        match crate::worker_roster(Some(&built.fleet), Some(host_id)) {
            Ok(roster) => {
                if !roster.hosts_unavailable.is_empty() {
                    errors.push(format!("host {host_id}: worker probe unavailable"));
                } else if roster.total_workers > 0 || roster.working > 0 {
                    errors.push(format!(
                        "host {host_id}: {} active worker(s) detected",
                        roster.total_workers
                    ));
                }
            }
            Err(error) => {
                errors.push(format!(
                    "host {host_id}: worker preflight failed ({error:#})"
                ));
            }
        }
    }

    if let Some(reason) = local_active_worker_lease_error(state_dir) {
        errors.push(reason);
    }
    for step in &built.targets {
        if step.owner.is_none() {
            errors.push(format!(
                "host {} component {}: no supported owner for profile/os",
                step.host, step.tool
            ));
        } else if step.argv.is_empty() {
            errors.push(format!(
                "host {} component {}: declare an upgrade command for its owner in the component lock",
                step.host, step.tool
            ));
        }
    }
    errors
}

fn check_local_http_health(url: &str, timeout_s: u64) -> Result<()> {
    let rest = url
        .strip_prefix("http://")
        .context("http_health must start with http://")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let path = format!("/{path}");
    let mut addrs: Vec<SocketAddr> = authority
        .to_socket_addrs()
        .context("resolve loopback http_health")?
        .collect();
    addrs.retain(|addr| addr.ip().is_loopback());
    let addr = addrs
        .first()
        .copied()
        .context("http_health did not resolve to loopback")?;
    let timeout = Duration::from_secs(timeout_s);
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()?;
    let mut buf = [0u8; 256];
    let read = stream.read(&mut buf)?;
    let status_line = std::str::from_utf8(&buf[..read])
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("");
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    ensure!(
        (200..300).contains(&code),
        "http_health {url} returned HTTP {code}"
    );
    Ok(())
}

fn run_post_probe(target: Target<'_>, resolved: &ResolvedPin) -> Result<()> {
    let timeout_s = resolved
        .pin
        .probe
        .as_ref()
        .and_then(|p| p.timeout_s)
        .unwrap_or(DEFAULT_PROBE_TIMEOUT_S)
        .clamp(1, MAX_PROBE_TIMEOUT_S);
    if let Some(probe) = &resolved.pin.probe {
        if let Some(command) = &probe.command {
            let refs: Vec<&str> = command.iter().map(String::as_str).collect();
            target
                .shell("exec \"$@\"", &refs, timeout_s)
                .with_context(|| format!("post-probe command failed for {}", resolved.name))?;
        }
        if let Some(url) = &probe.http_health {
            if target.is_local() {
                check_local_http_health(url, timeout_s)?;
            } else {
                let secs = timeout_s.to_string();
                target
                    .shell(
                        "exec python3 -IBS -c 'import urllib.request,sys; r=urllib.request.urlopen(sys.argv[1],timeout=int(sys.argv[2])); sys.exit(0 if 200<=r.status<300 else 1)' \"$1\" \"$2\"",
                        &[url, &secs],
                        timeout_s,
                    )
                    .with_context(|| format!("post-probe http_health failed for {}", resolved.name))?;
            }
        }
        if probe.command.is_none() && probe.http_health.is_none() {
            target.shell(
                "exec \"$1\" --version",
                &[&resolved.pin.binary_name],
                timeout_s,
            )?;
        }
    } else {
        target.shell(
            "exec \"$1\" --version",
            &[&resolved.pin.binary_name],
            timeout_s,
        )?;
    }
    Ok(())
}

fn invoke_owner(
    target: Target<'_>,
    host: &schema::Host,
    owner: OwnerKind,
    step: &PlannedHostStep,
    resolved: &ResolvedPin,
) -> Result<()> {
    match owner {
        OwnerKind::Mise => {
            let pkg = format!("{}@{}", step.tool, resolved.pin.version);
            target.shell("exec mise install \"$1\"", &[&pkg], OWNER_TIMEOUT_S)?;
        }
        OwnerKind::MethodKit | OwnerKind::ExternalCli => {
            let descriptor = resolved
                .descriptor(host, Some(&step.os))
                .context("upgrade descriptor missing after preflight")?;
            upgrade::run_apply(
                target,
                &descriptor,
                &step.tool,
                &step.target_ref,
                OWNER_TIMEOUT_S,
            )?;
        }
        OwnerKind::Wrapper => {
            // Run the argument list from the hashed plan.
            let argv: Vec<_> = step.argv.iter().map(String::as_str).collect();
            target.shell("exec \"$@\"", &argv, WRAPPER_TIMEOUT_S)?;
        }
        OwnerKind::ReleaseArchive => {
            ensure!(
                target.is_local(),
                "release_archive remote SSH delegation is unsupported; run on target host"
            );
            let home = crate::sessions::home()?;
            let bin_dir = home.join(".local/bin");
            let dest_dir = managed_fs::absolute(&bin_dir)?;
            let target_bin = dest_dir.join(&resolved.pin.binary_name);
            let sha = resolved
                .pin
                .sha256
                .clone()
                .context("release_archive requires sha256")?;
            let compat_pin = Pin {
                version: resolved.pin.version.clone(),
                sha256: sha,
                source: resolved.effective_url.clone(),
                binary_name: resolved.pin.binary_name.clone(),
                optional: resolved.pin.optional,
                archive: resolved.pin.archive.clone(),
            };
            validate_release(&compat_pin)?;
            managed_fs::regular_file(&target_bin)?;
            install_release(&target_bin, &compat_pin)?;
        }
    }
    Ok(())
}

fn write_execute_receipt(state_dir: &Path, receipt: &SyncExecuteReceipt) -> Result<()> {
    let directory = managed_fs::lock_directory(state_dir, true)?;
    let mut bytes = Vec::new();
    crate::json(&mut bytes, receipt)?;
    managed_fs::atomic_write(&receipt.receipt_path, &bytes, None)?;
    directory.sync_all()?;
    Ok(())
}

fn sync_execute_v2(
    options: &SyncOptions,
    config: &Path,
    lock: &Path,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let provided_hash = options
        .plan_hash
        .as_deref()
        .context("--execute requires --plan-hash <sha>")?;
    let AnyLock::V2(lock_v2) = load_any(lock)? else {
        bail!("--execute requires a schema_version \"2\" component lockfile");
    };
    let built = build_v2_plan(config, &lock_v2, options.tool.as_deref())?;
    let state_dir = managed_fs::absolute(&options.state_dir)?;
    let receipt_path = state_dir.join("sync-execute-latest.json");

    if provided_hash != built.plan_sha256 {
        bail!(
            "plan_sha256 mismatch: expected {}, got {}",
            built.plan_sha256,
            provided_hash
        );
    }

    let preflight_errors = preflight_all_hosts(&built, &state_dir);
    if !preflight_errors.is_empty() {
        let steps: Vec<SyncExecuteStep> = built
            .targets
            .iter()
            .map(|step| SyncExecuteStep {
                host: step.host.clone(),
                profile: step.profile,
                tool: step.tool.clone(),
                owner: step.owner,
                command: step.command.clone(),
                status: "skipped",
                probe_ok: None,
                detail: "blocked by safety preflight".into(),
                old_ref: step.old_ref.clone(),
                old_source_url: step.old_source_url.clone(),
                new_ref: step.target_ref.clone(),
                new_source_url: step.effective_source_url.clone(),
                rollback_hint: step.rollback_hint.clone(),
            })
            .collect();
        let receipt = SyncExecuteReceipt {
            schema_version: "2",
            status: "preflight_failed",
            receipt_path,
            plan_sha256: built.plan_sha256,
            executed_hosts: Vec::new(),
            halted_on: None,
            preflight_errors,
            steps,
            audit: Vec::new(),
        };
        write_execute_receipt(&state_dir, &receipt)?;
        emit_execute_output(options.options.json, out, &receipt)?;
        return Ok(ExitCode::FAILURE);
    }

    if built.targets.is_empty() {
        let receipt = SyncExecuteReceipt {
            schema_version: "2",
            status: "up_to_date",
            receipt_path,
            plan_sha256: built.plan_sha256,
            executed_hosts: Vec::new(),
            halted_on: None,
            preflight_errors: Vec::new(),
            steps: Vec::new(),
            audit: Vec::new(),
        };
        write_execute_receipt(&state_dir, &receipt)?;
        emit_execute_output(options.options.json, out, &receipt)?;
        return Ok(ExitCode::SUCCESS);
    }

    let mut executed_hosts = Vec::new();
    let mut halted_on = None;
    let mut steps = Vec::with_capacity(built.targets.len());
    let mut audit = Vec::new();

    for (index, step) in built.targets.iter().enumerate() {
        let host_cfg = built
            .fleet
            .hosts
            .get(&step.host)
            .context("target host missing from fleet")?;
        let resolved = built
            .resolved
            .get(&step.tool)
            .context("target tool missing from resolved lock")?;
        let owner = step.owner.context("owner missing after preflight")?;
        let target = target_for_host(host_cfg);

        audit.push(SyncAuditEntry {
            host: step.host.clone(),
            tool: step.tool.clone(),
            old_ref: step.old_ref.clone(),
            old_source_url: step.old_source_url.clone(),
            owner: Some(owner),
            rollback_hint: step.rollback_hint.clone(),
        });

        match invoke_owner(target, host_cfg, owner, step, resolved) {
            Ok(()) => match run_post_probe(target, resolved) {
                Ok(()) => {
                    if !executed_hosts.contains(&step.host) {
                        executed_hosts.push(step.host.clone());
                    }
                    steps.push(SyncExecuteStep {
                        host: step.host.clone(),
                        profile: step.profile,
                        tool: step.tool.clone(),
                        owner: Some(owner),
                        command: step.command.clone(),
                        status: "succeeded",
                        probe_ok: Some(true),
                        detail: "owner delegation and post-probe succeeded".into(),
                        old_ref: step.old_ref.clone(),
                        old_source_url: step.old_source_url.clone(),
                        new_ref: step.target_ref.clone(),
                        new_source_url: step.effective_source_url.clone(),
                        rollback_hint: step.rollback_hint.clone(),
                    });
                }
                Err(error) => {
                    halted_on = Some(step.host.clone());
                    steps.push(SyncExecuteStep {
                        host: step.host.clone(),
                        profile: step.profile,
                        tool: step.tool.clone(),
                        owner: Some(owner),
                        command: step.command.clone(),
                        status: "failed",
                        probe_ok: Some(false),
                        detail: format!("post-probe failed: {error:#}"),
                        old_ref: step.old_ref.clone(),
                        old_source_url: step.old_source_url.clone(),
                        new_ref: step.target_ref.clone(),
                        new_source_url: step.effective_source_url.clone(),
                        rollback_hint: step.rollback_hint.clone(),
                    });
                    for remaining in &built.targets[index + 1..] {
                        steps.push(SyncExecuteStep {
                            host: remaining.host.clone(),
                            profile: remaining.profile,
                            tool: remaining.tool.clone(),
                            owner: remaining.owner,
                            command: remaining.command.clone(),
                            status: "skipped",
                            probe_ok: None,
                            detail: format!("halted on {}", step.host),
                            old_ref: remaining.old_ref.clone(),
                            old_source_url: remaining.old_source_url.clone(),
                            new_ref: remaining.target_ref.clone(),
                            new_source_url: remaining.effective_source_url.clone(),
                            rollback_hint: remaining.rollback_hint.clone(),
                        });
                    }
                    break;
                }
            },
            Err(error) => {
                halted_on = Some(step.host.clone());
                steps.push(SyncExecuteStep {
                    host: step.host.clone(),
                    profile: step.profile,
                    tool: step.tool.clone(),
                    owner: Some(owner),
                    command: step.command.clone(),
                    status: "failed",
                    probe_ok: None,
                    detail: format!("owner delegation failed: {error:#}"),
                    old_ref: step.old_ref.clone(),
                    old_source_url: step.old_source_url.clone(),
                    new_ref: step.target_ref.clone(),
                    new_source_url: step.effective_source_url.clone(),
                    rollback_hint: step.rollback_hint.clone(),
                });
                for remaining in &built.targets[index + 1..] {
                    steps.push(SyncExecuteStep {
                        host: remaining.host.clone(),
                        profile: remaining.profile,
                        tool: remaining.tool.clone(),
                        owner: remaining.owner,
                        command: remaining.command.clone(),
                        status: "skipped",
                        probe_ok: None,
                        detail: format!("halted on {}", step.host),
                        old_ref: remaining.old_ref.clone(),
                        old_source_url: remaining.old_source_url.clone(),
                        new_ref: remaining.target_ref.clone(),
                        new_source_url: remaining.effective_source_url.clone(),
                        rollback_hint: remaining.rollback_hint.clone(),
                    });
                }
                break;
            }
        }
    }

    let status = if halted_on.is_some() {
        "halted"
    } else {
        "executed"
    };
    let receipt = SyncExecuteReceipt {
        schema_version: "2",
        status,
        receipt_path,
        plan_sha256: built.plan_sha256,
        executed_hosts,
        halted_on: halted_on.clone(),
        preflight_errors: Vec::new(),
        steps,
        audit,
    };
    write_execute_receipt(&state_dir, &receipt)?;
    emit_execute_output(options.options.json, out, &receipt)?;
    Ok(crate::exit(halted_on.is_some()))
}

fn emit_execute_output(
    as_json: bool,
    out: &mut impl Write,
    receipt: &SyncExecuteReceipt,
) -> Result<()> {
    if as_json {
        crate::json(out, receipt)?;
    } else {
        writeln!(
            out,
            "{}: {} step(s), executed_hosts={}, halted_on={}",
            receipt.status,
            receipt.steps.len(),
            receipt.executed_hosts.join(","),
            receipt.halted_on.as_deref().unwrap_or("none")
        )?;
        for err in &receipt.preflight_errors {
            writeln!(out, "  preflight: {err}")?;
        }
        writeln!(out, "Receipt: {}", receipt.receipt_path.display())?;
    }
    Ok(())
}

fn sibling_lock_path(fleet: &schema::Fleet) -> Option<PathBuf> {
    let config_path = fleet.config_path.as_deref()?;
    let config_abs = managed_fs::absolute(config_path).ok()?;
    let parent = config_abs.parent()?;
    ["components.lock.yaml", "components.lock.json"]
        .into_iter()
        .map(|name| parent.join(name))
        .find(|path| managed_fs::regular_file(path).ok().flatten().is_some())
}

pub fn has_sibling_lock(fleet: &schema::Fleet) -> bool {
    sibling_lock_path(fleet).is_some()
}

/// Pure, bounded decision surfacing over cached host probe reports (no live SSH).
pub fn decision_items(
    fleet: &schema::Fleet,
    reports: &[HostReport<probe::System>],
) -> Vec<decisions::Item> {
    let Some(config_path) = fleet.config_path.as_deref() else {
        return Vec::new();
    };
    let Some(lock_path) = sibling_lock_path(fleet) else {
        return Vec::new();
    };
    let Ok(AnyLock::V2(lock_v2)) = load_any(&lock_path) else {
        return Vec::new();
    };
    let Ok(resolved) = resolve_v2(&lock_v2, Some(fleet)) else {
        return Vec::new();
    };

    let mut items = Vec::new();
    for (tool, item) in &resolved {
        for report in reports {
            let Some(host_cfg) = fleet.hosts.get(&report.id) else {
                continue;
            };
            let ProbeResult::Available { data } = &report.result else {
                continue;
            };
            if data.tools.is_none() {
                continue;
            }
            if !host_applies(item, fleet, host_cfg, Some(&data.os)) {
                continue;
            }
            let (classification, obs_ver, _, _) = classify_tool(item, find_tool(data, item));
            if classification == DriftStatus::InSync
                || (classification == DriftStatus::Missing
                    && !pin_required_on_host(item, fleet, host_cfg))
            {
                continue;
            }
            let owner = resolve_owner(&item.pin, host_cfg.profile, Some(&data.os));
            let hint = owner
                .map(|o| owner_command(o, tool, &item.pin, host_cfg.profile, Some(&data.os)))
                .filter(|argv| !argv.is_empty())
                .map_or_else(
                    || remediation_sync_command(config_path, &lock_path, tool),
                    |argv| display_command(&argv),
                );
            items.push(decisions::Item {
                id: format!("component:{}:{}", report.id, tool),
                source: "keel_component",
                severity: if classification == DriftStatus::UnmanagedHotfix {
                    "urgent"
                } else {
                    "warning"
                },
                category: "merge_infra",
                host: report.id.clone(),
                title: format!(
                    "Component {tool} on {}: {}",
                    report.id,
                    classification.as_str()
                ),
                why: format!(
                    "Expected {} ({}) from {}; observed {}.",
                    item.pin.version,
                    item.effective_track.as_str(),
                    item.effective_url,
                    obs_ver
                ),
                command_hint: Some(hint),
                action_id: None,
                action_params: serde_json::json!({}),
                pressure_cause: None,
                structured: decisions::Structured::default(),
            });
            if items.len() >= 10 {
                return items;
            }
        }
    }
    items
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
        let destination = managed_fs::absolute(&bin_dir)?;
        let lock = load(path)?;
        if let Some(name) = &options.tool {
            ensure!(
                lock.components.contains_key(name),
                "tool is not in the component lock"
            );
        }
        let mut steps = Vec::new();
        let mut pending = Vec::new();
        let mut destinations = BTreeSet::new();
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
            managed_fs::regular_file(&target)?;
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
                .map(|word| shell_word(word))
                .collect::<Vec<_>>()
                .join(" ");
            steps.push(serde_json::json!({
                "tool": name, "command": command, "source": pin.source,
                "sha256": pin.sha256, "archive": pin.archive, "destination": target,
            }));
        }
        for (target, pin) in pending {
            ensure!(
                !destinations.contains(&managed_fs::backup_path(&target)?),
                "release backup would overwrite another component"
            );
            install_release(&target, pin)?;
        }
        steps
    } else {
        let steps = native_steps(cfg!(target_os = "macos"), options.tool.as_deref(), |tool| {
            probe::local_executable(tool).is_some()
        });
        ensure!(
            options.tool.is_none() || !steps.is_empty(),
            "unknown native tool; supply a verified component lock"
        );
        for step in &steps {
            if options.apply && probe::local_executable(&step.tool).is_none() {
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

fn validate_archive(archive: &Archive) -> Result<()> {
    ensure!(
        valid_non_placeholder_hex_64(&archive.sha256),
        "archive SHA-256 is required"
    );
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
    Ok(())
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
    ensure!(
        valid_non_placeholder_hex_64(&pin.sha256),
        "a non-placeholder SHA-256 is required"
    );
    if let Some(archive) = &pin.archive {
        validate_archive(archive)?;
    }
    Ok(())
}

fn install_release(target: &Path, pin: &Pin) -> Result<()> {
    use crate::managed_fs::open_regular;
    use crate::process::bounded_output;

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
    fn example_v2_lock_validates_strictly() -> Result<()> {
        let example = include_str!("../examples/components.lock.example.yaml");
        let lock: LockV2 = serde_yaml_ng::from_str(example)?;
        validate_v2_lock_structure(&lock)?;
        let resolved = resolve_v2(&lock, None)?;
        assert_eq!(resolved.len(), 5);
        assert_eq!(resolved["console"].effective_track, Track::Fork);
        assert_eq!(
            resolved["console"].effective_url,
            "https://example.org/maintainer/console.git"
        );
        assert_eq!(resolved["keel"].effective_track, Track::Upstream);
        assert!(version_key("0.26.0.dev0").is_some());
        Ok(())
    }

    #[test]
    fn earlier_owner_and_capability_names_load_as_generic_names() -> Result<()> {
        let example = include_str!("../examples/components.lock.example.yaml");
        let legacy = example
            .replace("method_kit", "agent-kit")
            .replace("[\"control-plane\"]", "[\"omnigent\"]");
        assert_ne!(legacy, example);
        let load = |text: &str| -> Result<serde_json::Value> {
            Ok(serde_json::to_value(serde_yaml_ng::from_str::<LockV2>(
                text,
            )?)?)
        };
        assert_eq!(load(&legacy)?, load(example)?);
        Ok(())
    }

    #[test]
    fn delegated_owners_run_only_declared_commands() -> Result<()> {
        let lock: LockV2 =
            serde_yaml_ng::from_str(include_str!("../examples/components.lock.example.yaml"))?;
        let console = &lock.components["console"];
        let command = |pin: &PinV2, owner, profile| {
            owner_command(owner, "console", pin, profile, Some("Linux")).join(" ")
        };
        let sha = "a".repeat(40);
        assert_eq!(
            command(console, OwnerKind::MethodKit, schema::Profile::Station),
            format!("method-kit service console upgrade --ref {sha} --json")
        );
        assert_eq!(
            command(console, OwnerKind::Wrapper, schema::Profile::LinuxWorker),
            format!("/usr/local/sbin/fleet-upgrade-console {sha}")
        );
        let mut undeclared = console.clone();
        undeclared.upgrade.clear();
        assert_eq!(
            command(&undeclared, OwnerKind::MethodKit, schema::Profile::Station),
            ""
        );
        // A wrapper owner keeps the documented path convention.
        assert_eq!(
            command(
                &undeclared,
                OwnerKind::Wrapper,
                schema::Profile::LinuxWorker
            ),
            format!("/usr/local/sbin/fleet-upgrade-console {sha}")
        );
        Ok(())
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
