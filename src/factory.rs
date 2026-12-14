//! Read-only factory inspection and exact repository scope checks.

mod scope;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    accounts, doctor, local_file, loop_engine, managed_fs, probe, projects, router,
    schema::{self, AiDlcMechanism, Fleet, ProjectFactory},
};

// A slow checkout must not hold a shared console snapshot indefinitely.
const GIT_SCAN_BUDGET: Duration = Duration::from_secs(3);
pub use scope::contains_repo;
pub(crate) use scope::{MIN_QUOTA_FLOOR, canonical_directory, concurrency_limit, lookup};

fn discover(fleet: &Fleet, factory: &ProjectFactory, hub: &Path) -> Result<Option<ProjectFactory>> {
    let path = hub.join(".keel/factory.yaml");
    if managed_fs::regular_file(&path)?.is_none() {
        return Ok(None);
    }
    let text = local_file::read_text(&path, schema::MAX_FACTORY_MANIFEST_BYTES)?;
    let manifest = schema::parse_factory(&text, fleet)?;
    ensure!(
        manifest.id == factory.id,
        "hub manifest factory ID mismatch"
    );
    Ok(Some(manifest))
}

#[derive(Serialize)]
struct RepoStatus<'a> {
    path: &'a str,
    exists: bool,
    status: &'static str,
    branch: Option<String>,
    dirty: Option<bool>,
}

fn repo_status<'a>(factory: &ProjectFactory, path: &'a str, deadline: Instant) -> RepoStatus<'a> {
    let mut report = RepoStatus {
        path,
        exists: false,
        status: "missing",
        branch: None,
        dirty: None,
    };
    match canonical_directory(&factory.declared_path(path)) {
        Ok(Some(repo)) => {
            report.exists = true;
            report.status = "unavailable";
            // A directory inside another checkout cannot report that checkout as its own.
            let git_dir = repo.join(".git");
            let own_git = managed_fs::directory(&git_dir).ok().flatten().is_some()
                || managed_fs::regular_file(&git_dir).ok().flatten().is_some();
            if own_git && Instant::now() < deadline {
                report.branch =
                    projects::git(&repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])
                        .and_then(|branch| local_file::display_metadata(&branch, 256));
                if Instant::now() < deadline {
                    report.dirty = projects::git_dirty(&repo);
                }
                if report.dirty.is_some() {
                    report.status = "ready";
                }
            }
        }
        Ok(None) => {}
        Err(_) => report.status = "unsafe",
    }
    report
}

#[derive(Serialize)]
struct AiDlcDescriptor<'a> {
    mechanism: AiDlcMechanism,
    expected_tools: &'static [&'static str],
    required_artifacts: Vec<&'a str>,
    verify_cmd: Option<&'a str>,
    require_human_phase_gates: bool,
}

impl<'a> AiDlcDescriptor<'a> {
    fn resolve(factory: &'a ProjectFactory) -> Self {
        let mechanism = factory.ai_dlc_mechanism();
        let (expected_tools, default_artifacts): (&[_], &[_]) = match mechanism {
            AiDlcMechanism::KunchenAxi => (&["lavish", "no-mistakes"], &[]),
            AiDlcMechanism::AnthropicHarness => (&[], &["FEATURES.md"]),
            _ => (&[], &[]),
        };
        let mut required_artifacts = default_artifacts.to_vec();
        if let Some(config) = &factory.ai_dlc {
            for artifact in &config.required_artifacts {
                if !required_artifacts.contains(&artifact.as_str()) {
                    required_artifacts.push(artifact);
                }
            }
        }
        Self {
            mechanism,
            expected_tools,
            required_artifacts,
            verify_cmd: factory.effective_verify_cmd(),
            require_human_phase_gates: factory
                .ai_dlc
                .as_ref()
                .is_some_and(|config| config.require_human_phase_gates),
        }
    }

    fn check(&self, factory: &ProjectFactory, config: &str, hints: &mut Vec<String>) -> Value {
        let tools: Vec<_> = self
            .expected_tools
            .iter()
            .map(|tool| {
                let present = probe::local_executable(tool).is_some();
                if !present {
                    hints.push(format!(
                        "Install {tool} on the local host and add it to PATH. Confirm with `command -v {tool}`."
                    ));
                }
                json!({"tool": tool, "present": present})
            })
            .collect();
        let mut artifacts = Vec::new();
        if !self.required_artifacts.is_empty() {
            for repo in &factory.repos {
                let root = canonical_directory(&factory.declared_path(repo))
                    .ok()
                    .flatten();
                for artifact in &self.required_artifacts {
                    let present = root
                        .as_ref()
                        .is_some_and(|root| artifact_exists(&root.join(artifact)));
                    if !present {
                        hints.push(format!(
                            "Restore {artifact} as a regular file or directory in checkout {repo}, then run `keel factory doctor {} --config {config} --json`.",
                            factory.id
                        ));
                    }
                    artifacts.push(json!({"repo": repo, "artifact": artifact, "present": present}));
                }
            }
        }
        json!({"tools": tools, "artifacts": artifacts})
    }
}

