//! Local policy checks, user schedules and metadata-only sensor recipes.
//! Only the watchdog's explicit apply path changes files.
use std::env;
use std::fs;
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::schedule::{PLIST_OWNER, Platform, SYSTEMD_OWNER};
use crate::{dispatch, jobs, local_file, managed_fs, schema, sessions};

const MAX_BYTES: usize = 256 * 1024;
const MAX_ENTRIES: usize = 64;
const DEFAULT_INTERVAL: u32 = 900;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Review local policy, shareable artifacts and MCP definitions.
    Scan {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Check local sensor prerequisites without running programs.
    Sensors {
        #[arg(long)]
        json: bool,
    },
    /// Preview or verify a sensor's prerequisites without installing software.
    Bootstrap {
        #[arg(long)]
        sensor: String,
        #[command(flatten)]
        options: Change,
    },
    /// Preview or change a periodic local scan schedule for the next login.
    Watchdog {
        /// Install the user's scan schedule.
        #[arg(long, required_unless_present = "disable", conflicts_with = "disable")]
        enable: bool,
        /// Move owned schedule files to inactive .disabled files.
        #[arg(long, required_unless_present = "enable")]
        disable: bool,
        /// Seconds between scans (300 to 86400).
        #[arg(long, default_value_t = DEFAULT_INTERVAL)]
        interval: u32,
        #[command(flatten)]
        options: Change,
    },
}

#[derive(clap::Args)]
pub struct Change {
    /// Show the proposed changes (default).
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    json: bool,
}

impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::Scan { json, .. } | Self::Sensors { json } => *json,
            Self::Bootstrap { options, .. } | Self::Watchdog { options, .. } => options.json,
        }
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let as_json = self.json_requested();
        match self {
            Self::Scan { config, .. } => {
                let report = scan(config.as_deref())?;
                if as_json {
                    crate::json(out, &report)?;
                } else {
                    writeln!(
                        out,
                        "Local security · {} · {} findings",
                        report.posture.grade,
                        report.findings.len()
                    )?;
                    for row in report.findings {
                        writeln!(
                            out,
                            "[{}] {}  {}\n  {}",
                            row.severity, row.target, row.title, row.remediation
                        )?;
                    }
                }
            }
            Self::Sensors { .. } => {
                let sensors = catalog();
                if as_json {
                    crate::json(out, &sensors)?;
                } else {
                    for sensor in sensors {
                        let status = if sensor.installed {
                            "installed"
                        } else if sensor.prerequisites_met {
                            "ready to set up"
                        } else {
                            "missing prerequisites"
                        };
                        writeln!(
                            out,
                            "{} · {} · {}\n  {}",
                            sensor.label, status, sensor.role, sensor.bootstrap_command
                        )?;
                    }
                }
            }
            Self::Bootstrap { sensor, options } => {
                let plan = bootstrap(&sensor)?;
                let result = if options.apply {
                    attest(&sensor, &plan)?
                } else {
                    plan
                };
                if as_json || options.apply {
                    crate::json(out, &result)?;
                } else {
                    writeln!(out, "Prerequisite preview for {sensor}")?;
                    for check in result["commands"].as_array().into_iter().flatten() {
                        writeln!(out, "  {}", check.as_str().unwrap_or_default())?;
                    }
                    writeln!(
                        out,
                        "Guarded request\n{}",
                        result["config_snippet"].as_str().unwrap_or_default()
                    )?;
                }
            }
            Self::Watchdog {
                enable,
                interval,
                options,
                ..
            } => {
                let request = WatchdogRequest {
                    enable,
                    interval_seconds: interval,
                };
                let plan = request.plan()?;
                if options.apply {
                    crate::json(out, &request.apply(&plan)?)?;
                } else if as_json {
                    crate::json(out, &plan)?;
                } else {
                    if enable {
                        writeln!(
                            out,
                            "Watchdog preview · enable at next login · {interval} seconds"
                        )?;
                    } else {
                        writeln!(out, "Watchdog preview · disable at next login")?;
                    }
                    for unit in plan.units {
                        if enable {
                            writeln!(out, "{}\n{}", unit.path, unit.content)?;
                        } else if let Some(destination) = unit.move_to {
                            writeln!(out, "{} -> {destination}", unit.path)?;
                        }
                    }
                }
            }
        }
        Ok(ExitCode::SUCCESS)
    }
}

// A package manager can satisfy a prerequisite without installing the sensor.
struct Sensor {
    id: &'static str,
    role: &'static str,
    binaries: &'static [&'static str],
    requires: &'static [&'static str],
}

