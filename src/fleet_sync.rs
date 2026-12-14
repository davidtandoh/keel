//! One bounded preview and reconciliation over declared fleet drift.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::method_sync::{self, Harness, Plan, Source};
use crate::{accounts, jobs, managed_fs, probe, process::Target, schema, sessions};

// Bound the round trip to the Keel binary already installed on a remote host.
const HOST_TIMEOUT_SECONDS: u64 = 45;
const MAX_HOST_SPEC_BYTES: usize = 16 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HostSpec<'a> {
    profiles: std::borrow::Cow<'a, [schema::AgentProfile]>,
    method: Option<String>,
    spotlight: bool,
    apply: bool,
}

fn profile_path(home: &Path, config_dir: Option<&str>, harness: Harness) -> Result<PathBuf> {
    let relative = match config_dir {
        Some(path) => path
            .strip_prefix("~/")
            .context("profile path must start with ~/")?,
        None => harness.directory(),
    };
    ensure!(
        Path::new(relative)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
            && !relative.is_empty(),
        "invalid profile directory"
    );
    Ok(home.join(relative))
}

fn plan_profile(
    plan: &mut Plan,
    source: Option<&Source>,
    id: &str,
    target: &Path,
    harness: Harness,
    sync: bool,
    apply: bool,
) -> Result<Value> {
    let missing = managed_fs::directory(target)?.is_none();
    let mut files = Vec::new();
    let mut action = if missing { "create" } else { "present" };
    let mut installed = false;
    if sync {
        if let Some(source) = source {
            plan.add(source, harness, target)?;
            files = plan.diffs_for(harness, target);
            if files.iter().any(|file| file.changed()) {
                installed = apply;
                if !apply {
                    action = if missing {
                        "create_and_install_pak"
                    } else {
                        "install_pak"
                    };
                }
            }
        } else {
            action = "pak_source_unavailable";
        }
    }
    Ok(
        json!({"kind":"profile","id":id,"path":target,"action":action,"missing":missing,
        "pak_installed":installed,"files":files}),
    )
}

fn sync_host(spec: HostSpec<'_>) -> Result<Vec<Value>> {
    let home = managed_fs::absolute(&sessions::home()?)?;
    ensure!(
        spec.profiles.len() <= 16,
        "host sync supports at most 16 declared profiles"
    );
    let source = spec
        .method
        .as_deref()
        .filter(|_| {
            spec.profiles.is_empty() || spec.profiles.iter().any(|profile| profile.sync_pak)
        })
        .map(|raw| {
            raw.strip_prefix("~/")
                .map_or_else(|| PathBuf::from(raw), |rest| home.join(rest))
        })
        .map(|path| Source::load(&path))
        .transpose()?
        .flatten();
    let defaults = accounts::synthetic();
    let mut plan = Plan::default();
    let mut profiles = Vec::new();
    let mut rows = Vec::new();
    for profile in if spec.profiles.is_empty() {
        &defaults
    } else {
        spec.profiles.as_ref()
    } {
        let harness = match profile.harness {
            schema::AgentHarness::Claude => Harness::Claude,
            schema::AgentHarness::Codex => Harness::Codex,
        };
        let path = profile_path(&home, profile.config_dir.as_deref(), harness)?;
        rows.push(plan_profile(
            &mut plan,
            source.as_ref(),
            &profile.id,
            &path,
            harness,
            profile.sync_pak,
            spec.apply,
        )?);
        profiles.push(path);
    }
    if spec.profiles.is_empty()
        && let Some(source) = &source
    {
        for path in method_sync::claude_profiles(&home)?.into_iter().skip(1) {
            let id = path
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .context("profile name must be UTF-8")?;
            rows.push(plan_profile(
                &mut plan,
                Some(source),
                id,
                &path,
                Harness::Claude,
                true,
                spec.apply,
            )?);
        }
        let path = home.join(Harness::Gemini.directory());
        rows.push(plan_profile(
            &mut plan,
            Some(source),
            "gemini-default",
            &path,
            Harness::Gemini,
            true,
            spec.apply,
        )?);
    }
    let mut markers = Vec::new();
    if spec.spotlight && cfg!(target_os = "macos") {
        for relative in [
            ".npm",
            ".cache/uv",
            ".no-mistakes/worktrees",
            ".agents/state/observation",
        ] {
            let path = home.join(relative);
            if managed_fs::directory(&path)?.is_none() {
                continue;
            }
            let marker = path.join(".metadata_never_index");
            let missing = managed_fs::regular_file(&marker)?.is_none();
            rows.push(json!({"kind":"spotlight","path":marker,"action": if missing {"create"} else {"present"},"missing":missing}));
            if missing {
                markers.push(marker);
            }
        }
    }
    if spec.apply {
        plan.apply()?;
        for path in profiles {
            managed_fs::create_private_directory(&path)?;
        }
        for marker in markers {
            crate::ops_files::create_new(&marker, b"", 0o600)?;
        }
    }
    Ok(rows)
}

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    pub config: PathBuf,
    #[arg(long, conflicts_with = "apply")]
    pub dry_run: bool,
    #[arg(long)]
    pub apply: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum Command {
    /// Compare two supplied local files offline. Never sync or apply.
    Compare(crate::fleet_compare::Options),
    Sync(Options),
    DeploySelf(crate::fleet_deploy::Options),
    #[command(hide = true)]
    SyncHost {
        spec: String,
    },
}

impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::Compare(options) => options.json,
            Self::Sync(options) => options.json,
            Self::DeploySelf(options) => options.json,
            Self::SyncHost { .. } => true,
        }
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        match self {
            Self::Compare(options) => options.run(out),
            Self::Sync(options) => run(options, out),
            Self::DeploySelf(options) => crate::fleet_deploy::run(options, out),
            Self::SyncHost { spec } => {
                ensure!(
                    spec.len() <= MAX_HOST_SPEC_BYTES,
                    "host sync specification too large"
                );
                crate::json(out, &sync_host(serde_json::from_str(&spec)?)?)?;
                Ok(ExitCode::SUCCESS)
            }
        }
    }
}

fn target(connection: &schema::Connection) -> Target<'_> {
    match connection {
        schema::Connection::Local {} => Target::local(),
        schema::Connection::Ssh { identity } => Target::ssh(identity),
    }
}

fn method_path(fleet: &schema::Fleet, config: &Path) -> Option<String> {
    fleet.method.as_ref()?.path.as_deref().map(|raw| {
        if raw.starts_with("~/") || Path::new(raw).is_absolute() {
            raw.to_string()
        } else {
            config
                .parent()
                .unwrap_or(Path::new("."))
                .join(raw)
                .to_string_lossy()
                .into_owned()
        }
    })
}

