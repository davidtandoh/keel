//! One bounded preview and reconciliation over declared fleet drift.

use std::borrow::Cow;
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
use crate::profile_sync::{BATCH_BUDGET, Bundle, Diff, MissingAssets, REQUEST_LIMIT};
use crate::{accounts, jobs, managed_fs, probe, process::Target, schema, sessions};

// Bound the round trip to the Keel binary already installed on a remote host.
const HOST_TIMEOUT_SECONDS: u64 = 45;
const MAX_HOST_SPEC_BYTES: usize = 16 * 1024;
const MAX_RECEIPT_BYTES: usize = 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HostSpec<'a> {
    profiles: Cow<'a, [schema::AgentProfile]>,
    method: Option<String>,
    spotlight: bool,
    apply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile_bundle: Option<Cow<'a, Bundle>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    passive_inventory: bool,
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

fn sync_host(spec: HostSpec<'_>) -> Result<Value> {
    let home = managed_fs::absolute(&sessions::home()?)?;
    ensure!(
        spec.profiles.len() <= 16,
        "host sync supports at most 16 declared profiles"
    );
    // Continuations carry assets only. Do not rerun PAK, profile creation,
    // Spotlight or inventory probes for each chunk of a large tree.
    if let Some(bundle) = spec.profile_bundle.as_deref().filter(|b| b.asset_batch) {
        ensure!(
            spec.profiles.is_empty() && spec.method.is_none() && !spec.spotlight,
            "unexpected actions in profile asset batch"
        );
        return Ok(
            json!({"actions":[], "missing_tools":[], "profiles_sync":bundle.sync(&home, spec.apply)?}),
        );
    }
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
    let diff = spec
        .profile_bundle
        .as_deref()
        .map(|bundle| bundle.sync(&home, spec.apply))
        .transpose()?;
    if spec.apply {
        plan.apply()?;
        for path in profiles {
            managed_fs::create_private_directory(&path)?;
        }
        for marker in markers {
            crate::ops_files::create_new(&marker, b"", 0o600)?;
        }
    }
    if spec.passive_inventory || diff.is_some() {
        // Version probes use scratch files and quota probes can run a provider.
        // Observe only executable presence and recent local account evidence.
        let missing: Vec<_> = probe::TOOLS
            .iter()
            .filter(|tool| probe::local_executable(tool).is_none())
            .collect();
        let mut report = json!({"actions":rows,"missing_tools":missing,"account_actions":account_actions(&home)});
        if let Some(diff) = diff {
            report["profiles_sync"] = json!(diff);
        }
        return Ok(report);
    }
    Ok(Value::Array(rows))
}

fn account_actions(home: &Path) -> Vec<Value> {
    let path = home.join(".local/state/keel/accounts/latest.json");
    let recent = || -> Option<Value> {
        managed_fs::regular_file_without_links(&path).ok()??;
        let bytes =
            crate::ops_files::read_bounded(&managed_fs::open_regular(&path).ok()?, 65536).ok()?;
        let receipt: Value = serde_json::from_slice(&bytes).ok()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs_f64();
        let age = now - receipt["timestamp"].as_f64()?;
        (receipt["version"] == 1 && (-60.0..=900.0).contains(&age)).then_some(receipt)
    };
    let Some(receipt) = recent() else {
        return Vec::new();
    };
    receipt["profiles"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, row)| {
            let state = row["auth_state"].as_str()?;
            (schema::valid_agent_profile_id(name)
                && matches!(state, "keychain_locked" | "sign_in_required" | "stale"))
            .then(|| json!({"profile":name,"reason":state}))
        })
        .take(16)
        .collect()
}