const SENSORS: &[Sensor] = &[
    Sensor {
        id: "osquery",
        role: "SQL host state & persistence queries",
        binaries: &["osqueryi", "osqueryd"],
        requires: &["osqueryi|osqueryd"],
    },
    Sensor {
        id: "mcp-scan",
        role: "MCP server & tool-poisoning audit",
        binaries: &["mcp-scan"],
        requires: &["mcp-scan|uv|pipx"],
    },
    Sensor {
        id: "falco",
        role: "Runtime syscall & container anomaly alerts",
        binaries: &["falco"],
        requires: &["falco|docker"],
    },
    Sensor {
        id: "lulu",
        role: "macOS outbound connection monitor",
        binaries: &["lulu"],
        requires: &["lulu|brew"],
    },
    Sensor {
        id: "lynis",
        role: "Host hardening & baseline audit",
        binaries: &["lynis"],
        requires: &["lynis|brew"],
    },
];

#[derive(Serialize)]
pub(crate) struct SecuritySensorRecipe {
    pub(crate) id: &'static str,
    label: &'static str,
    role: &'static str,
    installed: bool,
    requires: &'static [&'static str],
    missing_prerequisites: Vec<&'static str>,
    pub(crate) prerequisites_met: bool,
    bootstrap_command: String,
}

fn on_path(name: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).take(128).any(|dir| {
            dir.is_absolute()
                && dir
                    .join(name)
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
        })
    })
}

impl Sensor {
    fn recipe(&self, available: impl Fn(&str) -> bool) -> SecuritySensorRecipe {
        let missing: Vec<_> = self
            .requires
            .iter()
            .copied()
            .filter(|group| !group.split('|').any(&available))
            .collect();
        SecuritySensorRecipe {
            id: self.id,
            label: self.id,
            role: self.role,
            installed: self.binaries.iter().any(|name| available(name)),
            requires: self.requires,
            prerequisites_met: missing.is_empty(),
            missing_prerequisites: missing,
            bootstrap_command: format!("keel security bootstrap --sensor {} --dry-run", self.id),
        }
    }
}

pub(crate) fn sensor_recipes(available: impl Fn(&str) -> bool) -> Vec<SecuritySensorRecipe> {
    SENSORS.iter().map(|s| s.recipe(&available)).collect()
}

fn catalog() -> Vec<SecuritySensorRecipe> {
    sensor_recipes(on_path)
}

pub fn bootstrap(sensor: &str) -> Result<Value> {
    let recipe = SENSORS
        .iter()
        .find(|s| s.id == sensor)
        .context("unknown sensor, run keel security sensors")?
        .recipe(on_path);
    Ok(bootstrap_preview(&recipe))
}

pub(crate) const BOOTSTRAP_DESCRIPTION: &str = "Preview the sensor recipe and verify prerequisites on PATH. No packages are downloaded or installed.";

pub(crate) fn bootstrap_preview(recipe: &SecuritySensorRecipe) -> Value {
    let commands: Vec<_> = recipe
        .requires
        .iter()
        .map(|group| {
            group
                .split('|')
                .map(|name| format!("command -v {name}"))
                .collect::<Vec<_>>()
                .join(" || ")
        })
        .collect();
    let request = json!({"action_id":"security.bootstrap","params":{"sensor":recipe.id}});
    json!({"sensor":recipe.id,"recipe":recipe,"commands":commands, "config_snippet":request.to_string(),
        "operation":"prerequisite_check","description":BOOTSTRAP_DESCRIPTION,
        "dry_run":true,"applied":false,"receipt":null})
}

pub fn attest(sensor: &str, expected: &Value) -> Result<Value> {
    let mut current = bootstrap(sensor)?;
    ensure!(
        &current == expected,
        "sensor prerequisites changed, preview again"
    );
    ensure!(
        current["recipe"]["prerequisites_met"] == true,
        "missing sensor prerequisites, run keel security sensors"
    );
    current["dry_run"] = json!(false);
    current["applied"] = json!(true);
    current["receipt"] = json!({"sensor":sensor,"operation":"prerequisite_check","verified_utc":jobs::now()?, "prerequisites_met":true});
    Ok(current)
}

#[derive(Serialize)]
struct Finding {
    id: String,
    source: &'static str,
    severity: &'static str,
    category: &'static str,
    title: &'static str,
    detail: &'static str,
    target: String,
    remediation: &'static str,
}

#[derive(Default, Serialize)]
struct Posture {
    grade: &'static str,
    hostnames_leaked: usize,
    paths_leaked: usize,
    secrets_leaked: usize,
    open_findings: usize,
    high_count: usize,
    medium_count: usize,
    low_count: usize,
    scanned_utc: String,
}

#[derive(Serialize)]
pub struct Report {
    status: &'static str,
    posture: Posture,
    findings: Vec<Finding>,
    watchdog: Watchdog,
    sensors: Vec<SecuritySensorRecipe>,
}

