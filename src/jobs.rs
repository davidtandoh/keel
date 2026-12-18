//! File-backed, detached, typed Keel jobs.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{control, managed_fs, sessions};
use keel::job_wait::{terminate_group, timed_wait};

const RECORD_BYTES: usize = 16 * 1024;
const MAX_LOG_BYTES: usize = 4 * 1024 * 1024;
// A model audit must finish even when its CLI stops responding.
const EVAL_TIMEOUT: Duration = Duration::from_secs(120);
// A headless worker has a finite lease so abandoned runs do not persist.
const WORKER_TIMEOUT: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Kind {
    TracingCanary {
        config: PathBuf,
    },
    CheckPins {
        config: Option<PathBuf>,
    },
    BackpassDataset {
        out_dir: PathBuf,
        expected_sha256: String,
    },
    ProjectEval {
        project: PathBuf,
        slug: String,
        agent: Agent,
    },
    WorkerDispatch {
        agent: Agent,
        cwd: PathBuf,
        prompt: String,
        profile_config_dir: Option<PathBuf>,
        #[serde(default)]
        remote_identity: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Codex,
    Claude,
}

impl Agent {
    fn binary(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub job_id: String,
    pub kind: String,
    pub status: String,
    pub pid: Option<u32>,
    pub pgid: Option<u32>,
    pub command_preview: String,
    pub cwd: Option<PathBuf>,
    pub worktree: Option<PathBuf>,
    pub started_utc: Option<String>,
    pub finished_utc: Option<String>,
    pub exit_code: Option<i32>,
    pub session_id: Option<String>,
    pub resume_command: Option<String>,
    pub log_path: PathBuf,
}

#[derive(Subcommand)]
pub enum JobCommand {
    List {
        #[arg(long)]
        json: bool,
    },
    Logs {
        job_id: String,
        #[arg(long, default_value_t = 8192)]
        tail_bytes: usize,
        #[arg(long)]
        json: bool,
    },
    Cancel {
        job_id: String,
        #[arg(long)]
        json: bool,
    },
}

impl JobCommand {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::List { json } | Self::Logs { json, .. } | Self::Cancel { json, .. } => *json,
        }
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let state = state_dir()?;
        let value = match self {
            Self::List { .. } => json!({"jobs": list(&state, 128)?}),
            Self::Logs {
                job_id, tail_bytes, ..
            } => json!({"job_id": job_id, "log": logs(&state, &job_id, tail_bytes)?}),
            Self::Cancel { job_id, .. } => json!(cancel(&state, &job_id)?),
        };
        crate::json(out, &value)?;
        Ok(ExitCode::SUCCESS)
    }
}

pub fn state_dir() -> Result<PathBuf> {
    let home = managed_fs::absolute(&sessions::home()?)?;
    managed_fs::check_directory(&home)?;
    Ok(home.join(".keel"))
}