#[derive(Args)]
pub struct Options {
    /// Fleet YAML path (default: ~/.config/keel/fleet.yaml).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Preview declared fleet drift without applying changes.
    #[arg(long, conflicts_with = "apply")]
    pub dry_run: bool,
    /// Include portable harness preferences, trusted workspaces, skills and plugins.
    #[arg(long)]
    pub include_profiles: bool,
    /// Reconcile declared drift on fleet hosts.
    #[arg(long)]
    pub apply: bool,
    /// Emit machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum Command {
    /// Compare two supplied local files offline. Never sync or apply.
    Compare(crate::fleet_compare::Options),
    /// Preview or reconcile declared profile, tool, and marker drift across fleet hosts.
    Sync(Options),
    /// Deploy the Keel binary to compatible hosts in the fleet.
    DeploySelf(crate::fleet_deploy::Options),
    #[command(hide = true)]
    SyncHost { spec: String },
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
                let request = if spec == "-" {
                    let bytes = crate::input::read_bounded(std::io::stdin().lock(), REQUEST_LIMIT)?;
                    ensure!(
                        bytes.len() <= REQUEST_LIMIT,
                        "profile sync request too large (8 MiB limit)"
                    );
                    serde_json::from_slice(&bytes)
                        .ok()
                        .context("invalid profile sync request")?
                } else {
                    ensure!(
                        spec.len() <= MAX_HOST_SPEC_BYTES,
                        "host sync specification too large"
                    );
                    serde_json::from_str(&spec)?
                };
                crate::json(out, &sync_host(request)?)?;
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

// Keep the original positional protocol for ordinary sync. Profile bytes
// travel over stdin, never through a shell argument or a temporary file.
fn inspect(host: &schema::Host, spec: HostSpec<'_>) -> Result<Value> {
    if spec.passive_inventory || spec.profile_bundle.is_some() {
        let bytes = serde_json::to_vec(&spec)?;
        if spec.profile_bundle.is_some() && spec.apply {
            ensure!(bytes.len() <= BATCH_BUDGET, "profile sync batch too large");
        }
        ensure!(
            bytes.len() <= REQUEST_LIMIT,
            "profile sync request too large (8 MiB limit)"
        );
        let mut report = match &host.connection {
            schema::Connection::Local {} => sync_host(spec)?,
            schema::Connection::Ssh { identity } => {
                let mut command = keel::ssh::ssh_command(
                    identity,
                    5,
                    r#"export PATH="$HOME/.local/bin:$PATH"; exec keel fleet sync-host -"#,
                )?;
                let (status, raw, _) = crate::process::bounded_output_with_stdin_bytes(
                    &mut command,
                    &bytes,
                    HOST_TIMEOUT_SECONDS,
                )?;
                ensure!(
                    status.success(),
                    "remote profile sync failed (check the host's Keel version and profile paths)"
                );
                serde_json::from_slice(&raw).context("invalid remote profile response")?
            }
        };
        ensure!(
            report["actions"].is_array() && report["missing_tools"].is_array(),
            "incomplete host inventory"
        );
        ensure!(
            report.get("status").is_none_or(|s| s == "available"),
            "host unavailable"
        );
        report["status"] = json!("available");
        return Ok(report);
    }
    let rows = if matches!(host.connection, schema::Connection::Local {}) {
        sync_host(spec)?
    } else {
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
        rows
    };
    Ok(json!({"status":"available","actions":rows}))
}

fn inventory_report(
    fleet: &schema::Fleet,
    mut hosts: BTreeMap<String, Value>,
    apply: bool,
) -> Value {
    let mut drift = Vec::new();
    let mut actions = Vec::new();
    let mut unavailable = Vec::new();
    for (id, report) in &mut hosts {
        if let Some(fields) = report.as_object_mut() {
            if let Some(Value::Array(tools)) = fields.remove("missing_tools") {
                for name in tools {
                    if name.as_str().is_some_and(|n| probe::TOOLS.contains(&n)) {
                        drift.push(json!({"host":id,"tool":name,"status":"missing"}));
                    }
                }
            } else {
                unavailable.push(id.clone());
            }
            if let Some(Value::Array(entries)) = fields.remove("account_actions") {
                for mut action in entries.into_iter().filter(Value::is_object) {
                    action["host"] = json!(id);
                    actions.push(action);
                }
            }
        }
    }
    json!({"status":if apply {"applied"} else {"planned"},"config_digest":fleet.config_digest,"hosts":hosts,"tool_drift":drift,"tool_probe_unavailable":unavailable,"human_actions":actions})
}

fn profile_diff(report: &Value) -> Result<Diff> {
    Diff::deserialize(&report["profiles_sync"]).context("invalid profile sync response")
}

fn apply_assets(
    host: &schema::Host,
    missing: &MissingAssets<'_>,
    report: &mut Value,
) -> Result<()> {
    let mut applied = profile_diff(report)?;
    // The manifest comparison also counts aliases blocked by target-local links.
    applied.excluded_secret_paths_skipped = missing.skipped;
    let home = managed_fs::absolute(&sessions::home()?)?;
    let skipped = Bundle::capture_missing_batches(&home, missing, |batch| {
        let result = inspect(
            host,
            HostSpec {
                profiles: Cow::Borrowed(&[]),
                method: None,
                spotlight: false,
                apply: true,
                profile_bundle: Some(Cow::Borrowed(batch)),
                passive_inventory: false,
            },
        )?;
        let diff = profile_diff(&result)?;
        applied.missing_skills.extend(diff.missing_skills);
        applied.missing_plugins.extend(diff.missing_plugins);
        applied.excluded_secret_paths_skipped = applied
            .excluded_secret_paths_skipped
            .saturating_add(diff.excluded_secret_paths_skipped);
        Ok(())
    })?;
    applied.excluded_secret_paths_skipped = applied
        .excluded_secret_paths_skipped
        .saturating_add(skipped);
    applied.missing_skills.sort();
    applied.missing_plugins.sort();
    report["profiles_sync"] = json!(applied);
    Ok(())
}

fn build(
    fleet: &schema::Fleet,
    config: &Path,
    apply: bool,
    bundle: Option<&Bundle>,
    agent: bool,
) -> Result<Value> {
    ensure!(!agent || !apply, "agent previews are read-only");
    let method = method_path(fleet, config);
    let mut hosts = BTreeMap::new();
    let passive_inventory = agent || bundle.is_some();
    let sync = |host: &schema::Host, write, profile_bundle: Option<&Bundle>| {
        inspect(
            host,
            HostSpec {
                profiles: (&fleet.agent_profiles[..]).into(),
                method: method.clone(),
                spotlight: host.resources.spotlight_exclude_managed_dirs,
                apply: write,
                profile_bundle: profile_bundle.map(Cow::Borrowed),
                passive_inventory,
            },
        )
    };
    // Keep the per-host selection through receipt validation. No writes before
    // every peer has returned a complete, usable preview.
    let mut plans = BTreeMap::new();
    for (id, host) in &fleet.hosts {
        let preview = sync(host, false, bundle).and_then(|report| {
            if let Some(manifest) = bundle {
                let missing = manifest.missing_targets(&profile_diff(&report)?)?;
                if apply {
                    plans.insert(id, missing);
                }
            }
            Ok(report)
        });
        let report = match preview {
            Ok(report) => report,
            Err(_)
                if !apply
                    && (agent
                        || (bundle.is_some()
                            && matches!(host.connection, schema::Connection::Ssh { .. }))) =>
            {
                json!({"status":"unavailable","error":"Host preview unavailable"})
            }
            Err(e) => return Err(e).with_context(|| format!("fleet sync host {id}")),
        };
        hosts.insert(id.clone(), report);
    }
    if passive_inventory {
        let preview = inventory_report(fleet, std::mem::take(&mut hosts), false);
        if !apply {
            return Ok(preview);
        }
        ensure!(
            serde_json::to_vec(&preview)?.len() <= MAX_RECEIPT_BYTES,
            "fleet sync receipt too large"
        );
    }
    if apply {
        let settings = bundle.map(Bundle::settings_only);
        for (id, host) in &fleet.hosts {
            let mut report = sync(host, true, settings.as_ref())
                .with_context(|| format!("fleet sync host {id}"))?;
            if bundle.is_some() {
                let planned = plans.get(id).context("missing host preflight")?;
                apply_assets(host, planned, &mut report)
                    .with_context(|| format!("fleet sync host {id}"))?;
            }
            hosts.insert(id.clone(), report);
        }
        if passive_inventory {
            return Ok(inventory_report(fleet, hosts, true));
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
        match probe::status(
            target(&host.connection),
            host.coordinator_checkout.as_deref(),
        ) {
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

fn snapshot() -> Result<Bundle> {
    Bundle::capture_manifest(&managed_fs::absolute(&sessions::home()?)?)
}

/// Read-only projection for MCP. Never pass through peer-provided text,
/// diagnostic messages, workspace names, paths or recovery commands.
pub fn agent_plan(config: Option<&Path>, include_profiles: bool) -> Result<Value> {
    let fleet = match config {
        Some(path) => schema::load(path)?,
        None => schema::parse(
            "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n",
        )?,
    };
    let bundle = include_profiles.then(snapshot).transpose()?;
    let report = build(
        &fleet,
        config.unwrap_or(Path::new(".")),
        false,
        bundle.as_ref(),
        true,
    )?;
    let mut hosts = Vec::new();
    let home = sessions::home()?;
    for (index, (id, host)) in fleet.hosts.iter().enumerate() {
        let row = &report["hosts"][id];
        let available = row["status"] == "available";
        let private_id = matches!(
            &host.connection,
            schema::Connection::Ssh { identity }
                if identity.split(['@', '.']).any(|part| part.eq_ignore_ascii_case(id))
        ) || home.file_name().is_some_and(|name| name == id.as_str());
        let label = if !available || private_id {
            format!("host-{}", index + 1)
        } else {
            id.clone()
        };
        let diff = match &bundle {
            Some(bundle) if available => bundle.agent_diff(profile_diff(row)?),
            _ => Diff::default(),
        };
        let count = |key: &str| {
            report[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|action| action["host"] == *id)
                .count()
        };
        let pak = row["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|a| a["files"].as_array().into_iter().flatten())
            .filter(|file| matches!(file["status"].as_str(), Some("created" | "updated")))
            .count();
        hosts.push(json!({
            "id":label,"status":if available {"available"} else {"unavailable"},
            "changed_setting_keys":diff.setting_keys,
            "trusted_workspaces_to_add_count":diff.trusted_workspaces_added,
            "missing_skills":diff.missing_skills,"missing_plugins":diff.missing_plugins,
            "pak_changes_count":pak,"tool_drift_count":count("tool_drift"),
            "human_actions_count":count("human_actions"),
        }));
    }
    Ok(json!({"status":"planned","hosts":hosts}))
}

pub fn preview(config: &Path) -> Result<(String, Vec<PathBuf>, usize)> {
    let fleet = schema::load(config)?;
    let report = build(&fleet, config, false, None, false)?;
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
    let config = managed_fs::absolute(&crate::resolve_existing_config(options.config.as_deref())?)?;
    let fleet = schema::load(&config)?;
    if options.include_profiles && options.apply {
        managed_fs::check_directory(&jobs::state_dir()?.join("receipts"))?;
    }
    let bundle = options.include_profiles.then(snapshot).transpose()?;
    let mut report = build(&fleet, &config, options.apply, bundle.as_ref(), false)?;
    if options.apply {
        let dir = if options.include_profiles {
            jobs::state_dir()?.join("receipts")
        } else {
            sessions::home()?.join(".keel/receipts")
        };
        let _lock = managed_fs::lock_directory(&dir, true)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let id = jobs::new_id()?;
        let path = dir.join(format!("fleet-sync-{id}.json"));
        let bytes = serde_json::to_vec(&report)?;
        ensure!(
            bytes.len() <= MAX_RECEIPT_BYTES,
            "fleet sync receipt too large"
        );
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