impl Report {
    pub fn critical_finding_titles(&self) -> Vec<String> {
        self.findings
            .iter()
            .filter(|f| f.severity.eq_ignore_ascii_case("critical"))
            .map(|f| f.title.to_owned())
            .collect()
    }
}

#[derive(Default)]
struct Audit<'a> {
    findings: Vec<Finding>,
    posture: Posture,
    artifacts: usize,
    bindings: Option<&'a mut Vec<String>>,
}

// Each flag produces at most one finding per file. No input text, server name
// or operator-controlled filename is ever copied into a report.
#[derive(Default)]
struct Checks {
    shell: bool,
    unpinned: bool,
    exposed: bool,
    secret: bool,
    hostname: bool,
}

fn loopback(address: &str) -> bool {
    let address = address.trim();
    if let Ok(socket) = address.parse::<SocketAddr>() {
        return socket.ip().is_loopback();
    }
    if let Ok(ip) = address.trim_matches(['[', ']']).parse::<IpAddr>() {
        return ip.is_loopback();
    }
    address
        .split(':')
        .next()
        .is_some_and(|host| host.eq_ignore_ascii_case("localhost"))
}

fn remote_unpinned(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or_default();
    !loopback(host)
        && !value.rsplit_once('#').is_some_and(|(_, revision)| {
            let digest = revision.strip_prefix("sha256=").unwrap_or(revision);
            matches!(digest.len(), 40 | 64) && digest.bytes().all(|c| c.is_ascii_hexdigit())
        })
}