pub fn valid_id(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn new_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn now() -> Result<String> {
    let time = SystemTime::now().duration_since(UNIX_EPOCH)?;
    crate::utc::format_timestamp((time.as_secs() as i64, time.subsec_nanos()))
        .context("timestamp out of range")
}

fn workspace_dir(path: &Path) -> Result<PathBuf> {
    let path = managed_fs::absolute(path)?;
    let workspace = managed_fs::absolute(&sessions::home()?.join("workspace"))?;
    ensure!(
        path.starts_with(&workspace) && path != workspace,
        "directory must be under HOME/workspace"
    );
    ensure!(
        managed_fs::directory(&path)?.is_some(),
        "workspace directory does not exist"
    );
    Ok(path)
}

pub fn validate_kind(kind: &Kind, state: &Path) -> Result<()> {
    match kind {
        Kind::TracingCanary { config } => {
            managed_fs::regular_file(config)?.context("config file missing")?;
        }
        Kind::CheckPins {
            config: Some(config),
        } => {
            managed_fs::regular_file(config)?.context("config file missing")?;
        }
        Kind::CheckPins { config: None } => {}
        Kind::BackpassDataset {
            out_dir,
            expected_sha256,
        } => {
            ensure!(
                expected_sha256.len() == 64
                    && expected_sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid eval digest"
            );
            ensure!(
                out_dir.starts_with(state.join("datasets")),
                "dataset output must be under state datasets"
            );
            managed_fs::check_directory(out_dir)?;
        }
        Kind::ProjectEval { project, slug, .. } => {
            ensure!(valid_slug(slug), "invalid project slug");
            ensure!(
                workspace_dir(project)? == *project,
                "project path must be absolute"
            );
        }
        Kind::WorkerDispatch {
            cwd,
            prompt,
            profile_config_dir,
            remote_identity,
            ..
        } => {
            ensure!(workspace_dir(cwd)? == *cwd, "cwd must be absolute");
            ensure!(
                !prompt.is_empty() && prompt.len() <= 4000 && !prompt.contains('\0'),
                "prompt must have 1..4000 bytes"
            );
            if let Some(dir) = profile_config_dir {
                if remote_identity.is_some()
                    && dir.to_str().is_some_and(|text| text.starts_with("~/"))
                {
                    let value = dir.to_str().context("invalid remote profile config")?;
                    ensure!(
                        value.len() <= 128
                            && !value.contains("..")
                            && value[2..].bytes().all(|byte| byte.is_ascii_alphanumeric()
                                || matches!(byte, b'.' | b'_' | b'-' | b'/')),
                        "invalid remote profile config"
                    );
                } else {
                    let home = managed_fs::absolute(&sessions::home()?)?;
                    let dir = managed_fs::absolute(dir)?;
                    ensure!(
                        dir.starts_with(&home) && dir != home,
                        "profile config must be under HOME"
                    );
                    ensure!(
                        managed_fs::directory(&dir)?.is_some(),
                        "profile config directory missing"
                    );
                }
            }
            if let Some(identity) = remote_identity {
                ensure!(
                    crate::schema::valid_ssh(identity),
                    "invalid remote identity"
                );
            }
        }
    }
    Ok(())
}

pub fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn preview(kind: &Kind) -> String {
    match kind {
        Kind::TracingCanary { config } => {
            format!("keel tracing canary --config {} --apply", config.display())
        }
        Kind::CheckPins { config } => format!(
            "keel doctor {} --json",
            config
                .as_ref()
                .map_or(String::new(), |p| format!("--config {} ", p.display()))
        ),
        Kind::BackpassDataset {
            out_dir,
            expected_sha256,
        } => format!(
            "keel retro dataset --frozen-findings --expected-sha256 {expected_sha256} --apply --out-dir {}",
            out_dir.display()
        ),
        Kind::ProjectEval { agent, project, .. } => format!(
            "{} read-only semantic audit in {}",
            agent.binary(),
            project.display()
        ),
        Kind::WorkerDispatch { agent, cwd, .. } => format!(
            "{} headless worker in {} (prompt redacted)",
            agent.binary(),
            cwd.display()
        ),
    }
}

fn kind_name(kind: &Kind) -> &'static str {
    match kind {
        Kind::TracingCanary { .. } => "tracing_canary",
        Kind::CheckPins { .. } => "check_pins",
        Kind::BackpassDataset { .. } => "backpass_dataset",
        Kind::ProjectEval { .. } => "project_eval",
        Kind::WorkerDispatch { .. } => "worker_dispatch",
    }
}

fn job_path(state: &Path, id: &str) -> Result<PathBuf> {
    ensure!(valid_id(id), "invalid job_id");
    let dir = state.join("jobs").join(id);
    managed_fs::check_directory(&dir)?;
    Ok(dir)
}

fn save(dir: &Path, job: &Job) -> Result<()> {
    managed_fs::atomic_write(&dir.join("job.json"), &serde_json::to_vec(job)?, None)
}

fn load(dir: &Path) -> Result<Job> {
    let bytes = managed_fs::read_prefix(&dir.join("job.json"), RECORD_BYTES + 1)?;
    ensure!(bytes.len() <= RECORD_BYTES, "job record too large");
    let job: Job = serde_json::from_slice(&bytes)?;
    ensure!(
        dir.file_name().and_then(|name| name.to_str()) == Some(job.job_id.as_str()),
        "job ID mismatch"
    );
    ensure!(
        job.log_path == dir.join("output.log"),
        "job log path mismatch"
    );
    Ok(job)
}

pub fn spawn(state: &Path, kind: Kind) -> Result<Job> {
    spawn_after_admission(state, kind, None, || Ok(()))
}

