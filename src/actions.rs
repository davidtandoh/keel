//! Closed operator actions with a single-use preview and immutable receipt.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    component, control, fleet_deploy, fleet_sync, jobs, managed_fs, ops_files, process, schema,
    sessions,
};

// A plan expires quickly so a changed workspace cannot be approved later.
const PLAN_TTL: Duration = Duration::from_secs(300);
const MAX_RECORD: usize = 16 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub action_id: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    FleetSync {
        config: PathBuf,
        digest: String,
    },
    FleetDeploySelf {
        config: PathBuf,
        digest: String,
        host: Option<String>,
        source_repo: Option<PathBuf>,
        install_dir: Option<PathBuf>,
        binary: Option<PathBuf>,
    },
    TracingCanary {
        config: PathBuf,
    },
    ComponentCheckPins {
        config: Option<PathBuf>,
        lock: Option<PathBuf>,
    },
    InspectCleanPreview {
        config: Option<PathBuf>,
    },
    InspectClean {
        config: Option<PathBuf>,
    },
    BackpassDataset {
        out_dir: PathBuf,
    },
    ProjectEvaluate {
        project: PathBuf,
        slug: String,
        agent: Option<jobs::Agent>,
    },
    JobDispatch {
        agent: jobs::Agent,
        cwd: PathBuf,
        prompt: String,
        profile_config_dir: Option<PathBuf>,
    },
}