fn package_pinned(package: &str) -> bool {
    if package.starts_with(['.', '/']) || package.starts_with("file:") {
        return true;
    }
    if package.contains("://") {
        return !remote_unpinned(package);
    }
    let Some((name, version)) = package.rsplit_once('@') else {
        return false;
    };
    let base = version.split(['-', '+']).next().unwrap_or_default();
    !name.is_empty()
        && base.split('.').count() == 3
        && base
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

impl Checks {
    fn server(&mut self, server: &Value) {
        let command = server["command"].as_str().unwrap_or_default();
        let mut words = command.split_whitespace().chain(
            server["args"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        );
        let mut program = words.next().unwrap_or_default();
        if program.rsplit('/').next() == Some("env") {
            program = words
                .find(|s| !s.starts_with('-') && !s.contains('='))
                .unwrap_or_default();
        }
        let program = program.rsplit('/').next().unwrap_or_default();
        self.shell |= matches!(
            program,
            "sh" | "bash"
                | "zsh"
                | "fish"
                | "dash"
                | "ksh"
                | "cmd"
                | "cmd.exe"
                | "powershell"
                | "pwsh"
        ) || ["|", "&&", ";", "`", "$("]
            .iter()
            .any(|s| command.contains(s));
        self.unpinned |= ["url", "serverUrl", "httpUrl"]
            .iter()
            .filter_map(|k| server[*k].as_str())
            .any(remote_unpinned)
            || remote_unpinned(command);
        let mut package = matches!(program, "npx" | "npx.cmd");
        for arg in words {
            self.unpinned |= remote_unpinned(arg);
            if package && !arg.starts_with('-') {
                self.unpinned |= !package_pinned(arg);
                package = false;
            }
        }
    }

    fn visit(&mut self, value: &Value) {
        match value {
            Value::Object(map) => {
                let tailnet = matches!(
                    value["bind_mode"].as_str(),
                    Some("tailnet-only" | "tailnet")
                ) || value["tailnet"] == true
                    || value["tailnet_mode"] == true;
                for (key, child) in map {
                    if matches!(key.as_str(), "mcpServers" | "mcp_servers" | "servers")
                        && let Some(servers) = child.as_object()
                    {
                        for server in servers.values() {
                            self.server(server);
                        }
                    }
                    if let Some(text) = child.as_str() {
                        self.exposed |= !tailnet
                            && matches!(
                                key.as_str(),
                                "bind"
                                    | "bind_addr"
                                    | "bind_address"
                                    | "listen"
                                    | "listen_addr"
                                    | "listen_address"
                                    | "studio_bind"
                                    | "daemon_bind"
                            )
                            && !text.is_empty()
                            && !loopback(text)
                            && !matches!(text, "loopback" | "tailnet-only");
                        self.hostname |= matches!(key.as_str(), "hostname" | "host_name")
                            && !text.is_empty()
                            && !loopback(text);
                        self.secret |= local_file::secret_field(key)
                            && !text.is_empty()
                            && !text.starts_with('$')
                            && text != "[REDACTED]";
                    }
                    self.visit(child);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.visit(item);
                }
            }
            Value::String(text) => self.secret |= local_file::reject_secrets(text).is_err(),
            _ => {}
        }
    }
}

fn document(path: &Path, text: &str) -> Option<Value> {
    match path.extension()?.to_str()? {
        "json" => serde_json::from_str(text).ok(),
        "toml" => toml::from_str(text).ok(),
        "yaml" | "yml" => {
            schema::check_yaml_structure(text, false).ok()?;
            serde_yaml_ng::from_str(text).ok()
        }
        _ => None,
    }
}

impl Audit<'_> {
    fn add(
        &mut self,
        target: &str,
        severity: &'static str,
        category: &'static str,
        title: &'static str,
        detail: &'static str,
        remediation: &'static str,
    ) {
        self.findings.push(Finding {
            id: dispatch::sha256(format!("{target}\n{title}").as_bytes()),
            source: "builtin",
            severity,
            category,
            title,
            detail,
            target: target.into(),
            remediation,
        });
        self.posture.open_findings += 1;
        match severity {
            "high" => self.posture.high_count += 1,
            "medium" => self.posture.medium_count += 1,
            _ => self.posture.low_count += 1,
        }
    }

    fn unsafe_path(&mut self, target: &str) {
        self.add(
            target,
            "high",
            "filesystem",
            "Unsafe path skipped",
            "A symlink, special file or inaccessible component prevented inspection.",
            "Use an owner-controlled regular file and real parent directories.",
        );
    }

    fn permissions(&mut self, target: &str, meta: &fs::Metadata) {
        if meta.permissions().mode() & 0o002 != 0 {
            self.add(
                target,
                "high",
                "filesystem",
                "World-writable Keel state",
                "Other users can change this entry.",
                "Remove write permission for others and verify ownership.",
            );
        }
    }

    fn limit(&mut self, target: &str) {
        self.add(
            target,
            "low",
            "filesystem",
            "Scan limit reached",
            "Only a bounded set of entries was inspected.",
            "Review remaining entries separately.",
        );
    }

    fn inspect(&mut self, path: &Path, target: &str, home: &Path, config: bool) {
        match managed_fs::regular_file(path) {
            Ok(None) => return,
            Err(_) => return self.unsafe_path(target),
            Ok(Some(meta)) if meta.len() > MAX_BYTES as u64 => {
                return self.add(
                    target,
                    "low",
                    "filesystem",
                    "File exceeds scan limit",
                    "Skipped a file larger than 256 KiB.",
                    "Review the file separately or split the artifact.",
                );
            }
            _ => {}
        }
        let Ok(text) = local_file::read_text(path, MAX_BYTES) else {
            return self.unsafe_path(target);
        };
        if let Some(bindings) = &mut self.bindings {
            bindings.push(dispatch::sha256(path.as_os_str().as_encoded_bytes()));
            bindings.push(dispatch::sha256(text.as_bytes()));
        }
        let mut checks = Checks::default();
        if let Some(doc) = document(path, &text) {
            checks.visit(&doc);
        } else if config {
            self.add(
                target,
                "low",
                "filesystem",
                "Configuration could not be parsed",
                "Structured policy checks were incomplete.",
                "Validate the configuration syntax and scan again.",
            );
        }
        if checks.shell {
            self.add(
                target,
                "high",
                "mcp",
                "Shell wrapper in MCP command",
                "The server definition delegates execution to a shell.",
                "Use a trusted executable and a separate argument list.",
            );
        }
        if checks.unpinned {
            self.add(
                target,
                "medium",
                "mcp",
                "Unpinned MCP dependency",
                "The server uses a floating package or remote URL.",
                "Pin an exact package version or verify an immutable source.",
            );
        }
        if checks.exposed {
            self.add(
                target,
                "high",
                "network",
                "Non-loopback listener",
                "A configured bind leaves loopback without explicit tailnet mode.",
                "Bind to loopback or explicitly configure a tailnet-only listener.",
            );
        }
        let folded = text.to_ascii_lowercase();
        // Plain report text can include assignments outside a structured field.
        let sensitive_line = !config
            && (folded.contains('=') || folded.contains(':'))
            && text.lines().any(|line| {
                !line.trim().is_empty()
                    && !line.chars().any(char::is_control)
                    && local_file::display_metadata(line, 1).is_none()
            });
        if checks.secret || sensitive_line || local_file::reject_secrets(&text).is_err() {
            self.posture.secrets_leaked += 1;
            self.add(
                target,
                "high",
                "secrets",
                "Possible plaintext secret",
                "A credential marker was found.",
                "Remove credentials before sharing and rotate exposed values.",
            );
        }
        if folded.contains("/home/")
            || folded.contains(concat!("/use", "rs/"))
            || home
                .to_str()
                .is_some_and(|h| h.len() > 1 && text.contains(h))
        {
            self.posture.paths_leaked += 1;
            self.add(
                target,
                "medium",
                "secrets",
                "Private path in artifact",
                "Content includes an absolute home path.",
                "Replace personal paths with portable placeholders.",
            );
        }
        if checks.hostname
            || folded.contains('.')
                && folded
                    .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-'))
                    .any(|word| {
                        [".ts.net", ".local", ".internal", ".lan"]
                            .iter()
                            .any(|suffix| word.len() > suffix.len() && word.ends_with(suffix))
                    })
        {
            self.posture.hostnames_leaked += 1;
            self.add(
                target,
                "medium",
                "secrets",
                "Private hostname in artifact",
                "Content includes a private host identifier.",
                "Replace hostnames with anonymous role labels.",
            );
        }
    }

    fn entries(&mut self, path: &Path, target: &str) -> Vec<fs::DirEntry> {
        match managed_fs::bounded_entries(path, MAX_ENTRIES + 1) {
            Ok(mut entries) => {
                if entries.len() > MAX_ENTRIES {
                    self.limit(target);
                    entries.truncate(MAX_ENTRIES);
                }
                entries
            }
            Err(_) => {
                self.unsafe_path(target);
                Vec::new()
            }
        }
    }

    fn state(&mut self, path: &Path, target: &str, home: &Path, config: Option<&Path>) {
        match managed_fs::directory(path) {
            Ok(Some(meta)) => self.permissions(target, &meta),
            Ok(None) => return,
            Err(_) => return self.unsafe_path(target),
        }
        for entry in self.entries(path, target) {
            let path = entry.path();
            let name = entry.file_name();
            let label = entry_label(target, &name);
            let name = name.to_str().unwrap_or_default();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                self.unsafe_path(&label);
                continue;
            };
            if meta.is_symlink() {
                self.unsafe_path(&label);
                continue;
            }
            self.permissions(&label, &meta);
            if meta.is_dir() && matches!(name, "reports" | "share" | "shares" | "exports") {
                self.state_files(&path, &format!("{target}/{name}"), Some(home));
            } else if meta.is_dir() && matches!(name, "receipts" | "jobs" | "traces") {
                // Inspect permissions without reading private operational data.
                self.state_files(&path, &format!("{target}/{name}"), None);
            } else if meta.is_file() && Some(path.as_path()) != config {
                if matches!(
                    name,
                    "fleet.yaml"
                        | "fleet.yml"
                        | "studio.yaml"
                        | "studio.json"
                        | "studio.toml"
                        | "daemon.json"
                        | "daemon.yaml"
                        | "daemon.toml"
                        | "config.yaml"
                        | "config.toml"
                        | "config.json"
                ) {
                    self.inspect(&path, &format!("{target}/{name}"), home, true);
                } else if name.contains("report") || name.contains("share") {
                    self.artifact(&path, &label, home);
                }
            }
        }
    }

    fn state_files(&mut self, dir: &Path, target: &str, artifact_home: Option<&Path>) {
        for entry in self.entries(dir, target) {
            let label = entry_label(target, &entry.file_name());
            match entry.metadata() {
                Ok(meta) if meta.is_file() => {
                    self.permissions(&label, &meta);
                    if let Some(home) = artifact_home {
                        self.artifact(&entry.path(), &label, home);
                    }
                }
                Ok(meta) if meta.is_dir() => self.permissions(&label, &meta),
                _ => self.unsafe_path(&label),
            }
        }
    }

    fn artifact(&mut self, path: &Path, target: &str, home: &Path) {
        // Bound the total across all report directories to 4 MiB per scan.
        const MAX_ARTIFACTS: usize = 16;
        self.artifacts += 1;
        match self.artifacts {
            1..=MAX_ARTIFACTS => self.inspect(path, target, home, false),
            n if n == MAX_ARTIFACTS + 1 => self.limit(target),
            _ => {}
        }
    }
}

