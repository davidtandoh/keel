use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, ensure};
use keel::harnesses;
use serde::Serialize;

use crate::schema::{self, Connection, Fleet, Profile, Tracing, TracingBackend, TracingBindMode};
use crate::{managed_fs, managed_paths, workspace_settings};

const BACKUP_LIMIT: usize = 1024 * 1024;
const RECEIPT: &str = "receipts/apply-latest.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Create,
    Update,
    Noop,
}

#[derive(Serialize)]
struct Action {
    path: PathBuf,
    operation: Operation,
    content: String,
}

#[derive(Serialize)]
pub struct ReconcilePlan {
    config_digest: String,
    actions: Vec<Action>,
    quiet_point: QuietPoint,
}

#[derive(Serialize)]
struct QuietPoint {
    quiet: bool,
    active_processes: Vec<String>,
}

/// The control plane is not a coding harness and never counts as a worker, but a
/// host running it is not quiet.
const CONTROL_PLANE_PROCESS: &str = "omnigent";

/// Return `<pid> <name>` when a `ps` row belongs to a process that blocks a quiet point.
fn busy_process(row: &str) -> Option<String> {
    let mut fields = row.split_whitespace();
    let pid = fields.next()?;
    let name = fields.next()?.rsplit('/').next()?;
    (name == CONTROL_PLANE_PROCESS || harnesses::for_process(name).is_some())
        .then(|| format!("{pid} {name}"))
}

fn quiet_point() -> QuietPoint {
    let output = crate::process::bounded_output(Command::new("ps").args(["-eo", "pid=,comm="]), 5);
    let active_processes: Vec<String> = output
        .ok()
        .filter(|bytes| bytes.len() <= 1024 * 1024)
        .map(|bytes| {
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter_map(busy_process)
                .take(64)
                .collect()
        })
        .unwrap_or_default();
    QuietPoint {
        quiet: active_processes.is_empty(),
        active_processes,
    }
}

#[derive(Default, Serialize)]
pub struct ApplyReceipt {
    config_digest: String,
    created: usize,
    updated: usize,
    noop: usize,
    paths_touched: Vec<PathBuf>,
    backups: Vec<PathBuf>,
}

fn desired_files(fleet: &Fleet, state_dir: &Path) -> Result<BTreeMap<PathBuf, String>> {
    let rendered = state_dir.join("rendered");
    let marker_dirs = managed_paths::declared(&workspace_settings::load(None)?);
    let mut files = BTreeMap::new();
    for (id, host) in &fleet.hosts {
        let root = rendered.join(id);
        let resources = &host.resources;
        let policy = serde_json::json!({
            "max_concurrent_workers": resources.max_concurrent_workers,
            "worker_idle_timeout_s": resources.worker_idle_timeout_s,
            "supervisor_idle_timeout_s": resources.supervisor_idle_timeout_s,
            "min_free_disk_gb": resources.min_free_disk_gb,
        });
        files.insert(
            root.join("host-policy.json"),
            format!("{}\n", serde_json::to_string_pretty(&policy)?),
        );
        if host.profile != Profile::LinuxWorker && resources.spotlight_exclude_managed_dirs {
            for dir in &marker_dirs {
                files.insert(root.join(dir).join(".metadata_never_index"), String::new());
            }
        }
    }
    if let Some(tracing) = &fleet.topology.tracing {
        render_tracing(&mut files, &rendered, fleet, tracing)?;
    }
    Ok(files)
}

