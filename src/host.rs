use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;

use crate::{ProbeResult, exit, gib, jobs, json, managed_fs, probe, process, sessions, terminal};
use keel::discover::{
    self, AuthHelp, DiscoveredHost, DiscoveryReport, HostKeyOffer, ProbeReport, SshProbeStatus,
    TailscalePeerHealth,
};
use keel::schema::{self, Capability, Connection, Host, Profile};

const DISCOVER_SECONDS: u64 = 5;
const PROBE_SSH_SECONDS: u64 = 8;

#[derive(Args, Clone)]
pub struct HostConfigOptions {
    /// Fleet YAML path (default: ~/.config/keel/fleet.yaml).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Emit machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum HostCommand {
    /// List the declared hosts and their fleet roles.
    List(HostConfigOptions),
    /// Discover Tailscale peers and direct ~/.ssh/config aliases ready to onboard.
    Discover(HostConfigOptions),
    /// Read hardware metrics from one declared host or the whole fleet.
    Probe {
        #[command(flatten)]
        options: HostConfigOptions,
        /// Probe only the named host ID.
        #[arg(long)]
        host: Option<String>,
    },
    /// Preview adding a discovered peer or explicit host entry, or save with --apply.
    Add(AddOptions),
    /// Preview SSH and manifest setup for an unprivileged worker.
    Onboard(OnboardOptions),
}

#[derive(Args)]
pub struct AddOptions {
    #[command(flatten)]
    options: HostConfigOptions,
    /// Discovered peer name, SSH alias, or user@host destination.
    target: Option<String>,
    /// Host ID override when adding explicitly.
    #[arg(long)]
    id: Option<String>,
    /// Host profile (laptop, station, or linux-worker).
    #[arg(long)]
    profile: Option<String>,
    /// SSH alias or user@host destination.
    #[arg(long, allow_hyphen_values = true)]
    ssh: Option<String>,
    /// Declared host capability (repeatable).
    #[arg(long)]
    capability: Vec<String>,
    /// Write the updated fleet YAML to disk instead of only previewing.
    #[arg(long)]
    apply: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum RemoteProfile {
    Station,
    LinuxWorker,
}

#[derive(Args)]
pub struct OnboardOptions {
    #[command(flatten)]
    options: HostConfigOptions,
    /// Unique host identifier to add or update.
    #[arg(long)]
    id: String,
    /// Target host profile (station or linux-worker).
    #[arg(long)]
    profile: RemoteProfile,
    /// Non-root SSH username on the target machine.
    #[arg(long)]
    user: String,
    /// Tailscale IP, .ts.net FQDN, or short tailnet hostname.
    #[arg(long)]
    host: String,
    /// Optional local SSH alias (defaults to host ID).
    #[arg(long)]
    ssh_alias: Option<String>,
    /// Configure this host as the primary tracing store.
    #[arg(long)]
    set_tracing_primary: bool,
    /// Add this host to tracing.export_from.
    #[arg(long)]
    export_traces: bool,
    /// Save manifest updates (with backup) instead of dry-run preview.
    #[arg(long, conflicts_with = "dry_run")]
    apply: bool,
    /// Explicitly preview manifest updates without writing.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Serialize)]
struct Entry<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    tailscale_health: Option<&'a TailscalePeerHealth>,
    id: &'a str,
    profile: Profile,
    connection: String,
    capabilities: &'a BTreeSet<Capability>,
    roles: Vec<&'static str>,
}

#[derive(Serialize)]
struct Report<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    tailscale_health: Option<&'a TailscalePeerHealth>,
    id: &'a str,
    connection: String,
    reachable: bool,
    #[serde(flatten)]
    result: ProbeResult<probe::System>,
}

impl HostCommand {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::List(options) | Self::Discover(options) | Self::Probe { options, .. } => {
                options.json
            }
            Self::Add(args) => args.options.json,
            Self::Onboard(args) => args.options.json,
        }
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        match self {
            Self::List(options) => list(options, out)?,
            Self::Discover(options) => discover_cmd(options, out)?,
            Self::Probe { options, host } => return probe(options, host.as_deref(), out),
            Self::Add(args) => add(args, out)?,
            Self::Onboard(args) => onboard(args, out)?,
        }
        Ok(ExitCode::SUCCESS)
    }
}

fn current_username() -> String {
    if let Some(user) = std::env::var_os("USER")
        .and_then(|value| value.into_string().ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty() && value != "root")
    {
        return user;
    }
    if let Ok(bytes) = process::bounded_output(Command::new("/usr/bin/id").arg("-un"), 2)
        && let Ok(text) = String::from_utf8(bytes)
    {
        let trimmed = text.trim();
        if !trimmed.is_empty() && trimmed != "root" {
            return trimmed.to_owned();
        }
    }
    "operator".to_owned()
}

/// Discover Tailscale peers and direct `~/.ssh/config` aliases cleanly without probing network hosts.
pub(crate) fn discover_local(fleet: Option<&schema::Fleet>) -> DiscoveryReport {
    let user = current_username();
    let mut report = local_candidates(&user);
    let (checked, aliases) = ssh_candidates(&user);
    report.ssh_config_checked = checked;
    report.candidates = discover::merge_discovered(report.candidates, aliases, fleet);
    report
}

