use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::{Value, json};

use crate::input::{open_regular, read_bounded};
use crate::process::Target;
use crate::schema::{self, Connection, Fleet, Tracing};
use crate::traces::verify_canary;
use keel::canary::Attempt;
use keel::otlp::{canary_payload, field, fixed64_field, otlp_kv, otlp_span_kv, varint_field};
use keel::trace_backends;

const PROBE_SECONDS: u64 = 8;
const CONFIG_LIMIT: usize = 1024 * 1024;

#[derive(Subcommand)]
pub enum Command {
    /// List trace stores and local prerequisites without installing anything.
    Backends {
        #[arg(long)]
        json: bool,
    },
    /// Preview tracing setup. Apply writes only the specified fleet manifest.
    Bootstrap(BootstrapOptions),
    /// Receive OTLP JSON on loopback behind a tailnet proxy. Preview unless --apply.
    Hub {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        apply: bool,
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Inspect declared tracing, local harness configuration and the primary host.
    Status(Options),
    /// Preview or send one synthetic OTLP trace batch.
    Canary(CanaryOptions),
    /// Check or initialize MLflow reader authentication.
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Emit redacted OTLP spans from harness lifecycle hooks.
    Hook {
        #[command(subcommand)]
        command: HookCommand,
    },
}

#[derive(Args)]
pub struct BootstrapOptions {
    #[arg(long)]
    backend: String,
    #[arg(long)]
    host: Option<String>,
    #[arg(long)]
    config: Option<PathBuf>,
    /// HTTP(S) origin for a built-in or custom OTLP service.
    #[arg(long)]
    endpoint: Option<String>,
    #[arg(long, value_delimiter = ',')]
    export_from: Vec<String>,
    #[arg(long)]
    dry_run: bool,
    #[arg(long, conflicts_with = "dry_run", requires = "config")]
    apply: bool,
    #[arg(long)]
    json: bool,
}

fn bootstrap(options: BootstrapOptions, out: &mut impl Write) -> Result<ExitCode> {
    let config = match options.config {
        Some(path) => Some(path),
        None => crate::discover_config()?,
    };
    let mut plan = trace_backends::bootstrap_plan_with(
        &options.backend,
        options.host.as_deref(),
        config.as_deref(),
        options.endpoint.as_deref(),
        &options.export_from,
    )?;
    if options.apply {
        plan.apply()?;
    }
    if options.json || options.apply {
        crate::json(out, &plan)?;
    } else {
        writeln!(
            out,
            "Dry run for {} on {}. No commands executed.",
            plan.backend_id, plan.primary_host
        )?;
        writeln!(out, "{}", plan.recipe.description)?;
        for check in &plan.recipe.prerequisite_checks {
            writeln!(out, "Check on the primary host: {check}")?;
        }
        if !plan.recipe.prerequisites_met {
            writeln!(
                out,
                "Missing on this machine: {}",
                plan.recipe.missing_prerequisites.join(", ")
            )?;
        }
        for step in &plan.recipe.install_steps {
            writeln!(out, "  {step}")?;
        }
        writeln!(
            out,
            "\nTracing preview (config SHA-256 {})\n{}",
            plan.config_sha256, plan.tracing_yaml
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Subcommand)]
pub enum HookCommand {
    /// Emit one OTLP span from an Antigravity PostToolUse or Stop hook payload on stdin.
    Antigravity(AntigravityHookOptions),
}

#[derive(Args)]
pub struct AntigravityHookOptions {
    /// Loopback OTLP redactor base URL (e.g. http://127.0.0.1:5052).
    #[arg(long, default_value = "http://127.0.0.1:5052")]
    pub endpoint: String,
    /// Send generic OTLP without an MLflow experiment header.
    #[arg(long, conflicts_with = "experiment_id")]
    pub otlp: bool,
    /// Target MLflow experiment id header.
    #[arg(long, default_value = "1")]
    pub experiment_id: String,
    /// Print the encoded span summary without sending over loopback.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Subcommand)]
pub enum AuthCommand {
    /// Probe the configured MLflow reader.
    Status(AuthStatusOptions),
    /// Preview or initialize MLflow reader credentials.
    Init(AuthInitOptions),
}

#[derive(Args)]
pub struct AuthStatusOptions {
    #[arg(long)]
    pub config: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct AuthInitOptions {
    #[arg(long)]
    pub config: PathBuf,
    #[arg(long)]
    pub username: Option<String>,
    #[arg(long)]
    pub provision: bool,
    #[arg(long)]
    pub admin_user: Option<String>,
    #[arg(long, conflicts_with = "admin_password_stdin")]
    pub password_stdin: bool,
    #[arg(long, conflicts_with = "password_stdin")]
    pub admin_password_stdin: bool,
    #[arg(long, conflicts_with = "dry_run")]
    pub apply: bool,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    pub(crate) config: PathBuf,
    #[arg(long)]
    pub(crate) json: bool,
    #[arg(long, default_value = ".keel")]
    pub(crate) state_dir: PathBuf,
}

#[derive(Args)]
pub struct CanaryOptions {
    #[command(flatten)]
    options: Options,
    #[arg(long, conflicts_with = "dry_run")]
    apply: bool,
    #[arg(long)]
    dry_run: bool,
}

impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::Backends { json } | Self::Hub { json, .. } => *json,
            Self::Bootstrap(options) => options.json || options.apply,
            Self::Status(options) => options.json,
            Self::Canary(options) => options.options.json,
            Self::Auth { command } => match command {
                AuthCommand::Status(options) => options.json,
                AuthCommand::Init(options) => options.json,
            },
            Self::Hook { .. } => true,
        }
    }
}

// One request per connection, no queue of allocated bodies. A stalled sender
// gets at most one normal export timeout per blocking read or write.
const HUB_TIMEOUT: Duration = Duration::from_millis(schema::default_export_timeout() as u64);
const HUB_HEADER_BYTES: u64 = 8192;

fn receive_json(stream: &mut TcpStream) -> Result<Option<Value>> {
    let mut reader = BufReader::new(stream);
    let mut headers = (&mut reader).take(HUB_HEADER_BYTES);
    let mut line = String::new();
    headers.read_line(&mut line)?;
    let health = line == "GET /health HTTP/1.1\r\n";
    ensure!(
        health || line == "POST /v1/traces HTTP/1.1\r\n",
        "expected OTLP POST or health check"
    );
    let mut length = None;
    let mut json = false;
    loop {
        line.clear();
        ensure!(headers.read_line(&mut line)? > 0, "incomplete headers");
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').context("invalid header")?;
        match name.to_ascii_lowercase().as_str() {
            "content-length" => {
                ensure!(length.is_none(), "ambiguous request length");
                length = Some(value.trim().parse::<usize>()?);
            }
            "content-type" => {
                json = value
                    .trim()
                    .split(';')
                    .next()
                    .is_some_and(|s| s.eq_ignore_ascii_case("application/json"))
            }
            "transfer-encoding" | "content-encoding" => {
                anyhow::bail!("send uncompressed OTLP JSON")
            }
            _ => {}
        }
    }
    if health {
        ensure!(length.unwrap_or(0) == 0, "unexpected health check body");
        return Ok(None);
    }
    let length = length.context("missing content length")?;
    ensure!(
        json && (1..=crate::input::MESSAGE_BYTES).contains(&length),
        "invalid body"
    );
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

fn hub(config: &Path, apply: bool, out: &mut impl Write) -> Result<ExitCode> {
    let fleet = schema::load(config)?;
    let tracing = fleet.topology.tracing.context("missing topology.tracing")?;
    ensure!(
        tracing.backend == schema::TracingBackend::KeelHub
            && tracing.bind_mode == schema::TracingBindMode::TailnetOnly,
        "hub requires tailnet-only keel-hub tracing"
    );
    ensure!(
        !apply
            || matches!(
                fleet.hosts[&tracing.primary_host].connection,
                Connection::Local {}
            ),
        "run the Hub on its primary with a local connection"
    );
    let address = SocketAddr::from(([127, 0, 0, 1], tracing.port));
    let listener = apply.then(|| TcpListener::bind(address)).transpose()?;
    writeln!(
        out,
        "{}",
        json!({"applied":apply,"bind":address.to_string(),"protocol":"http/json","path":"/v1/traces","primary_host":tracing.primary_host})
    )?;
    out.flush()?;
    if let Some(listener) = listener {
        for stream in listener.incoming() {
            let mut stream = stream?;
            stream.set_read_timeout(Some(HUB_TIMEOUT))?;
            stream.set_write_timeout(Some(HUB_TIMEOUT))?;
            let (status, body) = match receive_json(&mut stream) {
                Err(_) => ("400 Bad Request", "{}"),
                Ok(None) => ("200 OK", r#"{"service":"keel-hub","status":"ok"}"#),
                Ok(Some(raw)) if crate::traces::store_hub_batch(&raw).is_ok() => ("200 OK", "{}"),
                Ok(Some(_)) => ("503 Service Unavailable", "{}"),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn declared(path: &Path) -> Result<(Fleet, String)> {
    let fleet = schema::load(path)?;
    let tracing = fleet
        .topology
        .tracing
        .as_ref()
        .context("fleet has no topology.tracing")?;
    let endpoint = match &fleet.hosts[&tracing.primary_host].connection {
        Connection::Local {} => format!("http://127.0.0.1:{}", tracing.port),
        Connection::Ssh { identity } => {
            let host = identity
                .rsplit('@')
                .next()
                .context("invalid SSH identity")?;
            fleet.hosts[&tracing.primary_host]
                .tracing_endpoint
                .clone()
                .unwrap_or_else(|| format!("http://{host}:{}", tracing.port))
        }
    };
    Ok((fleet, endpoint))
}

fn target_url(tracing: &Tracing, endpoint: &str) -> String {
    if let Some(port) = tracing.redactor_port {
        format!("http://127.0.0.1:{port}")
    } else {
        tracing.ingest_url.as_deref().unwrap_or(endpoint).to_owned()
    }
}

fn read_config(path: &Path) -> Result<Option<String>> {
    let file = match open_regular(path, OpenOptions::new().read(true), false) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let bytes = read_bounded(file, CONFIG_LIMIT)?;
    ensure!(
        bytes.len() <= CONFIG_LIMIT,
        "harness config exceeds one MiB"
    );
    Ok(Some(String::from_utf8(bytes)?))
}

fn harness_alignment(tracing: &Tracing, target: &str) -> Result<(Value, Vec<String>)> {
    let home = std::env::var_os("KEEL_TEST_HOME")
        .or_else(|| std::env::var_os("HOME"))
        .context("HOME is required for harness inspection")?;
    let home = PathBuf::from(home);
    let id = tracing.experiment_id.as_deref().unwrap_or("1");
    let mut warnings = Vec::new();
    let claude = match read_config(&home.join(".claude/settings.json"))? {
        Some(source) => {
            let doc: Value =
                serde_json::from_str(&source).context("invalid Claude settings JSON")?;
            let env = &doc["env"];
            let aligned = env["MLFLOW_TRACKING_URI"] == target && env["MLFLOW_EXPERIMENT_ID"] == id;
            if !aligned {
                warnings.push("Claude tracing settings differ from the manifest".into());
            }
            if env.get("MLFLOW_EXPERIMENT_NAME").is_some() && tracing.redactor_port.is_some() {
                warnings.push(
                    "Claude MLFLOW_EXPERIMENT_NAME is set against OTLP-only redacting ingress"
                        .into(),
                );
            }
            json!({"present": true, "aligned": aligned, "tracking_uri": env["MLFLOW_TRACKING_URI"], "experiment_id": env["MLFLOW_EXPERIMENT_ID"]})
        }
        None => {
            warnings.push("Claude settings.json is absent".into());
            json!({"present": false, "aligned": false})
        }
    };
    let codex = match read_config(&home.join(".codex/config.toml"))? {
        Some(source) => {
            let doc: toml::Value = toml::from_str(&source).context("invalid Codex config TOML")?;
            let otlp = doc
                .get("otel")
                .and_then(|v| v.get("trace_exporter"))
                .and_then(|v| v.get("otlp-http"));
            let aligned = otlp
                .and_then(|v| v.get("endpoint"))
                .and_then(toml::Value::as_str)
                == Some(format!("{target}/v1/traces").as_str())
                && otlp
                    .and_then(|v| v.get("headers"))
                    .and_then(|v| v.get("x-mlflow-experiment-id"))
                    .and_then(toml::Value::as_str)
                    == Some(id);
            if !aligned {
                warnings.push("Codex OTLP settings differ from the manifest".into());
            }
            json!({"present": true, "aligned": aligned})
        }
        None => {
            warnings.push("Codex config.toml is absent".into());
            json!({"present": false, "aligned": false})
        }
    };
    let agy_raw = match read_config(&home.join(".gemini/config/hooks.json"))? {
        Some(source) => Some(source),
        None => read_config(&home.join(".agents/hooks.json"))?,
    };
    let antigravity = match agy_raw {
        Some(source) => {
            let doc: Value =
                serde_json::from_str(&source).context("invalid Antigravity hooks JSON")?;
            let (found, hook_endpoint, hook_exp) = inspect_antigravity_hooks(&doc);
            let aligned = found
                && hook_endpoint.as_deref() == Some(target)
                && hook_exp.as_deref() == Some(id);
            if !aligned {
                warnings.push("Antigravity tracing hook differs from the manifest".into());
            }
            json!({
                "present": true,
                "aligned": aligned,
                "tracking_uri": hook_endpoint,
                "experiment_id": hook_exp,
            })
        }
        None => json!({"present": false, "aligned": false}),
    };
    Ok((
        json!({"claude": claude, "codex": codex, "antigravity": antigravity}),
        warnings,
    ))
}

fn inspect_antigravity_hooks(doc: &Value) -> (bool, Option<String>, Option<String>) {
    let Some(map) = doc.as_object() else {
        return (false, None, None);
    };
    for hook in map.values() {
        if hook.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let mut commands: Vec<&str> = Vec::new();
        for event in ["Stop", "PostToolUse", "PostInvocation"] {
            let Some(entries) = hook.get(event).and_then(Value::as_array) else {
                continue;
            };
            for entry in entries {
                if let Some(cmd) = entry.get("command").and_then(Value::as_str) {
                    commands.push(cmd);
                }
                if let Some(nested) = entry.get("hooks").and_then(Value::as_array) {
                    for item in nested {
                        if let Some(cmd) = item.get("command").and_then(Value::as_str) {
                            commands.push(cmd);
                        }
                    }
                }
            }
        }
        for cmd in commands {
            if cmd.contains("tracing hook antigravity") {
                let endpoint = extract_flag(cmd, "--endpoint")
                    .unwrap_or_else(|| "http://127.0.0.1:5052".to_owned());
                let exp = extract_flag(cmd, "--experiment-id").unwrap_or_else(|| "1".to_owned());
                return (true, Some(endpoint), Some(exp));
            }
        }
    }
    (false, None, None)
}

fn extract_flag(command: &str, flag: &str) -> Option<String> {
    let mut tokens = command.split_whitespace();
    while let Some(tok) = tokens.next() {
        if tok == flag {
            return tokens
                .next()
                .map(|val| val.trim_matches(['"', '\'']).to_owned());
        }
        if let Some(rest) = tok.strip_prefix(&format!("{flag}=")) {
            return Some(rest.trim_matches(['"', '\'']).to_owned());
        }
    }
    None
}

fn probe_command(target: Target<'_>, script: &str, args: &[&str]) -> Result<String> {
    let bytes = target.shell(script, args, PROBE_SECONDS)?;
    ensure!(bytes.len() <= 64 * 1024, "tracing probe output too large");
    Ok(String::from_utf8(bytes)?)
}

fn http_probe(target: Target<'_>, url: &str, host: Option<&str>) -> Value {
    let mut args = vec!["curl", "-sS", "--max-time", "5", "-w", "\n%{http_code}"];
    if let Some(host) = host {
        args.extend(["-H", host]);
    }
    args.push(url);
    match probe_command(target, "exec \"$@\"", &args) {
        Ok(output) => {
            let (body, code) = output.rsplit_once('\n').unwrap_or(("", "000"));
            let parsed = serde_json::from_str::<Value>(body).unwrap_or(Value::Null);
            collector_fields(&parsed, code.parse::<u16>().unwrap_or(0))
        }
        Err(error) => json!({"error": error.to_string()}),
    }
}

fn collector_fields(parsed: &Value, http_status: u16) -> Value {
    let batches = |key| {
        parsed
            .get("loss")
            .and_then(|loss| loss.get(key))
            .or_else(|| parsed.get(key))
    };
    json!({"http_status": http_status, "status": parsed.get("status"), "accepted_batches": batches("accepted_batches"), "delivered_batches": batches("delivered_batches"), "dropped_batches": batches("dropped_batches")})
}

fn collector(target: Target<'_>, port: u16) -> Value {
    json!({
        "ready": http_probe(target, &format!("http://127.0.0.1:{port}/ready"), None),
        "health": http_probe(target, &format!("http://127.0.0.1:{port}/health"), None),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct TracingHealth {
    pub primary_host: String,
    pub collector_ready_status: u16,
    pub collector_health_status: u16,
    pub store_health_status: u16,
    pub healthy: bool,
    pub issues: Vec<String>,
}

pub(crate) fn classify_health(
    primary_host: &str,
    collector_ready: u16,
    collector_health: u16,
    store_health: u16,
) -> TracingHealth {
    let mut issues = Vec::new();
    for (label, code) in [
        ("collector /ready", collector_ready),
        ("collector /health", collector_health),
        ("trace-store /health", store_health),
    ] {
        if code != 200 {
            let reason = if code == 0 {
                format!("{label} is unreachable")
            } else {
                format!("{label} returned HTTP {code}")
            };
            issues.push(reason);
        }
    }
    TracingHealth {
        primary_host: primary_host.to_owned(),
        collector_ready_status: collector_ready,
        collector_health_status: collector_health,
        store_health_status: store_health,
        healthy: issues.is_empty(),
        issues,
    }
}

pub(crate) fn parse_health_probe(primary_host: &str, output: &str) -> Option<TracingHealth> {
    let mut collector_ready = None;
    let mut collector_health = None;
    let mut store_health = None;
    for line in output.lines() {
        let Some((key, value)) = line.split_once('\t') else {
            continue;
        };
        let Ok(code) = value.trim().parse::<u16>() else {
            continue;
        };
        match key {
            "collector_ready" => collector_ready = Some(code),
            "collector_health" => collector_health = Some(code),
            "store_health" => store_health = Some(code),
            _ => {}
        }
    }
    Some(classify_health(
        primary_host,
        collector_ready?,
        collector_health?,
        store_health?,
    ))
}

const HEALTH_PROBE: &str = r#"
set -eu
command -v curl >/dev/null 2>&1 || exit 0
collector_port=$1
store_port=$2
ui_host=${3:-}
probe() {
  code=$(curl -sS --max-time 3 -o /dev/null -w '%{http_code}' "$2" 2>/dev/null) || code=000
  case "$code" in
    [0-9][0-9][0-9]) ;;
    *) code=000 ;;
  esac
  printf '%s\t%s\n' "$1" "$code"
}
probe collector_ready "http://127.0.0.1:${collector_port}/ready"
probe collector_health "http://127.0.0.1:${collector_port}/health"
if [ -n "$ui_host" ]; then
  code=$(curl -sS --max-time 3 -o /dev/null -w '%{http_code}' -H "Host: ${ui_host}" "http://127.0.0.1:${store_port}/health" 2>/dev/null) || code=000
else
  code=$(curl -sS --max-time 3 -o /dev/null -w '%{http_code}' "http://127.0.0.1:${store_port}/health" 2>/dev/null) || code=000
fi
case "$code" in
  [0-9][0-9][0-9]) ;;
  *) code=000 ;;
esac
printf 'store_health\t%s\n' "$code"
"#;

pub(crate) fn probe_health(fleet: &Fleet) -> Option<TracingHealth> {
    let tracing = fleet.topology.tracing.as_ref()?;
    let host = fleet.hosts.get(&tracing.primary_host)?;
    let target = match &host.connection {
        Connection::Local {} => Target::local(),
        Connection::Ssh { identity } => Target::ssh(identity),
    };
    let collector_port = tracing.redactor_port.unwrap_or(tracing.port).to_string();
    let store_port = tracing.port.to_string();
    let ui_host = tracing
        .ui_url
        .as_deref()
        .and_then(|url| url.strip_prefix("https://"))
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default();
    let bytes = target
        .shell(
            HEALTH_PROBE,
            &[&collector_port, &store_port, ui_host],
            PROBE_SECONDS,
        )
        .ok()?;
    let output = std::str::from_utf8(&bytes).ok()?;
    parse_health_probe(&tracing.primary_host, output)
}

fn storage_diagnostics(state_dir: &Path, local: bool) -> Value {
    const GIB: u64 = 1024 * 1024 * 1024;
    const WARN: u64 = 50 * GIB;
    let state_dir = crate::managed_fs::absolute(state_dir).ok();
    let db_bytes = ["mlflow.db", "traces.db", "trace-store/mlflow.db"]
        .iter()
        .filter_map(|relative| {
            crate::managed_fs::regular_file(&state_dir.as_ref()?.join(relative))
                .ok()
                .flatten()
        })
        .map(|metadata| metadata.len())
        .max();
    let status = match db_bytes {
        Some(bytes) if bytes >= WARN => "oversized",
        Some(bytes) if bytes >= 25 * GIB => "watch",
        Some(_) => "healthy",
        None => "remote_or_unmeasured",
    };
    let note = match status {
        "oversized" => "Evaluate retention, compaction, and content-addressed deduplication.",
        "watch" => "Review retention and compaction before the store reaches 50 GiB.",
        "healthy" => "Local trace store is below the watch threshold.",
        _ if local => "No regular local trace store database was found.",
        _ => "Trace store is remote or no regular local database was found.",
    };
    json!({"status": status, "db_bytes": db_bytes, "warn_threshold_bytes": WARN, "note": note})
}

pub fn status(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let (fleet, endpoint) = declared(&options.config)?;
    let tracing = fleet.topology.tracing.as_ref().context("missing tracing")?;
    if tracing.backend != schema::TracingBackend::Mlflow {
        let listing = crate::traces::list_traces(Some(&fleet), 1, None);
        let status = listing["status"].as_str().unwrap_or("unavailable");
        let mut warnings = Vec::new();
        let mut http_status = None;
        if status != "ok" {
            warnings.push(format!(
                "{} trace reader: {status}",
                tracing.backend.as_str()
            ));
        }
        if tracing.backend == schema::TracingBackend::KeelHub {
            if matches!(
                fleet.hosts[&tracing.primary_host].connection,
                Connection::Local {}
            ) && crate::traces::hub_healthy(tracing.port)
            {
                http_status = Some(200);
            } else {
                warnings
                    .push("Keel Hub unavailable. Check the receiver on its primary host.".into());
            }
        }
        if options.json {
            // Preserve the collector object shape without claiming probes that
            // do not exist for reader-only backends.
            crate::json(
                out,
                &json!({"topology":tracing,"reader_status":status,"healthy":warnings.is_empty(),
                "collector":{"ready":{"http_status":http_status},"health":{"http_status":http_status}},
                "harnesses":{}, "setup_hint":listing["setup_hint"],"warnings":warnings}),
            )?;
        } else {
            writeln!(out, "{} trace reader: {status}", tracing.backend.as_str())?;
            for warning in warnings {
                writeln!(out, "{warning}")?;
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    let target_url = target_url(tracing, &endpoint);
    let (harnesses, mut warnings) = harness_alignment(tracing, &target_url)?;
    let host = &fleet.hosts[&tracing.primary_host];
    let storage = storage_diagnostics(
        &options.state_dir,
        matches!(host.connection, Connection::Local {}),
    );
    let target = match &host.connection {
        Connection::Local {} => Target::local(),
        Connection::Ssh { identity } => Target::ssh(identity),
    };
    let collector = collector(target, tracing.redactor_port.unwrap_or(tracing.port));
    for name in ["ready", "health"] {
        if collector[name]["http_status"] != 200 {
            warnings.push(format!("collector {name} is unavailable"));
        }
    }
    let ui_host = tracing
        .ui_url
        .as_deref()
        .and_then(|url| url.strip_prefix("https://"));
    let ui = ui_host.map(|host| {
        http_probe(
            target,
            &format!("http://127.0.0.1:{}/health", tracing.port),
            Some(&format!("Host: {host}")),
        )
    });
    if let Some(ref ui) = ui {
        if ui["http_status"] == 403 {
            warnings.push("MLflow rejected the declared UI Host header (403)".into());
        } else if ui["http_status"] != 200 {
            warnings.push("MLflow UI Host check was inconclusive".into());
        }
    }
    let serve = match probe_command(
        target,
        "exec \"$@\"",
        &["tailscale", "serve", "status", "--json"],
    ) {
        Ok(output) => {
            json!({"available": true, "ingest_advertised": output.contains("svc:mlflow-ingest"), "ui_advertised": output.contains("svc:mlflow-ui")})
        }
        Err(error) => json!({"available": false, "error": error.to_string()}),
    };
    if tracing.bind_mode == schema::TracingBindMode::TailnetOnly
        && (!serve["ingest_advertised"].as_bool().unwrap_or(false)
            || !serve["ui_advertised"].as_bool().unwrap_or(false))
    {
        warnings.push("Tailscale Serve services are not both advertised".into());
    }
    let attempt = latest_canary(&fleet);
    let proof = verify_canary(&fleet, attempt.as_ref());
    let report = json!({"canary":proof,"topology": {"primary_host": tracing.primary_host, "engine": tracing.backend, "port": tracing.port, "redactor_port": tracing.redactor_port, "experiment_id": tracing.experiment_id.as_deref().unwrap_or("1"), "ingest_url": tracing.ingest_url, "ui_url": tracing.ui_url, "export_from": tracing.export_from}, "harnesses": harnesses, "collector": collector, "ui_host_check": ui, "tailscale_serve": serve, "storage_diagnostics": storage, "healthy": warnings.is_empty(), "warnings": warnings});
    if options.json {
        crate::json(out, &report)?;
    } else {
        writeln!(
            out,
            "Tracing status: {}",
            if warnings.is_empty() {
                "healthy"
            } else {
                "warnings"
            }
        )?;
        writeln!(
            out,
            "Collector ready  {:>3}",
            collector["ready"]["http_status"]
        )?;
        writeln!(
            out,
            "Collector health {:>3}",
            collector["health"]["http_status"]
        )?;
        print_canary(out, &proof)?;
        writeln!(out, "Claude aligned   {}", harnesses["claude"]["aligned"])?;
        writeln!(out, "Codex aligned    {}", harnesses["codex"]["aligned"])?;
        writeln!(
            out,
            "Antigravity      {}",
            harnesses["antigravity"]["aligned"]
        )?;
        for warning in warnings {
            writeln!(out, "Warning: {}", crate::terminal(&warning))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn spoke(fleet: &Fleet) -> String {
    fleet
        .hosts
        .iter()
        .find(|(_, host)| matches!(host.connection, Connection::Local {}))
        .map(|(id, _)| id.to_string())
        .unwrap_or_else(|| {
            format!(
                "spoke-{}",
                &keel::dispatch::sha256(local_machine_name().as_bytes())[..12]
            )
        })
}

fn canary_path(fleet: &Fleet) -> Result<PathBuf> {
    let scope = serde_json::to_vec(&(spoke(fleet), &fleet.topology.tracing))?;
    Ok(crate::sessions::home()?
        .join(".keel")
        .join(format!("canary-{}.json", keel::dispatch::sha256(&scope))))
}

pub(crate) fn latest_canary(fleet: &Fleet) -> Option<Attempt> {
    let bytes = crate::managed_fs::read_prefix(&canary_path(fleet).ok()?, 4097).ok()?;
    let attempt: Attempt = serde_json::from_slice(&bytes).ok()?;
    (bytes.len() <= 4096
        && attempt.host == spoke(fleet)
        && attempt.valid_id()
        && attempt.sent_at_ms > 0)
        .then_some(attempt)
}

fn print_canary(out: &mut impl Write, proof: &Value) -> Result<()> {
    let note = proof["reason"]
        .as_str()
        .map(|reason| format!(" (delivery unconfirmed) {reason}"))
        .unwrap_or_default();
    writeln!(
        out,
        "Canary: {}{note}",
        proof["state"].as_str().context("missing canary state")?
    )?;
    Ok(())
}

fn send_loopback(port: u16, id: Option<&str>, body: &[u8]) -> Result<u16> {
    send_loopback_timeout(port, id, body, Duration::from_secs(5))
}

fn send_loopback_timeout(
    port: u16,
    id: Option<&str>,
    body: &[u8],
    timeout: Duration,
) -> Result<u16> {
    let header = id
        .map(|id| format!("x-mlflow-experiment-id: {id}\r\n"))
        .unwrap_or_default();
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "POST /v1/traces HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-protobuf\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    let mut response = [0u8; 4096];
    let count = stream.read(&mut response)?;
    let first = std::str::from_utf8(&response[..count])?
        .lines()
        .next()
        .context("empty HTTP response")?;
    Ok(first
        .split_whitespace()
        .nth(1)
        .context("invalid HTTP status")?
        .parse()?)
}

fn send_https(url: &str, id: Option<&str>, body: &[u8]) -> Result<u16> {
    let mut command = ProcessCommand::new("curl");
    if let Some(id) = id {
        command.args(["-H", &format!("x-mlflow-experiment-id: {id}")]);
    }
    let mut child = command
        .args([
            "-sS",
            "--max-time",
            "5",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "-H",
            "Content-Type: application/x-protobuf",
            "--data-binary",
            "@-",
            url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    child
        .stdin
        .take()
        .context("curl stdin unavailable")?
        .write_all(body)?;
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success() && output.stdout.len() <= 8,
        "HTTPS canary failed"
    );
    Ok(std::str::from_utf8(&output.stdout)?.parse()?)
}

fn canary(options: CanaryOptions, out: &mut impl Write) -> Result<ExitCode> {
    let (fleet, endpoint) = declared(&options.options.config)?;
    let tracing = fleet.topology.tracing.as_ref().context("missing tracing")?;
    ensure!(
        matches!(
            tracing.backend,
            schema::TracingBackend::Mlflow | schema::TracingBackend::Otlp
        ),
        "the binary canary requires an MLflow or OTLP collector"
    );
    let id = (tracing.backend == schema::TracingBackend::Mlflow)
        .then(|| tracing.experiment_id.as_deref().unwrap_or("1"));
    let base = target_url(tracing, &endpoint);
    let url = format!("{base}/v1/traces");
    let host = &fleet.hosts[&tracing.primary_host];
    let target = match &host.connection {
        Connection::Local {} => Target::local(),
        Connection::Ssh { identity } => Target::ssh(identity),
    };
    let port = tracing.redactor_port.unwrap_or(tracing.port);
    let before = options
        .apply
        .then(|| collector(target, port)["health"]["delivered_batches"].as_u64())
        .flatten();
    let mut attempt = Attempt::new(
        &spoke(&fleet),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis()
            .try_into()?,
        false,
    )?;
    let body = canary_payload(&attempt)?;
    let preview = json!({"trace_id":attempt.trace_id, "host":attempt.host,"target_url": url, "header": id.map(|id|format!("x-mlflow-experiment-id: {id}")), "payload_bytes": body.len(), "payload_hex": body.iter().map(|byte| format!("{byte:02x}")).collect::<String>(), "span_name": "keel.tracing.canary", "service_name": "keel-canary"});
    let mut report = if options.apply {
        let status = if let Some(port) = tracing.redactor_port {
            send_loopback(port, id, &body)
        } else if let Some(port) = base
            .strip_prefix("http://127.0.0.1:")
            .and_then(|value| value.parse::<u16>().ok())
        {
            send_loopback(port, id, &body)
        } else {
            ensure!(
                base.starts_with("https://"),
                "canary requires HTTPS or local loopback"
            );
            send_https(&url, id, &body)
        };
        let status = if id.is_some() {
            status.ok()
        } else {
            Some(status?)
        };
        attempt.accepted = status.is_some_and(|code| (200..300).contains(&code));
        if id.is_some() {
            crate::managed_fs::atomic_write(
                &canary_path(&fleet)?,
                &serde_json::to_vec(&attempt)?,
                None,
            )?;
        }
        let after = collector(target, port)["health"]["delivered_batches"].as_u64();
        json!({"applied": true, "preview": preview, "http_status": status, "delivered_batches_before": before, "delivered_batches_after": after, "delivered_batches_delta": before.zip(after).map(|(before, after)| after.saturating_sub(before))})
    } else {
        json!({"applied": false, "preview": preview})
    };
    if id.is_some() {
        report["canary"] = verify_canary(&fleet, options.apply.then_some(&attempt));
    }
    if options.options.json {
        crate::json(out, &report)?;
    } else {
        writeln!(out, "Canary target: {url}")?;
        writeln!(
            out,
            "Trace ID: {} (host {})",
            attempt.trace_id, attempt.host
        )?;
        if let Some(id) = id {
            print_canary(out, &report["canary"])?;
            writeln!(out, "Header: x-mlflow-experiment-id: {id}")?;
        }
        writeln!(
            out,
            "OTLP payload: {} bytes (one keel.tracing.canary span)",
            body.len()
        )?;
        if options.apply {
            writeln!(out, "HTTP status: {}", report["http_status"])?;
            writeln!(
                out,
                "Delivered batches delta: {}",
                report["delivered_batches_delta"]
            )?;
        }
    }
    if options.apply && !attempt.accepted {
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

pub fn run(command: Command, out: &mut impl Write) -> Result<ExitCode> {
    match command {
        Command::Backends { json } => {
            let recipes = trace_backends::catalog();
            if json {
                crate::json(out, &recipes)?;
            } else {
                for recipe in recipes {
                    writeln!(
                        out,
                        "{} ({}, port {})  {}",
                        recipe.id, recipe.tier, recipe.default_port, recipe.description
                    )?;
                    if !recipe.prerequisites_met {
                        writeln!(
                            out,
                            "  Missing on this machine: {}",
                            recipe.missing_prerequisites.join(", ")
                        )?;
                    }
                    writeln!(out, "  {}", recipe.bootstrap_command)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Bootstrap(options) => bootstrap(options, out),
        Command::Hub { config, apply, .. } => hub(&config, apply, out),
        Command::Status(options) => status(options, out),
        Command::Canary(options) => canary(options, out),
        Command::Auth { command } => match command {
            AuthCommand::Status(options) => crate::traces::auth_status(options, out),
            AuthCommand::Init(options) => crate::traces::auth_init(options, out),
        },
        Command::Hook { command } => match command {
            HookCommand::Antigravity(options) => antigravity_hook(options, out),
        },
    }
}

const HOOK_STDIN_LIMIT: usize = 256 * 1024;

fn fnv1a64(seed: u64, parts: &[&str]) -> u64 {
    let mut hash = seed;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    if hash == 0 { 1 } else { hash }
}

fn trace_id_bytes(conv: &str, turn: &str) -> [u8; 16] {
    let hi = fnv1a64(0xcbf29ce484222325, &[conv, turn, "hi"]);
    let lo = fnv1a64(0x84222325cbf29ce4, &[conv, turn, "lo"]);
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&hi.to_be_bytes());
    out[8..].copy_from_slice(&lo.to_be_bytes());
    out
}

fn span_id_bytes(parts: &[&str]) -> [u8; 8] {
    fnv1a64(0xcbf29ce484222325, parts).to_be_bytes()
}

fn sanitize_label(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn project_from_hook(doc: &Value) -> String {
    let path = doc["cwd"]
        .as_str()
        .or_else(|| doc["workspacePaths"].as_array()?.first()?.as_str())
        .unwrap_or("");
    let base = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("workspace");
    let clean = sanitize_label(base, 80);
    if clean.is_empty() {
        "workspace".to_owned()
    } else {
        clean
    }
}

fn local_machine_name() -> String {
    if let Ok(name) = std::env::var("HOSTNAME") {
        let clean = sanitize_label(&name, 64);
        if !clean.is_empty() {
            return clean;
        }
    }
    ProcessCommand::new("hostname")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| sanitize_label(&s, 64))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".to_owned())
}

fn loopback_port(endpoint: &str) -> Option<u16> {
    let trimmed = endpoint.trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| trimmed.strip_prefix("http://localhost:"))?;
    let port_str = rest.split('/').next()?;
    port_str.parse::<u16>().ok().filter(|p| *p != 0)
}

fn build_antigravity_otlp(doc: &Value, host: &str, now_ns: u64) -> (Vec<u8>, Value) {
    let conv = sanitize_label(doc["conversationId"].as_str().unwrap_or("unknown"), 128);
    let event = sanitize_label(doc["hookEventName"].as_str().unwrap_or("Stop"), 64);
    let model = sanitize_label(doc["modelName"].as_str().unwrap_or("antigravity"), 128);
    let project = project_from_hook(doc);
    let turn = sanitize_label(doc["lastUserInput"].as_str().unwrap_or(""), 256);
    let step_idx = doc["stepIdx"]
        .as_u64()
        .map(|n| n.to_string())
        .unwrap_or_default();
    let error_msg = doc["error"]
        .as_str()
        .map(|e| sanitize_label(e, 200))
        .filter(|e| !e.is_empty());

    let trace_id = trace_id_bytes(&conv, &turn);
    let root_id = span_id_bytes(&[&conv, &turn, "root"]);
    let is_tool = event == "PostToolUse" || doc.get("toolCall").is_some();
    let tool_name = doc["toolCall"]["name"]
        .as_str()
        .map(|n| sanitize_label(n, 80))
        .filter(|n| !n.is_empty());
    let tool_id = doc["toolCall"]["id"]
        .as_str()
        .map(|n| sanitize_label(n, 80))
        .unwrap_or_default();

    let (span_id, parent_id, span_name, span_type, op_name) = if is_tool {
        let mut sid = span_id_bytes(&[
            &conv,
            &turn,
            &step_idx,
            &tool_id,
            tool_name.as_deref().unwrap_or("tool"),
        ]);
        if sid == root_id {
            sid[7] ^= 1;
        }
        (
            sid,
            Some(root_id),
            tool_name.clone().unwrap_or_else(|| "tool".to_owned()),
            "TOOL",
            "execute_tool",
        )
    } else {
        (
            root_id,
            None,
            format!("{project} · antigravity"),
            "LLM",
            "chat",
        )
    };

    let start_ns = now_ns.saturating_sub(5_000_000);
    let mut resource = Vec::new();
    otlp_kv("service.name", "antigravity", &mut resource);
    otlp_kv("agent.kit.harness", "antigravity", &mut resource);
    otlp_kv("agent.kit.project", &project, &mut resource);
    otlp_kv("agent.kit.model", &model, &mut resource);
    otlp_kv("agent.kit.machine", host, &mut resource);
    otlp_kv("mlflow.trace.session", &conv, &mut resource);

    let mut span = Vec::new();
    field(1, &trace_id, &mut span);
    field(2, &span_id, &mut span);
    if let Some(parent) = parent_id {
        field(4, &parent, &mut span);
    }
    field(5, span_name.as_bytes(), &mut span);
    varint_field(6, 1, &mut span); // SPAN_KIND_INTERNAL
    fixed64_field(7, start_ns, &mut span);
    fixed64_field(8, now_ns, &mut span);
    otlp_span_kv("mlflow.spanType", span_type, &mut span);
    otlp_span_kv("gen_ai.operation.name", op_name, &mut span);
    otlp_span_kv("gen_ai.request.model", &model, &mut span);
    otlp_span_kv("agent.kit.harness", "antigravity", &mut span);
    otlp_span_kv("agent.kit.project", &project, &mut span);
    otlp_span_kv("agent.kit.model", &model, &mut span);
    otlp_span_kv("agent.kit.machine", host, &mut span);
    otlp_span_kv("mlflow.trace.session", &conv, &mut span);
    otlp_span_kv("antigravity.hook_event", &event, &mut span);
    if let Some(tool) = &tool_name {
        otlp_span_kv("gen_ai.tool.name", tool, &mut span);
    } else {
        otlp_span_kv(
            "mlflow.traceName",
            &format!("{project} · antigravity"),
            &mut span,
        );
    }
    if let Some(err) = &error_msg {
        otlp_span_kv("error.message", err, &mut span);
    }
    let mut status = Vec::new();
    if let Some(err) = &error_msg {
        field(2, err.as_bytes(), &mut status);
        varint_field(3, 2, &mut status); // STATUS_CODE_ERROR
    } else {
        varint_field(3, 1, &mut status); // STATUS_CODE_OK
    }
    field(15, &status, &mut span);

    let mut scope = Vec::new();
    field(2, &span, &mut scope);
    let mut resource_spans = Vec::new();
    field(1, &resource, &mut resource_spans);
    field(2, &scope, &mut resource_spans);
    let mut request = Vec::new();
    field(1, &resource_spans, &mut request);

    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let summary = json!({
        "trace_id": hex(&trace_id),
        "span_id": hex(&span_id),
        "parent_span_id": parent_id.map(|p| hex(&p)),
        "span_name": span_name,
        "span_type": span_type,
        "project": project,
        "harness": "antigravity",
        "model": model,
        "machine": host,
        "event": event,
        "payload_bytes": request.len(),
    });
    (request, summary)
}

fn antigravity_hook(options: AntigravityHookOptions, out: &mut impl Write) -> Result<ExitCode> {
    let mut buf = Vec::new();
    let _ = std::io::stdin()
        .take(HOOK_STDIN_LIMIT as u64 + 1)
        .read_to_end(&mut buf);
    let doc: Value = if buf.is_empty() || buf.len() > HOOK_STDIN_LIMIT {
        Value::Null
    } else {
        serde_json::from_slice(&buf).unwrap_or(Value::Null)
    };
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1_700_000_000_000_000_000);
    let host = local_machine_name();
    let (body, summary) = build_antigravity_otlp(&doc, &host, now_ns);
    let id = (!options.otlp).then_some(options.experiment_id.as_str());
    if options.dry_run {
        crate::json(
            out,
            &json!({
                "applied": false,
                "endpoint": options.endpoint,
                "experiment_id": id,
                "span": summary,
            }),
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(port) = loopback_port(&options.endpoint) {
        let _ = send_loopback_timeout(port, id, &body, Duration::from_millis(1500));
    }
    writeln!(out, "{{}}")?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod live_audit_tests {
    use super::*;

    #[test]
    fn antigravity_hook_encodes_linked_tool_and_stop_spans() {
        let tool_doc = json!({
            "conversationId": "conv-123",
            "hookEventName": "PostToolUse",
            "modelName": "gemini-3",
            "cwd": "/tmp/workspace/infra",
            "lastUserInput": "trace antigravity",
            "stepIdx": 4,
            "toolCall": {"id": "toolu_1", "name": "run_command"}
        });
        let stop_doc = json!({
            "conversationId": "conv-123",
            "hookEventName": "Stop",
            "modelName": "gemini-3",
            "cwd": "/tmp/workspace/infra",
            "lastUserInput": "trace antigravity"
        });
        let (tool_bytes, tool_meta) =
            build_antigravity_otlp(&tool_doc, "test-host", 1_700_000_000_000_000_000);
        let (stop_bytes, stop_meta) =
            build_antigravity_otlp(&stop_doc, "test-host", 1_700_000_000_010_000_000);
        assert!(!tool_bytes.is_empty());
        assert!(!stop_bytes.is_empty());
        assert_eq!(tool_meta["trace_id"], stop_meta["trace_id"]);
        assert_eq!(tool_meta["parent_span_id"], stop_meta["span_id"]);
        assert_ne!(tool_meta["span_id"], stop_meta["span_id"]);
        assert_eq!(tool_meta["span_type"], "TOOL");
        assert_eq!(stop_meta["span_type"], "LLM");
        assert_eq!(tool_meta["project"], "infra");
    }

    #[test]
    fn inspect_antigravity_hooks_detects_aligned_and_drifted_commands() {
        let aligned = json!({
            "keel-tracing": {
                "Stop": [{"type": "command", "command": "/usr/local/bin/keel tracing hook antigravity --endpoint http://127.0.0.1:5052 --experiment-id 1"}]
            }
        });
        assert_eq!(
            inspect_antigravity_hooks(&aligned),
            (true, Some("http://127.0.0.1:5052".into()), Some("1".into()))
        );
        let disabled = json!({
            "keel-tracing": {
                "enabled": false,
                "Stop": [{"type": "command", "command": "keel tracing hook antigravity"}]
            }
        });
        assert_eq!(inspect_antigravity_hooks(&disabled), (false, None, None));
    }

    #[test]
    fn collector_prefers_nested_loss_counters() {
        let parsed = json!({"status":"ready", "accepted_batches":1,
            "loss":{"accepted_batches":1957,"delivered_batches":1957,"dropped_batches":0}});
        let fields = collector_fields(&parsed, 200);
        assert_eq!(fields["accepted_batches"], 1957);
        assert_eq!(fields["delivered_batches"], 1957);
        assert_eq!(fields["dropped_batches"], 0);
        assert_eq!(
            collector_fields(&json!({"accepted_batches":4}), 200)["accepted_batches"],
            4
        );
    }

    #[test]
    fn tracing_health_probe_distinguishes_healthy_unreachable_http_error_and_missing() {
        let healthy = parse_health_probe(
            "worker",
            "collector_ready\t200\ncollector_health\t200\nstore_health\t200\n",
        )
        .unwrap();
        assert!(healthy.healthy);
        assert!(healthy.issues.is_empty());

        let down = parse_health_probe(
            "worker",
            "collector_ready\t000\ncollector_health\t000\nstore_health\t000\n",
        )
        .unwrap();
        assert!(!down.healthy);
        assert_eq!(down.issues.len(), 3);
        assert!(down.issues[0].contains("unreachable"));

        let rejected = parse_health_probe(
            "worker",
            "collector_ready\t200\ncollector_health\t200\nstore_health\t403\n",
        )
        .unwrap();
        assert!(!rejected.healthy);
        assert_eq!(rejected.issues, ["trace-store /health returned HTTP 403"]);

        assert_eq!(parse_health_probe("worker", ""), None);
        assert_eq!(parse_health_probe("worker", "collector_ready\t200\n"), None);
    }
}
