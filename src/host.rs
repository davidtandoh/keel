use std::collections::BTreeSet;
use std::io::Write;
use std::net::IpAddr;
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;

use crate::managed_fs;
use crate::probe;
use crate::schema::{self, Capability, Connection, Host, Profile};
use crate::{ConfigOptions, ProbeResult, exit, gib, json, terminal};

#[derive(Subcommand)]
pub enum HostCommand {
    /// List the declared hosts and their fleet roles.
    List(ConfigOptions),
    /// Read hardware metrics from one declared host or the whole fleet.
    Probe {
        #[command(flatten)]
        options: ConfigOptions,
        #[arg(long)]
        host: Option<String>,
    },
    /// Preview a new host entry or save it with --apply.
    Add(AddOptions),
    /// Preview SSH and manifest setup for an unprivileged worker.
    Onboard(OnboardOptions),
}

#[derive(Args)]
pub struct AddOptions {
    #[command(flatten)]
    options: ConfigOptions,
    #[arg(long)]
    id: String,
    #[arg(long)]
    profile: String,
    #[arg(long, allow_hyphen_values = true)]
    ssh: Option<String>,
    #[arg(long)]
    capability: Vec<String>,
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
    options: ConfigOptions,
    #[arg(long)]
    id: String,
    #[arg(long)]
    profile: RemoteProfile,
    #[arg(long)]
    user: String,
    #[arg(long)]
    host: String,
    #[arg(long)]
    ssh_alias: Option<String>,
    #[arg(long)]
    set_tracing_primary: bool,
    #[arg(long)]
    export_traces: bool,
    #[arg(long, conflicts_with = "dry_run")]
    apply: bool,
    #[arg(long)]
    dry_run: bool,
}

#[derive(Serialize)]
struct Entry<'a> {
    id: &'a str,
    profile: Profile,
    connection: String,
    capabilities: &'a BTreeSet<Capability>,
    roles: Vec<&'static str>,
}

#[derive(Serialize)]
struct Report<'a> {
    id: &'a str,
    connection: String,
    reachable: bool,
    #[serde(flatten)]
    result: ProbeResult<probe::System>,
}

impl HostCommand {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::List(options) | Self::Probe { options, .. } => options.json,
            Self::Add(args) => args.options.json,
            Self::Onboard(args) => args.options.json,
        }
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        match self {
            Self::List(options) => list(options, out)?,
            Self::Probe { options, host } => return probe(options, host.as_deref(), out),
            Self::Add(args) => add(args, out)?,
            Self::Onboard(args) => onboard(args, out)?,
        }
        Ok(ExitCode::SUCCESS)
    }
}

fn connection(host: &Host) -> String {
    match &host.connection {
        Connection::Local {} => "local".into(),
        Connection::Ssh { identity } => format!("ssh:{identity}"),
    }
}

fn list(options: ConfigOptions, out: &mut impl Write) -> Result<()> {
    let fleet = schema::load(&options.config)?;
    let mut entries = Vec::new();
    for (id, host) in &fleet.hosts {
        let mut roles = Vec::new();
        if fleet
            .topology
            .control_plane
            .as_ref()
            .is_some_and(|control| control.omnigent_host == *id)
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

fn probe(options: ConfigOptions, selected: Option<&str>, out: &mut impl Write) -> Result<ExitCode> {
    let fleet = schema::load(&options.config)?;
    if let Some(id) = selected {
        ensure!(fleet.hosts.contains_key(id), "unknown host {id}");
    }
    let mut reports = Vec::new();
    for (id, host) in &fleet.hosts {
        if selected.is_some_and(|selected| selected != id) {
            continue;
        }
        let probe = probe::probe_host(&host.connection);
        reports.push(Report {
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

fn add(args: AddOptions, out: &mut impl Write) -> Result<()> {
    let config = managed_fs::absolute(&args.options.config)?;
    let parent = config
        .parent()
        .context("fleet config has no parent directory")?;
    let _lock = args
        .apply
        .then(|| managed_fs::lock_directory(parent, false))
        .transpose()?;
    managed_fs::regular_file(&config)?
        .with_context(|| format!("fleet config does not exist: {}", config.display()))?;
    let (fleet, original) = schema::load_with_source(&config)?;
    ensure!(
        !fleet.hosts.contains_key(&args.id),
        "host {} already exists",
        args.id
    );

    #[derive(Serialize)]
    struct NewHost {
        profile: Profile,
        connection: Connection,
        capabilities: BTreeSet<Capability>,
    }

    let host = NewHost {
        profile: value(args.profile).context("invalid host profile")?,
        connection: args
            .ssh
            .map_or(Connection::Local {}, |identity| Connection::Ssh {
                identity,
            }),
        capabilities: args
            .capability
            .into_iter()
            .map(|capability| value(capability).context("invalid host capability"))
            .collect::<Result<_>>()?,
    };
    let mut document: Value = serde_yaml_ng::from_str(&original)?;
    let hosts = document
        .get_mut("hosts")
        .and_then(Value::as_mapping_mut)
        .context("fleet config has no hosts mapping")?;
    hosts.insert(
        Value::String(args.id.clone()),
        serde_yaml_ng::to_value(host)?,
    );
    let yaml = serde_yaml_ng::to_string(&document)?;
    schema::parse(&yaml).context("updated fleet config is invalid")?;
    let backup = if args.apply {
        managed_fs::write_with_backup(&config, yaml.as_bytes(), schema::MAX_CONFIG_BYTES)?
    } else {
        None
    };
    if args.options.json {
        json(
            out,
            &serde_json::json!({
                "applied": args.apply, "backup": backup, "config": config, "id": args.id, "yaml": yaml
            }),
        )?;
    } else if let Some(backup) = backup {
        writeln!(
            out,
            "Added {}. Backup written to {}",
            args.id,
            terminal(&backup.display().to_string())
        )?;
    } else {
        out.write_all(yaml.as_bytes())?;
    }
    Ok(())
}

fn valid_tailnet_host(host: &str) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return probe::tailnet_address(ip);
    }
    let host = host.to_ascii_lowercase();
    if host.contains('.') && !host.ends_with(".ts.net") {
        return false;
    }
    host.len() <= 253 && host.split('.').all(schema::valid_id)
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
        valid_tailnet_host(hostname),
        "host must be a Tailscale IP, .ts.net name or short tailnet DNS name"
    );

    let config = managed_fs::absolute(&args.options.config)?;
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
        "# D7: an admin may separately install the SHA-pinned /usr/local/sbin/fleet-upgrade-omnigent wrapper and its narrow sudoers rule.\n"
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