pub fn spawn_after_admission(
    state: &Path,
    kind: Kind,
    config: Option<&Path>,
    before_create: impl FnOnce() -> Result<()>,
) -> Result<Job> {
    managed_fs::check_directory(state)?;
    validate_kind(&kind, state)?;
    let _admission = if matches!(kind, Kind::WorkerDispatch { .. }) {
        Some(crate::run::admit(
            state,
            config,
            crate::run::Policy::Standard,
        )?)
    } else {
        None
    };
    // Consume a confirmed plan only once the worker can launch. Keep the
    // admission guard through spawn so a second probe cannot burn the plan.
    before_create()?;
    let jobs = state.join("jobs");
    let _lock = managed_fs::lock_directory(&jobs, true)?;
    let id = new_id()?;
    let dir = jobs.join(&id);
    fs::create_dir(&dir)?;
    let _job_lock = managed_fs::lock_directory(&dir, false)?;
    let log_path = dir.join("output.log");
    let log = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&log_path)?;
    let cwd = match &kind {
        Kind::ProjectEval { project, .. } => Some(project.clone()),
        Kind::WorkerDispatch { cwd, .. } => Some(cwd.clone()),
        _ => None,
    };
    let job = Job {
        job_id: id.clone(),
        kind: kind_name(&kind).into(),
        status: "queued".into(),
        pid: None,
        pgid: None,
        command_preview: preview(&kind),
        cwd: cwd.clone(),
        worktree: cwd,
        started_utc: None,
        finished_utc: None,
        exit_code: None,
        session_id: None,
        resume_command: None,
        log_path,
    };
    managed_fs::atomic_write(&dir.join("spec.json"), &serde_json::to_vec(&kind)?, None)?;
    save(&dir, &job)?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("_run-job")
        .arg(&id)
        .env("KEEL_JOB_STATE_DIR", state)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .process_group(0);
    let child = command.spawn().context("spawn detached job runner")?;
    let mut running = job;
    running.pid = Some(child.id());
    running.status = "running".into();
    running.started_utc = Some(now()?);
    save(&dir, &running)?;
    Ok(running)
}

fn command_for(kind: &Kind) -> Result<Command> {
    let mut command = match kind {
        Kind::TracingCanary { .. } | Kind::CheckPins { .. } | Kind::BackpassDataset { .. } => {
            Command::new(std::env::current_exe()?)
        }
        Kind::ProjectEval { agent, .. } | Kind::WorkerDispatch { agent, .. } => {
            Command::new(agent.binary())
        }
    };
    command.env("HOME", sessions::home()?);
    match kind {
        Kind::TracingCanary { config } => {
            command
                .args(["tracing", "canary", "--config"])
                .arg(config)
                .arg("--apply");
        }
        Kind::CheckPins { config } => {
            command.args(["doctor", "--json"]);
            if let Some(config) = config {
                command.arg("--config").arg(config);
            }
        }
        Kind::BackpassDataset {
            out_dir,
            expected_sha256,
        } => {
            command
                .args(["retro", "dataset", "--frozen-findings", "--expected-sha256"])
                .arg(expected_sha256)
                .args(["--apply", "--out-dir"])
                .arg(out_dir);
        }
        Kind::ProjectEval { project, agent, .. } => {
            command.current_dir(project);
            let prompt = "Audit this project's context hub and Stage 0 foundations. Return concise JSON with findings and evidence. Read files only; do not modify anything.";
            match agent {
                Agent::Codex => {
                    command.args([
                        "exec",
                        "--sandbox",
                        "read-only",
                        "--skip-git-repo-check",
                        "--json",
                        prompt,
                    ]);
                }
                Agent::Claude => {
                    command.args([
                        "-p",
                        "--tools",
                        "Read,Glob,Grep",
                        "--permission-mode",
                        "plan",
                        "--permission-prompts",
                        "none",
                        "--output-format",
                        "json",
                        prompt,
                    ]);
                }
            }
        }
        Kind::WorkerDispatch {
            agent,
            cwd,
            prompt,
            profile_config_dir,
            remote_identity,
        } => {
            let args: Vec<&str> = match agent {
                Agent::Codex => vec!["exec", "--full-auto", "--json", prompt],
                Agent::Claude => vec![
                    "-p",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--permission-mode",
                    "acceptEdits",
                    "--permission-prompts",
                    "none",
                    prompt,
                ],
            };
            if let Some(identity) = remote_identity {
                let mut line = format!(
                    "cd {} && ",
                    crate::process::shell_word(&cwd.display().to_string())
                );
                if let Some(dir) = profile_config_dir {
                    line.push_str(match agent {
                        Agent::Claude => "CLAUDE_CONFIG_DIR=",
                        Agent::Codex => "CODEX_HOME=",
                    });
                    if let Some(rest) = dir.to_str().and_then(|text| text.strip_prefix("~/")) {
                        line.push_str("\"$HOME\"/");
                        line.push_str(&crate::process::shell_word(rest));
                    } else {
                        line.push_str(&crate::process::shell_word(&dir.display().to_string()));
                    }
                    line.push(' ');
                }
                line.push_str(&crate::process::shell_word(agent.binary()));
                for arg in args {
                    line.push(' ');
                    line.push_str(&crate::process::shell_word(arg));
                }
                command = keel::ssh::ssh_command(identity, 5, &line)?;
            } else {
                command.current_dir(cwd).args(args);
                if let Some(dir) = profile_config_dir {
                    command.env(
                        match agent {
                            Agent::Claude => "CLAUDE_CONFIG_DIR",
                            Agent::Codex => "CODEX_HOME",
                        },
                        dir,
                    );
                }
            }
        }
    }
    Ok(command)
}