// Creating the plans directory must not renumber the findings being approved.
fn entry_label(parent: &str, name: &std::ffi::OsStr) -> String {
    let digest = dispatch::sha256(name.as_encoded_bytes());
    format!("{parent}/[entry {}]", &digest[..12])
}

fn home() -> Result<PathBuf> {
    let path = sessions::home()?;
    ensure!(path.is_absolute(), "HOME must be absolute");
    managed_fs::absolute(&path).map_err(|_| anyhow!("invalid home directory"))
}

pub fn scan(config: Option<&Path>) -> Result<Report> {
    let report = scan_with(config, None)?;
    // Failure-isolated critical finding alert hook (Spec 46).
    crate::notify_cli::notify_security_scan(config, &report);
    Ok(report)
}

fn scan_with(config: Option<&Path>, bindings: Option<&mut Vec<String>>) -> Result<Report> {
    let home = home()?;
    let mut audit = Audit {
        bindings,
        ..Audit::default()
    };
    let default = crate::user_config_path().ok().flatten();
    let explicit = config.is_some();
    let config = config
        .or(default.as_deref())
        .map(managed_fs::absolute)
        .transpose()
        .map_err(|_| anyhow!("invalid configuration path"))?;
    if let Some(path) = config.as_deref() {
        let label = if path == home.join(".config/keel/fleet.yaml") {
            "~/.config/keel/fleet.yaml"
        } else {
            "[fleet config]"
        };
        if explicit {
            ensure!(
                !matches!(managed_fs::regular_file(path), Ok(None)),
                "scan configuration is missing"
            );
        }
        audit.inspect(path, label, &home, true);
        if explicit && audit.bindings.as_ref().is_some_and(|data| data.is_empty()) {
            return Err(anyhow!(
                "cannot bind scan to an unsafe or unreadable configuration"
            ));
        }
    }
    for rel in [
        ".claude.json",
        ".claude/settings.json",
        ".codex/config.toml",
        ".cursor/mcp.json",
        ".kiro/settings/mcp.json",
        ".gemini/config/mcp_config.json",
        ".gemini/antigravity/mcp_config.json",
    ] {
        audit.inspect(&home.join(rel), &format!("~/{rel}"), &home, true);
    }
    for rel in [".config/keel", ".keel"] {
        audit.state(
            &home.join(rel),
            &format!("~/{rel}"),
            &home,
            config.as_deref(),
        );
    }
    if let Ok(state) = keel::state_dir::for_home(&home)
        && state != keel::state_dir::default_in(&home)
    {
        audit.state(&state, "$KEEL_STATE_DIR", &home, config.as_deref());
    }
    if let Ok(Some(root)) = keel::ssh::user_config_root()
        && root != home.join(".config")
    {
        audit.state(
            &root.join("keel"),
            "$XDG_CONFIG_HOME/keel",
            &home,
            config.as_deref(),
        );
    }
    let cwd = env::current_dir().map_err(|_| anyhow!("workspace unavailable"))?;
    for rel in [
        ".mcp.json",
        ".vscode/mcp.json",
        ".vscode/settings.json",
        ".git/config",
        "fleet.yaml",
        "fleet.yml",
    ] {
        let path = cwd.join(rel);
        if config.as_ref() != Some(&path) {
            audit.inspect(&path, &format!("./{rel}"), &home, rel != ".git/config");
        }
    }
    if cwd != home {
        audit.state(&cwd.join(".keel"), "./.keel", &home, config.as_deref());
        for rel in [
            ".claude/settings.json",
            ".cursor/mcp.json",
            ".kiro/settings/mcp.json",
            ".codex/config.toml",
        ] {
            audit.inspect(&cwd.join(rel), &format!("./{rel}"), &home, true);
        }
    }
    audit.state_files(&cwd.join("reports"), "./reports", Some(&home));
    for rel in [
        "report.json",
        "report.md",
        "report.svg",
        "report.html",
        "share.json",
        "share.md",
        "share.svg",
        "share.html",
    ] {
        audit.inspect(&cwd.join(rel), &format!("./{rel}"), &home, false);
    }
    let watchdog = watchdog_status(&mut audit);
    audit.posture.grade = if audit.posture.high_count > 0 {
        "critical"
    } else if audit.posture.open_findings > 0 {
        "warning"
    } else {
        "clean"
    };
    audit.posture.scanned_utc = jobs::now()?;
    Ok(Report {
        status: "ok",
        posture: audit.posture,
        findings: audit.findings,
        watchdog,
        sensors: catalog(),
    })
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WatchdogRequest {
    pub enable: bool,
    #[serde(default = "default_interval")]
    pub interval_seconds: u32,
}

fn default_interval() -> u32 {
    DEFAULT_INTERVAL
}

#[derive(Serialize)]
struct Watchdog {
    installed: bool,
    platform: Platform,
    interval_seconds: u32,
    unit_path: String,
    last_run_utc: Option<String>,
}

#[derive(Serialize, PartialEq)]
struct Unit {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    move_to: Option<String>,
    content: String,
    existing_sha256: Option<String>,
    disabled_sha256: Option<String>,
}

#[derive(Serialize, PartialEq)]
pub struct WatchdogPlan {
    #[serde(flatten)]
    request: WatchdogRequest,
    platform: Platform,
    unit_path: String,
    dry_run: bool,
    applied: bool,
    activation: &'static str,
    units: Vec<Unit>,
    #[serde(skip)]
    directory: PathBuf,
}

fn platform() -> Platform {
    if cfg!(target_os = "macos") {
        Platform::Launchd
    } else {
        Platform::Systemd
    }
}

fn scheduler() -> Result<(PathBuf, &'static str)> {
    let home = home()?;
    if platform() == Platform::Launchd {
        return Ok((home.join("Library/LaunchAgents"), "~/Library/LaunchAgents"));
    }
    let base = keel::ssh::user_config_root()?.context("configuration root unavailable")?;
    let label = if base == home.join(".config") {
        "~/.config/systemd/user"
    } else {
        "$XDG_CONFIG_HOME/systemd/user"
    };
    Ok((managed_fs::absolute(&base)?.join("systemd/user"), label))
}

pub(crate) const PLIST: &str = "io.keel.security-watchdog.plist";
const TIMER: &str = "keel-security-watchdog.timer";
const SERVICE: &str = "keel-security-watchdog.service";
const WANTS: &str = "timers.target.d/keel-security-watchdog.conf";

fn filenames(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::Launchd => &[PLIST],
        Platform::Systemd => &[TIMER, SERVICE, WANTS],
    }
}

