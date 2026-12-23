//! Bounded local and remote trace readers share one summary and story reducer.
use std::collections::BTreeMap;
use std::fs::{self, File, Permissions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode, Stdio};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::{
    managed_fs,
    process::shell_word,
    schema::{self, Fleet},
    sessions,
    tracing::{AuthInitOptions, AuthStatusOptions},
};

const MAX_RESPONSE: usize = 2 * 1024 * 1024;
// Reader authentication probes and writes must finish within one UI request.
const AUTH_PROBE_SECONDS: u64 = 4;
const AUTH_RESPONSE_LIMIT: usize = 65_536;
const PASSWORD_LIMIT: usize = 4096;
const SETUP_HINT: &str = "keel tracing auth init --config <fleet.yaml> --provision --apply";

#[derive(Subcommand)]
pub enum Command {
    List(ListOptions),
    Show(ShowOptions),
}
#[derive(Args)]
pub struct ListOptions {
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
    #[arg(long)]
    pub project: Option<String>,
    #[arg(long)]
    pub json: bool,
}
#[derive(Args)]
pub struct ShowOptions {
    pub trace_id: String,
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}
impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::List(o) => o.json,
            Self::Show(o) => o.json,
        }
    }
    pub fn run(self, out: &mut impl Write) -> Result<()> {
        let value = match self {
            Self::List(o) => list_traces(
                o.config.as_deref().map(schema::load).transpose()?.as_ref(),
                o.limit,
                o.project.as_deref(),
            ),
            Self::Show(o) => get_trace_story(
                o.config.as_deref().map(schema::load).transpose()?.as_ref(),
                &o.trace_id,
            )?,
        };
        serde_json::to_writer(&mut *out, &value)?;
        writeln!(out)?;
        Ok(())
    }
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && id != "."
        && id != ".."
}
fn endpoint(fleet: Option<&Fleet>) -> Option<(String, String)> {
    let tracing = fleet?.topology.tracing.as_ref()?;
    let experiment = tracing.experiment_id.as_deref().unwrap_or("1").to_owned();
    let base = tracing
        .ui_url
        .clone()
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", tracing.port));
    if !(base.starts_with("http://127.0.0.1:")
        || base.starts_with("http://localhost:")
        || base.starts_with("https://"))
        || base.contains('@')
        || base.contains('?')
        || base.contains('#')
    {
        return None;
    }
    Some((base.trim_end_matches('/').to_owned(), experiment))
}
fn credential(name: &str, fallback: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .or_else(|| std::env::var(fallback).ok())
}
fn credentials_path() -> Result<PathBuf> {
    let explicit = std::env::var_os("KEEL_MLFLOW_CREDENTIALS_FILE");
    let path = if let Some(path) = explicit {
        PathBuf::from(path)
    } else {
        sessions::home()?.join(".config/keel/mlflow-reader.json")
    };
    managed_fs::absolute(&path)
}
fn credentials_file() -> Result<Option<(String, String)>> {
    let explicit = std::env::var_os("KEEL_MLFLOW_CREDENTIALS_FILE").is_some();
    let path = credentials_path()?;
    let Some(metadata) = managed_fs::regular_file(&path)? else {
        ensure!(!explicit, "credentials file missing");
        return Ok(None);
    };
    ensure!(
        metadata.permissions().mode() & 0o077 == 0,
        "credentials file permissions rejected"
    );
    ensure!(metadata.len() <= 4096, "credentials file exceeds limit");
    let bytes = managed_fs::read_prefix(&path, 4097)?;
    ensure!(bytes.len() <= 4096, "credentials file exceeds limit");
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Credentials {
        username: String,
        password: String,
    }
    let value: Credentials =
        serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("credentials file invalid"))?;
    ensure!(
        valid_user(&value.username)
            && !value.password.is_empty()
            && value.password.len() <= PASSWORD_LIMIT
            && curl_quote(&value.password).is_some(),
        "credentials file invalid"
    );
    Ok(Some((value.username, value.password)))
}
fn curl_quote(value: &str) -> Option<String> {
    if value.bytes().any(|b| b == b'\n' || b == b'\r' || b == 0) {
        return None;
    }
    Some(value.replace('\\', "\\\\").replace('"', "\\\""))
}
fn fetch(url: &str, mlflow: bool) -> Result<(u16, Value)> {
    let mut command = ProcessCommand::new("curl");
    command.args([
        "--disable",
        "--silent",
        "--show-error",
        "--max-time",
        "4",
        "--connect-timeout",
        "2",
        "--max-filesize",
        "2097152",
        "--config",
        "-",
        "--output",
        "-",
        "--write-out",
        "\n%{http_code}",
        url,
    ]);
    command.arg("--globoff");
    let mut config = String::new();
    if mlflow {
        let env_credentials = (
            credential("KEEL_MLFLOW_USERNAME", "MLFLOW_TRACKING_USERNAME"),
            credential("KEEL_MLFLOW_PASSWORD", "MLFLOW_TRACKING_PASSWORD"),
        );
        let credentials = match env_credentials {
            (Some(user), Some(password)) => Some((user, password)),
            _ => credentials_file()?,
        };
        if let Some((user, password)) = credentials
            && let Some(user) = curl_quote(&user)
            && let Some(password) = curl_quote(&password)
        {
            config = format!("user = \"{user}:{password}\"\n");
        }
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(config.as_bytes())?;
    }
    let mut bytes = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        stdout
            .take(MAX_RESPONSE as u64 + 16)
            .read_to_end(&mut bytes)?;
    }
    let status = child.wait()?;
    ensure!(
        status.success() && bytes.len() <= MAX_RESPONSE + 8,
        "trace service unavailable"
    );
    let split = bytes
        .iter()
        .rposition(|b| *b == b'\n')
        .ok_or_else(|| anyhow::anyhow!("trace service response invalid"))?;
    let code = std::str::from_utf8(&bytes[split + 1..])?.parse::<u16>()?;
    let value = serde_json::from_slice(&bytes[..split]).unwrap_or(Value::Null);
    Ok((code, value))
}
pub(crate) fn hub_healthy(port: u16) -> bool {
    matches!(fetch(&format!("http://127.0.0.1:{port}/health"), false),
        Ok((200,body)) if body["service"]=="keel-hub" && body["status"]=="ok")
}

fn service_status(code: u16) -> &'static str {
    match code {
        200..=299 => "ok",
        401 | 403 => "auth_required",
        _ => "unavailable",
    }
}