fn local_worker(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::WorkerDispatch {
            remote_identity: None,
            ..
        }
    )
}

fn load_kind(state: &Path, dir: &Path) -> Result<Kind> {
    let bytes = managed_fs::read_prefix(&dir.join("spec.json"), RECORD_BYTES + 1)?;
    ensure!(bytes.len() <= RECORD_BYTES, "job spec too large");
    let kind: Kind = serde_json::from_slice(&bytes)?;
    validate_kind(&kind, state)?;
    Ok(kind)
}

fn runner_state() -> Result<PathBuf> {
    let state = std::env::var_os("KEEL_JOB_STATE_DIR").context("missing job state directory")?;
    managed_fs::absolute(Path::new(&state))
}

pub fn exec_worker(id: &str, scoped: bool) -> Result<ExitCode> {
    let state = runner_state()?;
    let dir = job_path(&state, id)?;
    let (kind, pgid) = {
        // The parent publishes the PGID before releasing this job lock.
        let _lock = managed_fs::lock_directory(&dir, false)?;
        let job = load(&dir)?;
        ensure!(job.status == "running", "job is not active");
        let kind = load_kind(&state, &dir)?;
        ensure!(local_worker(&kind), "local worker spec required");
        (kind, job.pgid.context("missing assigned group")?)
    };
    crate::worker_leases::exec(
        &state,
        id,
        pgid,
        scoped,
        WORKER_TIMEOUT,
        command_for(&kind)?,
    )
}

