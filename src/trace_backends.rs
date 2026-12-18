//! Tracing recipes are previews. Probing checks the local PATH without running
//! programs. Only the digest-bound Setup Hub plan can change the manifest.
use std::env;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::managed_fs;
use crate::schema::{self, Connection, TracingBackend};
use crate::setup_hub::{self, SetupHubPlan, SetupHubReceipt, TracingSetupRequest};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prerequisite {
    pub name: String,
    pub present: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceBackendRecipe {
    pub id: String,
    pub tier: String,
    pub description: String,
    pub default_port: u16,
    pub requires: Vec<String>,
    pub prerequisites: Vec<Prerequisite>,
    pub prerequisites_met: bool,
    pub missing_prerequisites: Vec<String>,
    pub prerequisite_checks: Vec<String>,
    pub install_steps: Vec<String>,
    pub otlp_ingest_path: String,
    pub bootstrap_command: String,
    pub fleet_yaml_snippet: String,
}

fn on_path(name: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).take(128).any(|dir| {
            !dir.as_os_str().is_empty()
                && dir
                    .join(name)
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}

fn recipe(engine: TracingBackend) -> TraceBackendRecipe {
    use TracingBackend::*;
    let (tier, description, requires, steps): (_, _, &[&str], &[&str]) = match engine {
        Local => (
            "local",
            "Read harness transcripts and ~/.keel/traces/*.jsonl without a service.",
            &[],
            &[],
        ),
        KeelHub => (
            "hub",
            "Run the Rust OTLP/HTTP JSON collector on the always-on primary host behind Tailscale Serve.",
            &[],
            &[
                "keel tracing hub --config fleet.yaml --apply",
                "tailscale serve --bg --https=4318 http://127.0.0.1:4318",
            ],
        ),
        Langfuse => (
            "external",
            "Use the reviewed Langfuse Docker Compose stack.",
            &["docker"],
            &[
                "docker compose version",
                "Review the Langfuse compose file, replace example secrets and bind port 3000 to loopback.",
                "docker compose config --quiet",
                "docker compose up -d",
            ],
        ),
        Phoenix => (
            "external",
            "Start Arize Phoenix with one of uv, pipx or Docker.",
            &["docker|uv|python3"],
            &[
                "uv tool run --from arize-phoenix phoenix serve --host 127.0.0.1 --port 6006",
                "pipx run --spec arize-phoenix phoenix serve --host 127.0.0.1 --port 6006",
                "docker run --rm -p 127.0.0.1:6006:6006 arizephoenix/phoenix",
            ],
        ),
        Mlflow => (
            "external",
            "Start MLflow for OTLP ingestion and REST queries.",
            &["mlflow|uv|python3"],
            &[
                "uv tool install mlflow",
                "mlflow server --host 127.0.0.1 --port 5000 --backend-store-uri sqlite:///mlflow.db",
            ],
        ),
        Otlp => (
            "external",
            "Use an existing OTLP/HTTP service or start a configured collector.",
            &[],
            &["otelcol --config=tracing-collector.yaml"],
        ),
    };
    let missing_prerequisites: Vec<_> = requires
        .iter()
        .filter(|group| !group.split('|').any(on_path))
        .map(|s| (*s).to_owned())
        .collect();
    let prerequisite_checks = requires
        .iter()
        .map(|group| {
            group
                .split('|')
                .map(|name| format!("command -v {name}"))
                .collect::<Vec<_>>()
                .join(" || ")
        })
        .collect();
    let id = engine.as_str();
    let port = engine.default_port();
    let bind = if engine == KeelHub {
        "tailnet-only"
    } else {
        "loopback"
    };
    TraceBackendRecipe {
        id: id.into(),
        tier: tier.into(),
        description: description.into(),
        default_port: port,
        requires: requires.iter().map(|s| (*s).to_owned()).collect(),
        prerequisites: requires
            .iter()
            .map(|group| Prerequisite {
                name: (*group).to_owned(),
                present: !missing_prerequisites.iter().any(|name| name == group),
            })
            .collect(),
        prerequisites_met: missing_prerequisites.is_empty(),
        missing_prerequisites,
        prerequisite_checks,
        install_steps: steps.iter().map(|s| (*s).to_owned()).collect(),
        otlp_ingest_path: engine.ingest_path().into(),
        bootstrap_command: format!(
            "keel tracing bootstrap --backend {id} --config fleet.yaml --dry-run"
        ),
        fleet_yaml_snippet: format!(
            "topology:\n  tracing:\n    primary_host: local\n    engine: {id}\n    port: {port}\n    bind_mode: {bind}\n"
        ),
    }
}

const BUILT_INS: [TracingBackend; 6] = [
    TracingBackend::Local,
    TracingBackend::KeelHub,
    TracingBackend::Langfuse,
    TracingBackend::Phoenix,
    TracingBackend::Mlflow,
    TracingBackend::Otlp,
];

pub fn catalog() -> Vec<TraceBackendRecipe> {
    BUILT_INS.into_iter().map(recipe).collect()
}

#[derive(Serialize)]
pub struct BootstrapPlan {
    pub backend_id: String,
    pub primary_host: String,
    pub recipe: TraceBackendRecipe,
    pub tracing_yaml: String,
    pub config_sha256: String,
    pub applied: bool,
    pub receipt: Option<SetupHubReceipt>,
    #[serde(skip)]
    setup: Option<SetupHubPlan>,
}

impl BootstrapPlan {
    pub fn apply(&mut self) -> Result<()> {
        let setup = self.setup.as_ref().context("--apply requires --config")?;
        ensure!(
            setup.expected_yaml_sha256 == self.config_sha256,
            "bootstrap preview has changed"
        );
        self.receipt = Some(setup_hub::apply_plan(setup)?);
        self.applied = true;
        Ok(())
    }
}

pub fn bootstrap_plan(
    backend_id: &str,
    host: Option<&str>,
    config_path: Option<&Path>,
) -> Result<BootstrapPlan> {
    bootstrap_plan_with(backend_id, host, config_path, None, &[])
}

pub fn bootstrap_plan_with(
    backend_id: &str,
    host: Option<&str>,
    config_path: Option<&Path>,
    endpoint: Option<&str>,
    export_from: &[String],
) -> Result<BootstrapPlan> {
    ensure!(
        (1..=63).contains(&backend_id.len())
            && backend_id.as_bytes()[0].is_ascii_alphanumeric()
            && backend_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
        "invalid tracing backend ID"
    );
    let engine = BUILT_INS
        .into_iter()
        .find(|engine| engine.as_str() == backend_id)
        .or_else(|| endpoint.map(|_| TracingBackend::Otlp))
        .context("unknown tracing backend, supply --endpoint for an OTLP-compatible service")?;
    let path = config_path.map(managed_fs::absolute).transpose()?;
    let fleet = match path.as_deref() {
        Some(path) if managed_fs::regular_file(path)?.is_some() => Some(schema::load(path)?),
        _ => None,
    };
    let current = fleet.as_ref().and_then(|f| f.topology.tracing.as_ref());
    let primary_host = host
        .or_else(|| {
            current
                .filter(|_| engine != TracingBackend::Local)
                .map(|t| t.primary_host.as_str())
        })
        .or_else(|| {
            fleet
                .as_ref()?
                .hosts
                .iter()
                .find(|(_, h)| matches!(h.connection, Connection::Local {}))
                .map(|(id, _)| id.as_str())
        })
        .unwrap_or("local")
        .to_owned();
    ensure!(
        schema::valid_id(&primary_host) && primary_host != "all",
        "invalid tracing host ID"
    );
    if engine == TracingBackend::Local {
        ensure!(
            export_from.is_empty(),
            "local tracing cannot have exporters"
        );
        if let Some(fleet) = &fleet {
            ensure!(
                fleet
                    .hosts
                    .get(&primary_host)
                    .is_some_and(|h| matches!(h.connection, Connection::Local {})),
                "local tracing requires a local host"
            );
        }
    }
    let export_from = if export_from.is_empty() && engine != TracingBackend::Local {
        current
            .map(|t| {
                t.export_from
                    .iter()
                    .filter(|h| **h != primary_host)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    } else {
        export_from.to_vec()
    };
    let request = TracingSetupRequest {
        engine: Some(engine),
        primary_host: primary_host.clone(),
        endpoint: endpoint.map(str::to_owned),
        export_from,
        enabled_agents: Vec::new(),
        experiment_id: None,
        retention_max_gb: None,
    };
    let setup = path
        .as_deref()
        .map(|path| setup_hub::plan_tracing_setup(Some(path), None, request.clone()))
        .transpose()?;
    let seeded;
    let rendered_yaml = if let Some(plan) = &setup {
        ensure!(
            plan.existing_digest
                == fleet
                    .as_ref()
                    .map_or("missing", |f| f.config_digest.as_str()),
            "fleet config changed during bootstrap"
        );
        &plan.rendered_yaml
    } else {
        seeded = setup_hub::render_tracing_setup(None, &request)?;
        &seeded
    };
    let mut recipe = recipe(engine);
    let tracing = schema::parse(rendered_yaml)?
        .topology
        .tracing
        .context("missing rendered tracing")?;
    if tracing.port != recipe.default_port {
        let port = tracing.port.to_string();
        for step in &mut recipe.install_steps {
            *step = step.replace(&recipe.default_port.to_string(), &port);
        }
    }
    if backend_id != recipe.id {
        recipe.id = backend_id.into();
        recipe.description = "Use the supplied endpoint with the generic OTLP adapter.".into();
        recipe.install_steps.clear();
        recipe.bootstrap_command =
            format!("keel tracing bootstrap --backend {backend_id} --endpoint <origin> --dry-run");
    }
    // Only portable tracing policy belongs in a preview. Host bindings, URLs,
    // state paths and the rest of the manifest stay in the private apply plan.
    let tracing_yaml = serde_yaml_ng::to_string(&serde_json::json!({"topology":{"tracing":{
        "engine": tracing.backend, "primary_host": tracing.primary_host, "port": tracing.port,
        "bind_mode": tracing.bind_mode, "export_from": tracing.export_from,
        "spool_max_mb": tracing.spool_max_mb, "export_timeout_ms": tracing.export_timeout_ms,
        "retention_max_gb": tracing.retention_max_gb, "redactor_port": tracing.redactor_port,
        "ingest_url": tracing.ingest_url.map(|_| "[redacted]"),
        "ui_url": tracing.ui_url.map(|_| "[redacted]"),
    }}}))?;
    recipe.fleet_yaml_snippet.clone_from(&tracing_yaml);
    Ok(BootstrapPlan {
        backend_id: backend_id.into(),
        primary_host,
        recipe,
        config_sha256: crate::dispatch::sha256(rendered_yaml.as_bytes()),
        tracing_yaml,
        applied: false,
        receipt: None,
        setup,
    })
}