fn artifact_exists(path: &Path) -> bool {
    match managed_fs::regular_file(path) {
        Ok(metadata) => metadata.is_some(),
        Err(_) => managed_fs::directory(path).is_ok_and(|metadata| metadata.is_some()),
    }
}

fn inspect(
    fleet: &Fleet,
    factory: &ProjectFactory,
    ai_dlc: &AiDlcDescriptor<'_>,
    deadline: Instant,
) -> Value {
    let (hub_status, hub_manifest) = match factory.context_hub.as_deref() {
        None => ("unconfigured", "unconfigured"),
        Some(hub) => match canonical_directory(&factory.declared_path(hub)) {
            Ok(Some(path)) => match discover(fleet, factory, &path) {
                Ok(Some(_)) => ("ready", "discovered"),
                Ok(None) => ("ready", "missing"),
                Err(_) => ("ready", "invalid"),
            },
            Ok(None) => ("missing", "unavailable"),
            Err(_) => ("unsafe", "unavailable"),
        },
    };
    let repos: Vec<_> = factory
        .repos
        .iter()
        .map(|path| repo_status(factory, path, deadline))
        .collect();
    let healthy = repos.iter().all(|repo| repo.status == "ready")
        && matches!(hub_status, "ready" | "unconfigured")
        && hub_manifest != "invalid";
    let trace_id = factory.trace_experiment_id.as_ref().or_else(|| {
        fleet
            .topology
            .tracing
            .as_ref()
            .and_then(|tracing| tracing.experiment_id.as_ref())
    });
    json!({
        "id": factory.id,
        "label": factory.label,
        "context_hub": factory.context_hub,
        "hub_status": hub_status,
        "hub_manifest": hub_manifest,
        "repo_count": repos.len(),
        "repos": repos,
        "coder_profile": factory.coder_profile,
        "reviewer_profile": factory.reviewer_profile,
        "host_affinity": factory.host_affinity,
        "workload": factory.workload,
        "max_concurrent_loops": concurrency_limit(fleet, factory),
        "attention_budget_per_day": factory.attention_budget_per_day,
        "trace_experiment_id": trace_id,
        "ai_dlc": ai_dlc,
        "status": if healthy { "healthy" } else { "needs_attention" },
    })
}

pub(crate) fn list(fleet: Option<&Fleet>) -> Value {
    let deadline = Instant::now() + GIT_SCAN_BUDGET;
    let factories: Vec<_> = fleet
        .into_iter()
        .flat_map(|fleet| {
            fleet.factories.iter().map(move |factory| {
                inspect(fleet, factory, &AiDlcDescriptor::resolve(factory), deadline)
            })
        })
        .collect();
    let healthy = factories
        .iter()
        .filter(|factory| factory["status"] == "healthy")
        .count();
    json!({
        "factories": factories,
        "summary": {"total": factories.len(), "healthy": healthy, "needs_attention": factories.len() - healthy}
    })
}

#[derive(Serialize)]
struct ProfileHealth<'a> {
    profile_id: Option<&'a str>,
    status: &'static str,
    checks: Vec<ProfileHealthCheck<'a>>,
}

#[derive(Serialize)]
struct ProfileHealthCheck<'a> {
    host: &'a str,
    auth_state: &'a str,
    remaining_percent: Option<u8>,
    recovery_command: Option<&'a str>,
}

fn profile_health<'a>(id: Option<&'a str>, accounts: &'a accounts::Report) -> ProfileHealth<'a> {
    let checks: Vec<_> = accounts
        .profiles
        .iter()
        .filter(|profile| Some(profile.id.as_str()) == id)
        .map(|profile| ProfileHealthCheck {
            host: &profile.host,
            auth_state: &profile.auth_state,
            remaining_percent: profile.remaining_percent,
            recovery_command: profile.recovery_command.as_deref(),
        })
        .collect();
    let status = if id.is_none() {
        "unconfigured"
    } else if checks.iter().any(|check| check.auth_state == "signed_in") {
        "signed_in"
    } else if checks.is_empty() {
        "unavailable"
    } else {
        "needs_attention"
    };
    ProfileHealth {
        profile_id: id,
        status,
        checks,
    }
}