fn render_tracing(
    files: &mut BTreeMap<PathBuf, String>,
    rendered: &Path,
    fleet: &Fleet,
    tracing: &Tracing,
) -> Result<()> {
    if tracing.backend == TracingBackend::Local {
        return Ok(());
    }
    let primary = &tracing.primary_host;
    let host = &fleet.hosts[primary];
    let address = match &host.connection {
        Connection::Local {} => primary,
        Connection::Ssh { identity } => identity
            .split_once('@')
            .map_or(identity.as_str(), |(_, hostname)| hostname),
    };
    let port = tracing.port;
    let endpoint = if tracing.bind_mode == TracingBindMode::Loopback {
        format!("http://127.0.0.1:{port}")
    } else {
        host.tracing_endpoint.clone().unwrap_or_else(|| {
            if tracing.backend == TracingBackend::KeelHub {
                schema::hub_origin(primary, &host.connection, port)
            } else {
                format!("http://{address}:{port}")
            }
        })
    };
    let root = rendered.join(primary);
    let experiment_id = tracing.experiment_id.as_deref().unwrap_or("1");
    let engine = tracing.backend.as_str();
    let mode = if tracing.bind_mode == TracingBindMode::Loopback {
        "loopback"
    } else {
        "tailnet-only"
    };
    let mut env = BTreeMap::from([
        ("KEEL_TRACING_ENGINE", engine.to_owned()),
        ("KEEL_TRACING_PORT", port.to_string()),
        ("KEEL_TRACING_BIND_MODE", mode.to_owned()),
        ("KEEL_TRACING_BIND_ADDRESS", "127.0.0.1".into()),
        ("KEEL_TRACING_ENDPOINT", endpoint.clone()),
    ]);
    if let Some(gb) = tracing.retention_max_gb {
        env.insert("KEEL_TRACING_RETENTION_MAX_GB", gb.to_string());
    }
    let mut args = vec![
        "/bin/sh".into(),
        "-c".into(),
        r#"PATH="$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"; export PATH; exec "$@""#.into(),
        "keel-tracing-server".into(),
    ];
    match tracing.backend {
        TracingBackend::Mlflow => {
            let endpoint_host = endpoint
                .split_once("://")
                .map_or(address, |(_, authority)| authority);
            let ui_host = tracing
                .ui_url
                .as_deref()
                .and_then(|url| url.split_once("://"))
                .map(|(_, authority)| authority);
            let mut allowed_hosts = format!("localhost:*,127.0.0.1:*,{endpoint_host}");
            if let Some(ui_host) = ui_host {
                allowed_hosts.push(',');
                allowed_hosts.push_str(ui_host);
            }
            args.extend([
                "mlflow".into(),
                "server".into(),
                "--host".into(),
                "127.0.0.1".into(),
                "--port".into(),
                port.to_string(),
                "--backend-store-uri".into(),
                "sqlite:///mlflow.db".into(),
                "--allowed-hosts".into(),
                allowed_hosts,
            ]);
        }
        TracingBackend::KeelHub => {
            // The unit runs on the destination. Give it a receiver-only, local
            // manifest instead of copying the operator's fleet or SSH bindings.
            let config = serde_json::json!({
                "schema_version":"2", "rung":3,
                "hosts":{primary:{"profile":host.profile,"connection":{"kind":"local"}}},
                "topology":{"tracing":{"primary_host":primary,"engine":engine,"port":port,"bind_mode":mode}}
            });
            let yaml = serde_yaml_ng::to_string(&config)?;
            schema::parse(&yaml)?;
            files.insert(root.join("tracing-hub.yaml"), yaml);
            args.extend(
                [
                    "keel",
                    "tracing",
                    "hub",
                    "--config",
                    "tracing-hub.yaml",
                    "--apply",
                ]
                .map(String::from),
            );
        }
        TracingBackend::Local | TracingBackend::Langfuse | TracingBackend::Phoenix => {
            // External add-ons have their own service lifecycle.
            args.clear();
        }
        TracingBackend::Otlp => {
            files.insert(root.join("tracing-collector.yaml"), format!(
                "receivers:\n  otlp:\n    protocols:\n      http:\n        endpoint: 127.0.0.1:{port}\nexporters:\n  debug: {{}}\nservice:\n  pipelines:\n    traces:\n      receivers: [otlp]\n      exporters: [debug]\n"
            ));
            args.extend(["otelcol".into(), "--config=tracing-collector.yaml".into()]);
        }
    }
    files.insert(
        root.join("tracing-server.env"),
        env.iter()
            .map(|(key, value)| format!("{key}={value}\n"))
            .collect(),
    );
    if !args.is_empty() {
        render_tracing_unit(files, &root, host.profile, tracing, &args, &env)?;
    }
    if tracing.backend == TracingBackend::KeelHub {
        files.insert(
            root.join("tailscale-serve.sh"),
            format!("tailscale serve --bg --https={port} http://127.0.0.1:{port}\n"),
        );
    } else if tracing.backend == TracingBackend::Mlflow
        && tracing.bind_mode == TracingBindMode::TailnetOnly
    {
        let ingest_port = tracing.redactor_port.unwrap_or(port);
        files.insert(root.join("tailscale-serve.sh"), format!("tailscale serve --yes --service=svc:mlflow-ingest --https=443 http://127.0.0.1:{ingest_port}\ntailscale serve --yes --service=svc:mlflow-ui --https=443 http://127.0.0.1:{port}\n"));
        files.insert(root.join("tailnet-acl-snippet.hujson"), "// Merge these generic roles into your tailnet policy.\n{\n  \"autoApprovers\": {\"services\": {\"svc:mlflow-ingest\": [\"tag:tracing-server\"], \"svc:mlflow-ui\": [\"tag:tracing-server\"]}},\n  \"grants\": [\n    {\"src\": [\"tag:trace-exporter\"], \"dst\": [\"svc:mlflow-ingest\"], \"ip\": [\"tcp:443\"]},\n    {\"src\": [\"tag:trace-viewer\"], \"dst\": [\"svc:mlflow-ui\"], \"ip\": [\"tcp:443\"]}\n  ]\n}\n".into());
    }
    if let Some(redactor_port) = tracing.redactor_port {
        render_redactor(
            files,
            &root,
            host.profile,
            redactor_port,
            &format!("http://127.0.0.1:{port}"),
            experiment_id,
        );
    }
    for source in &tracing.export_from {
        let target = if let Some(redactor_port) = tracing.redactor_port {
            format!("http://127.0.0.1:{redactor_port}")
        } else {
            tracing
                .ingest_url
                .clone()
                .unwrap_or_else(|| endpoint.clone())
        };
        let upstream = tracing.ingest_url.as_deref().unwrap_or(&endpoint);
        let protocol = tracing.backend.protocol();
        let trace_url = format!("{target}{}", tracing.backend.ingest_path());
        let mlflow = tracing.backend == TracingBackend::Mlflow;
        let headers = if mlflow {
            format!("OTEL_EXPORTER_OTLP_TRACES_HEADERS=x-mlflow-experiment-id={experiment_id}\n")
        } else {
            String::new()
        };
        let source_root = rendered.join(source);
        files.insert(
            source_root.join("tracing-exporter.env"),
            format!(
                "OTEL_EXPORTER_OTLP_ENDPOINT={target}\nOTEL_EXPORTER_OTLP_PROTOCOL={protocol}\nOTEL_EXPORTER_OTLP_TRACES_ENDPOINT={trace_url}\nOTEL_EXPORTER_OTLP_TRACES_PROTOCOL={protocol}\n{headers}OTEL_EXPORTER_OTLP_TIMEOUT={}\nKEEL_OTEL_CONNECT_TIMEOUT_MS={}\nKEEL_OTEL_SPOOL_DIR=${{HOME}}/.keel/spool/traces\nKEEL_OTEL_SPOOL_MAX_MB={}\nKEEL_OTEL_ON_UNREACHABLE=spool-then-drop\n",
                tracing.export_timeout_ms, tracing.export_timeout_ms, tracing.spool_max_mb
            ),
        );
        let claude = if mlflow {
            serde_json::json!({"env": {"MLFLOW_CLAUDE_TRACING_ENABLED": "true", "MLFLOW_TRACKING_URI": target, "MLFLOW_EXPERIMENT_ID": experiment_id}, "_note": "Omit MLFLOW_EXPERIMENT_NAME against an OTLP-only redacting ingress."})
        } else {
            serde_json::json!({"env":{"OTEL_EXPORTER_OTLP_TRACES_ENDPOINT": trace_url,"OTEL_EXPORTER_OTLP_TRACES_PROTOCOL":protocol}})
        };
        files.insert(
            source_root.join("claude-settings-patch.json"),
            format!("{}\n", serde_json::to_string_pretty(&claude)?),
        );
        // Codex's binary-only exporter cannot send to the JSON Hub.
        if tracing.backend != TracingBackend::KeelHub {
            let headers = if mlflow {
                format!("headers = {{ \"x-mlflow-experiment-id\" = \"{experiment_id}\" }}\n")
            } else {
                String::new()
            };
            files.insert(source_root.join("codex-otel-snippet.toml"), format!("[otel]\nexporter = \"none\"\nmetrics_exporter = \"none\"\nlog_user_prompt = false\n\n[otel.trace_exporter.otlp-http]\nendpoint = \"{trace_url}\"\nprotocol = \"binary\"\n{headers}"));
        }
        if let Some(redactor_port) = tracing.redactor_port {
            let source_host = &fleet.hosts[source];
            render_redactor(
                files,
                &source_root,
                source_host.profile,
                redactor_port,
                upstream,
                experiment_id,
            );
        }
    }
    Ok(())
}