pub fn build(fleet: &schema::Fleet, config: &Path, apply: bool) -> Result<Value> {
    let method = method_path(fleet, config);
    let mut hosts = BTreeMap::new();
    let inspect_host = |id: &str, host: &schema::Host, apply: bool| -> Result<Value> {
        let spec = HostSpec {
            profiles: (&fleet.agent_profiles[..]).into(),
            method: method.clone(),
            spotlight: host.resources.spotlight_exclude_managed_dirs,
            apply,
        };
        let result = || -> Result<Value> {
            if matches!(host.connection, schema::Connection::Local {}) {
                return Ok(json!(sync_host(spec)?));
            }
            let spec = serde_json::to_string(&spec)?;
            ensure!(
                spec.len() <= MAX_HOST_SPEC_BYTES,
                "host sync specification too large"
            );
            let (status, raw) = target(&host.connection).shell_status(
                r#"export PATH="$HOME/.local/bin:$PATH"; exec keel fleet sync-host "$1""#,
                &[&spec],
                HOST_TIMEOUT_SECONDS,
            )?;
            let rows: Value = serde_json::from_slice(&raw)
                .context("read remote sync response (the host needs an up-to-date Keel binary)")?;
            ensure!(
                status.success() && rows.is_array(),
                "remote sync failed: {}",
                rows["error"].as_str().unwrap_or("unexpected response")
            );
            Ok(rows)
        };
        result().with_context(|| format!("fleet sync host {id}"))
    };
    // Check every host before applying the first local or remote change.
    for (id, host) in &fleet.hosts {
        let rows = inspect_host(id, host, false)?;
        hosts.insert(id.clone(), json!({"status":"available","actions":rows}));
    }
    if apply {
        for (id, host) in &fleet.hosts {
            let rows = inspect_host(id, host, true)?;
            hosts.insert(id.clone(), json!({"status":"available","actions":rows}));
        }
    }
    let accounts = accounts::collect(Some(fleet));
    let mut human_actions = Vec::new();
    for profile in &accounts.profiles {
        if matches!(
            profile.auth_state.as_str(),
            "keychain_locked" | "sign_in_required" | "stale"
        ) {
            let command = profile.recovery_command.clone().unwrap_or_else(|| {
                let variable = if profile.harness == "claude" {
                    "CLAUDE_CONFIG_DIR"
                } else {
                    "CODEX_HOME"
                };
                let prefix = profile.config_dir.as_ref().map_or(String::new(), |path| {
                    format!("{variable}={} ", crate::process::shell_word(path))
                });
                format!("{prefix}{} login", profile.harness)
            });
            human_actions.push(json!({"host":profile.host,"profile":profile.id,"reason":profile.auth_state,"command":command}));
        }
    }
    let mut matrix = BTreeMap::<String, BTreeMap<String, String>>::new();
    let mut drift = Vec::new();
    let mut tool_probe_unavailable = Vec::new();
    for (id, host) in &fleet.hosts {
        match probe::status(target(&host.connection), host.firstmate_checkout.as_deref()) {
            Err(_) => tool_probe_unavailable.push(id),
            Ok(system) => {
                let mut versions = BTreeMap::new();
                if let Some(tools) = system.tools {
                    for (name, tool) in tools {
                        let version = tool
                            .commit
                            .or(tool.version)
                            .unwrap_or_else(|| "missing".into());
                        if !tool.present {
                            drift.push(json!({"host":id,"tool":name,"status":"missing","hint":format!("keel component sync --config {} --tool {name} --json", crate::process::shell_word(&config.to_string_lossy()))}));
                        }
                        versions.insert(name, version);
                    }
                }
                matrix.insert(id.clone(), versions);
            }
        }
    }
    for name in probe::TOOLS {
        let values: Vec<_> = matrix
            .iter()
            .filter_map(|(id, tools)| tools.get(*name).map(|version| (id, version)))
            .collect();
        if let Some((_, baseline)) = values.iter().find(|(_, version)| *version != "missing") {
            for &(id, version) in &values {
                if version != *baseline && version != "missing" {
                    drift.push(json!({"host":id,"tool":name,"status":"drifted","observed":version,"reference":baseline,"hint":format!("keel component sync --config {} --tool {name} --json", crate::process::shell_word(&config.to_string_lossy()))}));
                }
            }
        }
    }
    Ok(
        json!({"status":if apply {"applied"} else {"planned"},"config_digest":fleet.config_digest,"hosts":hosts,"tool_drift":drift,"tool_probe_unavailable":tool_probe_unavailable,"human_actions":human_actions}),
    )
}

pub fn preview(config: &Path) -> Result<(String, Vec<PathBuf>, usize)> {
    let fleet = schema::load(config)?;
    let report = build(&fleet, config, false)?;
    let hosts = &report["hosts"];
    let bytes = serde_json::to_vec(hosts)?;
    let digest = crate::component::digest(bytes.as_slice(), 4 * 1024 * 1024)?;
    let mut count = 0;
    let mut paths = Vec::new();
    if let Some(hosts) = hosts.as_object() {
        for host in hosts.values() {
            if let Some(actions) = host["actions"].as_array() {
                for action in actions {
                    let changed = action["missing"] == true
                        || matches!(
                            action["action"].as_str(),
                            Some("create" | "install_pak" | "create_and_install_pak")
                        );
                    if changed {
                        count += 1;
                        if paths.len() < 32
                            && let Some(path) = action["path"].as_str()
                        {
                            paths.push(PathBuf::from(path));
                        }
                    }
                }
            }
        }
    }
    Ok((digest, paths, count))
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let config = managed_fs::absolute(&options.config)?;
    let fleet = schema::load(&config)?;
    let mut report = build(&fleet, &config, options.apply)?;
    if options.apply {
        let home = sessions::home()?;
        let dir = home.join(".keel/receipts");
        let _lock = managed_fs::lock_directory(&dir, true)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let id = jobs::new_id()?;
        let path = dir.join(format!("fleet-sync-{id}.json"));
        let bytes = serde_json::to_vec(&report)?;
        ensure!(bytes.len() <= 1024 * 1024, "fleet sync receipt too large");
        ensure!(
            managed_fs::regular_file(&path)?.is_none(),
            "receipt already exists"
        );
        managed_fs::atomic_write(&path, &bytes, None)
            .context("publish fleet sync receipt atomically")?;
        report["receipt_path"] = json!(path);
    }
    if options.json {
        crate::json(out, &report)?;
    } else {
        writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
    }
    Ok(ExitCode::SUCCESS)
}