impl Action {
    fn mutates(&self) -> bool {
        !matches!(
            self,
            Self::InspectCleanPreview { .. } | Self::ComponentCheckPins { .. }
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckParams {
    #[serde(default)]
    lock: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeployParams {
    host: Option<String>,
    source_repo: Option<PathBuf>,
    install_dir: Option<PathBuf>,
    binary: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectParams {
    project: String,
    #[serde(default)]
    agent: Option<jobs::Agent>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchParams {
    agent: jobs::Agent,
    cwd: PathBuf,
    prompt: String,
    #[serde(default)]
    profile_config_dir: Option<PathBuf>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub plan_id: String,
    pub action_id: String,
    pub summary: String,
    pub command_preview: String,
    pub blast_radius: String,
    pub affected_paths: Vec<PathBuf>,
    pub expires_utc: String,
    pub requires_confirm: bool,
    expires_epoch: u64,
    preview_digest: Option<String>,
    action: Action,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub receipt_id: String,
    pub plan_id: String,
    pub action_id: String,
    pub status: String,
    pub job_id: Option<String>,
    pub summary: String,
    pub output_preview: String,
    pub created_utc: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum StoredReceipt {
    Action(Receipt),
    Slo(keel::slo::Observation),
    #[expect(
        dead_code,
        reason = "fleet-sync, deploy, method-sync, and loop receipts share the receipts directory"
    )]
    Other(serde_json::Map<String, Value>),
}

pub(crate) fn read_receipt(path: &Path) -> Result<StoredReceipt> {
    managed_fs::regular_file(path)?.context("receipt is missing")?;
    let bytes = managed_fs::read_prefix(path, MAX_RECORD + 1)?;
    ensure!(bytes.len() <= MAX_RECORD, "receipt too large");
    serde_json::from_slice(&bytes).with_context(|| format!("invalid receipt {}", path.display()))
}

pub fn catalog() -> Value {
    json!([
        {"action_id":"fleet.sync","schema":{"type":"object","additionalProperties":false},"summary":"Preview and reconcile declared fleet drift"},
        {"action_id":"fleet.deploy_self","schema":{"type":"object","additionalProperties":false,"properties":{"host":{"type":"string"},"source_repo":{"type":"string"},"install_dir":{"type":"string"},"binary":{"type":"string"}}},"summary":"Preview and deploy Keel on selected fleet hosts"},
        {"action_id":"tracing.canary","schema":{"type":"object","additionalProperties":false},"summary":"Send one configured OTLP canary"},
        {"action_id":"component.check_pins","schema":{"type":"object","additionalProperties":false,"properties":{"lock":{"type":"string"}}},"summary":"Check pinned components or run the local doctor"},
        {"action_id":"inspect.clean_preview","schema":{"type":"object","additionalProperties":false},"summary":"Preview managed cleanup"},
        {"action_id":"inspect.clean","schema":{"type":"object","additionalProperties":false},"summary":"Apply guarded managed cleanup"},
        {"action_id":"backpass.dataset","schema":{"type":"object","additionalProperties":false},"summary":"Export an offline dataset"},
        {"action_id":"project.evaluate","schema":{"type":"object","additionalProperties":false,"required":["project"],"properties":{"project":{"type":"string","pattern":"^[A-Za-z0-9_-]{1,64}$"},"agent":{"enum":["codex","claude"]}}},"summary":"Read-only semantic audit"},
        {"action_id":"job.dispatch","schema":{"type":"object","additionalProperties":false,"required":["agent","cwd","prompt"],"properties":{"agent":{"enum":["codex","claude"]},"cwd":{"type":"string"},"prompt":{"type":"string","minLength":1,"maxLength":4000},"profile_config_dir":{"type":"string"}}},"summary":"Start detached worker"}
    ])
}

fn config_path(config: Option<&Path>) -> Result<Option<PathBuf>> {
    config
        .map(|path| {
            let path = managed_fs::absolute(path)?;
            managed_fs::regular_file(&path)?.context("fleet config missing")?;
            Ok(path)
        })
        .transpose()
}

fn parse_action(config: Option<&Path>, request: Request, state: &Path) -> Result<Action> {
    let params = if request.params.is_null() {
        json!({})
    } else {
        request.params
    };
    let action = match request.action_id.as_str() {
        "fleet.sync" => {
            let _: Empty = serde_json::from_value(params)?;
            let config = config_path(config)?.context("fleet sync needs --config")?;
            let digest = schema::load(&config)?.config_digest;
            Action::FleetSync { config, digest }
        }
        "fleet.deploy_self" => {
            let params: DeployParams = serde_json::from_value(params)?;
            let config = config_path(config)?.context("fleet deploy needs --config")?;
            let digest = schema::load(&config)?.config_digest;
            Action::FleetDeploySelf {
                config,
                digest,
                host: params.host,
                source_repo: params.source_repo,
                install_dir: params.install_dir,
                binary: params.binary,
            }
        }
        "tracing.canary" => {
            let _: Empty = serde_json::from_value(params)?;
            Action::TracingCanary {
                config: config_path(config)?.context("tracing canary needs --config")?,
            }
        }
        "component.check_pins" => {
            let params: CheckParams = serde_json::from_value(params)?;
            let lock = params
                .lock
                .map(|path| -> Result<PathBuf> {
                    let path = managed_fs::absolute(&path)?;
                    managed_fs::regular_file(&path)?.context("component lockfile missing")?;
                    Ok(path)
                })
                .transpose()?;
            Action::ComponentCheckPins {
                config: config_path(config)?,
                lock,
            }
        }
        "inspect.clean_preview" => {
            let _: Empty = serde_json::from_value(params)?;
            Action::InspectCleanPreview {
                config: config_path(config)?,
            }
        }
        "inspect.clean" => {
            let _: Empty = serde_json::from_value(params)?;
            Action::InspectClean {
                config: config_path(config)?,
            }
        }
        "backpass.dataset" => {
            let _: Empty = serde_json::from_value(params)?;
            Action::BackpassDataset {
                out_dir: state.join("datasets").join(jobs::new_id()?),
            }
        }
        "project.evaluate" => {
            let params: ProjectParams = serde_json::from_value(params)?;
            ensure!(jobs::valid_slug(&params.project), "invalid project slug");
            let project =
                managed_fs::absolute(&sessions::home()?.join("workspace").join(&params.project))?;
            Action::ProjectEvaluate {
                project,
                slug: params.project,
                agent: params.agent,
            }
        }
        "job.dispatch" => {
            let params: DispatchParams = serde_json::from_value(params)?;
            Action::JobDispatch {
                agent: params.agent,
                cwd: managed_fs::absolute(&params.cwd)?,
                prompt: params.prompt,
                profile_config_dir: params
                    .profile_config_dir
                    .map(|p| managed_fs::absolute(&p))
                    .transpose()?,
            }
        }
        _ => bail!("unknown action_id"),
    };
    match &action {
        Action::BackpassDataset { out_dir } => jobs::validate_kind(
            &jobs::Kind::BackpassDataset {
                out_dir: out_dir.clone(),
            },
            state,
        )?,
        Action::ProjectEvaluate {
            project,
            slug,
            agent: Some(agent),
        } => jobs::validate_kind(
            &jobs::Kind::ProjectEval {
                project: project.clone(),
                slug: slug.clone(),
                agent: *agent,
            },
            state,
        )?,
        Action::ProjectEvaluate {
            project,
            slug,
            agent: None,
        } => {
            jobs::validate_kind(
                &jobs::Kind::ProjectEval {
                    project: project.clone(),
                    slug: slug.clone(),
                    agent: jobs::Agent::Codex,
                },
                state,
            )?;
        }
        Action::JobDispatch {
            agent,
            cwd,
            prompt,
            profile_config_dir,
        } => jobs::validate_kind(
            &jobs::Kind::WorkerDispatch {
                agent: *agent,
                cwd: cwd.clone(),
                prompt: prompt.clone(),
                profile_config_dir: profile_config_dir.clone(),
                remote_identity: None,
            },
            state,
        )?,
        _ => {}
    }
    Ok(action)
}

fn summary(action: &Action) -> (&'static str, &'static str) {
    match action {
        Action::FleetSync { .. } => (
            "Reconcile declared fleet drift",
            "Declared profiles and managed Spotlight markers on fleet hosts",
        ),
        Action::FleetDeploySelf { .. } => (
            "Deploy Keel across fleet",
            "Selected fleet hosts receive a verified binary",
        ),
        Action::TracingCanary { .. } => (
            "Send one tracing canary",
            "Configured tracing endpoint receives one batch",
        ),
        Action::ComponentCheckPins { .. } => {
            ("Check local prerequisites", "Read-only local checks")
        }
        Action::InspectCleanPreview { .. } => (
            "Preview managed cleanup",
            "Read-only managed path inventory",
        ),
        Action::InspectClean { .. } => (
            "Clean Keel-managed findings",
            "Only paths in the inspector's managed cleanup plan",
        ),
        Action::BackpassDataset { .. } => {
            ("Export offline dataset", "Writes one new dataset directory")
        }
        Action::ProjectEvaluate { .. } => (
            "Evaluate workspace project",
            "Reads one workspace project; writes one eval cache",
        ),
        Action::JobDispatch { .. } => (
            "Dispatch headless worker",
            "Worker may edit the selected workspace directory",
        ),
    }
}

fn command_preview(action: &Action) -> String {
    match action {
        Action::FleetSync { config, .. } => format!(
            "keel fleet sync --config {} --apply --json",
            process::shell_word(&config.to_string_lossy())
        ),
        Action::FleetDeploySelf {
            config,
            host,
            source_repo,
            install_dir,
            binary,
            ..
        } => format!(
            "keel fleet deploy-self --config {} {}{}{}{}--apply --json",
            process::shell_word(&config.to_string_lossy()),
            host.as_ref().map_or(String::new(), |id| format!(
                "--host {} ",
                process::shell_word(id)
            )),
            source_repo.as_ref().map_or(String::new(), |p| format!(
                "--source-repo {} ",
                process::shell_word(&p.to_string_lossy())
            )),
            install_dir.as_ref().map_or(String::new(), |p| format!(
                "--install-dir {} ",
                process::shell_word(&p.to_string_lossy())
            )),
            binary.as_ref().map_or(String::new(), |p| format!(
                "--binary {} ",
                process::shell_word(&p.to_string_lossy())
            ))
        ),
        Action::TracingCanary { config } => jobs::preview(&jobs::Kind::TracingCanary {
            config: config.clone(),
        }),
        Action::ComponentCheckPins {
            config,
            lock: Some(lock),
        } => format!(
            "keel component check-pins --lock {} {}--json",
            lock.display(),
            config
                .as_ref()
                .map_or(String::new(), |p| format!("--config {} ", p.display()))
        ),
        Action::ComponentCheckPins { config, lock: None } => {
            jobs::preview(&jobs::Kind::CheckPins {
                config: config.clone(),
            })
        }
        Action::InspectCleanPreview { config } => format!(
            "keel inspect --clean {}--json",
            config
                .as_ref()
                .map_or(String::new(), |p| format!("--config {} ", p.display()))
        ),
        Action::InspectClean { config } => format!(
            "keel inspect --clean {}--apply --json",
            config
                .as_ref()
                .map_or(String::new(), |p| format!("--config {} ", p.display()))
        ),
        Action::BackpassDataset { out_dir } => jobs::preview(&jobs::Kind::BackpassDataset {
            out_dir: out_dir.clone(),
        }),
        Action::ProjectEvaluate { project, .. } => {
            format!("read-only semantic audit in {}", project.display())
        }
        Action::JobDispatch {
            agent,
            cwd,
            prompt,
            profile_config_dir,
        } => jobs::preview(&jobs::Kind::WorkerDispatch {
            agent: *agent,
            cwd: cwd.clone(),
            prompt: prompt.clone(),
            profile_config_dir: profile_config_dir.clone(),
            remote_identity: None,
        }),
    }
}

fn paths(action: &Action, state: &Path) -> Vec<PathBuf> {
    match action {
        Action::FleetSync { config, .. } => vec![config.clone()],
        Action::FleetDeploySelf {
            config,
            binary,
            install_dir,
            ..
        } => std::iter::once(config)
            .chain(binary.iter())
            .chain(install_dir.iter())
            .cloned()
            .collect(),
        Action::TracingCanary { config } => vec![config.clone()],
        Action::ComponentCheckPins { config, lock } => {
            config.iter().chain(lock.iter()).cloned().collect()
        }
        Action::InspectCleanPreview { config } | Action::InspectClean { config } => {
            config.iter().cloned().collect()
        }
        Action::BackpassDataset { out_dir } => vec![out_dir.clone()],
        Action::ProjectEvaluate { project, slug, .. } => vec![
            project.clone(),
            state.join("projects").join(slug).join("eval.json"),
        ],
        Action::JobDispatch { cwd, .. } => vec![cwd.clone()],
    }
}

fn deploy_options(action: &Action, apply: bool) -> Result<fleet_deploy::Options> {
    let Action::FleetDeploySelf {
        config,
        host,
        source_repo,
        install_dir,
        binary,
        ..
    } = action
    else {
        bail!("not a fleet deploy action");
    };
    Ok(fleet_deploy::Options {
        config: config.clone(),
        host: host.clone(),
        source_repo: source_repo.clone(),
        install_dir: install_dir.clone(),
        binary: binary.clone(),
        dry_run: !apply,
        apply,
        json: true,
    })
}

fn inspect_preview(config: Option<&Path>) -> Result<(String, Vec<PathBuf>)> {
    let mut command = Command::new(std::env::current_exe()?);
    command.env("HOME", sessions::home()?);
    command.args(["inspect", "--clean", "--json"]);
    if let Some(config) = config {
        command.arg("--config").arg(config);
    }
    let (status, bytes) = process::bounded_output_status(&mut command, 30)?;
    ensure!(status.success(), "inspect preview failed");
    let report: Value = serde_json::from_slice(&bytes)?;
    let actions = report
        .get("actions")
        .and_then(Value::as_array)
        .context("inspect preview has no actions")?;
    ensure!(
        actions.len() <= 100,
        "inspection has too many actions to review"
    );
    let affected = actions
        .iter()
        .flat_map(|action| {
            ["path", "backup"]
                .into_iter()
                .filter_map(|key| action.get(key).and_then(Value::as_str).map(PathBuf::from))
        })
        .collect();
    Ok((
        component::digest(bytes.as_slice(), 4 * 1024 * 1024)?,
        affected,
    ))
}

pub fn plan_action(config: Option<&Path>, request: Request, state: &Path) -> Result<Plan> {
    managed_fs::check_directory(state)?;
    let action = parse_action(config, request, state)?;
    let (summary, blast_radius) = summary(&action);
    let id = jobs::new_id()?;
    let expires = SystemTime::now().duration_since(UNIX_EPOCH)? + PLAN_TTL;
    let (preview_digest, affected_paths, fleet_path_count) = match &action {
        Action::FleetSync { config, .. } => {
            let (digest, paths, count) = fleet_sync::preview(config)?;
            (Some(digest), paths, Some(count))
        }
        Action::FleetDeploySelf { .. } => {
            let preview = fleet_deploy::preview(&deploy_options(&action, false)?)?;
            let bytes = serde_json::to_vec(&preview)?;
            (
                Some(component::digest(bytes.as_slice(), 1024 * 1024)?),
                paths(&action, state),
                None,
            )
        }
        Action::InspectCleanPreview { config } | Action::InspectClean { config } => {
            let (digest, paths) = inspect_preview(config.as_deref())?;
            (Some(digest), paths, None)
        }
        _ => (None, paths(&action, state), None),
    };
    let plan = Plan {
        plan_id: id.clone(),
        action_id: match &action {
            Action::FleetSync { .. } => "fleet.sync",
            Action::FleetDeploySelf { .. } => "fleet.deploy_self",
            Action::TracingCanary { .. } => "tracing.canary",
            Action::ComponentCheckPins { .. } => "component.check_pins",
            Action::InspectCleanPreview { .. } => "inspect.clean_preview",
            Action::InspectClean { .. } => "inspect.clean",
            Action::BackpassDataset { .. } => "backpass.dataset",
            Action::ProjectEvaluate { .. } => "project.evaluate",
            Action::JobDispatch { .. } => "job.dispatch",
        }
        .into(),
        summary: fleet_path_count.map_or_else(
            || summary.into(),
            |count| format!("Reconcile {count} fleet paths; first 32 shown"),
        ),
        command_preview: command_preview(&action),
        blast_radius: blast_radius.into(),
        affected_paths,
        expires_utc: crate::utc::format_timestamp((
            expires.as_secs() as i64,
            expires.subsec_nanos(),
        ))
        .context("expiry out of range")?,
        // Every catalog action requires confirmation, including under revoke_l3.
        requires_confirm: true,
        expires_epoch: expires.as_secs(),
        preview_digest,
        action,
    };
    let dir = state.join("plans");
    let _lock = managed_fs::lock_directory(&dir, true)?;
    let bytes = serde_json::to_vec(&plan)?;
    ensure!(bytes.len() <= MAX_RECORD, "plan exceeds review limit");
    managed_fs::atomic_write(&dir.join(format!("{id}.json")), &bytes, None)?;
    Ok(plan)
}

fn run_fast(action: &Action) -> Result<(String, String)> {
    let mut command = Command::new(std::env::current_exe()?);
    command.env("HOME", sessions::home()?);
    match action {
        Action::FleetSync { config, digest } => {
            ensure!(
                schema::load(config)?.config_digest == *digest,
                "fleet config changed since plan"
            );
            command
                .args(["fleet", "sync", "--config"])
                .arg(config)
                .args(["--apply", "--json"]);
        }
        Action::FleetDeploySelf {
            config,
            digest,
            host,
            source_repo,
            install_dir,
            binary,
        } => {
            ensure!(
                schema::load(config)?.config_digest == *digest,
                "fleet config changed since plan"
            );
            command
                .args(["fleet", "deploy-self", "--config"])
                .arg(config)
                .args(["--apply", "--json"]);
            if let Some(host) = host {
                command.arg("--host").arg(host);
            }
            if let Some(path) = source_repo {
                command.arg("--source-repo").arg(path);
            }
            if let Some(path) = install_dir {
                command.arg("--install-dir").arg(path);
            }
            if let Some(path) = binary {
                command.arg("--binary").arg(path);
            }
        }
        Action::ComponentCheckPins { config, lock } => {
            if let Some(lock) = lock {
                command
                    .args(["component", "check-pins", "--lock"])
                    .arg(lock)
                    .arg("--json");
            } else {
                command.args(["doctor", "--json"]);
            }
            if let Some(config) = config {
                command.arg("--config").arg(config);
            }
        }
        Action::InspectCleanPreview { config } | Action::InspectClean { config } => {
            command.args(["inspect", "--clean", "--json"]);
            if matches!(action, Action::InspectClean { .. }) {
                command.arg("--apply");
            }
            if let Some(config) = config {
                command.arg("--config").arg(config);
            }
        }
        _ => bail!("action is not a fast operation"),
    }
    let (status, bytes) = process::bounded_output_status(
        &mut command,
        if matches!(
            action,
            Action::FleetSync { .. } | Action::FleetDeploySelf { .. }
        ) {
            900
        } else {
            30
        },
    )?;
    let text = jobs::redact(&String::from_utf8_lossy(&bytes));
    Ok((
        if status.success() {
            "succeeded"
        } else {
            "failed"
        }
        .into(),
        text.chars().take(1024).collect(),
    ))
}

fn choose_agent(agent: Option<jobs::Agent>) -> Option<jobs::Agent> {
    let candidates = match agent {
        Some(jobs::Agent::Codex) => vec![jobs::Agent::Codex],
        Some(jobs::Agent::Claude) => vec![jobs::Agent::Claude],
        None => vec![jobs::Agent::Codex, jobs::Agent::Claude],
    };
    candidates.into_iter().find(|agent| {
        let binary = match agent {
            jobs::Agent::Codex => "codex",
            jobs::Agent::Claude => "claude",
        };
        process::bounded_output_status(Command::new(binary).arg("--version"), 3)
            .is_ok_and(|(status, _)| status.success())
    })
}

pub fn confirm_action(plan_id: &str, state: &Path) -> Result<Receipt> {
    ensure!(jobs::valid_id(plan_id), "invalid plan_id");
    let dir = state.join("plans");
    let _lock = managed_fs::lock_directory(&dir, false)?;
    let source = dir.join(format!("{plan_id}.json"));
    ensure!(
        managed_fs::regular_file(&source)?.is_some(),
        "plan not found or consumed"
    );
    let bytes = managed_fs::read_prefix(&source, MAX_RECORD + 1)?;
    ensure!(bytes.len() <= MAX_RECORD, "plan too large");
    let plan: Plan = serde_json::from_slice(&bytes)?;
    ensure!(plan.plan_id == plan_id, "plan ID mismatch");
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    ensure!(now < plan.expires_epoch, "plan expired");
    let admission = if plan.action.mutates() {
        let lock = control::lock_private_directory(state)?;
        control::read(state)?.ensure_dispatch_allowed()?;
        Some(lock)
    } else {
        None
    };
    fs::rename(&source, dir.join(format!("{plan_id}.used")))?;
    drop(admission);
    drop(_lock);

    let result: Result<(String, Option<String>, String)> = match &plan.action {
        Action::FleetSync { config, .. } => match fleet_sync::preview(config) {
            Ok((digest, _, _)) if Some(digest.as_str()) == plan.preview_digest.as_deref() => {
                run_fast(&plan.action).map(|(status, output)| (status, None, output))
            }
            Ok(_) => Err(anyhow::anyhow!("fleet sync changed since plan")),
            Err(error) => Err(error),
        },
        Action::FleetDeploySelf { .. } => deploy_options(&plan.action, false)
            .and_then(|options| fleet_deploy::preview(&options))
            .and_then(|preview| {
                let bytes = serde_json::to_vec(&preview)?;
                let digest = component::digest(bytes.as_slice(), 1024 * 1024)?;
                ensure!(
                    Some(digest.as_str()) == plan.preview_digest.as_deref(),
                    "fleet deploy changed since plan"
                );
                run_fast(&plan.action).map(|(status, output)| (status, None, output))
            }),
        Action::InspectClean { config } => match inspect_preview(config.as_deref()) {
            Ok((digest, _)) if Some(digest.as_str()) == plan.preview_digest.as_deref() => {
                run_fast(&plan.action).map(|(status, output)| (status, None, output))
            }
            Ok(_) => Err(anyhow::anyhow!("inspection changed since plan")),
            Err(error) => Err(error),
        },
        Action::ComponentCheckPins { .. } | Action::InspectCleanPreview { .. } => {
            run_fast(&plan.action).map(|(status, output)| (status, None, output))
        }
        Action::TracingCanary { config } => jobs::spawn(
            state,
            jobs::Kind::TracingCanary {
                config: config.clone(),
            },
        )
        .map(|job| ("running".into(), Some(job.job_id), String::new())),
        Action::BackpassDataset { out_dir } => jobs::spawn(
            state,
            jobs::Kind::BackpassDataset {
                out_dir: out_dir.clone(),
            },
        )
        .map(|job| ("running".into(), Some(job.job_id), String::new())),
        Action::ProjectEvaluate {
            project,
            slug,
            agent,
        } => match choose_agent(*agent) {
            Some(agent) => jobs::spawn(
                state,
                jobs::Kind::ProjectEval {
                    project: project.clone(),
                    slug: slug.clone(),
                    agent,
                },
            )
            .map(|job| ("running".into(), Some(job.job_id), String::new())),
            None => Ok((
                "unavailable".into(),
                None,
                "Neither codex nor claude is installed".into(),
            )),
        },
        Action::JobDispatch {
            agent,
            cwd,
            prompt,
            profile_config_dir,
        } => jobs::spawn(
            state,
            jobs::Kind::WorkerDispatch {
                agent: *agent,
                cwd: cwd.clone(),
                prompt: prompt.clone(),
                profile_config_dir: profile_config_dir.clone(),
                remote_identity: None,
            },
        )
        .map(|job| ("running".into(), Some(job.job_id), String::new())),
    };
    let (status, job_id, output_preview) =
        result.unwrap_or_else(|error| ("failed".into(), None, format!("{error:#}")));
    let receipt_id = jobs::new_id()?;
    let receipt = Receipt {
        receipt_id: receipt_id.clone(),
        plan_id: plan.plan_id,
        action_id: plan.action_id,
        status,
        job_id,
        summary: plan.summary,
        output_preview: jobs::redact(&output_preview),
        created_utc: jobs::now()?,
    };
    let receipts = state.join("receipts");
    let _lock = managed_fs::lock_directory(&receipts, true)?;
    let path = receipts.join(format!("{receipt_id}.json"));
    managed_fs::regular_file(&path)?;
    ops_files::create_new(&path, &serde_json::to_vec(&receipt)?, 0o600)?;
    Ok(receipt)
}

pub fn list_receipts(state: &Path, limit: usize) -> Result<Vec<Value>> {
    let entries = managed_fs::bounded_entries(&state.join("receipts"), 1024)?;
    let mut receipts = entries
        .into_iter()
        .filter_map(|entry| match read_receipt(&entry.path()) {
            Ok(StoredReceipt::Action(receipt)) => Some(Ok(json!(receipt))),
            Ok(StoredReceipt::Slo(_) | StoredReceipt::Other(_)) => None,
            Err(error) => Some(Err(error)),
        })
        .collect::<Result<Vec<Value>>>()?;
    receipts.sort_by(|a, b| b["created_utc"].as_str().cmp(&a["created_utc"].as_str()));
    receipts.truncate(limit.min(100));
    Ok(receipts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_control_blocks_confirmation_without_consuming_plan() -> Result<()> {
        let state = managed_fs::absolute(&std::env::temp_dir().join(jobs::new_id()?))?;
        let control = state.join("control.json");
        managed_fs::atomic_write(
            &control,
            br#"{"revoke_l3":true,"paused":false,"block_new":true}"#,
            None,
        )?;
        let plan = plan_action(
            None,
            Request {
                action_id: "backpass.dataset".into(),
                params: json!({}),
            },
            &state,
        )?;
        assert!(plan.requires_confirm);
        for _ in 0..2 {
            let error = confirm_action(&plan.plan_id, &state)
                .err()
                .context("expected blocked confirmation")?;
            assert_eq!(error.to_string(), "control_stop_active");
        }
        assert!(!state.join("jobs").exists());
        fs::remove_dir_all(state)?;
        Ok(())
    }
}