fn render_tracing_unit(
    files: &mut BTreeMap<PathBuf, String>,
    root: &Path,
    profile: Profile,
    tracing: &Tracing,
    args: &[String],
    env: &BTreeMap<&str, String>,
) -> Result<()> {
    let service_root = tracing
        .remote_state_dir
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if profile == Profile::LinuxWorker {
                PathBuf::from("/var/lib/keel-tracing")
            } else {
                root.to_path_buf()
            }
        });
    let directory = service_root
        .to_str()
        .filter(|path| !path.chars().any(char::is_control))
        .ok_or_else(|| anyhow::anyhow!("tracing state directory must be printable UTF-8"))?;
    if profile == Profile::LinuxWorker {
        // Unit directives support specifiers, and ExecStart also expands dollar signs.
        let systemd = |value: &str| {
            format!(
                "\"{}\"",
                value
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('%', "%%")
            )
        };
        let argv = args
            .iter()
            .map(|arg| systemd(&arg.replace('$', "$$")))
            .collect::<Vec<_>>()
            .join(" ");
        // systemd's WorkingDirectory and EnvironmentFile take paths, not shell words.
        let directory = directory.replace('%', "%%");
        ensure!(
            directory.trim_end() == directory && !directory.ends_with('\\'),
            "tracing state directory has an unsupported systemd path ending"
        );
        files.insert(root.join("keel-tracing-server.service"), format!(
            "[Unit]\nDescription=Keel tracing server\n\n[Service]\nWorkingDirectory={directory}\nEnvironmentFile={directory}/tracing-server.env\nExecStart={argv}\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n"
        ));
    } else {
        let xml = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let argv: String = args
            .iter()
            .map(|arg| format!("<string>{}</string>\n", xml(arg)))
            .collect();
        let environment: String = env
            .iter()
            .map(|(key, value)| format!("<key>{key}</key><string>{}</string>\n", xml(value)))
            .collect();
        files.insert(root.join("io.keel.tracing-server.plist"), format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>io.keel.tracing-server</string>\n<key>ProgramArguments</key><array>\n{argv}</array>\n<key>EnvironmentVariables</key><dict>\n{environment}</dict>\n<key>WorkingDirectory</key><string>{}</string>\n<key>RunAtLoad</key><true/>\n<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n</dict></plist>\n", xml(directory)
        ));
    }
    Ok(())
}