pub fn run_job(id: &str) -> Result<ExitCode> {
    let state = runner_state()?;
    let dir = job_path(&state, id)?;
    let kind = load_kind(&state, &dir)?;
    let lock = managed_fs::lock_directory(&dir, false)?;
    let mut job = load(&dir)?;
    if job.status == "cancelled" {
        return Ok(ExitCode::SUCCESS);
    }
    ensure!(
        job.status == "running" || job.status == "queued",
        "job is not runnable"
    );
    managed_fs::regular_file(&job.log_path)?.context("job log missing")?;
    let log = OpenOptions::new()
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&job.log_path)?;
    let managed = local_worker(&kind);
    ensure!(!managed || job.pgid.is_none(), "worker already assigned");
    // Manual cancellation waits on this lock for the runner to reap its child.
    let lease = managed_fs::open_regular(&dir.join("spec.json"))?;
    lease.lock()?;
    let child = (|| -> Result<_> {
        let mut command = if managed {
            crate::worker_leases::launch_command(id)?
        } else {
            command_for(&kind)?
        };
        let _admission = if matches!(kind, Kind::WorkerDispatch { .. }) {
            let admission = control::lock_private_directory(&state)?;
            control::read(&state)?.ensure_dispatch_allowed()?;
            Some(admission)
        } else {
            None
        };
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .process_group(0)
            .spawn()?;
        job.pgid = Some(child.id());
        if let Err(error) = save(&dir, &job) {
            let _ = timed_wait(child, Duration::ZERO);
            return Err(error);
        }
        Ok(child)
    })();
    drop(lock);
    let result = child.and_then(|child| {
        if managed {
            return crate::worker_leases::wait(&state, id, child, WORKER_TIMEOUT);
        }
        timed_wait(
            child,
            match kind {
                Kind::ProjectEval { .. } => EVAL_TIMEOUT,
                _ => WORKER_TIMEOUT,
            },
        )
    });
    drop(lease);
    let result = if managed {
        crate::worker_leases::reap(&state, Some(id), None, true).and_then(|report| {
            ensure!(
                report.errors.is_empty(),
                "worker cleanup incomplete: {:?}",
                report.errors
            );
            result
        })
    } else {
        result
    };
    let _lock = managed_fs::lock_directory(&dir, false)?;
    job = load(&dir)?;
    if job.status == "cancelled" {
        return Ok(ExitCode::SUCCESS);
    }
    job.finished_utc = Some(now()?);
    job.exit_code = result
        .as_ref()
        .ok()
        .and_then(std::process::ExitStatus::code);
    job.status = if result.as_ref().is_ok_and(std::process::ExitStatus::success) {
        "succeeded"
    } else {
        "failed"
    }
    .into();
    let text = read_log(&state, id, MAX_LOG_BYTES).unwrap_or_default();
    job.session_id = session_id(&text);
    job.resume_command = Some(match (&kind, &job.session_id) {
        (
            Kind::ProjectEval {
                agent: Agent::Codex,
                ..
            }
            | Kind::WorkerDispatch {
                agent: Agent::Codex,
                ..
            },
            Some(id),
        ) => format!("codex resume {id}"),
        (
            Kind::ProjectEval {
                agent: Agent::Claude,
                ..
            }
            | Kind::WorkerDispatch {
                agent: Agent::Claude,
                ..
            },
            Some(id),
        ) => format!("claude --resume {id}"),
        _ => format!(
            "cd {}",
            job.cwd.as_deref().unwrap_or(Path::new(".")).display()
        ),
    });
    if let Kind::ProjectEval { slug, agent, .. } = &kind {
        let eval = state.join("projects").join(slug).join("eval.json");
        managed_fs::atomic_write(
            &eval,
            &serde_json::to_vec(&json!({
            "project": job.cwd, "status": job.status, "agent": agent.binary(),
            "summary": audit_summary(&text),
            "created_utc": job.finished_utc
            }))?,
            None,
        )?;
    }
    managed_fs::atomic_write(&dir.join("receipt.json"), &serde_json::to_vec(&job)?, None)?;
    save(&dir, &job)?;
    Ok(ExitCode::SUCCESS)
}

fn session_id(text: &str) -> Option<String> {
    for line in text.lines().take(10_000) {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            for key in ["session_id", "sessionId", "thread_id"] {
                if let Some(id) = value
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|id| valid_id(id))
                {
                    return Some(id.to_owned());
                }
            }
        }
    }
    None
}

fn audit_summary(text: &str) -> String {
    let selected = text.lines().rev().take(10_000).find_map(|line| {
        let value = serde_json::from_str::<Value>(line).ok()?;
        value
            .get("result")
            .and_then(Value::as_str)
            .or_else(|| {
                value
                    .pointer("/item/content/0/text")
                    .and_then(Value::as_str)
            })
            .or_else(|| value.pointer("/item/text").and_then(Value::as_str))
            .map(str::to_owned)
    });
    let text = selected.as_deref().unwrap_or(text);
    redact(text).chars().take(16 * 1024).collect()
}