fn local_candidates(default_user: &str) -> DiscoveryReport {
    let mut notes = Vec::new();
    let mut tailscale_available = false;
    let mut tailscale_hosts = Vec::new();

    if let Some(tailscale) = probe::local_executable("tailscale") {
        let mut command = Command::new(tailscale);
        command.args(["status", "--json"]);
        match process::bounded_output_with_stderr(&mut command, DISCOVER_SECONDS) {
            Ok((status, stdout, _stderr)) if status.success() => {
                match serde_json::from_slice::<serde_json::Value>(&stdout) {
                    Ok(value) if value["BackendState"] == "Running" => {
                        tailscale_available = true;
                        match discover::tailscale_peers(
                            &value,
                            default_user,
                            std::time::SystemTime::now(),
                        ) {
                            Ok(hosts) => tailscale_hosts = hosts,
                            Err(error) => {
                                notes.push(format!("tailscale status parse failed: {error}"));
                            }
                        }
                    }
                    Ok(_) => {
                        notes.push(
                            "Tailscale is installed but not signed in (`tailscale up`).".into(),
                        );
                    }
                    Err(error) => {
                        notes.push(format!("Tailscale status output was unreadable: {error}"));
                    }
                }
            }
            Ok((_, _, stderr)) => {
                let err = String::from_utf8_lossy(&stderr).trim().to_owned();
                notes.push(if err.is_empty() {
                    "Tailscale did not report active tailnet peers.".to_owned()
                } else {
                    format!("Tailscale unavailable: {}", terminal(&jobs::redact(&err)))
                });
            }
            Err(error) => {
                notes.push(format!("Tailscale check failed: {error}"));
            }
        }
    }

    DiscoveryReport {
        tailscale_available,
        ssh_config_checked: false,
        candidates: tailscale_hosts,
        notes,
    }
}

fn ssh_candidates(default_user: &str) -> (bool, Vec<DiscoveredHost>) {
    let mut ssh_config_checked = false;
    let mut ssh_hosts = Vec::new();
    if let Ok(home) = sessions::home() {
        let ssh_config = home.join(".ssh/config");
        if let Ok(Some(_)) = managed_fs::regular_file_without_links(&ssh_config) {
            ssh_config_checked = true;
            if let Ok(bytes) =
                managed_fs::read_prefix(&ssh_config, discover::MAX_SSH_CONFIG_BYTES + 1)
                && bytes.len() <= discover::MAX_SSH_CONFIG_BYTES
                && let Ok(text) = String::from_utf8(bytes)
            {
                ssh_hosts = discover::parse_ssh_config(&text, default_user);
            }
        }
    }

    (ssh_config_checked, ssh_hosts)
}

fn destination<'a>(identity: &'a str, aliases: &'a [DiscoveredHost]) -> (&'a str, Option<&'a str>) {
    let dest = identity.rsplit('@').next().unwrap_or(identity);
    match aliases
        .iter()
        .find(|entry| entry.label.eq_ignore_ascii_case(dest))
    {
        Some(entry) => (&entry.host, entry.host_key_alias.as_deref()),
        None => (dest, None),
    }
}

pub(crate) type PeerHealth = BTreeMap<String, TailscalePeerHealth>;

pub(crate) fn peer_health(fleet: &schema::Fleet) -> PeerHealth {
    if !fleet
        .hosts
        .values()
        .any(|host| matches!(host.connection, Connection::Ssh { .. }))
    {
        return PeerHealth::new();
    }
    let peers = local_candidates("operator").candidates;
    let (_, aliases) = ssh_candidates("operator");
    fleet
        .hosts
        .iter()
        .filter_map(|(id, host)| {
            let Connection::Ssh { identity } = &host.connection else {
                return None;
            };
            let (dest, _) = destination(identity, &aliases);
            let index = discover::matching_peer(&peers, dest)?;
            Some((id.clone(), peers[index].tailscale_health.clone()?))
        })
        .collect()
}

