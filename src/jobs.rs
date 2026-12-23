//! File-backed, detached, typed Keel jobs.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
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

use crate::{control, managed_fs, sessions, workspace_roots};
use keel::job_wait::{terminate_group, timed_wait};

const RECORD_BYTES: usize = 16 * 1024;
const MAX_LOG_BYTES: usize = 4 * 1024 * 1024;
const LIST_SCAN_LIMIT: usize = 1024;
const LIST_MAX_LIMIT: usize = 256;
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
    BenchmarkPrepare {
        model: String,
        #[serde(default)]
        against: Option<String>,
        #[serde(default)]
        harness: Option<String>,
        #[serde(default)]
        thorough: bool,
    },
    BenchmarkRun {
        suite_path: PathBuf,
        plan_sha256: String,
        deadline_seconds: u64,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Unknown(String),
}

impl JobStatus {
    pub fn decode(raw: &str) -> Self {
        match raw {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            other => Self::Unknown(other.to_owned()),
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_status: Option<String>,
    pub log_path: PathBuf,
}

impl Job {
    pub fn decoded_status(&self) -> JobStatus {
        JobStatus::decode(&self.status)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct JobList {
    pub jobs: Vec<Value>,
    pub coverage: &'static str,
    pub complete: bool,
    pub truncated: bool,
    pub scanned: usize,
    pub scan_limit: usize,
    pub observed: usize,
    pub returned: usize,
    pub limit: usize,
    pub skipped_corrupt: usize,
    pub skipped_missing: usize,
}

fn write_list_text(out: &mut impl Write, listed: &JobList) -> Result<()> {
    if listed.truncated {
        if listed.skipped_corrupt > 0 {
            writeln!(
                out,
                "jobs: truncated (incomplete coverage: directory exceeded scan limit of {}; showing {} of {} observed, {} corrupt entries skipped; newest jobs may be omitted)",
                listed.scan_limit, listed.returned, listed.observed, listed.skipped_corrupt
            )?;
        } else {
            writeln!(
                out,
                "jobs: truncated (incomplete coverage: directory exceeded scan limit of {}; showing {} of {} observed; newest jobs may be omitted)",
                listed.scan_limit, listed.returned, listed.observed
            )?;
        }
    } else if listed.skipped_corrupt > 0 {
        writeln!(
            out,
            "jobs: partial (incomplete coverage: {} corrupt entries skipped; showing {} of {} observed)",
            listed.skipped_corrupt, listed.returned, listed.observed
        )?;
    } else {
        writeln!(
            out,
            "jobs: complete (showing {} of {} observed, {} scanned)",
            listed.returned, listed.observed, listed.scanned
        )?;
    }
    for entry in &listed.jobs {
        let job = &entry["job"];
        let id = job["job_id"].as_str().unwrap_or("-");
        let status = job["status"].as_str().unwrap_or("-");
        let kind = job["kind"].as_str().unwrap_or("-");
        let started = job["started_utc"].as_str().unwrap_or("-");
        writeln!(out, "{id}  {status}  {kind}  {started}")?;
    }
    Ok(())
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
        match self {
            Self::List { json } => {
                let listed = list(&state, 128)?;
                if json {
                    crate::json(out, &listed)?;
                } else {
                    write_list_text(out, &listed)?;
                }
            }
            Self::Logs {
                job_id, tail_bytes, ..
            } => {
                let value = json!({"job_id": job_id, "log": logs(&state, &job_id, tail_bytes)?});
                crate::json(out, &value)?;
            }
            Self::Cancel { job_id, .. } => {
                let value = json!(cancel(&state, &job_id)?);
                crate::json(out, &value)?;
            }
        }
        Ok(ExitCode::SUCCESS)
    }
}

pub fn state_dir() -> Result<PathBuf> {
    let dir = keel::state_dir::resolve(None)?;
    if let Some(parent) = dir.parent()
        && parent.exists()
    {
        managed_fs::check_directory(parent)?;
    }
    Ok(dir)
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
    let roots = workspace_roots::resolve(&sessions::home()?)?;
    ensure!(
        workspace_roots::contains(&roots, &path),
        "directory must be inside a configured workspace root; set {} to change the roots",
        workspace_roots::ENV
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
            if remote_identity.is_some() {
                let cwd_str = cwd.to_str().context("invalid remote cwd")?;
                ensure!(
                    workspace_roots::valid_root_entry(cwd_str),
                    "remote cwd must be an absolute or ~/ path without parent traversal"
                );
            } else {
                ensure!(workspace_dir(cwd)? == *cwd, "cwd must be absolute");
            }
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
        Kind::BenchmarkPrepare {
            model,
            against,
            harness,
            ..
        } => {
            ensure!(keel::benchmark::label(model), "invalid benchmark model");
            if let Some(base) = against {
                ensure!(keel::benchmark::label(base), "invalid baseline model");
            }
            if let Some(h) = harness {
                ensure!(
                    keel::benchmark::harness::HarnessKind::parse(h).is_some(),
                    "unsupported benchmark harness"
                );
            }
        }
        Kind::BenchmarkRun {
            suite_path,
            plan_sha256,
            deadline_seconds,
        } => {
            ensure!(
                plan_sha256.len() == 64 && plan_sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid benchmark plan digest"
            );
            ensure!(
                (1..=7200).contains(deadline_seconds),
                "benchmark deadline out of bounds"
            );
            let suite_dir = state.join("benchmark-suites");
            let abs = managed_fs::absolute(suite_path)?;
            ensure!(
                abs.starts_with(&suite_dir),
                "benchmark suite must be under state benchmark-suites"
            );
            managed_fs::regular_file(&abs)?.context("benchmark suite missing")?;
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
        Kind::BenchmarkPrepare {
            model,
            against,
            thorough,
            ..
        } => format!(
            "keel benchmark try {model}{}{}",
            against
                .as_deref()
                .map_or(String::new(), |b| format!(" --against {b}")),
            if *thorough { " --thorough" } else { "" }
        ),
        Kind::BenchmarkRun {
            suite_path,
            plan_sha256,
            ..
        } => format!(
            "keel benchmark run --suite {} --apply (plan {})",
            suite_path.display(),
            &plan_sha256[..12.min(plan_sha256.len())]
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
        Kind::BenchmarkPrepare { .. } => "benchmark_prepare",
        Kind::BenchmarkRun { .. } => "benchmark_run",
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
        cleanup_status: None,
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
        Kind::TracingCanary { .. }
        | Kind::CheckPins { .. }
        | Kind::BackpassDataset { .. }
        | Kind::BenchmarkPrepare { .. }
        | Kind::BenchmarkRun { .. } => Command::new(std::env::current_exe()?),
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
        Kind::BenchmarkPrepare {
            model,
            against,
            harness,
            thorough,
        } => {
            command.args(["benchmark", "try", model, "--prepare-only", "--json"]);
            if let Some(base) = against {
                command.args(["--against", base]);
            }
            if let Some(h) = harness {
                command.args(["--harness", h]);
            }
            if *thorough {
                command.arg("--thorough");
            }
        }
        Kind::BenchmarkRun { suite_path, .. } => {
            command
                .args(["benchmark", "run", "--suite"])
                .arg(suite_path)
                .args(["--apply", "--json"]);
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
                let cwd_text = cwd.to_str().context("invalid remote cwd")?;
                let mut line = if let Some(rest) = cwd_text.strip_prefix("~/") {
                    format!("cd \"$HOME\"/{} && ", crate::process::shell_word(rest))
                } else {
                    format!("cd {} && ", crate::process::shell_word(cwd_text))
                };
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
        ensure!(job.decoded_status().is_running(), "job is not active");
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
    run_job_inner(&state, id, None, None)
}

fn run_job_inner(
    state: &Path,
    id: &str,
    command_override: Option<Command>,
    timeout_override: Option<Duration>,
) -> Result<ExitCode> {
    let dir = job_path(state, id)?;
    let kind = load_kind(state, &dir)?;
    let lock = managed_fs::lock_directory(&dir, false)?;
    let mut job = load(&dir)?;
    if job.decoded_status().is_cancelled() {
        return Ok(ExitCode::SUCCESS);
    }
    ensure!(job.decoded_status().is_active(), "job is not runnable");
    managed_fs::regular_file(&job.log_path)?.context("job log missing")?;
    let log = OpenOptions::new()
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&job.log_path)?;
    let managed = command_override.is_none() && local_worker(&kind);
    let check_admission = command_override.is_none() && matches!(kind, Kind::WorkerDispatch { .. });
    ensure!(!managed || job.pgid.is_none(), "worker already assigned");
    ensure!(job.pgid.is_none(), "job already assigned");
    // Manual cancellation waits on this lock for the runner to reap its child.
    let lease = managed_fs::open_regular(&dir.join("spec.json"))?;
    lease.lock()?;
    let child = (|| -> Result<_> {
        let mut command = if let Some(command) = command_override {
            command
        } else if managed {
            crate::worker_leases::launch_command(id)?
        } else {
            command_for(&kind)?
        };
        if matches!(
            kind,
            Kind::BenchmarkPrepare { .. } | Kind::BenchmarkRun { .. }
        ) {
            command
                .env("KEEL_JOB_STATE_DIR", state)
                .env("KEEL_JOB_ID", id);
        }
        let _admission = if check_admission {
            let admission = control::lock_private_directory(state)?;
            control::read(state)?.ensure_dispatch_allowed()?;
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
            return crate::worker_leases::wait(state, id, child, WORKER_TIMEOUT);
        }
        let timeout = timeout_override.unwrap_or(match &kind {
            Kind::ProjectEval { .. } => EVAL_TIMEOUT,
            Kind::BenchmarkPrepare { .. } => Duration::from_secs(150),
            Kind::BenchmarkRun {
                deadline_seconds, ..
            } => Duration::from_secs((*deadline_seconds).min(7200)),
            _ => WORKER_TIMEOUT,
        });
        timed_wait(child, timeout)
    });
    drop(lease);
    let result = if managed {
        crate::worker_leases::reap(state, Some(id), None, true).and_then(|report| {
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
    if !job.decoded_status().is_active() {
        return Ok(ExitCode::SUCCESS);
    }
    job.finished_utc = Some(now()?);
    job.exit_code = result
        .as_ref()
        .ok()
        .and_then(std::process::ExitStatus::code);
    job.cleanup_status = match &result {
        Ok(_) => None,
        Err(error) => {
            if let Some(timeout_err) = error.downcast_ref::<keel::job_wait::TimeoutError>() {
                Some(format!("timeout:{}", timeout_err.cleanup_status()))
            } else if error.to_string().contains("worker cleanup incomplete") {
                Some("worker_cleanup_incomplete".into())
            } else {
                Some("wait_error".into())
            }
        }
    };
    job.status = if result.as_ref().is_ok_and(std::process::ExitStatus::success) {
        "succeeded"
    } else {
        "failed"
    }
    .into();
    let text = read_log(state, id, MAX_LOG_BYTES).unwrap_or_default();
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
    crate::notify_cli::notify_job_terminal(state, &job);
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

fn is_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io_err| io_err.kind() == ErrorKind::NotFound)
    })
}

fn needs_stale_reconciliation(job: &Job, is_live: &impl Fn(u32) -> bool) -> bool {
    job.decoded_status().is_running() && job.pid.is_some_and(|pid| !is_live(pid))
}

fn reconcile_stale_running(
    state: &Path,
    dir: &Path,
    mut job: Job,
    is_live: impl Fn(u32) -> bool,
    before_lock: impl FnOnce(),
) -> Result<Job> {
    if needs_stale_reconciliation(&job, &is_live) {
        before_lock();
        let _lock = managed_fs::lock_directory(dir, false)?;
        job = load(dir)?;
        if needs_stale_reconciliation(&job, &is_live) {
            job.status = "failed".into();
            job.finished_utc = Some(now()?);
            // Persist the receipt before updating job.json so concurrent
            // readers never observe a terminal job record without its receipt.
            managed_fs::atomic_write(&dir.join("receipt.json"), &serde_json::to_vec(&job)?, None)?;
            save(dir, &job)?;
            crate::notify_cli::notify_job_terminal(state, &job);
        }
    }
    Ok(job)
}

fn get_with_hook(state: &Path, id: &str, before_lock: impl FnOnce()) -> Result<Value> {
    let dir = job_path(state, id)?;
    let job = reconcile_stale_running(state, &dir, load(&dir)?, live, before_lock)?;
    let receipt_path = dir.join("receipt.json");
    let receipt = if managed_fs::regular_file(&receipt_path)?.is_some() {
        match managed_fs::read_prefix(&receipt_path, RECORD_BYTES + 1) {
            Ok(bytes) => {
                ensure!(bytes.len() <= RECORD_BYTES, "job receipt too large");
                let record: Job = serde_json::from_slice(&bytes)?;
                ensure!(record.job_id == id, "job receipt ID mismatch");
                Some(record)
            }
            Err(error) if is_not_found(&error) => None,
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let progress = read_optional_json(&dir.join("progress.json"));
    let mut payload = json!({"job": job, "receipt": receipt});
    if let Some(progress) = progress {
        payload["progress"] = progress;
    }
    Ok(payload)
}

fn read_optional_json(path: &Path) -> Option<Value> {
    managed_fs::regular_file(path).ok().flatten()?;
    let bytes = managed_fs::read_prefix(path, RECORD_BYTES + 1).ok()?;
    if bytes.len() > RECORD_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

/// Record child process groups spawned by a multi-process job (e.g. Spec 55 pairs)
/// so `cancel` terminates every agent group, not only the job runner leader.
#[allow(dead_code)]
pub fn record_active_groups(state: &Path, id: &str, pgids: &[u32]) -> Result<()> {
    let dir = job_path(state, id)?;
    let bounded: Vec<u32> = pgids.iter().copied().filter(|g| *g > 0).take(16).collect();
    managed_fs::atomic_write(
        &dir.join("active_groups.json"),
        &serde_json::to_vec(&bounded)?,
        None,
    )
}

fn terminate_active_groups(dir: &Path, post_kill_grace: Duration) {
    let Some(Value::Array(groups)) = read_optional_json(&dir.join("active_groups.json")) else {
        return;
    };
    for raw in groups.into_iter().take(16) {
        if let Some(pgid) = raw.as_u64().and_then(|n| u32::try_from(n).ok())
            && pgid > 0
            && keel::job_wait::signal_group(pgid, "-0").is_ok_and(|s| s.success())
        {
            let _ = terminate_group(pgid, |grace| {
                let _ = grace.min(post_kill_grace);
            });
        }
    }
}

pub fn get(state: &Path, id: &str) -> Result<Value> {
    get_with_hook(state, id, || {})
}

pub fn list(state: &Path, limit: usize) -> Result<JobList> {
    list_with_scan(state, limit, LIST_SCAN_LIMIT, |_, _| {})
}

fn list_with_scan(
    state: &Path,
    limit: usize,
    scan_limit: usize,
    mut before_entry: impl FnMut(&Path, &str),
) -> Result<JobList> {
    let jobs_dir = state.join("jobs");
    let scan = managed_fs::scan_entries(&jobs_dir, scan_limit)?;
    let mut jobs = Vec::new();
    let mut skipped_corrupt = 0usize;
    let mut skipped_missing = 0usize;
    for entry in scan.entries {
        let id = entry.file_name().to_string_lossy().into_owned();
        if !valid_id(&id) {
            continue;
        }
        before_entry(&jobs_dir, &id);
        match get(state, &id) {
            Ok(value) => jobs.push(value),
            Err(error) if is_not_found(&error) => skipped_missing += 1,
            Err(_) => skipped_corrupt += 1,
        }
    }
    jobs.sort_by(|a, b| {
        b["job"]["started_utc"]
            .as_str()
            .cmp(&a["job"]["started_utc"].as_str())
            .then_with(|| {
                a["job"]["job_id"]
                    .as_str()
                    .cmp(&b["job"]["job_id"].as_str())
            })
    });
    let observed = jobs.len();
    let effective_limit = limit.min(LIST_MAX_LIMIT);
    jobs.truncate(effective_limit);
    let returned = jobs.len();
    let truncated = !scan.complete;
    let complete = scan.complete && skipped_corrupt == 0;
    let coverage = if truncated {
        "truncated"
    } else if skipped_corrupt > 0 {
        "partial"
    } else {
        "complete"
    };
    Ok(JobList {
        jobs,
        coverage,
        complete,
        truncated,
        scanned: scan.scanned,
        scan_limit: scan.scan_limit,
        observed,
        returned,
        limit: effective_limit,
        skipped_corrupt,
        skipped_missing,
    })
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
    keel::local_file::redact(text)
}

enum LeaseWaitOutcome {
    Reaped,
    WaitError,
    Disconnected,
    GraceExpired,
}

impl LeaseWaitOutcome {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Reaped => "reaped",
            Self::WaitError => "wait_error",
            Self::Disconnected => "waiter_disconnected",
            Self::GraceExpired => "grace_expired",
        }
    }
}

fn poll_lease_wait(rx: &mpsc::Receiver<std::io::Result<()>>, wait: Duration) -> LeaseWaitOutcome {
    match rx.recv_timeout(wait) {
        Ok(Ok(())) => LeaseWaitOutcome::Reaped,
        Ok(Err(_)) => LeaseWaitOutcome::WaitError,
        Err(mpsc::RecvTimeoutError::Disconnected) => LeaseWaitOutcome::Disconnected,
        Err(mpsc::RecvTimeoutError::Timeout) => LeaseWaitOutcome::GraceExpired,
    }
}

pub fn cancel(state: &Path, id: &str) -> Result<Job> {
    cancel_with_grace(state, id, keel::job_wait::TERMINATION_GRACE)
}

fn cancel_with_grace(state: &Path, id: &str, post_kill_grace: Duration) -> Result<Job> {
    let dir = job_path(state, id)?;
    let _lock = managed_fs::lock_directory(&dir, false)?;
    let mut job = load(&dir)?;
    ensure!(job.decoded_status().is_active(), "job is not active");
    let mut cleanup_status = "reaped";
    if let Some(pgid) = job.pgid {
        if job.pid == job.pgid {
            // A runner started by an older Keel shares its group with its worker.
            if live(pgid) {
                let status = keel::job_wait::signal_group(pgid, "-TERM")?;
                ensure!(
                    status.success() || !live(pgid),
                    "could not terminate job group"
                );
                cleanup_status = "signaled_term";
            }
        } else if job.pid.is_some_and(live) {
            let lease = managed_fs::open_regular(&dir.join("spec.json"))?;
            match lease.try_lock_shared() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    let (tx, rx) = mpsc::sync_channel(1);
                    std::thread::spawn(move || {
                        let _ = tx.send(lease.lock_shared());
                    });
                    let mut outcome = LeaseWaitOutcome::GraceExpired;
                    terminate_group(pgid, |grace| {
                        outcome = poll_lease_wait(&rx, grace.min(post_kill_grace));
                    })?;
                    if matches!(outcome, LeaseWaitOutcome::GraceExpired) {
                        outcome = poll_lease_wait(&rx, post_kill_grace);
                    }
                    cleanup_status = outcome.as_str();
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }
    terminate_active_groups(&dir, post_kill_grace);
    job.status = "cancelled".into();
    job.finished_utc = Some(now()?);
    job.cleanup_status = Some(cleanup_status.into());
    managed_fs::atomic_write(&dir.join("receipt.json"), &serde_json::to_vec(&job)?, None)?;
    save(&dir, &job)?;
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::time::Instant;

    struct TempState {
        root: PathBuf,
    }

    impl TempState {
        fn new() -> Result<Self> {
            let dir = std::env::temp_dir().join(format!("keel-jobs-test-{}", new_id()?));
            fs::create_dir_all(dir.join(".keel/jobs"))?;
            Ok(Self {
                root: dir.canonicalize()?,
            })
        }

        fn state(&self) -> PathBuf {
            self.root.join(".keel")
        }

        fn write_job(
            &self,
            id: &str,
            status: &str,
            pid: Option<u32>,
            started_utc: Option<&str>,
        ) -> PathBuf {
            let dir = self.state().join("jobs").join(id);
            fs::create_dir_all(&dir).unwrap();
            let log_path = dir.join("output.log");
            fs::write(&log_path, b"").unwrap();
            let job = Job {
                job_id: id.into(),
                kind: "check_pins".into(),
                status: status.into(),
                pid,
                pgid: pid,
                command_preview: "synthetic".into(),
                cwd: None,
                worktree: None,
                started_utc: started_utc.map(str::to_owned),
                finished_utc: None,
                exit_code: None,
                session_id: None,
                resume_command: None,
                cleanup_status: None,
                log_path,
            };
            save(&dir, &job).unwrap();
            dir
        }

        fn write_spec(&self, dir: &Path) {
            let spec = json!({"kind": "check_pins", "config": null});
            fs::write(dir.join("spec.json"), serde_json::to_vec(&spec).unwrap()).unwrap();
        }
    }

    impl Drop for TempState {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn test_id(index: usize) -> String {
        format!("job-{index:08x}")
    }

    #[test]
    fn list_reports_complete_through_1024_and_truncated_at_1025() -> Result<()> {
        let tmp = TempState::new()?;
        let state = tmp.state();
        for i in 0..1023 {
            tmp.write_job(&test_id(i), "succeeded", None, Some("2026-01-01T00:00:00Z"));
        }
        let at_1023 = list(&state, 128)?;
        assert!(at_1023.complete);
        assert!(!at_1023.truncated);
        assert_eq!(at_1023.coverage, "complete");
        assert_eq!(at_1023.scanned, 1023);
        assert_eq!(at_1023.scan_limit, 1024);
        assert_eq!(at_1023.observed, 1023);
        assert_eq!(at_1023.returned, 128);
        let mut text = Vec::new();
        write_list_text(&mut text, &at_1023)?;
        assert!(
            String::from_utf8(text)?
                .starts_with("jobs: complete (showing 128 of 1023 observed, 1023 scanned)")
        );

        tmp.write_job(
            &test_id(1023),
            "succeeded",
            None,
            Some("2026-01-01T00:00:01Z"),
        );
        let at_1024 = list(&state, 128)?;
        assert!(at_1024.complete);
        assert!(!at_1024.truncated);
        assert_eq!(at_1024.coverage, "complete");
        assert_eq!(at_1024.scanned, 1024);
        assert_eq!(at_1024.observed, 1024);
        assert_eq!(at_1024.returned, 128);

        tmp.write_job(
            &test_id(1024),
            "succeeded",
            None,
            Some("2026-01-01T00:00:02Z"),
        );
        let at_1025 = list(&state, 128)?;
        assert!(!at_1025.complete);
        assert!(at_1025.truncated);
        assert_eq!(at_1025.coverage, "truncated");
        assert_eq!(at_1025.scanned, 1024);
        assert_eq!(at_1025.scan_limit, 1024);
        assert_eq!(at_1025.returned, 128);
        let mut text = Vec::new();
        write_list_text(&mut text, &at_1025)?;
        let rendered = String::from_utf8(text)?;
        assert!(rendered.contains(
            "jobs: truncated (incomplete coverage: directory exceeded scan limit of 1024"
        ));
        assert!(rendered.contains("newest jobs may be omitted"));
        Ok(())
    }

    #[test]
    fn list_orders_equal_timestamps_deterministically_by_job_id() -> Result<()> {
        let tmp = TempState::new()?;
        let state = tmp.state();
        tmp.write_job(
            "job-cccc0003",
            "succeeded",
            None,
            Some("2026-02-01T12:00:00Z"),
        );
        tmp.write_job(
            "job-aaaa0001",
            "succeeded",
            None,
            Some("2026-02-01T12:00:00Z"),
        );
        tmp.write_job(
            "job-bbbb0002",
            "succeeded",
            None,
            Some("2026-02-01T12:00:00Z"),
        );
        tmp.write_job("job-ffff0006", "queued", None, None);
        tmp.write_job("job-dddd0004", "queued", None, None);
        tmp.write_job(
            "job-eeee0005",
            "succeeded",
            None,
            Some("2026-02-02T00:00:00Z"),
        );

        let listed = list(&state, 10)?;
        let ids: Vec<&str> = listed
            .jobs
            .iter()
            .map(|row| row["job"]["job_id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec![
                "job-eeee0005",
                "job-aaaa0001",
                "job-bbbb0002",
                "job-cccc0003",
                "job-dddd0004",
                "job-ffff0006",
            ]
        );
        assert!(listed.complete);
        assert_eq!(listed.coverage, "complete");
        Ok(())
    }

    #[test]
    fn list_skips_corrupt_and_disappearing_entries_without_panicking() -> Result<()> {
        let tmp = TempState::new()?;
        let state = tmp.state();
        tmp.write_job(
            "job-valid001",
            "succeeded",
            None,
            Some("2026-03-01T00:00:00Z"),
        );
        let vanishing = "job-vanish01";
        tmp.write_job(vanishing, "succeeded", None, Some("2026-03-01T00:00:01Z"));

        // 1. Corrupt JSON in job.json
        let bad_json = state.join("jobs/job-badjson1");
        fs::create_dir_all(&bad_json)?;
        fs::write(bad_json.join("job.json"), b"{not valid json")?;

        // 2. Oversized job.json
        let oversized = state.join("jobs/job-oversize");
        fs::create_dir_all(&oversized)?;
        fs::write(oversized.join("job.json"), vec![b' '; RECORD_BYTES + 1])?;

        // 3. Job ID mismatch
        let mismatch = tmp.write_job(
            "job-mismatch",
            "succeeded",
            None,
            Some("2026-03-01T00:00:00Z"),
        );
        let mut wrong: Job = serde_json::from_slice(&fs::read(mismatch.join("job.json"))?)?;
        wrong.job_id = "job-other001".into();
        save(&mismatch, &wrong)?;

        // 4. Non-directory entry with valid job ID name
        fs::write(state.join("jobs/job-notadir1"), b"junk")?;

        // 5. Corrupt receipt.json
        let bad_receipt = tmp.write_job(
            "job-badrec01",
            "succeeded",
            None,
            Some("2026-03-01T00:00:00Z"),
        );
        fs::write(bad_receipt.join("receipt.json"), b"{broken")?;

        let mut removed = false;
        let listed = list_with_scan(&state, 128, LIST_SCAN_LIMIT, |jobs_dir, id| {
            if !removed && id == vanishing {
                removed = true;
                fs::remove_dir_all(jobs_dir.join(id)).unwrap();
            }
        })?;
        assert!(removed);
        assert_eq!(listed.skipped_corrupt, 5);
        assert_eq!(listed.skipped_missing, 1);
        assert!(!listed.complete);
        assert!(!listed.truncated);
        assert_eq!(listed.coverage, "partial");
        assert_eq!(listed.returned, 1);
        assert_eq!(listed.jobs[0]["job"]["job_id"], "job-valid001");

        let mut text = Vec::new();
        write_list_text(&mut text, &listed)?;
        assert!(
            String::from_utf8(text)?
                .contains("jobs: partial (incomplete coverage: 5 corrupt entries skipped")
        );

        // Disappearing-only case remains complete (no corrupt entries).
        let clean = TempState::new()?;
        let clean_state = clean.state();
        clean.write_job(
            "job-keep0001",
            "succeeded",
            None,
            Some("2026-03-01T00:00:00Z"),
        );
        clean.write_job(
            "job-gone0001",
            "succeeded",
            None,
            Some("2026-03-01T00:00:01Z"),
        );
        let only_missing = list_with_scan(&clean_state, 128, LIST_SCAN_LIMIT, |jobs_dir, id| {
            if id == "job-gone0001" {
                fs::remove_dir_all(jobs_dir.join(id)).unwrap();
            }
        })?;
        assert_eq!(only_missing.skipped_missing, 1);
        assert_eq!(only_missing.skipped_corrupt, 0);
        assert!(only_missing.complete);
        assert_eq!(only_missing.coverage, "complete");
        Ok(())
    }

    #[test]
    fn stale_job_recovery_persists_failure_and_single_receipt_idempotently() -> Result<()> {
        let tmp = TempState::new()?;
        let state = tmp.state();
        let id = "job-stale001";
        let dir = tmp.write_job(
            id,
            "running",
            Some(99_999_999),
            Some("2026-01-01T00:00:00Z"),
        );

        let first = get(&state, id)?;
        assert_eq!(first["job"]["status"], "failed");
        assert_eq!(first["receipt"]["status"], "failed");
        let job_bytes = fs::read(dir.join("job.json"))?;
        let receipt_bytes = fs::read(dir.join("receipt.json"))?;

        let second = get(&state, id)?;
        assert_eq!(second, first);
        assert_eq!(fs::read(dir.join("job.json"))?, job_bytes);
        assert_eq!(fs::read(dir.join("receipt.json"))?, receipt_bytes);
        Ok(())
    }

    #[test]
    fn unknown_wire_status_remains_readable_and_ineligible_for_active_transitions() -> Result<()> {
        let tmp = TempState::new()?;
        let state = tmp.state();
        let id = "job-unknown1";
        let dir = tmp.write_job(
            id,
            "paused_future_state",
            Some(99_999_999),
            Some("2026-01-01T00:00:00Z"),
        );
        tmp.write_spec(&dir);
        let original = fs::read(dir.join("job.json"))?;

        assert_eq!(
            JobStatus::decode("paused_future_state"),
            JobStatus::Unknown("paused_future_state".into())
        );
        assert!(!JobStatus::decode("paused_future_state").is_active());

        let got = get(&state, id)?;
        assert_eq!(got["job"]["status"], "paused_future_state");
        assert!(got["receipt"].is_null());
        assert!(!dir.join("receipt.json").exists());
        assert_eq!(fs::read(dir.join("job.json"))?, original);

        let listed = list(&state, 16)?;
        assert_eq!(listed.returned, 1);
        assert_eq!(listed.jobs[0]["job"]["status"], "paused_future_state");

        assert!(cancel(&state, id).is_err());
        let mut noop = Command::new("/bin/true");
        let _ = &mut noop;
        assert!(run_job_inner(&state, id, Some(noop), Some(Duration::from_secs(1))).is_err());
        assert!(!dir.join("receipt.json").exists());
        assert_eq!(fs::read(dir.join("job.json"))?, original);
        Ok(())
    }

    #[test]
    fn concurrent_readers_on_stale_job_converge_to_one_receipt() -> Result<()> {
        let tmp = TempState::new()?;
        let state = tmp.state();
        let id = "job-race0001";
        let dir = tmp.write_job(
            id,
            "running",
            Some(99_999_999),
            Some("2026-01-01T00:00:00Z"),
        );
        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::with_capacity(8);
        for _ in 0..8 {
            let state = state.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                get(&state, id).unwrap()
            }));
        }
        let results: Vec<Value> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let finished = results[0]["job"]["finished_utc"].as_str().unwrap();
        for row in &results {
            assert_eq!(row["job"]["status"], "failed");
            assert_eq!(row["receipt"]["status"], "failed");
            assert_eq!(row["job"]["finished_utc"].as_str(), Some(finished));
        }
        let persisted_job: Job = serde_json::from_slice(&fs::read(dir.join("job.json"))?)?;
        let persisted_receipt: Job = serde_json::from_slice(&fs::read(dir.join("receipt.json"))?)?;
        assert_eq!(persisted_job.status, "failed");
        assert_eq!(persisted_receipt.status, "failed");
        assert_eq!(persisted_job.finished_utc.as_deref(), Some(finished));
        assert_eq!(persisted_receipt.finished_utc.as_deref(), Some(finished));
        Ok(())
    }

    #[test]
    fn concurrent_cancel_between_reads_preserves_single_terminal_outcome() -> Result<()> {
        let tmp = TempState::new()?;
        let state = tmp.state();
        let id = "job-cancel01";
        let dir = tmp.write_job(
            id,
            "running",
            Some(99_999_999),
            Some("2026-01-01T00:00:00Z"),
        );

        let got = get_with_hook(&state, id, || {
            let cancelled = cancel(&state, id).unwrap();
            assert_eq!(cancelled.status, "cancelled");
        })?;
        assert_eq!(got["job"]["status"], "cancelled");
        assert_eq!(got["receipt"]["status"], "cancelled");
        let receipt_bytes = fs::read(dir.join("receipt.json"))?;
        assert_eq!(get(&state, id)?["receipt"]["status"], "cancelled");
        assert_eq!(fs::read(dir.join("receipt.json"))?, receipt_bytes);

        // Multi-threaded barrier race between readers and cancel.
        let race_id = "job-racecan1";
        let race_dir = tmp.write_job(
            race_id,
            "running",
            Some(99_999_999),
            Some("2026-01-01T00:00:00Z"),
        );
        let barrier = Arc::new(Barrier::new(5));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let state = state.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let _ = get(&state, race_id);
            }));
        }
        {
            let state = state.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let _ = cancel(&state, race_id);
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let final_job: Job = serde_json::from_slice(&fs::read(race_dir.join("job.json"))?)?;
        let final_receipt: Job = serde_json::from_slice(&fs::read(race_dir.join("receipt.json"))?)?;
        assert!(matches!(final_job.status.as_str(), "cancelled" | "failed"));
        assert_eq!(final_job.status, final_receipt.status);
        assert_eq!(final_job.finished_utc, final_receipt.finished_utc);
        let stable_bytes = fs::read(race_dir.join("receipt.json"))?;
        assert_eq!(get(&state, race_id)?["job"]["status"], final_job.status);
        assert_eq!(fs::read(race_dir.join("receipt.json"))?, stable_bytes);
        Ok(())
    }

    #[test]
    fn simultaneous_cancel_and_timeout_produces_single_receipt_and_cleanup_status() -> Result<()> {
        let tmp = TempState::new()?;
        let state = tmp.state();
        let id = "job-sim00001";
        let dir = tmp.write_job(
            id,
            "running",
            Some(std::process::id()),
            Some("2026-01-01T00:00:00Z"),
        );
        let mut initial_job = load(&dir)?;
        initial_job.pgid = None;
        save(&dir, &initial_job)?;
        tmp.write_spec(&dir);
        let ready = dir.join("ready");
        let gate = dir.join("gate");
        assert!(Command::new("mkfifo").arg(&gate).status()?.success());

        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "trap 'exit 0' TERM; (trap '' TERM; exec 3<>\"$2\"; printf ready > \"$1\"; exec /bin/cat <&3) & wait",
            "sh",
        ])
        .arg(&ready)
        .arg(&gate);

        let runner_state = state.clone();
        let runner = std::thread::spawn(move || {
            run_job_inner(
                &runner_state,
                id,
                Some(cmd),
                Some(Duration::from_millis(150)),
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.is_file() {
            assert!(
                !runner.is_finished(),
                "runner exited early: {:?}",
                runner.join()
            );
            assert!(
                Instant::now() < deadline,
                "disposable child group did not start"
            );
            std::thread::yield_now();
        }

        // Duplicate runner must be rejected while PGID is assigned.
        let dup_err = run_job_inner(
            &state,
            id,
            Some(Command::new("/bin/true")),
            Some(Duration::from_secs(1)),
        )
        .unwrap_err();
        assert!(
            dup_err.to_string().contains("job already assigned"),
            "{dup_err}"
        );

        let cancel_result = cancel(&state, id);
        let run_result = runner.join().unwrap();
        assert!(run_result.is_ok(), "{run_result:?}");

        let final_job: Job = serde_json::from_slice(&fs::read(dir.join("job.json"))?)?;
        let final_receipt: Job = serde_json::from_slice(&fs::read(dir.join("receipt.json"))?)?;
        assert_eq!(final_job.status, final_receipt.status);
        assert_eq!(final_job.finished_utc, final_receipt.finished_utc);
        assert_eq!(final_job.cleanup_status, final_receipt.cleanup_status);
        if cancel_result.is_ok() {
            assert_eq!(final_job.status, "cancelled");
            assert_eq!(final_job.cleanup_status.as_deref(), Some("reaped"));
        } else {
            assert_eq!(final_job.status, "failed");
            assert_eq!(final_job.cleanup_status.as_deref(), Some("timeout:reaped"));
        }
        if let Some(pgid) = final_job.pgid {
            assert!(!keel::job_wait::signal_group(pgid, "-0")?.success());
        }
        Ok(())
    }

    #[test]
    fn cancel_reports_unresolved_cleanup_when_lease_grace_expires() -> Result<()> {
        let tmp = TempState::new()?;
        let state = tmp.state();
        let id = "job-grace001";
        let mut child = Command::new("/bin/sh")
            .args(["-c", "trap 'exit 0' TERM; exec /bin/cat"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        let pgid = child.id();
        let dir = tmp.write_job(
            id,
            "running",
            Some(std::process::id()),
            Some("2026-01-01T00:00:00Z"),
        );
        tmp.write_spec(&dir);
        let mut job = load(&dir)?;
        job.pgid = Some(pgid);
        save(&dir, &job)?;

        // Hold an exclusive lock on spec.json to simulate a runner that has not
        // yet released its lease after TERM/KILL grace expires.
        let held_lease = managed_fs::open_regular(&dir.join("spec.json"))?;
        held_lease.lock()?;
        let cancelled = cancel_with_grace(&state, id, Duration::from_millis(25))?;
        drop(held_lease);
        let _ = child.wait();

        assert_eq!(cancelled.status, "cancelled");
        assert_eq!(cancelled.cleanup_status.as_deref(), Some("grace_expired"));
        let receipt: Job = serde_json::from_slice(&fs::read(dir.join("receipt.json"))?)?;
        assert_eq!(receipt.cleanup_status.as_deref(), Some("grace_expired"));
        Ok(())
    }
}