fn detail(fleet: &Fleet, factory: &ProjectFactory, config: &Path, doctor: bool) -> Result<Value> {
    let ai_dlc = AiDlcDescriptor::resolve(factory);
    let report = inspect(fleet, factory, &ai_dlc, Instant::now() + GIT_SCAN_BUDGET);
    let accounts = accounts::collect(Some(fleet));
    let coder = profile_health(factory.coder_profile.as_deref(), &accounts);
    let reviewer = profile_health(factory.reviewer_profile.as_deref(), &accounts);
    let mut hints = Vec::new();
    let config = crate::process::shell_word(&config.to_string_lossy());
    if report["hub_manifest"] == "invalid" {
        hints.push("Replace the hub manifest with a regular file up to 64 KiB. Use the factory fields and match the ID in the fleet config.".to_owned());
    }
    if matches!(report["hub_status"].as_str(), Some("missing" | "unsafe"))
        || report["repos"]
            .as_array()
            .is_some_and(|repos| repos.iter().any(|repo| repo["status"] != "ready"))
    {
        hints.push(format!(
            "Check the checkout and Context Hub paths. Run `keel doctor --config {config}` to validate the fleet config."
        ));
    }
    if [&coder, &reviewer]
        .iter()
        .any(|profile| !matches!(profile.status, "signed_in" | "unconfigured"))
    {
        hints.push(format!(
            "Run `keel accounts --config {config} --json` and follow the recovery command on the indicated host. Check agent_profiles if the profile has no checks."
        ));
    }
    let ai_dlc_checks = doctor.then(|| ai_dlc.check(factory, &config, &mut hints));
    let mut result = json!({
        "factory": report,
        "host_health": accounts.hosts,
        "profile_health": {"coder": coder, "reviewer": reviewer},
        "status": if hints.is_empty() { "healthy" } else { "needs_attention" },
        "remediation": hints,
    });
    if let Some(checks) = ai_dlc_checks {
        result["ai_dlc_checks"] = checks;
        if let Some(hosts) = result["host_health"].as_array_mut() {
            let isolation = doctor::isolation_reports(Some(fleet));
            for host in hosts {
                if let Some(report) = isolation.iter().find(|report| host["host"] == report.host) {
                    host["isolation_posture"] = json!(report.isolation_posture);
                    host["remediation"] = json!(report.remediation);
                }
            }
        }
    } else {
        let request = router::RouteRequest {
            provider: None,
            workload: factory.workload.as_str().into(),
            floor: router::DEFAULT_FLOOR,
            allowed_profiles: Vec::new(),
            allowed_providers: Vec::new(),
            preferred_profile: None,
            host_affinity: None,
            priority: None,
            ci_preempt: false,
        }
        .with_factory(factory);
        result["recommended_route"] =
            json!(router::route_with_accounts(fleet, &request, accounts)?);
        result["active_loops"] = json!(loop_engine::active_factory_loops(&factory.id)?);
    }
    Ok(result)
}

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct IdOptions {
    id: String,
    #[command(flatten)]
    options: Options,
}

#[derive(Subcommand)]
pub enum Command {
    /// List factory scopes and local repository status.
    List(Options),
    /// Show profile health, a recommended route and active milestones.
    Status(IdOptions),
    /// Check local paths, account health and delivery readiness.
    Doctor(IdOptions),
}

impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::List(options) => options.json,
            Self::Status(options) | Self::Doctor(options) => options.options.json,
        }
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let json = self.json_requested();
        let (value, failed) = match &self {
            Self::List(options) => (list(Some(&schema::load(&options.config)?)), false),
            Self::Status(options) | Self::Doctor(options) => {
                let fleet = schema::load(&options.options.config)?;
                let factory = lookup(&fleet, &options.id)?;
                let doctor = matches!(self, Self::Doctor(_));
                let value = detail(&fleet, factory, &options.options.config, doctor)?;
                let failed = doctor && value["status"] == "needs_attention";
                (value, failed)
            }
        };
        if json {
            crate::json(out, &value)?;
        } else {
            writeln!(out, "{}", serde_json::to_string_pretty(&value)?)?;
        }
        Ok(if failed {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        })
    }
}