fn read_local_pubkey() -> Option<String> {
    let home = sessions::home().ok()?;
    for name in ["id_ed25519.pub", "id_rsa.pub"] {
        let path = home.join(".ssh").join(name);
        if matches!(managed_fs::regular_file_without_links(&path), Ok(Some(_)))
            && let Ok(bytes) = managed_fs::read_prefix(&path, 4096)
            && let Ok(text) = String::from_utf8(bytes)
        {
            let trimmed = text.trim();
            if !trimmed.is_empty()
                && !trimmed.chars().any(char::is_control)
                && trimmed.starts_with("ssh-")
            {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn scan_host_keys(host: &str, coordinated: bool) -> Result<Vec<HostKeyOffer>> {
    ensure!(
        schema::valid_ssh(host) && !host.contains('@'),
        "invalid SSH host for keyscan"
    );
    let Some(scanner) = probe::local_executable("ssh-keyscan") else {
        return Ok(Vec::new());
    };
    let mut scan = Command::new(scanner);
    let types = if coordinated {
        "ed25519,ecdsa,rsa"
    } else {
        "ed25519"
    };
    scan.args(["-T", "5", "-t", types, host]);
    // Some scanners return partial results with a nonzero exit status.
    // Any key returned is evidence and must be checked.
    let (_, stdout, _) = process::bounded_output_with_stderr(&mut scan, 7)?;
    let text = String::from_utf8(stdout).context("ssh-keyscan output must be UTF-8")?;
    let mut offers = Vec::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let (name, key) = line
            .split_once(char::is_whitespace)
            .context("malformed host key scan")?;
        ensure!(
            name.eq_ignore_ascii_case(host),
            "unexpected keyscan destination"
        );
        let offer =
            discover::host_key_offer(host, key.trim()).context("invalid scanned host key")?;
        ensure!(
            offers.len() < discover::MAX_HOST_KEYS,
            "too many scanned host keys"
        );
        offers.push(offer);
    }
    Ok(offers)
}

fn auth_help_for_user(identity: &str) -> AuthHelp {
    let pubkey = read_local_pubkey();
    let authorized_keys_command = pubkey.as_deref().map(|key| {
        format!(
            "mkdir -p -m 700 ~/.ssh && touch ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys && grep -Fqx -- {word} ~/.ssh/authorized_keys || printf '%s\\n' {word} >> ~/.ssh/authorized_keys",
            word = process::shell_word(key)
        )
    });
    let _ = identity;
    AuthHelp {
        tailscale_ssh_command: "sudo tailscale set --ssh".to_owned(),
        authorized_keys_command,
        has_local_pubkey: pubkey.is_some(),
    }
}

fn ssh_probe(identity: &str) -> Result<(ProbeReport, Option<String>)> {
    let mut command =
        keel::ssh::ssh_command(identity, 5, "LC_ALL=C sh -c 'uname -s; uname -m; id -un'")?;
    let (status, stdout, stderr) =
        process::bounded_output_with_stderr(&mut command, PROBE_SSH_SECONDS)?;
    let text = String::from_utf8_lossy(&stdout);
    let mut lines = text.lines().map(str::trim);
    let mut field = || {
        lines
            .next()
            .filter(|s| status.success() && !s.is_empty())
            .map(str::to_owned)
    };
    let diagnostic = String::from_utf8_lossy(&stderr);
    let kind = if status.success() {
        SshProbeStatus::Ok
    } else {
        discover::classify_ssh_failure(&diagnostic)
    };
    let summary = match kind {
        SshProbeStatus::Ok => "SSH connection succeeded",
        SshProbeStatus::UnknownHostKey => "Verify the host fingerprint before pinning",
        SshProbeStatus::HostKeyChanged => {
            "Remote SSH host key changed. Verify the replacement before confirming rotation."
        }
        SshProbeStatus::AuthDenied => "SSH reached the host, but key authentication failed",
        SshProbeStatus::Unreachable => "SSH could not connect to the target host",
    };
    // Extract before escaping newlines or truncating the display diagnostic.
    let fingerprint = matches!(
        kind,
        SshProbeStatus::HostKeyChanged | SshProbeStatus::UnknownHostKey
    )
    .then(|| discover::extract_ssh_keygen_fingerprint(&diagnostic))
    .flatten();
    let report = ProbeReport {
        status: kind,
        summary: summary.into(),
        remote_os: field(),
        remote_arch: field(),
        remote_user: field(),
        host_key: None,
        tailscale_health: None,
        auth_help: (kind == SshProbeStatus::AuthDenied).then(|| auth_help_for_user(identity)),
        diagnostic: if status.success() {
            String::new()
        } else {
            terminal(&jobs::redact(diagnostic.trim()))
                .chars()
                .take(512)
                .collect()
        },
    };
    Ok((report, fingerprint))
}

/// Resolve the destination from the SSH identity. A display name supplied
/// by the client may only refer to the same peer. Repeat this check at confirm.
pub(crate) fn probe_candidate(
    identity: &str,
    requested: Option<&str>,
) -> Result<(ProbeReport, Option<String>)> {
    ensure!(schema::valid_ssh(identity), "invalid SSH destination");
    let peers = local_candidates("operator").candidates;
    let (_, aliases) = ssh_candidates("operator");
    let name = identity.rsplit('@').next().unwrap_or(identity);
    let (host, alias) = destination(identity, &aliases);
    let index = discover::matching_peer(&peers, host);
    ensure!(
        discover::valid_tailnet_host(name)
            || index.is_some()
            || aliases.iter().any(|entry| {
                entry.supported
                    && (entry.host.eq_ignore_ascii_case(name)
                        || entry.label.eq_ignore_ascii_case(name))
            }),
        "target must be a discovered candidate, tailnet IP, or .ts.net host"
    );
    if let Some(requested) = requested {
        ensure!(
            host.eq_ignore_ascii_case(requested)
                || name.eq_ignore_ascii_case(requested)
                || index.is_some() && discover::matching_peer(&peers, requested) == index,
            "probe host does not match SSH destination"
        );
    }
    let peer = index.map(|i| &peers[i]);
    let keys = peer.map_or(&[][..], |p| p.ssh_host_keys.as_slice());
    let coordinated = discover::parse_coordination_ssh_keys(host, keys);
    let path =
        keel::ssh::keel_known_hosts_path()?.context("unable to resolve Keel known_hosts path")?;
    // Reject linked paths before even passing the configuration to OpenSSH.
    managed_fs::regular_file(&managed_fs::absolute(&path)?)?;
    let (mut report, reported) = ssh_probe(identity)?;
    report.tailscale_health = peer.and_then(|p| p.tailscale_health.clone());
    if coordinated.is_none()
        && !matches!(
            report.status,
            SshProbeStatus::UnknownHostKey | SshProbeStatus::HostKeyChanged
        )
    {
        return Ok((report, None));
    }
    let scanned = scan_host_keys(host, coordinated.is_some());
    let mut offer = if let Some(mut offer) = coordinated {
        let live = scanned?;
        let advertised: BTreeSet<_> = keys
            .iter()
            .filter_map(|key| discover::host_key_offer(host, key).map(|o| o.fingerprint))
            .collect();
        let differing = live
            .iter()
            .map(|key| key.fingerprint.as_str())
            .chain(reported.as_deref())
            .find(|fp| !advertised.contains(*fp));
        if let Some(other) = differing {
            offer.conflict_detected = true;
            offer.previous_fingerprint = Some(other.to_owned());
            offer.note = Some(format!(
                "Live SSH key {other} differs from Tailscale coordination. OpenSSH and Tailscale SSH may use different keys. Confirm only to pin the coordination key."
            ));
        } else if live.is_empty() && reported.is_none() {
            offer.note = Some(
                "No live key was available for comparison. The key comes from Tailscale coordination.".into()
            );
        }
        offer
    } else {
        match scanned.and_then(|keys| keys.into_iter().next().context("no ED25519 host key")) {
            Ok(offer) => offer,
            Err(error) => {
                report.summary = format!("{} Keyscan failed: {error}", report.summary);
                return Ok((report, None));
            }
        }
    };
    offer.key_line = discover::with_host_key_alias(&offer.key_line, alias)?;
    let digest = discover::review_known_host(&path, &mut offer)?;
    if report.status == SshProbeStatus::HostKeyChanged && !offer.conflict_detected {
        offer.rotation_detected = true;
    }
    if offer.rotation_detected || offer.conflict_detected {
        report.status = SshProbeStatus::HostKeyChanged;
        report.summary = if offer.conflict_detected {
            offer.note.clone().unwrap_or_default()
        } else {
            "SSH host key changed. Verify the replacement and explicitly confirm rotation.".into()
        };
    } else if offer.source.is_some() && report.status == SshProbeStatus::UnknownHostKey {
        report.summary = "Tailscale coordination supplied the unpinned SSH host key.".into();
    }
    report.host_key = Some(offer);
    Ok((report, Some(digest)))
}

fn connection(host: &Host) -> String {
    match &host.connection {
        Connection::Local {} => "local".into(),
        Connection::Ssh { identity } => format!("ssh:{identity}"),
    }
}

fn list(options: HostConfigOptions, out: &mut impl Write) -> Result<()> {
    let config = crate::resolve_existing_config(options.config.as_deref())?;
    let fleet = schema::load(&config)?;
    let health = options.json.then(|| peer_health(&fleet));
    let mut entries = Vec::new();
    for (id, host) in &fleet.hosts {
        let mut roles = Vec::new();
        if fleet
            .topology
            .control_plane
            .as_ref()
            .is_some_and(|control| control.host == *id)
        {
            roles.push("control_plane");
        }
        if let Some(tracing) = &fleet.topology.tracing {
            if tracing.primary_host == *id {
                roles.push("trace_store");
            }
            if tracing.export_from.contains(id) {
                roles.push("trace_exporter");
            }
        }
        entries.push(Entry {
            tailscale_health: health.as_ref().and_then(|h| h.get(id)),
            id,
            profile: host.profile,
            connection: connection(host),
            capabilities: &host.capabilities,
            roles,
        });
    }
    if options.json {
        return json(out, &serde_json::json!({ "hosts": entries }));
    }
    writeln!(out, "HOST\tPROFILE\tCONNECTION\tCAPABILITIES\tROLES")?;
    for entry in entries {
        let profile = serde_json::to_value(entry.profile)?;
        let capabilities = serde_json::to_value(entry.capabilities)?;
        writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}",
            entry.id,
            profile.as_str().context("invalid profile label")?,
            entry.connection,
            capabilities,
            entry.roles.join(",")
        )?;
    }
    Ok(())
}

fn discover_cmd(options: HostConfigOptions, out: &mut impl Write) -> Result<()> {
    let existing = match options.config.as_deref() {
        Some(path) => Some(schema::load(path)?),
        None => crate::discover_config()?
            .as_deref()
            .map(schema::load)
            .transpose()?,
    };
    let report = discover_local(existing.as_ref());
    if options.json {
        return json(out, &report);
    }
    if report.candidates.is_empty() {
        writeln!(out, "No Tailscale peers or SSH config aliases found.")?;
    } else {
        writeln!(out, "ID\tADDRESS\tOS\tSOURCE\tSTATUS")?;
        for item in &report.candidates {
            let status = if item.in_fleet {
                "in fleet"
            } else if !item.supported {
                item.unsupported_reason.as_deref().unwrap_or("unsupported")
            } else if item.online {
                "ready to test"
            } else {
                "offline"
            };
            writeln!(
                out,
                "{}\t{}\t{}\t{}\t{}",
                terminal(&item.id),
                terminal(&item.suggested_identity),
                terminal(&item.os),
                terminal(&item.source),
                terminal(status),
            )?;
        }
    }
    for note in &report.notes {
        writeln!(out, "note: {}", terminal(note))?;
    }
    Ok(())
}

fn probe(
    options: HostConfigOptions,
    selected: Option<&str>,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let config = crate::resolve_existing_config(options.config.as_deref())?;
    let fleet = schema::load(&config)?;
    if let Some(id) = selected {
        ensure!(
            fleet.hosts.contains_key(id),
            "unknown host '{id}' — run keel host list"
        );
    }
    let health = options.json.then(|| peer_health(&fleet));
    let mut reports = Vec::new();
    for (id, host) in &fleet.hosts {
        if selected.is_some_and(|selected| selected != id) {
            continue;
        }
        let probe = probe::probe_host(&host.connection);
        reports.push(Report {
            tailscale_health: health.as_ref().and_then(|h| h.get(id)),
            id,
            connection: connection(host),
            reachable: probe.is_ok(),
            result: ProbeResult::from(probe),
        });
    }
    if options.json {
        json(out, &serde_json::json!({ "hosts": reports }))?;
    } else {
        writeln!(
            out,
            "HOST\tCONNECTION\tOS/ARCH\tRAM USED/TOTAL GiB\tSWAP GiB\tFREE GiB"
        )?;
        for report in &reports {
            match &report.result {
                ProbeResult::Available { data } => {
                    let metrics = &data.metrics;
                    writeln!(
                        out,
                        "{}\t{}\t{}/{}\t{}/{}\t{}\t{}",
                        report.id,
                        report.connection,
                        terminal(&data.os),
                        terminal(&data.arch),
                        gib(metrics.ram_used_bytes),
                        gib(metrics.ram_total_bytes),
                        gib(metrics.swap_used_bytes),
                        gib(metrics.free_disk_bytes)
                    )?;
                }
                ProbeResult::Unavailable { error } => {
                    writeln!(
                        out,
                        "{}\t{}\tunavailable ({})",
                        report.id,
                        report.connection,
                        terminal(error)
                    )?;
                }
            }
        }
    }
    Ok(exit(reports.iter().any(|report| !report.reachable)))
}

fn value<T: for<'de> Deserialize<'de>>(input: String) -> Result<T> {
    Ok(serde_yaml_ng::from_value(Value::String(input))?)
}

fn write_added_yaml(
    config: &std::path::Path,
    yaml: &str,
    id: &str,
    expected: managed_fs::ExpectedState<'_>,
    apply: bool,
    json_out: bool,
    out: &mut impl Write,
) -> Result<()> {
    let config = managed_fs::absolute(config)?;
    let backup = if apply {
        let parent = config
            .parent()
            .context("fleet config has no parent directory")?;
        managed_fs::create_private_directory(parent)?;
        let _lock = managed_fs::lock_directory(parent, false)?;
        let stale_error = match expected {
            managed_fs::ExpectedState::Absent => {
                "fleet config was created since preview; re-run preview and retry"
            }
            managed_fs::ExpectedState::Sha256(_) => {
                "fleet config changed since preview; re-run preview and retry"
            }
        };
        managed_fs::write_with_backup_if_matches(
            &config,
            yaml.as_bytes(),
            schema::MAX_CONFIG_BYTES,
            expected,
            stale_error,
        )?
    } else {
        None
    };
    if json_out {
        json(
            out,
            &serde_json::json!({
                "applied": apply, "backup": backup, "config": config, "id": id, "yaml": yaml
            }),
        )?;
    } else if apply {
        if let Some(backup) = backup {
            writeln!(
                out,
                "Added {}. Updated {} (backup at {}).",
                terminal(id),
                terminal(&config.display().to_string()),
                terminal(&backup.display().to_string())
            )?;
        } else {
            writeln!(
                out,
                "Added {}. Saved {}.",
                terminal(id),
                terminal(&config.display().to_string())
            )?;
        }
    } else {
        out.write_all(yaml.as_bytes())?;
    }
    Ok(())
}

fn add(args: AddOptions, out: &mut impl Write) -> Result<()> {
    let capabilities = args
        .capability
        .into_iter()
        .map(|cap| value::<Capability>(cap).context("invalid host capability"))
        .collect::<Result<Vec<_>>>()?;

    if let Some(target) = args.target {
        let config = crate::resolve_target_config(args.options.config.as_deref())?;
        let existing_source = if managed_fs::regular_file(&config)?.is_some() {
            Some(schema::load_with_source(&config)?)
        } else {
            None
        };
        let fleet = existing_source.as_ref().map(|(fleet, _)| fleet);
        let discovery = discover_local(fleet);
        let matched = discovery.candidates.iter().find(|item| {
            item.id.eq_ignore_ascii_case(&target)
                || item.label.eq_ignore_ascii_case(&target)
                || item.host.eq_ignore_ascii_case(&target)
                || item.suggested_identity == target
                || item
                    .dns_name
                    .as_deref()
                    .is_some_and(|dns| dns.eq_ignore_ascii_case(&target))
        });

        let (id, profile, identity) = if let Some(candidate) = matched {
            ensure!(
                candidate.supported,
                "cannot add '{}': {}",
                candidate.label,
                candidate
                    .unsupported_reason
                    .as_deref()
                    .unwrap_or("unsupported target")
            );
            (
                args.id.unwrap_or_else(|| candidate.id.clone()),
                match args.profile {
                    Some(p) => value(p).context("invalid host profile")?,
                    None => candidate.suggested_profile,
                },
                args.ssh
                    .unwrap_or_else(|| candidate.suggested_identity.clone()),
            )
        } else {
            let user = current_username();
            let raw_host = target.rsplit('@').next().unwrap_or(&target);
            let id = args.id.unwrap_or_else(|| discover::sanitize_id(raw_host));
            let identity = args.ssh.unwrap_or_else(|| {
                if target.contains('@') {
                    target.clone()
                } else {
                    format!("{user}@{target}")
                }
            });
            let profile = match args.profile {
                Some(p) => value(p).context("invalid host profile")?,
                None => Profile::LinuxWorker,
            };
            (id, profile, identity)
        };

        let existing_yaml = existing_source.as_ref().map(|(_, src)| src.as_str());
        let expected_sha = existing_yaml.map(|src| keel::dispatch::sha256(src.as_bytes()));
        let expected = expected_sha.as_deref().map_or(
            managed_fs::ExpectedState::Absent,
            managed_fs::ExpectedState::Sha256,
        );
        let yaml =
            discover::render_fleet_addition(existing_yaml, &id, profile, &identity, &capabilities)?;
        return write_added_yaml(
            &config,
            &yaml,
            &id,
            expected,
            args.apply,
            args.options.json,
            out,
        );
    }

    let id = args.id.context(
        "pass a discovered target (`keel host add <peer>`) or explicit `--id`, `--profile`",
    )?;
    let profile_str = args
        .profile
        .context("pass `--profile` (laptop, station, linux-worker) or a discovered target")?;
    let profile: Profile = value(profile_str).context("invalid host profile")?;
    let config = crate::resolve_target_config(args.options.config.as_deref())?;
    let existing_yaml = if managed_fs::regular_file(&config)?.is_some() {
        Some(schema::load_with_source(&config)?.1)
    } else if args.options.config.is_some() {
        bail!("fleet config does not exist: {}", config.display());
    } else {
        None
    };

    if let Some(original) = existing_yaml {
        let expected_sha = keel::dispatch::sha256(original.as_bytes());
        let (fleet, mut document) = schema::parse_document(&original)?;
        ensure!(!fleet.hosts.contains_key(&id), "host {id} already exists");

        #[derive(Serialize)]
        struct NewHost {
            profile: Profile,
            connection: Connection,
            capabilities: BTreeSet<Capability>,
        }

        let host = NewHost {
            profile,
            connection: args
                .ssh
                .map_or(Connection::Local {}, |identity| Connection::Ssh {
                    identity,
                }),
            capabilities: capabilities.into_iter().collect(),
        };
        let hosts = document
            .get_mut("hosts")
            .and_then(Value::as_mapping_mut)
            .context("fleet config has no hosts mapping")?;
        hosts.insert(Value::String(id.clone()), serde_yaml_ng::to_value(host)?);
        let yaml = serde_yaml_ng::to_string(&document)?;
        schema::parse(&yaml).context("updated fleet config is invalid")?;
        return write_added_yaml(
            &config,
            &yaml,
            &id,
            managed_fs::ExpectedState::Sha256(&expected_sha),
            args.apply,
            args.options.json,
            out,
        );
    }

    let identity = args
        .ssh
        .context("initializing a new config requires --ssh <user@host>")?;
    let yaml = discover::render_fleet_addition(None, &id, profile, &identity, &capabilities)?;
    write_added_yaml(
        &config,
        &yaml,
        &id,
        managed_fs::ExpectedState::Absent,
        args.apply,
        args.options.json,
        out,
    )
}

fn onboard(args: OnboardOptions, out: &mut impl Write) -> Result<()> {
    use crate::process::shell_word;
    use serde_json::json;

    let alias = args.ssh_alias.as_deref().unwrap_or(&args.id);
    ensure!(
        schema::valid_id(&args.id) && args.id != "all",
        "invalid host ID"
    );
    ensure!(
        schema::valid_ssh(alias) && !alias.contains('@') && !alias.contains(".."),
        "invalid SSH alias"
    );
    let user = &args.user;
    ensure!(
        user != "root"
            && user.len() <= 32
            && user.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && user
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-')),
        "worker user must be a non-root Unix username"
    );
    let hostname = &args.host;
    ensure!(
        discover::valid_tailnet_host(hostname),
        "host must be a Tailscale IP, .ts.net name or short tailnet DNS name"
    );

    let config = managed_fs::absolute(&crate::resolve_existing_config(
        args.options.config.as_deref(),
    )?)?;
    let parent = config
        .parent()
        .context("fleet config has no parent directory")?;
    let _lock = args
        .apply
        .then(|| managed_fs::lock_directory(parent, false))
        .transpose()?;
    managed_fs::regular_file(&config)?.context("fleet config does not exist")?;
    let (fleet, mut document) = schema::load_document(&config)?;
    let profile = match args.profile {
        RemoteProfile::Station => Profile::Station,
        RemoteProfile::LinuxWorker => Profile::LinuxWorker,
    };
    let port = fleet
        .topology
        .tracing
        .as_ref()
        .map_or_else(schema::default_tracing_port, |tracing| tracing.port);
    let upgrade_rung = match (fleet.rung, profile) {
        (schema::Rung::Three, _) | (_, Profile::LinuxWorker) => 3,
        (_, Profile::Station)
            if fleet
                .hosts
                .values()
                .any(|host| host.profile == Profile::Station) =>
        {
            3
        }
        _ => 2,
    };
    let hosts = document["hosts"]
        .as_mapping_mut()
        .context("missing fleet hosts")?;
    let host = hosts
        .entry(Value::String(args.id.clone()))
        .or_insert(Value::Null);
    if let Some(existing) = fleet.hosts.get(&args.id) {
        // The initial onboarding plan can declare a remote tracing host before its SSH details are known.
        ensure!(
            existing.profile == profile
                && matches!(&existing.connection, Connection::Ssh { identity } if identity == &args.id || identity == alias),
            "a different host already uses this ID"
        );
    }
    ensure!(
        fleet.hosts.iter().all(|(id, host)| id == &args.id
            || !matches!(&host.connection, Connection::Ssh { identity } if identity == alias)),
        "SSH alias already belongs to another fleet host"
    );
    host["profile"] = serde_yaml_ng::to_value(profile)?;
    host["connection"] = serde_yaml_ng::to_value(Connection::Ssh {
        identity: alias.into(),
    })?;
    let trace_host = if hostname.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{hostname}]")
    } else {
        hostname.to_owned()
    };
    if args.set_tracing_primary
        || fleet
            .topology
            .tracing
            .as_ref()
            .is_some_and(|tracing| tracing.primary_host == args.id)
    {
        host["tracing_endpoint"] = Value::String(format!("http://{trace_host}:{port}"));
    }
    document["rung"] = Value::Number(upgrade_rung.into());
    if args.set_tracing_primary {
        let exporters: BTreeSet<_> = fleet.hosts.keys().filter(|id| **id != args.id).collect();
        let tracing = &mut document["topology"]["tracing"];
        tracing["primary_host"] = Value::String(args.id.clone());
        tracing["export_from"] = serde_yaml_ng::to_value(exporters)?;
        tracing["bind_mode"] = Value::String("tailnet-only".into());
    }
    if args.export_traces {
        let tracing = document["topology"]["tracing"]
            .as_mapping_mut()
            .context("--export-traces requires topology.tracing")?;
        let mut exporters = fleet
            .topology
            .tracing
            .as_ref()
            .context("--export-traces requires topology.tracing")?
            .export_from
            .clone();
        exporters.insert(args.id.clone());
        tracing.insert(
            Value::String("export_from".into()),
            serde_yaml_ng::to_value(exporters)?,
        );
    }
    let yaml = serde_yaml_ng::to_string(&document)?;
    schema::parse(&yaml).context("updated fleet config is invalid")?;
    let tailnet = probe::tailscale_running();
    let key = format!(".ssh/keel-{}_ed25519", args.id);
    let keygen =
        format!("mkdir -p -m 700 \"$HOME/.ssh\" && ssh-keygen -t ed25519 -f \"$HOME/{key}\"");
    let pin = format!(
        "ssh-keyscan -T 5 -t ed25519 {} > \"$HOME/.ssh/keel-{}.hostkey\" && ssh-keygen -lf \"$HOME/.ssh/keel-{}.hostkey\"",
        shell_word(hostname),
        args.id,
        args.id
    );
    let pin_confirm = format!(
        "cat \"$HOME/.ssh/keel-{}.hostkey\" >> \"$HOME/.ssh/known_hosts\"",
        args.id
    );
    let ssh_config = format!(
        "Host {alias}\n    HostName {hostname}\n    User {user}\n    IdentityFile ~/{key}\n    IdentityAgent none\n    ForwardAgent no\n    IdentitiesOnly yes\n    StrictHostKeyChecking yes\n"
    );
    let bootstrap = bootstrap(args.profile, user);
    let backup_path = managed_fs::backup_path(&config)?;
    managed_fs::regular_file(&backup_path)?;
    let backup = if args.apply {
        managed_fs::write_with_backup(&config, yaml.as_bytes(), schema::MAX_CONFIG_BYTES)?
    } else {
        None
    };
    if args.options.json {
        return crate::json(
            out,
            &json!({
                "applied": args.apply,
                "config": config,
                "backup": backup,
                "yaml": yaml,
                "tailscale_sign_in": (!tailnet).then_some("tailscale up"),
                "keygen": keygen,
                "public_key": format!("cat \"$HOME/{key}.pub\""),
                "remote_bootstrap": bootstrap,
                "host_key_scan": pin,
                "host_key_confirm": "Compare the fingerprint with the worker's local host key before adding it to known_hosts.",
                "host_key_install": pin_confirm,
                "ssh_config": ssh_config,
                "tracing_next_step": args.export_traces.then(|| format!("keel plan --config {} && keel tracing status --config {}", shell_word(&config.display().to_string()), shell_word(&config.display().to_string()))),
            }),
        );
    }
    if !tailnet {
        writeln!(
            out,
            "Sign into Tailscale interactively with `tailscale up`."
        )?;
    }
    writeln!(
        out,
        "Generate the one-way key on this machine\n{keygen}\ncat \"$HOME/{key}.pub\""
    )?;
    writeln!(out, "Run on the worker from an admin console\n{bootstrap}")?;
    writeln!(out, "Scan the worker's host key locally\n{pin}")?;
    writeln!(
        out,
        "Compare that fingerprint with the worker's local host key. If it matches, run\n{pin_confirm}"
    )?;
    writeln!(
        out,
        "Merge this stanza into ~/.ssh/config before broader Host entries\n{ssh_config}"
    )?;
    if let Some(backup) = backup {
        writeln!(
            out,
            "Manifest saved. Backup at {}",
            terminal(&backup.display().to_string())
        )?;
    } else if !args.apply {
        out.write_all(yaml.as_bytes())?;
    }
    if args.export_traces {
        let config_word = shell_word(&config.display().to_string());
        writeln!(out, "Next: keel plan --config {config_word}")?;
        writeln!(out, "Next: keel tracing status --config {config_word}")?;
    }
    Ok(())
}