fn valid_auth_url(base: &str) -> bool {
    if base.len() > 512 || base.bytes().any(|b| b.is_ascii_control()) {
        return false;
    }
    let (authority, loopback) = if let Some(rest) = base.strip_prefix("https://") {
        (rest, false)
    } else if let Some(rest) = base.strip_prefix("http://") {
        (rest, true)
    } else {
        return false;
    };
    if authority.is_empty() || authority.contains(['@', '?', '#', '/', '\\']) {
        return false;
    }
    let (host, port) = authority.split_once(':').unwrap_or((authority, ""));
    let valid_port = !authority.contains(':') || port.parse::<u16>().is_ok_and(|p| p != 0);
    if !valid_port {
        return false;
    }
    if loopback {
        return (host == "127.0.0.1" || host == "localhost") && !port.is_empty();
    }
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label.starts_with(|c: char| c.is_ascii_alphanumeric())
                && label.ends_with(|c: char| c.is_ascii_alphanumeric())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn auth_endpoint(fleet: &Fleet) -> Result<Option<(String, String)>> {
    let Some(tracing) = &fleet.topology.tracing else {
        return Ok(None);
    };
    ensure!(
        tracing.backend == schema::TracingBackend::Mlflow,
        "tracing auth requires the MLflow backend"
    );
    let base = tracing
        .ui_url
        .clone()
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", tracing.port));
    ensure!(valid_auth_url(&base), "tracing UI URL is unsafe");
    Ok(Some((
        base,
        tracing.experiment_id.as_deref().unwrap_or("1").to_owned(),
    )))
}

fn valid_user(user: &str) -> bool {
    (1..=128).contains(&user.len())
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn auth_request(
    method: &str,
    url: &str,
    credentials: Option<(&str, &str)>,
    body: Option<&Value>,
) -> Result<u16> {
    let mut command = ProcessCommand::new("curl");
    let timeout = AUTH_PROBE_SECONDS.to_string();
    command.args([
        "--disable",
        "--silent",
        "--max-time",
        &timeout,
        "--connect-timeout",
        "2",
        "--max-filesize",
        "65536",
        "--noproxy",
        "*",
        "--proto",
        "=http,https",
        "--config",
        "-",
        "--output",
        "/dev/null",
        "--write-out",
        "%{http_code}",
        "--request",
        method,
        "--url",
        url,
    ]);
    let mut config = String::new();
    if let Some((user, password)) = credentials {
        let user = curl_quote(user).context("invalid credential")?;
        let password = curl_quote(password).context("invalid credential")?;
        config.push_str(&format!("user = \"{user}:{password}\"\n"));
    }
    if let Some(body) = body {
        let encoded = serde_json::to_string(body)?;
        let encoded = curl_quote(&encoded).context("invalid request body")?;
        config.push_str("header = \"Content-Type: application/json\"\n");
        config.push_str(&format!("data-binary = \"{encoded}\"\n"));
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("cannot start curl")?;
    child
        .stdin
        .take()
        .context("curl stdin unavailable")?
        .write_all(config.as_bytes())
        .context("cannot send curl configuration")?;
    let mut output = Vec::new();
    child
        .stdout
        .take()
        .context("curl stdout unavailable")?
        .take(AUTH_RESPONSE_LIMIT as u64 + 1)
        .read_to_end(&mut output)?;
    let status = child.wait()?;
    ensure!(
        status.success() && output.len() <= 3,
        "MLflow request failed"
    );
    std::str::from_utf8(&output)?
        .parse()
        .context("MLflow status invalid")
}

fn experiment_url(base: &str, id: &str) -> String {
    format!("{base}/api/2.0/mlflow/experiments/get?experiment_id={id}")
}

fn auth_credentials() -> Result<(&'static str, Option<(String, String)>)> {
    let user = credential("KEEL_MLFLOW_USERNAME", "MLFLOW_TRACKING_USERNAME");
    let password = credential("KEEL_MLFLOW_PASSWORD", "MLFLOW_TRACKING_PASSWORD");
    match (user, password) {
        (Some(user), Some(password))
            if valid_user(&user)
                && !password.is_empty()
                && password.len() <= PASSWORD_LIMIT
                && curl_quote(&password).is_some() =>
        {
            Ok(("env", Some((user, password))))
        }
        (Some(_), _) | (_, Some(_)) => Ok(("invalid", None)),
        (None, None) => match credentials_file() {
            Ok(Some(pair)) => Ok(("file", Some(pair))),
            Ok(None) => Ok(("none", None)),
            Err(_) => Ok(("invalid", None)),
        },
    }
}

pub fn auth_status(options: AuthStatusOptions, out: &mut impl Write) -> Result<ExitCode> {
    let config_text = options
        .config
        .to_str()
        .context("config path must be UTF-8")?;
    ensure!(
        !config_text.chars().any(char::is_control),
        "config path contains control characters"
    );
    let fleet = schema::load(&options.config)?;
    let endpoint = auth_endpoint(&fleet)?;
    let path = credentials_path()?;
    let permissions_ok = managed_fs::regular_file(&path)
        .ok()
        .flatten()
        .is_some_and(|metadata| metadata.permissions().mode() & 0o077 == 0);
    let (credential_source, credentials) = auth_credentials()?;
    let probe_status = if let Some((base, id)) = &endpoint {
        match auth_request(
            "GET",
            &experiment_url(base, id),
            credentials.as_ref().map(|(u, p)| (u.as_str(), p.as_str())),
            None,
        ) {
            Ok(200) if credential_source != "invalid" => "authenticated",
            Ok(200 | 401 | 403) => "auth_required",
            _ => "unreachable",
        }
    } else {
        "unconfigured"
    };
    let next_command = (probe_status != "authenticated").then(|| {
        format!(
            "keel tracing auth init --config {} --provision --apply",
            shell_word(config_text)
        )
    });
    let report = json!({
        "configured": endpoint.is_some(),
        "ui_url": endpoint.as_ref().map(|(base, _)| base),
        "experiment_id": endpoint.as_ref().map_or("1", |(_, id)| id.as_str()),
        "credential_source": credential_source,
        "credentials_path": path,
        "permissions_ok": permissions_ok,
        "probe_status": probe_status,
        "next_command": next_command,
    });
    if options.json {
        crate::json(out, &report)?;
    } else {
        writeln!(out, "Tracing auth: {probe_status}")?;
        writeln!(out, "Credentials: {credential_source} ({})", path.display())?;
        if let Some(command) = next_command {
            writeln!(out, "Next: {}", crate::terminal(&command))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn read_password_line(reader: impl Read) -> Result<String> {
    let mut bytes = Vec::new();
    BufReader::new(reader.take((PASSWORD_LIMIT + 2) as u64)).read_until(b'\n', &mut bytes)?;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    ensure!(
        !bytes.is_empty() && bytes.len() <= PASSWORD_LIMIT,
        "password is empty or too long"
    );
    let password = String::from_utf8(bytes).context("password must be UTF-8")?;
    ensure!(
        curl_quote(&password).is_some(),
        "password contains invalid characters"
    );
    Ok(password)
}

struct EchoGuard(Option<File>);
impl Drop for EchoGuard {
    fn drop(&mut self) {
        if let Some(tty) = self.0.take() {
            let _ = ProcessCommand::new("stty")
                .arg("echo")
                .stdin(Stdio::from(tty))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn hidden_password(prompt: &str) -> Result<String> {
    let mut tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .context(
            "password required; use stdin or an environment variable when no terminal is available",
        )?;
    let guard = EchoGuard(Some(tty.try_clone()?));
    let status = ProcessCommand::new("stty")
        .arg("-echo")
        .stdin(Stdio::from(tty.try_clone()?))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    ensure!(status.success(), "cannot disable terminal echo");
    tty.write_all(prompt.as_bytes())?;
    let result = read_password_line(tty.try_clone()?);
    let _ = tty.write_all(b"\n");
    drop(guard);
    result
}

fn supplied_password(stdin_flag: bool, env_name: &str, prompt: &str) -> Result<String> {
    if stdin_flag {
        return read_password_line(std::io::stdin().lock());
    }
    if let Ok(value) = std::env::var(env_name) {
        ensure!(
            !value.is_empty() && value.len() <= PASSWORD_LIMIT && curl_quote(&value).is_some(),
            "password is empty, too long, or invalid"
        );
        return Ok(value);
    }
    hidden_password(prompt)
}

fn preflight_credentials_path(path: &Path) -> Result<()> {
    managed_fs::regular_file(path)?;
    let parent = path.parent().context("credentials path has no parent")?;
    if let Some(metadata) = managed_fs::directory(parent)? {
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "credentials directory permissions rejected"
        );
    }
    Ok(())
}

fn store_credentials(path: &Path, user: &str, password: &str) -> Result<()> {
    preflight_credentials_path(path)?;
    let parent = path.parent().context("credentials path has no parent")?;
    let existed = managed_fs::directory(parent)?.is_some();
    if !existed {
        fs::create_dir_all(parent).context("cannot create credentials directory")?;
        fs::set_permissions(parent, Permissions::from_mode(0o700))?;
    }
    let metadata = managed_fs::directory(parent)?.context("credentials directory missing")?;
    ensure!(
        metadata.permissions().mode() & 0o077 == 0,
        "credentials directory permissions rejected"
    );
    let bytes = serde_json::to_vec(&json!({"username":user,"password":password}))?;
    managed_fs::atomic_write(path, &bytes, Some(Permissions::from_mode(0o600)))?;
    let metadata =
        managed_fs::regular_file(path)?.context("credentials file missing after write")?;
    ensure!(
        metadata.permissions().mode() & 0o077 == 0,
        "credentials file permissions rejected"
    );
    Ok(())
}

pub fn auth_init(options: AuthInitOptions, out: &mut impl Write) -> Result<ExitCode> {
    ensure!(
        !options.admin_password_stdin || options.provision,
        "--admin-password-stdin requires --provision"
    );
    ensure!(
        !options.password_stdin || !options.provision,
        "--password-stdin is for existing reader credentials"
    );
    let fleet = schema::load(&options.config)?;
    let (base, id) = auth_endpoint(&fleet)?.context("fleet has no topology.tracing")?;
    let user = options.username.as_deref().unwrap_or("keel-reader");
    ensure!(valid_user(user), "invalid reader username");
    let admin = options.admin_user.as_deref().unwrap_or("admin");
    ensure!(valid_user(admin), "invalid admin username");
    let path = credentials_path()?;
    let mode = if options.provision {
        "provision"
    } else {
        "store"
    };
    if !options.apply {
        let steps = if options.provision {
            vec![
                format!("Create or update read-only user {user}"),
                format!("Grant READ on experiment {id}"),
                "Verify reader access".to_owned(),
                "Write 0600 credentials file".to_owned(),
            ]
        } else {
            vec![
                "Verify reader access".to_owned(),
                "Write 0600 credentials file".to_owned(),
            ]
        };
        let report = json!({"status":"planned","mode":mode,"ui_url":base,"experiment_id":id,"username":user,"credentials_path":path,"steps":steps});
        if options.json {
            crate::json(out, &report)?;
        } else {
            writeln!(
                out,
                "Tracing auth plan ({mode}) for {user} on experiment {id}"
            )?;
            for step in steps {
                writeln!(out, "- {step}")?;
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    preflight_credentials_path(&path)?;
    let password = if options.provision {
        let admin_password = supplied_password(
            options.admin_password_stdin,
            "KEEL_MLFLOW_ADMIN_PASSWORD",
            &format!("Password for admin user '{admin}': "),
        )?;
        let generated = crate::jobs::new_id()?;
        let credentials = (admin, admin_password.as_str());
        let body = json!({"username":user,"password":generated});
        let created = auth_request(
            "POST",
            &format!("{base}/api/2.0/mlflow/users/create"),
            Some(credentials),
            Some(&body),
        )?;
        if created == 400 || created == 409 {
            let rotated = auth_request(
                "PATCH",
                &format!("{base}/api/2.0/mlflow/users/update-password"),
                Some(credentials),
                Some(&body),
            )?;
            ensure!(
                (200..300).contains(&rotated),
                "MLflow reader password update failed (HTTP {rotated})"
            );
        } else {
            ensure!(
                (200..300).contains(&created),
                "MLflow reader creation failed (HTTP {created})"
            );
        }
        let grant = json!({"username":user,"resource_type":"experiment","resource_id":id,"permission":"READ"});
        let mut granted = auth_request(
            "POST",
            &format!("{base}/api/3.0/mlflow/users/permissions/grant"),
            Some(credentials),
            Some(&grant),
        )?;
        if granted == 404 {
            let fallback = json!({"experiment_id":id,"username":user,"permission":"READ"});
            granted = auth_request(
                "POST",
                &format!("{base}/api/2.0/mlflow/experiments/permissions/create"),
                Some(credentials),
                Some(&fallback),
            )?;
        }
        ensure!(
            (200..300).contains(&granted) || granted == 400 || granted == 409,
            "MLflow reader grant failed (HTTP {granted})"
        );
        generated
    } else {
        supplied_password(
            options.password_stdin,
            "KEEL_MLFLOW_INIT_PASSWORD",
            &format!("Password for user '{user}': "),
        )?
    };
    let verified = auth_request(
        "GET",
        &experiment_url(&base, &id),
        Some((user, &password)),
        None,
    )?;
    ensure!(
        verified == 200,
        "MLflow reader verification failed (HTTP {verified})"
    );
    store_credentials(&path, user, &password)?;
    let report = json!({"status":"applied","mode":mode,"username":user,"credentials_path":path,"experiment_id":id,"verified":true});
    if options.json {
        crate::json(out, &report)?;
    } else {
        writeln!(
            out,
            "Tracing auth applied ({mode}) for {user} on experiment {id}"
        )?;
        writeln!(out, "Credentials: {}", path.display())?;
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg_attr(
    not(feature = "ui"),
    expect(dead_code, reason = "used by guarded Studio tracing.auth_init action")
)]
pub(crate) fn preview_auth_init(config: &Path, username: &str, provision: bool) -> Result<Value> {
    let config_text = config.to_str().context("config path must be UTF-8")?;
    ensure!(
        !config_text.chars().any(char::is_control),
        "config path contains control characters"
    );
    ensure!(valid_user(username), "invalid reader username");
    let fleet = schema::load(config)?;
    let (base, id) = auth_endpoint(&fleet)?.context("fleet has no topology.tracing")?;
    let path = credentials_path()?;
    preflight_credentials_path(&path)?;
    let mode = if provision { "provision" } else { "store" };
    let env_name = if provision {
        "KEEL_MLFLOW_ADMIN_PASSWORD"
    } else {
        "KEEL_MLFLOW_INIT_PASSWORD"
    };
    let env_ready = std::env::var(env_name)
        .ok()
        .is_some_and(|v| !v.is_empty() && v.len() <= PASSWORD_LIMIT && curl_quote(&v).is_some());
    let steps = if provision {
        vec![
            format!("Verify credentials path permissions at {}", path.display()),
            format!("Create or update read-only user {username}"),
            format!("Grant READ on experiment {id}"),
            "Verify reader access and write 0600 credentials file".to_owned(),
        ]
    } else {
        vec![
            format!("Verify credentials path permissions at {}", path.display()),
            "Verify reader access and write 0600 credentials file".to_owned(),
        ]
    };
    let command_hint = format!(
        "keel tracing auth init --config {} --username {}{} --apply",
        shell_word(config_text),
        shell_word(username),
        if provision { " --provision" } else { "" },
    );
    Ok(json!({
        "status": "planned",
        "mode": mode,
        "ui_url": base,
        "experiment_id": id,
        "username": username,
        "credentials_path": path,
        "env_ready": env_ready,
        "steps": steps,
        "command_hint": command_hint,
    }))
}

#[cfg_attr(
    not(feature = "ui"),
    expect(dead_code, reason = "used by guarded Studio tracing.auth_init action")
)]
pub(crate) fn apply_auth_init_action(
    config: &Path,
    username: &str,
    provision: bool,
) -> Result<Value> {
    let planned = preview_auth_init(config, username, provision)?;
    if planned["env_ready"] == json!(true) {
        let mut bytes = Vec::new();
        let exit = auth_init(
            AuthInitOptions {
                config: config.to_path_buf(),
                username: Some(username.to_owned()),
                admin_user: None,
                provision,
                password_stdin: false,
                admin_password_stdin: false,
                dry_run: false,
                apply: true,
                json: true,
            },
            &mut bytes,
        )?;
        ensure!(exit == ExitCode::SUCCESS, "tracing auth init failed");
        let value: Value = serde_json::from_slice(&bytes)?;
        return Ok(value);
    }
    Ok(json!({
        "status": "guided",
        "mode": planned["mode"],
        "ui_url": planned["ui_url"],
        "experiment_id": planned["experiment_id"],
        "username": planned["username"],
        "credentials_path": planned["credentials_path"],
        "env_ready": false,
        "command_hint": planned["command_hint"],
        "steps": planned["steps"],
        "message": "Credentials path preflight passed. Run the command below in a terminal so your password never enters the browser.",
    }))
}
const MAX_TRACE_FILES: usize = 32;
const FILE_BYTES: usize = 1024 * 1024;
const SCAN_BYTES: usize = 4 * FILE_BYTES;
const MAX_SPANS: usize = 256;
const MAX_BATCH_SPANS: usize = 2048;

// Normalize vendor envelopes and flat JSONL spans without retaining inputs or outputs.
#[derive(Default)]
struct TraceBatch {
    traces: BTreeMap<String, Value>,
    span_count: usize,
}

impl TraceBatch {
    fn ingest(&mut self, raw: &Value, fallback_id: Option<&str>) {
        if let Some(resources) = raw["resourceSpans"].as_array() {
            for group in resources {
                for scope in group["scopeSpans"].as_array().into_iter().flatten() {
                    for span in scope["spans"].as_array().into_iter().flatten() {
                        if let Some(id) = trace_id(span) {
                            self.record(id, &group["resource"], Some(span));
                        }
                    }
                }
            }
            return;
        }
        let rows = raw
            .as_array()
            .or_else(|| raw["traces"].as_array())
            .or_else(|| raw["data"].as_array())
            .or_else(|| raw["results"].as_array());
        if let Some(rows) = rows {
            for row in rows {
                self.trace(row, fallback_id);
            }
        } else {
            self.trace(
                raw.get("data")
                    .filter(|d| d.is_object() && trace_id(raw).is_none())
                    .unwrap_or(raw),
                fallback_id,
            );
        }
    }

    fn trace(&mut self, row: &Value, fallback_id: Option<&str>) {
        let trace = trace_body(row);
        let info = trace_info(trace);
        let id = trace_id(info)
            .or_else(|| trace_id(&info["context"]))
            .or_else(|| {
                fallback_id.filter(|_| {
                    [
                        "spans",
                        "observations",
                        "steps",
                        "name",
                        "tool",
                        "tool_name",
                    ]
                    .iter()
                    .any(|key| trace.get(*key).is_some())
                })
            });
        if let Some(spans) = ["spans", "observations", "steps"]
            .iter()
            .find_map(|key| trace[*key].as_array())
            .or_else(|| trace["data"]["spans"].as_array())
            .or_else(|| trace["trace_data"]["spans"].as_array())
        {
            if let Some(id) = id {
                self.record(id, info, None);
            }
            for span in spans.iter().filter(|span| span.is_object()) {
                if let Some(id) = id
                    .or_else(|| trace_id(span))
                    .or_else(|| trace_id(&span["context"]))
                {
                    self.record(id, info, Some(span));
                }
            }
        } else if let Some(id) = id
            && info.is_object()
        {
            let simple = ["name", "tool", "tool_name", "span_id", "spanId", "kind"]
                .iter()
                .any(|key| info.get(*key).is_some());
            self.record(id, info, simple.then_some(info));
        }
    }

    fn record(&mut self, id: &str, info: &Value, span: Option<&Value>) {
        if self.span_count >= MAX_BATCH_SPANS
            || (self.traces.len() >= 256 && !self.traces.contains_key(id))
        {
            return;
        }
        let trace = self
            .traces
            .entry(id.to_owned())
            .or_insert_with(|| json!({"trace_id":id,"spans":[]}));
        let source = span.unwrap_or(info);
        for (field, keys) in [
            ("harness", &["agent.kit.harness", "service.name"][..]),
            (
                "model",
                &[
                    "agent.kit.model",
                    "gen_ai.request.model",
                    "gen_ai.response.model",
                    "llm.model_name",
                ],
            ),
            (
                "host",
                &["agent.kit.machine", "agent.kit.origin.host", "host.name"],
            ),
            ("project", &["agent.kit.project", "project.name"]),
            ("skill", &["agent.kit.skill", "skill.name"]),
        ] {
            if trace[field].is_null()
                && let Some(value) =
                    metadata_text(info, keys, field).or_else(|| metadata_text(source, keys, field))
            {
                trace[field] = Value::String(value);
            }
        }
        if trace["timestamp_ms"].is_null()
            && let Some(time) =
                timestamp_ms(&info["timestamp_ms"]).or_else(|| timestamp_ms(&info["timestamp"]))
        {
            trace["timestamp_ms"] = time.into();
        }
        if info["arize_loop_warning"] == true
            || info["arize_loop_warning"] == "true"
            || attribute(source, "arize_loop_warning").is_some_and(|v| v == true)
        {
            trace["arize_loop_warning"] = true.into();
        }
        for key in [
            "max_consecutive_retries",
            "retry_percent",
            "retry_count",
            "span_count",
            "tool_calls",
        ] {
            if let Some(value) = unsigned(&info[key]) {
                trace[key] = value.into();
            }
        }
        let Some(raw) = span else {
            if let Some(ms) = duration_ms(info)
                .or_else(|| info["latency"].as_f64().map(|s| (s * 1000.).round() as u64))
            {
                trace["duration_ms"] = ms.into();
            }
            trace["state"] = if span_failed(info) {
                json!("ERROR")
            } else {
                json!(status_text(&info["state"]).or_else(|| status_text(&info["status"])))
            };
            trace["name"] = json!(info["name"].as_str().filter(|name| safe_id(name)));
            return;
        };
        let Some(spans) = trace["spans"].as_array_mut() else {
            return;
        };
        if spans.len() >= MAX_SPANS {
            return;
        }
        let parsed = Span::read(raw);
        let tool = parsed.tool;
        let failed = span_failed(raw);
        let mut step = json!({
            "name":parsed.label(),"tool":tool,"kind":parsed.kind.unwrap_or("span"),
            "start_ms":parsed.start,"duration_ms":parsed.duration,"retry_count":parsed.retries,
            "status":if failed {"ERROR"} else {status_text(&raw["status"]).unwrap_or("OK")},
            "span_id": (["spanId","span_id","id"].iter().find_map(|k|raw[*k].as_str().filter(|id|safe_id(id))))
        });
        if failed {
            step["error_signature"] = json!(error_signature(raw));
        }
        spans.push(step);
        self.span_count += 1;
    }

    fn local(home: &Path) -> Self {
        let mut batch = Self::default();
        let entries = keel::state_dir::for_home(home)
            .and_then(|state| managed_fs::bounded_entries(&state.join("traces"), 512))
            .unwrap_or_default();
        let mut files: Vec<_> = entries
            .into_iter()
            .filter_map(|entry| {
                let path = entry.path();
                if path.extension()? != "jsonl" {
                    return None;
                }
                let meta = managed_fs::regular_file_without_links(&path).ok()??;
                Some((std::cmp::Reverse(meta.modified().ok()?), path))
            })
            .collect();
        files.sort_unstable();
        let mut remaining = SCAN_BYTES;
        for (_, path) in files.into_iter().take(MAX_TRACE_FILES) {
            if remaining == 0 || batch.span_count >= MAX_BATCH_SPANS {
                break;
            }
            let limit = FILE_BYTES.min(remaining);
            let Ok(bytes) = managed_fs::read_prefix(&path, limit + 1) else {
                continue;
            };
            remaining = remaining.saturating_sub(bytes.len());
            let mut lines = bytes.split(|&b| b == b'\n');
            if bytes.len() > limit {
                lines.next_back();
            }
            for line in lines {
                if batch.span_count >= MAX_BATCH_SPANS {
                    break;
                }
                if let Ok(raw) = serde_json::from_slice(line) {
                    batch.ingest(&raw, None);
                }
            }
        }
        batch
    }

    fn summaries(self) -> Vec<Value> {
        self.traces
            .into_values()
            .map(|row| summarize_trace(&row, &trace_spans(&row)).value)
            .collect()
    }
}

// A hub accepts whole batches only. Persist the same allowlisted fields the
// local reader consumes, never the incoming OTLP envelope or transcript text.
pub(crate) fn store_hub_batch(raw: &Value) -> Result<()> {
    let expected: usize = raw["resourceSpans"]
        .as_array()
        .context("missing resourceSpans")?
        .iter()
        .flat_map(|r| r["scopeSpans"].as_array().into_iter().flatten())
        .filter_map(|s| s["spans"].as_array())
        .map(Vec::len)
        .sum();
    ensure!(
        (1..=MAX_BATCH_SPANS).contains(&expected),
        "invalid batch size"
    );
    let mut batch = TraceBatch::default();
    batch.ingest(raw, None);
    ensure!(expected == batch.span_count, "invalid or oversized trace");
    let mut bytes = Vec::new();
    for row in batch.traces.into_values() {
        serde_json::to_writer(&mut bytes, &row)?;
        bytes.push(b'\n');
    }
    ensure!(bytes.len() <= FILE_BYTES, "trace batch too large");
    let dir = keel::state_dir::for_home(&sessions::home()?)?.join("traces");
    let _lock = managed_fs::lock_directory(&dir, true)?;
    // Stop at the reader's byte budget. Only the operator can retire old files.
    for index in 0..SCAN_BYTES / FILE_BYTES {
        let path = dir.join(format!("keel-hub-{index}.jsonl"));
        let mut existing = if let Some(meta) = managed_fs::regular_file(&path)? {
            if meta.len() + bytes.len() as u64 > FILE_BYTES as u64 {
                continue;
            }
            managed_fs::read_prefix(&path, FILE_BYTES + 1)?
        } else {
            Vec::new()
        };
        if existing.len() + bytes.len() <= FILE_BYTES {
            existing.extend_from_slice(&bytes);
            return managed_fs::atomic_write(&path, &existing, None);
        }
    }
    anyhow::bail!("trace hub storage full")
}

const MAX_SESSIONS: usize = 50;

fn session_trace(session: sessions::TraceSession) -> Value {
    let id = format!("session-{}", keel::dispatch::sha256(session.id.as_bytes()));
    let time = |step: &sessions::TraceStep| step.timestamp.as_deref().and_then(utc_ms);
    let started = session.steps.iter().find_map(time);
    let duration = started
        .zip(session.steps.iter().rev().find_map(time))
        .map(|(start, end)| end.saturating_sub(start));
    let steps = session.steps.iter().map(|step| json!({
        "kind":step.kind, "name":step.tool.as_deref().unwrap_or(step.kind), "tool":step.tool,
        "start_ms":time(step).or(started)
    })).collect::<Vec<_>>();
    json!({"trace_id":id,"harness":session.harness,"timestamp_ms":started,
        "duration_ms":duration,"spans":steps})
}

fn local_list(limit: usize, project: Option<&str>, include_sessions: bool) -> Value {
    let Ok(home) = sessions::home() else {
        return json!({"status":"unavailable","traces":[]});
    };
    let mut rows = TraceBatch::local(&home).summaries();
    if include_sessions
        && project.is_none()
        && let Ok(sessions) = sessions::trace_sessions(&home, MAX_SESSIONS, MAX_SPANS, tool_label)
    {
        for session in sessions {
            let trace = session_trace(session);
            rows.push(summarize_trace(&trace, &trace_spans(&trace)).value);
        }
    }
    rows.retain(|row| project.is_none_or(|p| row["project"] == p));
    rows.sort_by(|a, b| {
        b["timestamp_ms"]
            .as_u64()
            .cmp(&a["timestamp_ms"].as_u64())
            .then_with(|| a["trace_id"].as_str().cmp(&b["trace_id"].as_str()))
    });
    rows.truncate(limit);
    json!({"status":"ok","traces":rows})
}

fn is_digest(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn local_story(id: &str, include_sessions: bool) -> Option<Value> {
    let home = sessions::home().ok()?;
    let batch = TraceBatch::local(&home);
    if let Some(trace) = batch.traces.get(id) {
        return Some(collapse_trace_story(trace));
    }
    if is_digest(id)
        && let Some((_, trace)) = batch
            .traces
            .iter()
            .find(|(key, _)| keel::dispatch::sha256(key.as_bytes()) == id)
    {
        return Some(collapse_trace_story(trace));
    }
    if include_sessions && (id.starts_with("session-") || is_digest(id)) {
        for session in sessions::trace_sessions(&home, MAX_SESSIONS, MAX_SPANS, tool_label).ok()? {
            let trace = session_trace(session);
            let key = trace["trace_id"].as_str()?;
            if key == id || (is_digest(id) && keel::dispatch::sha256(key.as_bytes()) == id) {
                return Some(collapse_trace_story(&trace));
            }
        }
    }
    None
}

pub(crate) fn backend(fleet: Option<&Fleet>) -> schema::TracingBackend {
    fleet
        .and_then(|f| f.topology.tracing.as_ref())
        .map_or(schema::TracingBackend::Local, |t| t.backend)
}

// The Hub exposes ingestion and health, with no remote trace read API.
// Only the machine hosting it can read its bounded on-disk inventory.
fn local_primary(fleet: Option<&Fleet>) -> bool {
    fleet.is_some_and(|f| {
        f.topology.tracing.as_ref().is_some_and(|t| {
            matches!(
                f.hosts[&t.primary_host].connection,
                schema::Connection::Local {}
            )
        })
    })
}

pub fn list_traces(fleet: Option<&Fleet>, limit: usize, project: Option<&str>) -> Value {
    use schema::TracingBackend::*;
    let source = backend(fleet);
    let limit = limit.clamp(1, 50);
    let mut result = match source {
        Mlflow => {
            let mut listing = mlflow_list(fleet, limit);
            if let Some(fleet) = fleet {
                let attempt = crate::tracing::latest_canary(fleet);
                listing["canary"] = verify_canary(fleet, attempt.as_ref());
            }
            listing
        }
        KeelHub if !local_primary(fleet) => json!({"status":"unavailable","traces":[]}),
        Local | KeelHub => local_list(limit, project, source == Local),
        Langfuse | Phoenix | Otlp => remote_read(fleet, None, limit),
    };
    result["source_backend"] = json!(source);
    filter_project(&mut result, project);
    result
}

/// Bounded digest inventory. A full remote page is explicitly incomplete.
pub(crate) fn retro_window(fleet: Option<&Fleet>, start: u64, end: u64) -> Value {
    const LIMIT: usize = 1000;
    let mut result = if backend(fleet) == schema::TracingBackend::Mlflow {
        let mut result = mlflow_list(fleet, LIMIT);
        if result["traces"]
            .as_array()
            .is_some_and(|rows| rows.len() >= LIMIT)
        {
            result["truncated"] = json!(true);
        }
        result
    } else {
        let read = || -> Result<Value> {
            let home = sessions::home()?;
            let path = home.join(".keel/traces");
            if managed_fs::directory(&path)?.is_none() {
                return Ok(json!({"status":"not_configured","traces":[]}));
            }
            let entries = managed_fs::complete_entries(&path, 512)?;
            let Some(entries) = entries else {
                return Ok(json!({"status":"ok","truncated":true,"traces":[]}));
            };
            let mut batch = TraceBatch::default();
            let mut remaining = SCAN_BYTES;
            let mut truncated = false;
            for entry in entries {
                let path = entry.path();
                if !path.extension().is_some_and(|ext| ext == "jsonl") {
                    continue;
                }
                let limit = FILE_BYTES.min(remaining);
                let bytes = managed_fs::read_prefix(&path, limit + 1)?;
                if bytes.len() > limit || batch.span_count >= MAX_BATCH_SPANS {
                    truncated = true;
                    break;
                }
                remaining = remaining.saturating_sub(bytes.len());
                for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
                    if batch.span_count >= MAX_BATCH_SPANS {
                        truncated = true;
                        break;
                    }
                    batch.ingest(&serde_json::from_slice::<Value>(line)?, None);
                }
            }
            truncated |= batch.traces.len() >= 256 || batch.span_count >= MAX_BATCH_SPANS;
            Ok(json!({"status":"ok","truncated":truncated,"traces":batch.summaries()}))
        };
        read().unwrap_or_else(|_| json!({"status":"source_unavailable","traces":[]}))
    };
    retro_filter_window(&mut result, start, end);
    result
}

pub(crate) fn retro_sessions(start: u64, end: u64) -> Value {
    let read = || -> Result<Value> {
        let home = sessions::home()?;
        let (sessions, truncated) =
            sessions::trace_sessions_coverage(&home, 256, MAX_SPANS, tool_label)?;
        let rows: Vec<_> = sessions
            .map(|session| {
                let trace = session_trace(session);
                let mut summary = summarize_trace(&trace, &trace_spans(&trace)).value;
                summary["timestamp_ms"] = trace["timestamp_ms"].clone();
                summary
            })
            .collect();
        Ok(json!({"status":"ok","truncated":truncated,"traces":rows}))
    };
    let mut result = read().unwrap_or_else(|_| json!({"status":"source_unavailable","traces":[]}));
    retro_filter_window(&mut result, start, end);
    result
}

fn retro_filter_window(result: &mut Value, start: u64, end: u64) {
    let undated = result["traces"].as_array().map_or(0, |rows| {
        rows.iter()
            .filter(|row| row["timestamp_ms"].as_u64().is_none())
            .count()
    });
    result["undated"] = json!(undated);
    if let Some(rows) = result["traces"].as_array_mut() {
        rows.retain(|row| {
            row["timestamp_ms"]
                .as_u64()
                .is_some_and(|time| time >= start && time < end)
        });
    }
}

pub fn get_trace_story(fleet: Option<&Fleet>, id: &str) -> Result<Value> {
    use schema::TracingBackend::*;
    ensure!(safe_id(id), "invalid trace_id");
    let source = backend(fleet);
    // Pinned links carry SHA-256 only. Resolve against at most one bounded
    // remote page. Raw 64-digit trace IDs remain valid when no digest matches.
    let inventory;
    let id = if !matches!(source, Local | KeelHub) && is_digest(id) {
        inventory = list_traces(fleet, 50, None);
        inventory["traces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(trace_id)
            .find(|key| keel::dispatch::sha256(key.as_bytes()) == id)
            .unwrap_or(id)
    } else {
        id
    };
    let mut story = match source {
        Mlflow => mlflow_story(fleet, id)?,
        KeelHub if !local_primary(fleet) => json!({"status":"unavailable"}),
        Local | KeelHub => {
            local_story(id, source == Local).unwrap_or_else(|| json!({"status":"unavailable"}))
        }
        Langfuse | Phoenix | Otlp => remote_read(fleet, Some(id), 1),
    };
    if story["status"].is_null() {
        story["status"] = json!("ok");
    }
    story["source_backend"] = json!(source);
    Ok(story)
}

fn remote_read(fleet: Option<&Fleet>, id: Option<&str>, limit: usize) -> Value {
    use schema::TracingBackend::*;
    let failure = |status: &str| {
        if id.is_some() {
            json!({"status":status})
        } else {
            json!({"status":status,"traces":[]})
        }
    };
    let Some((fleet, tracing)) = fleet.and_then(|f| Some((f, f.topology.tracing.as_ref()?))) else {
        return failure("unavailable");
    };
    let base = tracing
        .ui_url
        .as_ref()
        .or_else(|| {
            fleet
                .hosts
                .get(&tracing.primary_host)?
                .tracing_endpoint
                .as_ref()
        })
        .or(tracing.ingest_url.as_ref())
        .cloned()
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", tracing.port));
    let path = match (tracing.backend, id) {
        (Langfuse, None) => format!("/api/public/traces?limit={limit}"),
        (Langfuse, Some(id)) => format!("/api/public/traces/{id}"),
        (Phoenix, None) => format!("/v1/projects/default/traces?include_spans=true&limit={limit}"),
        (Phoenix, Some(id)) => format!("/v1/traces/{id}"),
        // OTLP has no standard query API. Only stores offering a JSON GET can answer.
        (Otlp, None) => format!("/v1/traces?limit={limit}"),
        (Otlp, Some(id)) => format!("/v1/traces/{id}"),
        _ => return failure("unavailable"),
    };
    let Ok((code, raw)) = fetch(&format!("{base}{path}"), false) else {
        return failure("unavailable");
    };
    if !(200..300).contains(&code) {
        let mut result = failure(service_status(code));
        if result["status"] == "auth_required" {
            result["setup_hint"] = json!(match tracing.backend {
                Langfuse =>
                    "Check Langfuse project credentials and reader access at the configured endpoint.",
                Phoenix =>
                    "Check the Phoenix API key and project permissions at the configured endpoint.",
                _ =>
                    "Check OTLP store authentication and JSON trace reader access at the configured endpoint.",
            });
        }
        return result;
    }
    let mut batch = TraceBatch::default();
    batch.ingest(&raw, id);
    if let Some(id) = id {
        return batch
            .traces
            .get(id)
            .map(collapse_trace_story)
            .unwrap_or_else(|| failure("unavailable"));
    }
    if batch.traces.is_empty()
        && !raw.is_array()
        && !["data", "resourceSpans", "traces", "results", "spans"]
            .iter()
            .any(|k| raw[*k].is_array())
    {
        return failure("unavailable");
    }
    let mut rows = batch.summaries();
    rows.sort_by_key(|r| std::cmp::Reverse(r["timestamp_ms"].as_u64()));
    rows.truncate(limit);
    json!({"status":"ok","traces":rows})
}

fn reader_credentials_rejected() -> bool {
    (credential("KEEL_MLFLOW_USERNAME", "MLFLOW_TRACKING_USERNAME").is_none()
        || credential("KEEL_MLFLOW_PASSWORD", "MLFLOW_TRACKING_PASSWORD").is_none())
        && credentials_file().is_err()
}

pub(crate) fn verify_canary(fleet: &Fleet, attempt: Option<&keel::canary::Attempt>) -> Value {
    let Some(sent) = attempt.filter(|a| a.accepted) else {
        return keel::canary::verification(attempt, &Value::Null);
    };
    let Some((base, experiment)) = endpoint(Some(fleet)) else {
        return keel::canary::verification(attempt, &json!({"status":"unconfigured"}));
    };
    if reader_credentials_rejected() {
        return keel::canary::verification(attempt, &json!({"status":"auth_required"}));
    }
    keel::canary::readback(sent, &base, &experiment, fetch)
}

fn mlflow_pages(
    base: &str,
    experiment: &str,
    limit: usize,
    mut read: impl FnMut(&str) -> Result<(u16, Value)>,
) -> Result<(u16, Value)> {
    let mut rows = Vec::new();
    let mut token = String::new();
    for _ in 0..10 {
        let size = limit.saturating_sub(rows.len()).clamp(1, 100);
        let mut url =
            format!("{base}/api/2.0/mlflow/traces?experiment_ids={experiment}&max_results={size}");
        if !token.is_empty() {
            url.push_str("&page_token=");
            url.push_str(&token);
        }
        let (code, raw) = read(&url)?;
        if code != 200 {
            return Ok((code, raw));
        }
        ensure!(
            raw["traces"].is_null() || raw["traces"].is_array(),
            "invalid MLflow traces response"
        );
        rows.extend(
            raw["traces"]
                .as_array()
                .into_iter()
                .flatten()
                .take(size)
                .cloned(),
        );
        let next = raw["next_page_token"].as_str().unwrap_or_default();
        if next.is_empty() {
            return Ok((200, json!({"traces":rows})));
        }
        ensure!(next.len() <= 4096, "MLflow page token too large");
        token = next.bytes().map(|byte| format!("%{byte:02X}")).collect();
        if rows.len() >= limit {
            break;
        }
    }
    Ok((200, json!({"traces":rows,"next_page_token":token})))
}

#[cfg(test)]
mod retro_reader_tests {
    use super::*;

    #[test]
    fn retro_mlflow_empty_pages_and_bound() -> Result<()> {
        let (_, empty) = mlflow_pages("https://example.invalid", "1", 1000, |_| {
            Ok((200, json!({})))
        })?;
        assert_eq!(empty["traces"], json!([]));
        let mut calls = 0;
        let (_, pages) = mlflow_pages("https://example.invalid", "1", 1000, |url| {
            calls += 1;
            assert!(url.contains("max_results=100"));
            Ok((
                200,
                if calls == 1 {
                    assert!(!url.contains("page_token"));
                    json!({"traces":[{"trace_id":"a"}],"next_page_token":"a+b"})
                } else {
                    assert!(url.contains("page_token=%61%2B%62"));
                    json!({"traces":[{"trace_id":"b"}]})
                },
            ))
        })?;
        assert_eq!(calls, 2);
        assert_eq!(pages["traces"].as_array().map(Vec::len), Some(2));
        let mut calls = 0;
        let (_, bounded) = mlflow_pages("https://example.invalid", "1", 1000, |_| {
            calls += 1;
            Ok((200, json!({"next_page_token":"repeat"})))
        })?;
        assert_eq!(calls, 10);
        assert!(
            bounded["next_page_token"]
                .as_str()
                .is_some_and(|token| !token.is_empty())
        );
        Ok(())
    }
}

pub(crate) fn mlflow_list(fleet: Option<&Fleet>, limit: usize) -> Value {
    let Some((base, experiment)) = endpoint(fleet) else {
        return json!({"status":"unconfigured","traces":[]});
    };
    if reader_credentials_rejected() {
        return json!({"status":"auth_required","note":"credentials file rejected","traces":[],"setup_hint":SETUP_HINT});
    }
    let Ok((code, raw)) = mlflow_pages(&base, &experiment, limit, |url| fetch(url, true)) else {
        return json!({"status":"unavailable","mlflow_ui_url":base,"traces":[]});
    };
    let traces = if code == 200 {
        raw["traces"]
            .as_array()
            .into_iter()
            .flatten()
            .take(limit)
            .filter_map(|row| {
                let trace = trace_body(row);
                let info = trace_info(trace);
                let id = trace_id(info)?;
                let mut summary = summarize_trace(info, &trace_spans(trace)).value;
                summary["mlflow_link"] = json!(format!("{base}/#/traces/{id}"));
                Some(summary)
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let incomplete = raw["next_page_token"]
        .as_str()
        .is_some_and(|token| !token.is_empty())
        || raw["traces"]
            .as_array()
            .is_some_and(|rows| rows.len() != traces.len());
    let mut result = json!({"status":service_status(code),"mlflow_ui_url":base,"traces":traces,
        "truncated":incomplete});
    if result["status"] == "auth_required" {
        result["setup_hint"] = json!(SETUP_HINT);
    }
    result
}

fn analytics(rows: &[Value]) -> Value {
    let mut durations = Vec::with_capacity(rows.len());
    let mut loops = 0;
    let mut errors = 0;
    let mut tools = BTreeMap::new();
    let mut harnesses = BTreeMap::new();
    let mut models = BTreeMap::new();
    for row in rows {
        let warning = usize::from(row["arize_loop_warning"] == true);
        loops += warning;
        errors += usize::from(row["state"] == "ERROR");
        if let Some(ms) = row["duration_ms"].as_u64() {
            durations.push(ms);
        }
        if let Some(failures) = row["failing_tools"].as_object() {
            for (tool, count) in failures {
                *tools.entry(tool).or_insert(0u64) += count.as_u64().unwrap_or(0);
            }
        }
        if let Some(harness) = row["harness"].as_str() {
            let entry = harnesses.entry(harness).or_insert((0, 0));
            entry.0 += 1;
            entry.1 += warning;
        }
        if let Some(model) = row["model"].as_str() {
            *models.entry(model).or_insert(0) += 1;
        }
    }
    durations.sort_unstable();
    // Nearest rank, so p95 includes the slowest trace on short pages.
    let percentile =
        |p: usize| durations.get((durations.len() * p).div_ceil(100).saturating_sub(1));
    let mut tools: Vec<_> = tools.into_iter().collect();
    tools.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let divisor = rows.len().max(1) as f64;
    json!({
        "total_traces":rows.len(),"loop_count":loops,"loop_rate":loops as f64/divisor,
        "error_count":errors,"error_rate":errors as f64/divisor,
        "p50_duration_ms":percentile(50),"p95_duration_ms":percentile(95),
        "top_failing_tools":tools.into_iter().take(10).map(|(tool,count)|json!({"tool":tool,"count":count})).collect::<Vec<_>>(),
        "by_harness":harnesses.into_iter().map(|(harness,(count,loop_count))|json!({"harness":harness,"count":count,"loop_count":loop_count})).collect::<Vec<_>>(),
        "by_model":models.into_iter().map(|(model,count)|json!({"model":model,"count":count})).collect::<Vec<_>>()
    })
}

pub fn filter_project(result: &mut Value, project: Option<&str>) {
    if let Some(project) = project
        && let Some(rows) = result["traces"].as_array_mut()
    {
        rows.retain(|row| row["project"].as_str() == Some(project));
    }
    if let Some(rows) = result["traces"].as_array() {
        result["analytics"] = analytics(rows);
    }
}

fn mlflow_story(fleet: Option<&Fleet>, id: &str) -> Result<Value> {
    let Some((base, _)) = endpoint(fleet) else {
        return Ok(json!({"status":"unconfigured"}));
    };
    if reader_credentials_rejected() {
        return Ok(
            json!({"status":"auth_required","note":"credentials file rejected","setup_hint":SETUP_HINT}),
        );
    }
    let response = fetch(&format!("{base}/api/3.0/mlflow/traces/{id}"), true).and_then(|pair| {
        if pair.0 == 404 {
            fetch(&format!("{base}/api/2.0/mlflow/traces/{id}"), true)
        } else {
            Ok(pair)
        }
    });
    let (code, raw) = match response {
        Ok(pair) => pair,
        Err(_) => return Ok(json!({"status":"unavailable"})),
    };
    if code != 200 {
        let mut result = json!({"status":service_status(code)});
        if result["status"] == "auth_required" {
            result["setup_hint"] = json!(SETUP_HINT);
        }
        return Ok(result);
    }
    let mut story = collapse_trace_story(&raw);
    story["status"] = json!("ok");
    story["trace_id"] = json!(id);
    story["mlflow_link"] = json!(format!("{base}/#/traces/{id}"));
    Ok(story)
}
// Tool identities are short identifiers or bounded command names, never
// arbitrary span titles, shell arguments, paths or transcript content.
pub(crate) fn tool_label(text: &str) -> Option<&str> {
    (text.len() <= 80
        && text.split(' ').count() <= 3
        && text
            .split(' ')
            .all(|part| valid_id(part) && !part.starts_with('-'))
        && display_label(text).is_some())
    .then_some(text)
}

fn display_label(text: &str) -> Option<String> {
    if text.len() > 128 {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if text.contains(['@', '\\'])
        || text.starts_with(['/', '~'])
        || text.contains("../")
        || [
            "tskey-",
            "xoxb-",
            "xoxp-",
            "token\"",
            "password\"",
            "secret\"",
            "authorization",
            "credential=",
            "access-key",
            "private key",
            "token:",
            "token ",
            "password ",
            "secret ",
            "/users/",
            " /",
            "/home/",
            "://",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return None;
    }
    crate::local_file::display_metadata(text, 128)
}

pub(crate) fn safe_id(id: &str) -> bool {
    valid_id(id) && display_label(id).is_some()
}

fn trace_body(raw: &Value) -> &Value {
    raw.get("trace")
        .filter(|trace| trace.is_object())
        .unwrap_or(raw)
}

fn trace_info(trace: &Value) -> &Value {
    ["trace_info", "info"]
        .iter()
        .find_map(|key| trace.get(*key).filter(|info| info.is_object()))
        .unwrap_or(trace)
}

fn trace_id(info: &Value) -> Option<&str> {
    ["trace_id", "traceId", "request_id", "id"]
        .iter()
        .find_map(|key| info[*key].as_str().filter(|id| safe_id(id)))
}

fn entry_value<'a>(entries: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(entries) = entries.as_array() {
        entries
            .iter()
            .take(128)
            .find(|entry| entry["key"].as_str() == Some(key))?
            .get("value")
    } else {
        entries.get(key)
    }
}

fn tag_value<'a>(row: &'a Value, key: &str) -> Option<&'a Value> {
    ["tags", "request_metadata", "trace_metadata", "metadata"]
        .iter()
        .find_map(|field| entry_value(&row[*field], key).filter(|value| !value.is_null()))
}

fn attribute<'a>(span: &'a Value, key: &str) -> Option<&'a Value> {
    let value = entry_value(&span["attributes"], key)?;
    if value.is_object() {
        [
            "stringValue",
            "intValue",
            "boolValue",
            "string_value",
            "int_value",
            "bool_value",
        ]
        .iter()
        .find_map(|key| value.get(*key))
    } else {
        Some(value)
    }
}

fn unsigned(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim_matches('"').parse().ok())
}

fn duration_ms(info: &Value) -> Option<u64> {
    ["duration_ms", "execution_time_ms", "execution_duration_ms"]
        .iter()
        .find_map(|key| unsigned(&info[*key]))
        .or_else(|| unsigned(&info["execution_duration"]))
        .or_else(|| {
            let seconds: f64 = info["execution_duration"]
                .as_str()?
                .strip_suffix('s')?
                .parse()
                .ok()?;
            let millis = (seconds * 1000.0).round();
            (millis.is_finite() && millis >= 0.0 && millis < u64::MAX as f64)
                .then_some(millis as u64)
        })
}

fn metadata_text(info: &Value, tags: &[&str], field: &str) -> Option<String> {
    tags.iter()
        .filter_map(|key| tag_value(info, key).or_else(|| attribute(info, key)))
        .chain(info.get(field))
        .filter_map(Value::as_str)
        .filter(|value| !matches!(field, "project" | "harness" | "skill") || valid_id(value))
        .find_map(display_label)
}

fn status_text(value: &Value) -> Option<&'static str> {
    let code = value
        .get("status_code")
        .or_else(|| value.get("code"))
        .unwrap_or(value);
    match code.as_str().map(str::to_ascii_uppercase).as_deref() {
        Some("OK" | "STATUS_CODE_OK") => Some("OK"),
        Some("ERROR" | "FAILED" | "FAILURE" | "STATUS_CODE_ERROR") => Some("ERROR"),
        Some("IN_PROGRESS" | "RUNNING") => Some("IN_PROGRESS"),
        Some("UNSET" | "STATUS_CODE_UNSET") => Some("UNSET"),
        _ => match unsigned(code) {
            Some(1) => Some("OK"),
            Some(2) => Some("ERROR"),
            Some(0) => Some("UNSET"),
            _ => None,
        },
    }
}

fn utc_ms(text: &str) -> Option<u64> {
    let (seconds, nanos) = crate::utc::timestamp(text)?;
    u64::try_from(seconds)
        .ok()?
        .checked_mul(1000)?
        .checked_add(u64::from(nanos / 1_000_000))
}

fn timestamp_ms(value: &Value) -> Option<u64> {
    unsigned(value).or_else(|| utc_ms(value.as_str()?))
}

fn error_text(raw: &Value) -> Option<&str> {
    [
        raw.get("error"),
        raw.get("error_message"),
        raw.get("statusMessage"),
        raw["status"].get("message"),
        attribute(raw, "error.message"),
        attribute(raw, "exception.message"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find(|s| !s.trim().is_empty())
}

fn error_signature(raw: &Value) -> String {
    if let Some(hash) = raw["error_signature"]
        .as_str()
        .filter(|text| text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return hash.to_owned();
    }
    let normalized: String = error_text(raw)
        .unwrap_or_default()
        .chars()
        .take(240)
        .filter(|ch| !ch.is_ascii_digit() && !ch.is_whitespace())
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    keel::dispatch::sha256(normalized.as_bytes())
}

fn span_failed(raw: &Value) -> bool {
    ["status", "status_code", "level", "state"]
        .iter()
        .any(|field| status_text(&raw[*field]) == Some("ERROR"))
        || raw["error"] == true
        || raw["error"].as_str().is_some_and(|s| !s.trim().is_empty())
        || raw["error_message"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        || attribute(raw, "error.message")
            .and_then(Value::as_str)
            .is_some_and(|error| !error.trim().is_empty())
}

struct Span<'a> {
    raw: &'a Value,
    tool: Option<&'a str>,
    kind: Option<&'static str>,
    start: u64,
    duration: u64,
    retries: u64,
}

impl<'a> Span<'a> {
    fn read(raw: &'a Value) -> Self {
        let name = ["name", "tool", "tool_name", "label"]
            .iter()
            .find_map(|key| raw[*key].as_str())
            .unwrap_or("Step");
        let lower = name.to_ascii_lowercase();
        let span_type = attribute(raw, "mlflow.spanType")
            .or_else(|| attribute(raw, "openinference.span.kind"))
            .or_else(|| raw.get("kind"))
            .or_else(|| raw.get("type"))
            .or_else(|| raw.get("span_kind"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_matches('"');
        let operation = attribute(raw, "gen_ai.operation.name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_matches('"');
        let tool = attribute(raw, "gen_ai.tool.name")
            .or_else(|| attribute(raw, "tool.name"))
            .or_else(|| raw.get("tool"))
            .or_else(|| raw.get("tool_name"))
            .and_then(Value::as_str)
            .map(|value| value.trim_matches('"'))
            .or_else(|| {
                (span_type.eq_ignore_ascii_case("tool") || operation == "execute_tool")
                    .then_some(name)
            })
            .filter(|value| !value.eq_ignore_ascii_case("tool"))
            .and_then(tool_label);
        let kind = if matches!(lower.as_str(), "retry" | "tool retry" | "retry_loop")
            || span_type.eq_ignore_ascii_case("retry_loop")
        {
            Some("retry_loop")
        } else if tool.is_some() || span_type.eq_ignore_ascii_case("tool") {
            Some("tool")
        } else if span_failed(raw) {
            Some("error")
        } else if lower.contains("llm")
            || lower.contains("model")
            || span_type.eq_ignore_ascii_case("llm")
            || matches!(
                operation,
                "chat" | "text_completion" | "generate_content" | "embeddings"
            )
        {
            Some("llm")
        } else if lower.contains("prompt") || span_type == "prompt" {
            Some("prompt")
        } else if lower.contains("answer") || span_type == "answer" {
            Some("answer")
        } else {
            None
        };
        let nanos = |keys: &[&str]| keys.iter().find_map(|key| unsigned(&raw[*key]));
        let start_ns = nanos(&["startTimeUnixNano", "start_time_unix_nano", "start_time"]);
        let end_ns = nanos(&["endTimeUnixNano", "end_time_unix_nano", "end_time"]);
        let start = unsigned(&raw["start_time_ms"])
            .or_else(|| unsigned(&raw["start_ms"]))
            .or_else(|| start_ns.map(|ns| ns / 1_000_000))
            .or_else(|| timestamp_ms(&raw["start_time"]))
            .or_else(|| timestamp_ms(&raw["startTime"]))
            .or_else(|| timestamp_ms(&raw["timestamp_ms"]))
            .unwrap_or(0);
        let duration = unsigned(&raw["duration_ms"])
            .or_else(|| unsigned(&raw["end_time_ms"]).map(|end| end.saturating_sub(start)))
            .or_else(|| Some(end_ns?.saturating_sub(start_ns?) / 1_000_000))
            .or_else(|| {
                timestamp_ms(&raw["end_time"])
                    .or_else(|| timestamp_ms(&raw["endTime"]))
                    .map(|end| end.saturating_sub(start))
            })
            .unwrap_or(0);
        let retries = unsigned(&raw["retry_count"])
            .or_else(|| unsigned(attribute(raw, "retry_count")?))
            .unwrap_or(u64::from(kind == Some("retry_loop")));
        Self {
            raw,
            tool,
            kind,
            start,
            duration,
            retries,
        }
    }

    fn label(&self) -> &str {
        self.tool.or(self.kind).unwrap_or("span")
    }

    fn step(&self, index: usize, total: u64) -> Option<Value> {
        let span = self.raw;
        let id = ["span_id", "spanId"]
            .iter()
            .find_map(|key| span[*key].as_str().filter(|id| safe_id(id)))
            .or_else(|| span["context"]["span_id"].as_str().filter(|id| safe_id(id)))
            .map_or_else(|| format!("step-{index}"), str::to_owned);
        let status = if span_failed(span) {
            Some("ERROR")
        } else {
            status_text(&span["status"])
        }
        .unwrap_or("OK")
        .to_ascii_lowercase();
        Some(json!({
            "step_id":id, "kind":self.kind?, "label":self.label(),
            "start_ms":self.start, "duration_ms":self.duration,
            "pct_of_total":(self.duration as f64 * 100.0 / total.max(1) as f64).round(),
            "status":status, "retry_count":self.retries, "preview":""
        }))
    }
}

fn span_list<'a>(raw: &'a Value, out: &mut Vec<Span<'a>>, depth: usize) {
    if depth > 16 || out.len() >= MAX_SPANS {
        return;
    }
    if let Some(rows) = raw.as_array() {
        for row in rows {
            if out.len() >= MAX_SPANS {
                break;
            }
            span_list(row, out, depth + 1);
        }
    } else {
        if ["name", "span_id", "spanId", "tool", "tool_name", "label"]
            .iter()
            .any(|key| raw.get(*key).is_some())
        {
            out.push(Span::read(raw));
        }
        for key in ["spans", "children"] {
            if let Some(child) = raw.get(key) {
                span_list(child, out, depth + 1);
            }
        }
    }
}

fn trace_spans(trace: &Value) -> Vec<Span<'_>> {
    let mut spans = Vec::new();
    let data = ["trace_data", "data"]
        .iter()
        .find_map(|key| trace[*key].get("spans"));
    if let Some(raw) = data.or_else(|| trace.get("spans")) {
        span_list(raw, &mut spans, 0);
        spans.sort_by_key(|span| span.start);
    }
    spans
}

#[derive(Default)]
struct SpanStats {
    duration: u64,
    tool_calls: u64,
    retry_count: u64,
    consecutive_retries: u64,
    retry_duration: u64,
    tool_run: u64,
    repeated_tool: Option<String>,
    failing_tools: BTreeMap<String, usize>,
    failed: bool,
}

impl SpanStats {
    fn measure(spans: &[Span<'_>]) -> Self {
        let mut stats = Self::default();
        let mut last_tool = None;
        let mut tool_run = 0;
        let mut retry_run: u64 = 0;
        let mut end = 0;
        for span in spans {
            end = end.max(span.start.saturating_add(span.duration));
            stats.retry_count = stats.retry_count.saturating_add(span.retries);
            if span.retries > 0 {
                retry_run = retry_run.saturating_add(span.retries);
                stats.consecutive_retries = stats.consecutive_retries.max(retry_run);
                stats.retry_duration = stats.retry_duration.saturating_add(span.duration);
            } else {
                retry_run = 0;
            }
            let failed = span_failed(span.raw) || span.kind == Some("error");
            stats.failed |= failed;
            if let Some(tool) = span.tool {
                if failed && let Some(label) = display_label(tool) {
                    *stats.failing_tools.entry(label).or_default() += 1;
                }
                stats.tool_calls += 1;
                tool_run = if span.tool == last_tool {
                    tool_run + 1
                } else {
                    1
                };
                if tool_run > stats.tool_run {
                    stats.tool_run = tool_run;
                    stats.repeated_tool = display_label(tool);
                }
            } else {
                tool_run = 0;
            }
            last_tool = span.tool;
        }
        stats.duration = spans
            .first()
            .map_or(0, |first| end.saturating_sub(first.start));
        stats
    }
}

// Compare only stable labels, failure state and error signatures. Error text is never emitted.
fn loop_fingerprint(
    spans: &[Span<'_>],
    stats: &SpanStats,
    consecutive: u64,
    retry_percent: u64,
) -> Value {
    let fingerprint = |kind: &str, tools: Vec<String>, count: u64, detail: String| json!({"detected":kind!="none","kind":kind,"cycle_tools":tools,"repeated_count":count,"detail":detail});
    if consecutive >= 5 {
        return fingerprint(
            "consecutive_retry",
            vec![],
            consecutive,
            format!("{consecutive} consecutive retries"),
        );
    }
    if stats.tool_run >= 5 {
        return fingerprint(
            "tool_thrash",
            stats.repeated_tool.iter().cloned().collect(),
            stats.tool_run,
            format!("Same tool called {} times in a row", stats.tool_run),
        );
    }

    let mut previous = [None, None];
    let mut run = 0;
    let mut longest = 0;
    let mut cycle = None;
    for span in spans {
        let Some(tool) = span.tool.and_then(display_label) else {
            previous = [None, None];
            run = 0;
            continue;
        };
        let failed = span_failed(span.raw);
        let signature = failed.then(|| error_signature(span.raw));
        let key = (tool.to_ascii_lowercase(), failed, signature);
        if let [Some((first, _)), Some((second, _))] = &previous
            && first == &key
            && second != &key
        {
            run += 1;
        } else {
            run = 0;
        }
        previous.rotate_left(1);
        previous[1] = Some((key, tool));
        if run >= 2
            && run % 2 == 0
            && run > longest
            && let [Some((_, a)), Some((_, b))] = &previous
        {
            longest = run;
            cycle = Some((a.clone(), b.clone()));
        }
    }
    if let Some((a, b)) = cycle {
        let count = longest / 2 + 1;
        let detail = format!("Alternating {a} -> {b} repeated {count}x without state change");
        return fingerprint("alternating_cycle", vec![a, b], count, detail);
    }
    if retry_percent > 40 {
        return fingerprint(
            "consecutive_retry",
            vec![],
            stats.retry_count,
            format!("Retries took {retry_percent}% of total duration"),
        );
    }
    fingerprint("none", vec![], 0, String::new())
}

struct TraceSummary {
    value: Value,
    duration: u64,
    retry_percent: u64,
}

fn summarize_trace(info: &Value, spans: &[Span<'_>]) -> TraceSummary {
    let skill =
        metadata_text(info, &["agent.kit.skill", "skill.name"], "skill").filter(|s| safe_id(s));
    let project = metadata_text(info, &["agent.kit.project"], "project");
    let harness = metadata_text(info, &["agent.kit.harness", "service.name"], "harness");
    let model = metadata_text(info, &["agent.kit.model", "gen_ai.request.model"], "model");
    let host = metadata_text(
        info,
        &["agent.kit.machine", "agent.kit.origin.host", "host.name"],
        "host",
    );
    let title = tag_value(info, "mlflow.traceName")
        .and_then(Value::as_str)
        .into_iter()
        .chain(info["name"].as_str())
        .filter(|name| safe_id(name))
        .map(str::to_owned)
        .find(|title| !title.eq_ignore_ascii_case("trace"))
        .unwrap_or_else(
            || match (project.as_deref(), harness.as_deref(), model.as_deref()) {
                (Some(project), Some(harness), _) => format!("{project} · {harness}"),
                (_, Some(harness), Some(model)) => format!("{harness} ({model})"),
                (Some(label), _, _) | (_, Some(label), _) | (_, _, Some(label)) => label.to_owned(),
                _ => "Trace".to_owned(),
            },
        );
    let state = status_text(&info["state"]).or_else(|| status_text(&info["status"]));
    let sli = |key: &str| {
        info.get(key)
            .filter(|value| !value.is_null())
            .or_else(|| tag_value(info, key))
            .or_else(|| tag_value(info, &format!("agent.kit.{key}")))
    };
    let count = |key: &str| sli(key).and_then(unsigned).unwrap_or(0);
    let mlflow_span_count = tag_value(info, "mlflow.trace.sizeStats")
        .and_then(Value::as_str)
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .and_then(|stats| unsigned(&stats["num_spans"]))
        .unwrap_or(0);
    let stats = SpanStats::measure(spans);
    let duration = duration_ms(info).unwrap_or(stats.duration);
    let retry_percent = (((stats.retry_duration as u128 * 100) / duration.max(1) as u128).min(100)
        as u64)
        .max(count("retry_percent"))
        .min(100);
    let consecutive = stats
        .consecutive_retries
        .max(count("max_consecutive_retries"));
    let reported_warning = sli("arize_loop_warning").is_some_and(|value| {
        value.as_bool() == Some(true)
            || value
                .as_str()
                .is_some_and(|text| text.eq_ignore_ascii_case("true"))
    });
    let state = if stats.failed || span_failed(info) {
        "ERROR"
    } else {
        state.unwrap_or("unknown")
    };
    let fingerprint = loop_fingerprint(spans, &stats, consecutive, retry_percent);
    let warning = reported_warning || fingerprint["detected"] == true;
    let timestamp = timestamp_ms(&info["timestamp_ms"])
        .or_else(|| timestamp_ms(&info["request_time"]))
        .or_else(|| timestamp_ms(&info["timestamp"]))
        .or_else(|| spans.first().map(|span| span.start));
    TraceSummary {
        value: json!({
            "trace_id":trace_id(info),
            "timestamp_ms":timestamp, "failing_tools":stats.failing_tools,
            "loop_fingerprint":fingerprint,
            "duration_ms":duration, "state":state, "project":project, "harness":harness,
            "model":model, "host":host, "skill":skill, "summary_title":title,
            "span_count":count("span_count").max(mlflow_span_count).max(spans.len() as u64),
            "tool_calls":count("tool_calls").max(stats.tool_calls),
            "retry_count":count("retry_count").max(stats.retry_count),
            "max_consecutive_retries":consecutive, "max_consecutive_tool_calls":stats.tool_run,
            "arize_loop_warning":warning
        }),
        duration,
        retry_percent,
    }
}

pub fn collapse_trace_story(raw: &Value) -> Value {
    let trace = trace_body(raw);
    let spans = trace_spans(trace);
    let TraceSummary {
        mut value,
        duration,
        retry_percent,
    } = summarize_trace(trace_info(trace), &spans);
    let steps: Vec<_> = spans
        .iter()
        .enumerate()
        .filter_map(|(index, span)| span.step(index, duration))
        .collect();
    let slowest = steps
        .iter()
        .filter(|step| step["duration_ms"].as_u64() > Some(0))
        .max_by_key(|step| step["duration_ms"].as_u64());
    value["slowest_step_id"] = slowest.map_or(Value::Null, |step| step["step_id"].clone());
    let headline = if let Some(retries) = value["max_consecutive_retries"]
        .as_u64()
        .filter(|&count| count > 0)
        && retry_percent > 0
    {
        format!("{retries} consecutive retries took {retry_percent}% of total duration")
    } else if value["arize_loop_warning"] == true {
        "Repeated tool calls or retries detected".to_owned()
    } else {
        format!(
            "{} spans ({:.1}s)",
            value["span_count"],
            duration as f64 / 1000.0
        )
    };
    value["steps"] = json!(steps);
    value["headline"] = json!(headline);
    value["mlflow_link"] = Value::Null;
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn story_collapses_wrappers_and_redacts_secrets() {
        let raw = json!({"trace":{"spans":[
            {"name":"wrapper","start_ms":0,"duration_ms":1000,"children":[
                {"name":"prompt","span_id":"p","start_ms":0,"duration_ms":100,"preview":format!("key sk-{}", "synthetic")},
                {"name":"tool retry","span_id":"r","start_ms":100,"duration_ms":600,"retry_count":5,"preview":format!("Bearer {}", "synthetic")},
                {"name":"answer","span_id":"a","start_ms":700,"duration_ms":300}
            ]}
        ]}});
        let story = collapse_trace_story(&raw);
        assert_eq!(story["steps"].as_array().map(Vec::len), Some(3));
        assert_eq!(story["slowest_step_id"], "r");
        assert_eq!(story["arize_loop_warning"], true);
        assert!(!story.to_string().contains("synthetic"));
    }
}