pub(crate) fn render(name: &str, interval: u32) -> String {
    match name {
        PLIST => format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
{PLIST_OWNER}
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>io.keel.security-watchdog</string>
<key>EnvironmentVariables</key><dict>
<key>PATH</key><string>/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin</string>
</dict>
<key>ProgramArguments</key><array>
<string>/usr/bin/env</string><string>keel</string><string>security</string><string>scan</string><string>--json</string>
</array>
<key>StartInterval</key><integer>{interval}</integer>
</dict></plist>
"#
        ),
        TIMER => format!(
            "{SYSTEMD_OWNER}\n[Unit]\nDescription=Keel security watchdog\n\n[Timer]\nOnStartupSec={interval}s\nOnUnitActiveSec={interval}s\nUnit={SERVICE}\n\n[Install]\nWantedBy=timers.target\n"
        ),
        SERVICE => format!(
            "{SYSTEMD_OWNER}\n[Unit]\nDescription=Keel security scan\n\n[Service]\nType=oneshot\nExecStart=/usr/bin/env keel security scan --json\n"
        ),
        // A declarative dependency also works offline, without talking to a
        // different user's session bus or following a wants-directory symlink.
        _ => format!("{SYSTEMD_OWNER}\n[Unit]\nWants={TIMER}\n"),
    }
}