fn bootstrap(profile: RemoteProfile, user: &str) -> String {
    let create = match profile {
        RemoteProfile::Station => format!("sudo /usr/sbin/sysadminctl -addUser {user} -password -"),
        RemoteProfile::LinuxWorker => {
            format!("sudo useradd --create-home --shell /bin/sh -- {user}")
        }
    };
    let privilege = if profile == RemoteProfile::LinuxWorker {
        "# D7: an admin may separately install the SHA-pinned upgrade wrapper declared in the component lock and its narrow sudoers rule.\n"
    } else {
        ""
    };
    let as_worker = r#"set -eu
umask 077
[ "$(id -u)" -ne 0 ]
[ -n "$HOME" ] && [ ! -L "$HOME" ] && [ ! -L "$HOME/.local" ] &&
    [ ! -L "$HOME/.local/bin" ] && [ ! -L "$HOME/.ssh" ] &&
    [ ! -L "$HOME/.ssh/authorized_keys" ]
mkdir -p "$HOME/.local/bin" "$HOME/.ssh"
chmod 700 "$HOME/.ssh"
printf '%s\n' 'Paste the workstation public key, then press Enter:'
IFS= read -r key
case "$key" in
    'ssh-ed25519 '*) ;;
    *) printf '%s\n' 'Expected an ED25519 public key' >&2; exit 1 ;;