fn render_redactor(
    files: &mut BTreeMap<PathBuf, String>,
    root: &Path,
    profile: Profile,
    port: u16,
    upstream: &str,
    experiment_id: &str,
) {
    let args = format!(
        "keel-tracing-redactor --listen 127.0.0.1:{port} --upstream {upstream} --experiment-id {experiment_id}"
    );
    if profile == Profile::LinuxWorker {
        files.insert(root.join("keel-tracing-redactor.service"), format!("[Unit]\nDescription=Keel tracing redactor\n\n[Service]\nExecStart={args}\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n"));
    } else {
        files.insert(root.join("io.keel.tracing-redactor.plist"), format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>Label</key><string>io.keel.tracing-redactor</string><key>ProgramArguments</key><array>{}</array><key>RunAtLoad</key><true/></dict></plist>\n", args.split_whitespace().map(|arg| format!("<string>{arg}</string>")).collect::<String>()));
    }
}

fn plan(fleet: &Fleet, state_dir: &Path) -> Result<ReconcilePlan> {
    let mut actions = Vec::new();
    for (path, content) in desired_files(fleet, state_dir)? {
        let operation = match managed_fs::regular_file(&path)? {
            None => Operation::Create,
            Some(metadata) if metadata.len() != content.len() as u64 => Operation::Update,
            Some(_) => {
                let actual = managed_fs::read_prefix(&path, content.len() + 1)?;
                if actual == content.as_bytes() {
                    Operation::Noop
                } else {
                    Operation::Update
                }
            }
        };
        actions.push(Action {
            path,
            operation,
            content,
        });
    }
    Ok(ReconcilePlan {
        config_digest: fleet.config_digest.clone(),
        actions,
        quiet_point: quiet_point(),
    })
}

fn apply(plan: ReconcilePlan, receipt_path: &Path) -> Result<ApplyReceipt> {
    let mut receipt = ApplyReceipt {
        config_digest: plan.config_digest,
        ..ApplyReceipt::default()
    };
    for action in plan.actions {
        match action.operation {
            Operation::Noop => {
                receipt.noop += 1;
                continue;
            }
            Operation::Create => receipt.created += 1,
            Operation::Update => receipt.updated += 1,
        }
        if let Some(backup) =
            managed_fs::write_with_backup(&action.path, action.content.as_bytes(), BACKUP_LIMIT)?
        {
            receipt.backups.push(backup);
        }
        receipt.paths_touched.push(action.path);
    }
    let mut bytes = Vec::new();
    crate::json(&mut bytes, &receipt)?;
    managed_fs::write_with_backup(receipt_path, &bytes, BACKUP_LIMIT)?;
    Ok(receipt)
}

pub fn run(
    config: &Path,
    state_dir: &Path,
    dry_run: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    let config = managed_fs::absolute(config)?;
    let state_dir = managed_fs::absolute(state_dir)?;
    managed_fs::regular_file(&config)?;
    let fleet = schema::load(&config)?;
    let preview = plan(&fleet, &state_dir)?;
    if dry_run {
        if json {
            return crate::json(out, &preview);
        }
        for action in preview.actions {
            writeln!(
                out,
                "{:<6} {}",
                match action.operation {
                    Operation::Create => "create",
                    Operation::Update => "update",
                    Operation::Noop => "noop",
                },
                crate::terminal(&action.path.display().to_string())
            )?;
        }
        writeln!(
            out,
            "Quiet point: {}",
            if preview.quiet_point.quiet {
                "quiet"
            } else {
                "active agent processes present"
            }
        )?;
        return Ok(());
    }

    let receipt_path = state_dir.join(RECEIPT);
    ensure!(
        receipt_path != config && preview.actions.iter().all(|action| action.path != config),
        "state output would overwrite the fleet config"
    );
    managed_fs::regular_file(&receipt_path)?;
    let _lock = managed_fs::lock_directory(&state_dir, true)?;
    // Read the current manifest and state after an earlier apply completes.
    managed_fs::regular_file(&config)?;
    managed_fs::regular_file(&receipt_path)?;
    let current = plan(&schema::load(&config)?, &state_dir)?;
    ensure!(
        current.actions.iter().all(|action| action.path != config),
        "state output would overwrite the fleet config"
    );
    for path in current
        .actions
        .iter()
        .map(|action| action.path.as_path())
        .chain([receipt_path.as_path()])
    {
        let backup = managed_fs::backup_path(path)?;
        ensure!(
            backup != config,
            "state backup would overwrite the fleet config"
        );
        managed_fs::regular_file(&backup)?;
    }
    let receipt = apply(current, &receipt_path)?;
    if json {
        crate::json(out, &receipt)
    } else {
        writeln!(
            out,
            "Created {}, updated {}, noop {}. Receipt written to {}",
            receipt.created,
            receipt.updated,
            receipt.noop,
            crate::terminal(&receipt_path.display().to_string())
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_point_recognizes_harnesses_and_the_control_plane() {
        for name in harnesses::process_names().chain([CONTROL_PLANE_PROCESS]) {
            let expected = Some(format!("42 {name}"));
            assert_eq!(busy_process(&format!("   42 {name}")), expected);
            assert_eq!(busy_process(&format!("42 /usr/local/bin/{name}")), expected);
        }
        for row in ["", "42", "42 sh", "42 claude-helper", "42 coordinator"] {
            assert_eq!(busy_process(row), None, "{row}");
        }
        assert!(harnesses::for_process(CONTROL_PLANE_PROCESS).is_none());
    }
}