pub(crate) fn validate_interval(seconds: u32) -> Result<()> {
    ensure!(
        (300..=86400).contains(&seconds),
        "interval must be between 300 and 86400 seconds"
    );
    Ok(())
}

// Match the complete template, including ownership markers. Never overwrite
// a foreign unit, a locally edited unit or a link, even on disable.
fn owned(path: &Path, name: &str) -> Result<Option<(String, u32)>> {
    let Some(meta) = managed_fs::regular_file(path)? else {
        return Ok(None);
    };
    ensure!(
        meta.nlink() == 1 && meta.mode() & 0o022 == 0,
        "unsafe unit permissions"
    );
    let text = local_file::read_text(path, 4096)?;
    let interval = match name {
        PLIST => text
            .split_once("<key>StartInterval</key><integer>")
            .and_then(|(_, s)| s.split_once("</integer>"))
            .and_then(|(s, _)| s.parse().ok()),
        TIMER => text.lines().find_map(|l| {
            l.strip_prefix("OnUnitActiveSec=")?
                .strip_suffix('s')?
                .parse()
                .ok()
        }),
        _ => Some(DEFAULT_INTERVAL),
    }
    .context("unknown watchdog unit")?;
    validate_interval(interval)?;
    ensure!(text == render(name, interval), "watchdog unit changed");
    Ok(Some((dispatch::sha256(text.as_bytes()), interval)))
}

fn watchdog_status(audit: &mut Audit<'_>) -> Watchdog {
    let mut status = Watchdog {
        installed: false,
        platform: platform(),
        interval_seconds: DEFAULT_INTERVAL,
        unit_path: String::new(),
        last_run_utc: None,
    };
    let Ok((dir, prefix)) = scheduler() else {
        audit.unsafe_path("[watchdog]");
        return status;
    };
    let files = filenames(status.platform);
    status.unit_path = format!("{prefix}/{}", files[0]);
    let mut count = 0;
    for name in files {
        match owned(&dir.join(name), name) {
            Ok(Some((_, seconds))) => {
                count += 1;
                if *name == files[0] {
                    status.interval_seconds = seconds;
                }
            }
            Ok(None) => {}
            Err(_) => audit.unsafe_path(&format!("{prefix}/{name}")),
        }
    }
    status.installed = count == files.len();
    if count > 0 && !status.installed {
        audit.add(
            &status.unit_path,
            "medium",
            "filesystem",
            "Incomplete watchdog schedule",
            "Only part of the user schedule is present.",
            "Review keel security watchdog --enable --dry-run.",
        );
    }
    status
}