esac
touch "$HOME/.ssh/authorized_keys"
chmod 600 "$HOME/.ssh/authorized_keys"
grep -Fqx -- "$key" "$HOME/.ssh/authorized_keys" ||
    printf '%s\n' "$key" >> "$HOME/.ssh/authorized_keys"
"#;
    format!(
        "(\nset -eu\n# Choose a dedicated worker account. Review any existing account before continuing.\nif ! id {user} >/dev/null 2>&1; then\n    {create}\nfi\nsudo -H -u {user} sh -c {}\n{privilege}sudo ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub\n)",
        crate::process::shell_word(as_worker)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    const BASE_FLEET: &str = "schema_version: '2'\nrung: 3\nhosts:\n  relay:\n    profile: station\n    connection: {kind: local}\n";

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "keel-host-unit-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn write_added_yaml_rejects_concurrent_peer_update_behind_directory_lock() {
        let dir = temp_dir("concurrent-peer");
        let cfg = dir.join("fleet.yaml");
        let backup = dir.join("fleet.yaml.bak");
        fs::write(&cfg, BASE_FLEET).unwrap();
        let sha0 = keel::dispatch::sha256(BASE_FLEET.as_bytes());
        let yaml_alpha = discover::render_fleet_addition(
            Some(BASE_FLEET),
            "alpha",
            Profile::LinuxWorker,
            "probe@alpha.example",
            &[],
        )
        .unwrap();
        let yaml_beta = discover::render_fleet_addition(
            Some(BASE_FLEET),
            "beta",
            Profile::LinuxWorker,
            "probe@beta.example",
            &[],
        )
        .unwrap();

        let lock = managed_fs::lock_directory(&dir, false).unwrap();
        let (tx, rx) = mpsc::channel();
        let cfg_worker = cfg.clone();
        let sha_worker = sha0.clone();
        let worker = std::thread::spawn(move || {
            let mut buf = Vec::new();
            tx.send(()).unwrap();
            write_added_yaml(
                &cfg_worker,
                &yaml_alpha,
                "alpha",
                managed_fs::ExpectedState::Sha256(&sha_worker),
                true,
                true,
                &mut buf,
            )
        });

        rx.recv().unwrap();
        managed_fs::write_with_backup_if_matches(
            &cfg,
            yaml_beta.as_bytes(),
            schema::MAX_CONFIG_BYTES,
            managed_fs::ExpectedState::Sha256(&sha0),
            "stale",
        )
        .unwrap();
        drop(lock);

        let err = worker.join().unwrap().unwrap_err();
        assert!(
            err.to_string()
                .contains("fleet config changed since preview")
        );
        assert_eq!(fs::read_to_string(&cfg).unwrap(), yaml_beta);
        assert_eq!(fs::read_to_string(&backup).unwrap(), BASE_FLEET);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_added_yaml_rejects_concurrent_initial_creation() {
        let dir = temp_dir("concurrent-create");
        let cfg = dir.join("fleet.yaml");
        let backup = dir.join("fleet.yaml.bak");
        let yaml_alpha = discover::render_fleet_addition(
            None,
            "alpha",
            Profile::LinuxWorker,
            "probe@alpha.example",
            &[],
        )
        .unwrap();
        let yaml_beta = discover::render_fleet_addition(
            None,
            "beta",
            Profile::LinuxWorker,
            "probe@beta.example",
            &[],
        )
        .unwrap();

        let lock = managed_fs::lock_directory(&dir, false).unwrap();
        let (tx, rx) = mpsc::channel();
        let cfg_worker = cfg.clone();
        let worker = std::thread::spawn(move || {
            let mut buf = Vec::new();
            tx.send(()).unwrap();
            write_added_yaml(
                &cfg_worker,
                &yaml_alpha,
                "alpha",
                managed_fs::ExpectedState::Absent,
                true,
                true,
                &mut buf,
            )
        });

        rx.recv().unwrap();
        managed_fs::write_with_backup_if_matches(
            &cfg,
            yaml_beta.as_bytes(),
            schema::MAX_CONFIG_BYTES,
            managed_fs::ExpectedState::Absent,
            "stale",
        )
        .unwrap();
        drop(lock);

        let err = worker.join().unwrap().unwrap_err();
        assert!(err.to_string().contains("created since preview"));
        assert_eq!(fs::read_to_string(&cfg).unwrap(), yaml_beta);
        assert!(!backup.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_added_yaml_rejects_conflicting_same_host_id_race() {
        let dir = temp_dir("same-id");
        let cfg = dir.join("fleet.yaml");
        let backup = dir.join("fleet.yaml.bak");
        fs::write(&cfg, BASE_FLEET).unwrap();
        let sha0 = keel::dispatch::sha256(BASE_FLEET.as_bytes());
        let yaml_alpha = discover::render_fleet_addition(
            Some(BASE_FLEET),
            "peer-one",
            Profile::LinuxWorker,
            "probe@alpha.example",
            &[],
        )
        .unwrap();
        let yaml_beta = discover::render_fleet_addition(
            Some(BASE_FLEET),
            "peer-one",
            Profile::LinuxWorker,
            "probe@beta.example",
            &[],
        )
        .unwrap();

        let mut buf = Vec::new();
        write_added_yaml(
            &cfg,
            &yaml_beta,
            "peer-one",
            managed_fs::ExpectedState::Sha256(&sha0),
            true,
            true,
            &mut buf,
        )
        .unwrap();
        let err = write_added_yaml(
            &cfg,
            &yaml_alpha,
            "peer-one",
            managed_fs::ExpectedState::Sha256(&sha0),
            true,
            true,
            &mut buf,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("fleet config changed since preview")
        );
        let current = fs::read_to_string(&cfg).unwrap();
        assert!(current.contains("probe@beta.example"));
        assert!(!current.contains("probe@alpha.example"));
        assert_eq!(fs::read_to_string(&backup).unwrap(), BASE_FLEET);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_added_yaml_handles_unchanged_replay_stale_replay_and_exact_backup() {
        let dir = temp_dir("replay");
        let cfg = dir.join("fleet.yaml");
        let backup = dir.join("fleet.yaml.bak");
        fs::write(&cfg, BASE_FLEET).unwrap();
        fs::set_permissions(&cfg, fs::Permissions::from_mode(0o640)).unwrap();
        let sha0 = keel::dispatch::sha256(BASE_FLEET.as_bytes());

        // Unchanged replay with matching digest succeeds with no backup created.
        let mut buf = Vec::new();
        write_added_yaml(
            &cfg,
            BASE_FLEET,
            "relay",
            managed_fs::ExpectedState::Sha256(&sha0),
            true,
            true,
            &mut buf,
        )
        .unwrap();
        let replay: serde_json::Value = serde_json::from_slice(&buf).unwrap();
        assert!(replay["backup"].is_null());
        assert!(!backup.exists());
        assert_eq!(fs::read_to_string(&cfg).unwrap(), BASE_FLEET);

        // Valid write updates config and writes exact backup preserving mode.
        let yaml_alpha = discover::render_fleet_addition(
            Some(BASE_FLEET),
            "alpha",
            Profile::LinuxWorker,
            "probe@alpha.example",
            &[],
        )
        .unwrap();
        buf.clear();
        write_added_yaml(
            &cfg,
            &yaml_alpha,
            "alpha",
            managed_fs::ExpectedState::Sha256(&sha0),
            true,
            true,
            &mut buf,
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&cfg).unwrap(), yaml_alpha);
        assert_eq!(fs::read_to_string(&backup).unwrap(), BASE_FLEET);
        assert_eq!(
            fs::metadata(&cfg).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(
            fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o640
        );

        // Stale replay with prior digest is rejected cleanly without touching config or backup.
        buf.clear();
        let err = write_added_yaml(
            &cfg,
            &yaml_alpha,
            "alpha",
            managed_fs::ExpectedState::Sha256(&sha0),
            true,
            true,
            &mut buf,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("fleet config changed since preview")
        );
        assert_eq!(fs::read_to_string(&cfg).unwrap(), yaml_alpha);
        assert_eq!(fs::read_to_string(&backup).unwrap(), BASE_FLEET);

        let _ = fs::remove_dir_all(&dir);
    }
}