fn live(pid: u32) -> bool {
    Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub fn get(state: &Path, id: &str) -> Result<Value> {
    let dir = job_path(state, id)?;
    let mut job = load(&dir)?;
    if job.status == "running" && job.pid.is_some_and(|pid| !live(pid)) {
        let _lock = managed_fs::lock_directory(&dir, false)?;
        job = load(&dir)?;
        if job.status == "running" && job.pid.is_some_and(|pid| !live(pid)) {
            job.status = "failed".into();
            job.finished_utc = Some(now()?);
            save(&dir, &job)?;
            managed_fs::atomic_write(&dir.join("receipt.json"), &serde_json::to_vec(&job)?, None)?;
        }
    }
    let receipt = if managed_fs::regular_file(&dir.join("receipt.json"))?.is_some() {
        let record: Job = serde_json::from_slice(&managed_fs::read_prefix(
            &dir.join("receipt.json"),
            RECORD_BYTES,
        )?)?;
        ensure!(record.job_id == id, "job receipt ID mismatch");
        Some(record)
    } else {
        None
    };
    Ok(json!({"job": job, "receipt": receipt}))
}

pub fn list(state: &Path, limit: usize) -> Result<Vec<Value>> {
    let ids = managed_fs::bounded_entries(&state.join("jobs"), 1024)?;
    let mut jobs = Vec::new();
    for entry in ids {
        let id = entry.file_name().to_string_lossy().into_owned();
        if valid_id(&id) {
            jobs.push(get(state, &id)?);
        }
    }
    jobs.sort_by(|a, b| {
        b["job"]["started_utc"]
            .as_str()
            .cmp(&a["job"]["started_utc"].as_str())
    });
    jobs.truncate(limit.min(256));
    Ok(jobs)
}

pub fn logs(state: &Path, id: &str, tail_bytes: usize) -> Result<String> {
    Ok(redact(&read_log(state, id, tail_bytes)?))
}

fn read_log(state: &Path, id: &str, tail_bytes: usize) -> Result<String> {
    ensure!(tail_bytes <= MAX_LOG_BYTES, "log tail exceeds 4 MiB");
    let dir = job_path(state, id)?;
    let path = dir.join("output.log");
    let mut file = managed_fs::open_regular(&path)?;
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(tail_bytes as u64)))?;
    let mut bytes = Vec::new();
    file.take(tail_bytes as u64).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

// This duplicates the sessions redactor until that helper can be shared in
// an approved change to sessions.rs. Keep output bounded at the caller.
pub fn redact(text: &str) -> String {
    let mut output = String::new();
    let mut offset = 0;
    while offset < text.len() {
        let rest = &text[offset..];
        if rest.starts_with("-----BEGIN ") && rest.contains("PRIVATE KEY-----") {
            if let Some(end) = rest.find("-----END ")
                && let Some(close) = rest[end + "-----END ".len()..].find("-----")
            {
                offset += end + "-----END ".len() + close + 5;
                output.push_str("[REDACTED]");
                continue;
            }
            output.push_str("[REDACTED]");
            break;
        }
        let prefix = [
            "sk-",
            concat!("gh", "p_"),
            "gho_",
            "github_pat_",
            "tskey-",
            concat!("AK", "IA"),
            "AIza",
            "xoxb-",
            "Bearer ",
            "password=",
            "token=",
            "api_key=",
        ]
        .into_iter()
        .find(|prefix| rest.starts_with(prefix));
        if let Some(prefix) = prefix {
            let value = &rest[prefix.len()..];
            let len = value
                .find(|ch: char| {
                    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | '}' | ']' | '&')
                })
                .unwrap_or(value.len());
            if len > 0 {
                output.push_str("[REDACTED]");
                offset += prefix.len() + len;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap_or_default();
        output.push(ch);
        offset += ch.len_utf8();
    }
    output
}

pub fn cancel(state: &Path, id: &str) -> Result<Job> {
    let dir = job_path(state, id)?;
    let _lock = managed_fs::lock_directory(&dir, false)?;
    let mut job = load(&dir)?;
    ensure!(
        job.status == "running" || job.status == "queued",
        "job is not active"
    );
    if let Some(pgid) = job.pgid {
        if job.pid == job.pgid {
            // A runner started by an older Keel shares its group with its worker.
            if live(pgid) {
                let status = keel::job_wait::signal_group(pgid, "-TERM")?;
                ensure!(
                    status.success() || !live(pgid),
                    "could not terminate job group"
                );
            }
        } else if job.pid.is_some_and(live) {
            let lease = managed_fs::open_regular(&dir.join("spec.json"))?;
            match lease.try_lock_shared() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => terminate_group(pgid, |grace| {
                    let (tx, rx) = mpsc::sync_channel(1);
                    std::thread::spawn(move || {
                        let _ = tx.send(lease.lock_shared());
                    });
                    let _ = rx.recv_timeout(grace);
                })?,
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }
    job.status = "cancelled".into();
    job.finished_utc = Some(now()?);
    save(&dir, &job)?;
    managed_fs::atomic_write(&dir.join("receipt.json"), &serde_json::to_vec(&job)?, None)?;
    Ok(job)
}