impl WatchdogRequest {
    pub fn plan(self) -> Result<WatchdogPlan> {
        validate_interval(self.interval_seconds)?;
        self.inspect()
            .map_err(|_| anyhow!("refusing unsafe, linked or modified watchdog files"))
    }

    fn inspect(self) -> Result<WatchdogPlan> {
        let (directory, prefix) = scheduler()?;
        let mut units = Vec::new();
        for &name in filenames(platform()) {
            let path = directory.join(name);
            let parent = path.parent().context("missing scheduler parent")?;
            if let Some(meta) = managed_fs::directory(parent)? {
                ensure!(meta.mode() & 0o022 == 0, "unsafe scheduler directory");
            }
            let current = owned(&path, name)?;
            let disabled = owned(&directory.join(format!("{name}.disabled")), name)?;
            let content = if self.enable {
                render(name, self.interval_seconds)
            } else {
                current
                    .as_ref()
                    .map(|(_, interval)| render(name, *interval))
                    .unwrap_or_default()
            };
            units.push(Unit {
                path: format!("{prefix}/{name}"),
                move_to: (!self.enable && current.is_some())
                    .then(|| format!("{prefix}/{name}.disabled")),
                content,
                existing_sha256: current.map(|(digest, _)| digest),
                disabled_sha256: disabled.map(|(digest, _)| digest),
            });
        }
        Ok(WatchdogPlan {
            request: self,
            platform: platform(),
            unit_path: units[0].path.clone(),
            dry_run: true,
            applied: false,
            activation: "next_user_session",
            units,
            directory,
        })
    }

    pub fn apply(self, expected: &WatchdogPlan) -> Result<WatchdogPlan> {
        self.install(expected)
            .map_err(|_| anyhow!("watchdog files unsafe or changed, preview again"))
    }

    fn install(self, expected: &WatchdogPlan) -> Result<WatchdogPlan> {
        let mut plan = self.plan()?;
        ensure!(&plan == expected, "watchdog plan changed");
        let directory = &plan.directory;
        if self.enable || plan.units.iter().any(|unit| unit.existing_sha256.is_some()) {
            managed_fs::create_private_directory(directory)?;
            let _lock = managed_fs::lock_directory(directory, false)?;
            ensure!(self.inspect()? == plan, "watchdog files changed");
            let files = filenames(plan.platform);
            for (unit, &name) in plan.units.iter().zip(files) {
                let path = directory.join(name);
                if self.enable {
                    managed_fs::create_private_directory(
                        path.parent().context("missing unit directory")?,
                    )?;
                    if unit.existing_sha256.as_deref()
                        != Some(&dispatch::sha256(unit.content.as_bytes()))
                    {
                        managed_fs::atomic_write(&path, unit.content.as_bytes(), None)?;
                    }
                } else if unit.existing_sha256.is_some() {
                    fs::rename(&path, directory.join(format!("{name}.disabled")))?;
                }
            }
        }
        plan.dry_run = false;
        plan.applied = true;
        Ok(plan)
    }
}

#[cfg(feature = "ui")]
pub fn digest(value: &impl Serialize) -> Result<String> {
    Ok(dispatch::sha256(&serde_json::to_vec(value)?))
}

#[cfg(feature = "ui")]
pub fn scan_preview(config: Option<&Path>) -> Result<(Value, String)> {
    let mut inputs = Vec::new();
    let mut report = scan_with(config, Some(&mut inputs))?;
    // A confirmation must re-evaluate the same evidence, at a later time.
    let timestamp = std::mem::take(&mut report.posture.scanned_utc);
    let binding = digest(&(inputs, &report))?;
    report.posture.scanned_utc = timestamp;
    Ok((serde_json::to_value(report)?, binding))
}

#[cfg(feature = "ui")]
impl WatchdogPlan {
    pub fn digest(&self) -> Result<String> {
        digest(&(&self.directory, self))
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.units
            .iter()
            .filter(|unit| self.request.enable || unit.move_to.is_some())
            .flat_map(|unit| std::iter::once(&unit.path).chain(unit.move_to.iter()))
            .map(PathBuf::from)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_native_templates_use_user_schedules_and_fixed_arguments() {
        let plist = render(PLIST, 300);
        assert!(plist.contains(PLIST_OWNER));
        assert!(plist.contains("<key>StartInterval</key><integer>300</integer>"));
        assert!(
            plist.contains("<string>security</string><string>scan</string><string>--json</string>")
        );
        let timer = render(TIMER, 86400);
        assert!(timer.contains("OnUnitActiveSec=86400s"));
        assert!(timer.contains(&format!("Unit={SERVICE}")));
        assert!(render(WANTS, 900).contains(&format!("Wants={TIMER}")));
        let service = render(SERVICE, 900);
        assert!(service.starts_with(SYSTEMD_OWNER));
        assert!(service.contains("keel security scan --json"));
    }
}
