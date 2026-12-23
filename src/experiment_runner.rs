//! Bounded, isolated execution of an already validated paired plan (Spec 41).
//!
//! A plan never authorizes execution. Only a caller that supplies an
//! [`ExecutionContext`] together with an explicit apply can start an attempt.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Component as PathPart, Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Case, MAX_SAFE_INTEGER, Pin, digest};
use crate::benchmark::{fingerprint, label};
use crate::dispatch::sha256;
use crate::local_file::{display_metadata, read_single_link, read_text, reject_secrets};
use crate::{input, job_wait, managed_fs};

pub(crate) const CASE_BYTES: usize = 64 * 1024;
const PROMPT_CHARS: usize = 4000;
const ARGV_ITEMS: usize = 64;
const ARG_CHARS: usize = 4096;
// Spec 41 defaults and ceilings for one verifier run and one agent attempt.
const VERIFIER_SECONDS: (u64, u64) = (120, 600);
const ATTEMPT_SECONDS: (u64, u64) = (300, 1800);
// A local checkout or cleanup of a large repository can take minutes, not hours.
const GIT_SECONDS: u64 = 300;
const CLEANUP_SECONDS: u64 = 300;
// Pipes close once the process group is dead. Do not wait on an escaped child.
const DRAIN_GRACE: Duration = Duration::from_secs(2);
// Retained bytes per stream. Anything beyond this is drained and discarded.
const OUTPUT_BYTES: usize = 1024 * 1024;
const SUMMARY_CHARS: usize = 400;
const CONTROL_BYTES: usize = 4096;
const COMPONENT_BYTES: usize = 4 * 1024 * 1024;
const COMPONENT_ENTRIES: usize = 128;
const COMPONENT_DEPTH: usize = 16;
const SCRATCH: &str = include_str!("experiment_scratch.py");

const VERIFIERS: [&str; 8] = [
    "cargo", "go", "node", "npm", "pnpm", "pytest", "python3", "yarn",
];
const SHELLS: [&str; 7] = ["ash", "bash", "dash", "fish", "ksh", "sh", "zsh"];
/// Instruction files that a harness can discover by walking up from a worktree.
const AMBIENT_FILES: [&str; 4] = [
    "AGENTS.md",
    "CLAUDE.md",
    "CLAUDE.local.md",
    ".claude/CLAUDE.md",
];

/// A local repository and the commit every attempt starts from.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RepoRef {
    pub path: PathBuf,
    pub commit: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HiddenChecks {
    pub commit: String,
    pub paths: Vec<String>,
}

/// Runner settings for one frozen task. Relative paths start at the descriptor's directory.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CaseRunnerSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_ref: Option<RepoRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempt_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_command: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenger_command: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_checks: Option<HiddenChecks>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<BTreeMap<String, PathBuf>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l0_lines_saved: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadinessCheck {
    /// "GREEN", "YELLOW", "RED" or "UNKNOWN".
    pub governor_state: String,
    pub allow_background_spawns: bool,
    pub control_paused: bool,
    pub control_block_new: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Host services supplied by the binary. Without them the runner can only preview.
pub struct ExecutionContext<'a> {
    pub state_dir: PathBuf,
    pub check_readiness: Box<dyn Fn() -> Result<ReadinessCheck> + 'a>,
    pub redact: Box<dyn Fn(&str) -> String + 'a>,
}

/// Where a run reads its descriptor and writes its receipts.
pub(crate) struct Request<'a> {
    pub descriptor: &'a Path,
    pub out: Option<PathBuf>,
    pub score_out: Option<PathBuf>,
    pub apply: bool,
    pub json: bool,
}

// ---------------------------------------------------------------- descriptor

fn program(argv: &[String], what: &str) -> Result<()> {
    ensure!(
        (1..=ARGV_ITEMS).contains(&argv.len()) && !argv[0].is_empty(),
        "{what} must be a bounded, non-empty argv"
    );
    for arg in argv {
        ensure!(
            arg.chars().count() <= ARG_CHARS && !arg.contains('\0'),
            "invalid {what} argument"
        );
        reject_secrets(arg)?;
    }
    let name = |arg: &str| arg.rsplit('/').next().unwrap_or_default().to_owned();
    for (index, arg) in argv.iter().enumerate() {
        let inline_shell = SHELLS.contains(&name(arg).as_str())
            && argv[index + 1..]
                .iter()
                .any(|flag| flag.starts_with('-') && !flag.starts_with("--") && flag.contains('c'));
        ensure!(
            !inline_shell && arg != "eval",
            "{what} must not run an inline shell string"
        );
    }
    Ok(())
}

/// A program path inside the attempt's worktree, such as `./scripts/verify.sh`.
fn worktree_path(program: &str) -> Result<Option<&Path>> {
    let Some(relative) = program.strip_prefix("./") else {
        return Ok(None);
    };
    let path = Path::new(relative);
    ensure!(
        !relative.is_empty()
            && path
                .components()
                .all(|part| matches!(part, PathPart::Normal(_))),
        "worktree program must stay inside the repository"
    );
    Ok(Some(path))
}

fn seconds(value: Option<u64>, (default, max): (u64, u64), what: &str) -> Result<Duration> {
    let value = value.unwrap_or(default);
    ensure!((1..=max).contains(&value), "{what} must be 1 to {max}");
    Ok(Duration::from_secs(value))
}

impl CaseRunnerSpec {
    /// Check the descriptor without touching the host.
    pub(crate) fn validate(&self) -> Result<()> {
        if let Some(repo) = &self.repo_ref {
            let path = repo.path.to_str().context("invalid repository path")?;
            ensure!(
                !path.is_empty() && !path.contains("://") && !path.contains('\0'),
                "repo_ref must name a local repository, not a URL"
            );
            ensure!(
                matches!(repo.commit.len(), 40 | 64)
                    && repo.commit.bytes().all(|b| b.is_ascii_hexdigit()),
                "repo_ref needs a full commit SHA"
            );
        }
        if let Some(prompt) = &self.prompt {
            ensure!(
                !prompt.trim().is_empty()
                    && prompt.chars().count() <= PROMPT_CHARS
                    && !prompt.contains('\0'),
                "prompt must have 1 to {PROMPT_CHARS} characters"
            );
            reject_secrets(prompt)?;
        }
        if let Some(verifier) = &self.verifier {
            program(verifier, "verifier")?;
            ensure!(
                VERIFIERS.contains(&verifier[0].as_str()) || worktree_path(&verifier[0])?.is_some(),
                "verifier executable is not allowlisted"
            );
        }
        if let Some(agent) = &self.agent_command {
            program(agent, "agent_command")?;
            worktree_path(&agent[0])?;
            ensure!(
                agent[0].starts_with(['/', '.']) || !agent[0].contains('/'),
                "agent_command needs an absolute path, a bare name or a ./ path"
            );
        }
        if let Some(challenger) = &self.challenger_command {
            program(challenger, "challenger_command")?;
            worktree_path(&challenger[0])?;
            ensure!(
                challenger[0].starts_with(['/', '.']) || !challenger[0].contains('/'),
                "challenger_command needs an absolute path, a bare name or a ./ path"
            );
        }
        if let Some(hidden) = &self.hidden_checks {
            ensure!(
                matches!(hidden.commit.len(), 40 | 64)
                    && hidden.commit.bytes().all(|b| b.is_ascii_hexdigit()),
                "hidden_checks needs a full commit SHA"
            );
            ensure!(
                !hidden.paths.is_empty() && hidden.paths.len() <= 32,
                "hidden_checks must list 1 to 32 paths"
            );
        }
        if let Some(setup) = &self.setup {
            ensure!(
                matches!(setup.as_str(), "isolated" | "current"),
                "setup must be 'isolated' or 'current'"
            );
        }
        seconds(
            self.verifier_timeout_seconds,
            VERIFIER_SECONDS,
            "verifier_timeout_seconds",
        )?;
        seconds(
            self.max_attempt_seconds,
            ATTEMPT_SECONDS,
            "max_attempt_seconds",
        )?;
        let mut folded = BTreeSet::new();
        for id in self.components.iter().flatten().map(|(id, _)| id) {
            // Component IDs become directory names, also on case-folding filesystems.
            ensure!(
                label(id) && folded.insert(id.to_ascii_lowercase()),
                "invalid component identifier"
            );
        }
        Ok(())
    }
}

// ----------------------------------------------------------------- components

struct ComponentFile {
    path: String,
    bytes: Vec<u8>,
    executable: bool,
}

struct LoadedComponent {
    sha256: String,
    files: Vec<ComponentFile>,
}

#[derive(Default)]
struct Walk {
    files: Vec<ComponentFile>,
    entries: usize,
    bytes: usize,
}

impl Walk {
    fn visit(&mut self, dir: &Path, prefix: &str, depth: usize) -> Result<()> {
        ensure!(depth <= COMPONENT_DEPTH, "component is too deep");
        let entries = managed_fs::complete_entries(dir, COMPONENT_ENTRIES)?
            .context("component has too many entries")?;
        self.entries += entries.len();
        ensure!(
            self.entries <= COMPONENT_ENTRIES,
            "component has too many entries"
        );
        for entry in entries {
            let name = entry.file_name();
            let name = name.to_str().context("component name is not UTF-8")?;
            let path = format!("{prefix}{name}");
            let kind = entry.file_type()?;
            if kind.is_dir() {
                self.visit(&entry.path(), &format!("{path}/"), depth + 1)?;
                continue;
            }
            ensure!(kind.is_file(), "component contains a link or special file");
            let bytes = read_single_link(&entry.path(), COMPONENT_BYTES - self.bytes)
                .map_err(|_| anyhow!("component is linked, unreadable or oversized"))?;
            self.bytes += bytes.len();
            self.files.push(ComponentFile {
                path,
                bytes,
                executable: entry.metadata()?.permissions().mode() & 0o100 != 0,
            });
        }
        Ok(())
    }
}

fn load_component(path: &Path) -> Result<LoadedComponent> {
    let path = managed_fs::absolute(path)?;
    let metadata =
        fs::symlink_metadata(&path).map_err(|_| anyhow!("component source is missing"))?;
    if metadata.is_file() {
        let bytes = read_single_link(&path, COMPONENT_BYTES)
            .map_err(|_| anyhow!("component is linked, unreadable or oversized"))?;
        return Ok(LoadedComponent {
            sha256: sha256(&bytes),
            files: vec![ComponentFile {
                path: "SKILL.md".into(),
                bytes,
                executable: false,
            }],
        });
    }
    ensure!(
        metadata.is_dir(),
        "component source must be a regular file or directory"
    );
    let mut walk = Walk::default();
    walk.visit(&path, "", 1)?;
    let mut files = walk.files;
    ensure!(!files.is_empty(), "component directory is empty");
    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    let mut framed = Vec::with_capacity(walk.bytes + files.len() * 64);
    for file in &files {
        framed.extend_from_slice(format!("F\0{}\0{}\0", file.path, file.bytes.len()).as_bytes());
        framed.extend_from_slice(&file.bytes);
    }
    Ok(LoadedComponent {
        sha256: sha256(&framed),
        files,
    })
}

/// The digest a component pin must carry: file bytes, or the framed sorted tree.
pub fn component_digest(path: &Path) -> Result<String> {
    Ok(load_component(path)?.sha256)
}

#[derive(Clone, Serialize)]
pub(crate) struct Component {
    id: String,
    sha256: String,
    #[serde(skip)]
    source: PathBuf,
}

impl Component {
    pub(crate) fn new(id: &str, sha256: &str, source: PathBuf) -> Self {
        Self {
            id: id.into(),
            sha256: sha256.into(),
            source,
        }
    }

    fn load(&self) -> Result<LoadedComponent> {
        let loaded =
            load_component(&self.source).with_context(|| format!("component {}", self.id))?;
        ensure!(
            loaded.sha256 == self.sha256,
            "component {} does not match its pin: expected {}, found {}",
            self.id,
            self.sha256,
            loaded.sha256
        );
        Ok(loaded)
    }

    fn materialize(&self, skills: &[PathBuf]) -> Result<()> {
        let loaded = self.load()?;
        for root in skills {
            let target = root.join(&self.id);
            private_directory(&target)?;
            for file in &loaded.files {
                let path = target.join(&file.path);
                if let Some(parent) = path.parent() {
                    managed_fs::create_private_directory(parent)?;
                }
                let mode = if file.executable { 0o700 } else { 0o600 };
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(mode)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&path)?
                    .write_all(&file.bytes)?;
            }
            // A one-file component is pinned by its bytes, not by a framed tree.
            let copy = if fs::symlink_metadata(&self.source)?.is_file() {
                target.join("SKILL.md")
            } else {
                target
            };
            ensure!(
                component_digest(&copy)? == self.sha256,
                "copied component {} does not match its pin",
                self.id
            );
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ processes

pub(crate) struct Finished {
    /// None when the deadline expired and the process group was killed.
    pub(crate) status: Option<ExitStatus>,
    elapsed: Duration,
    pub(crate) stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn drain(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let bytes = input::read_bounded(&mut pipe, OUTPUT_BYTES).unwrap_or_default();
        // Keep a verbose child running without keeping its output.
        let _ = io::copy(&mut pipe, &mut io::sink());
        let _ = tx.send(bytes);
    });
    rx
}

fn run_bounded(command: &mut Command, timeout: Duration) -> Result<Finished> {
    let started = Instant::now();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .context("start bounded command")?;
    let pgid = child.id();
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let waited = job_wait::timed_wait(child, timeout);
    let elapsed = started.elapsed();
    // The leader can exit first. Nothing it started may outlive the attempt.
    let _ = job_wait::signal_group(pgid, "-KILL");
    let status = match waited {
        Ok(status) => Some(status),
        Err(_) if elapsed >= timeout => None,
        Err(error) => return Err(error),
    };
    let collect = |rx: Option<mpsc::Receiver<Vec<u8>>>| {
        rx.and_then(|rx| rx.recv_timeout(DRAIN_GRACE).ok())
            .unwrap_or_default()
    };
    Ok(Finished {
        status,
        elapsed,
        stdout: collect(stdout),
        stderr: collect(stderr),
    })
}

fn search_path() -> std::ffi::OsString {
    std::env::var_os("PATH")
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| "/usr/bin:/bin".into())
}

/// Git with no hooks, user configuration, prompts or network protocols.
pub(crate) fn git(repo: &Path, args: &[&std::ffi::OsStr]) -> Result<Finished> {
    let mut command = Command::new("git");
    command
        .env_clear()
        .env("PATH", search_path())
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .arg("-C")
        .arg(repo)
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["-c", "core.fsmonitor=false"])
        .args(["-c", "protocol.allow=never"])
        .args(args);
    // Do not silently use a repository that merely contains this directory.
    if let Some(parent) = repo.parent() {
        command.env("GIT_CEILING_DIRECTORIES", parent);
    }
    run_bounded(&mut command, Duration::from_secs(GIT_SECONDS))
}

fn git_text(repo: &Path, args: &[&str]) -> Result<Option<String>> {
    let args: Vec<_> = args.iter().map(std::ffi::OsStr::new).collect();
    let run = git(repo, &args)?;
    Ok(run
        .status
        .is_some_and(|status| status.success())
        .then(|| String::from_utf8_lossy(&run.stdout).trim().to_owned()))
}

// -------------------------------------------------------------------- tasks

/// One task whose repository, commit and programs were checked on this host.
#[derive(Serialize)]
pub(crate) struct Task {
    repo: PathBuf,
    commit: String,
    #[serde(skip)]
    prompt: String,
    verifier: Vec<String>,
    verifier_timeout_seconds: u64,
    max_attempt_seconds: u64,
    agent_command: Option<Vec<String>>,
}

impl Task {
    pub(crate) fn prepare(spec: &CaseRunnerSpec, base: &Path) -> Result<Self> {
        spec.validate()?;
        let (Some(repo_ref), Some(prompt), Some(verifier)) =
            (&spec.repo_ref, &spec.prompt, &spec.verifier)
        else {
            bail!("not runnable: repo_ref, prompt and verifier are required");
        };
        let repo = managed_fs::absolute(&base.join(&repo_ref.path))?;
        ensure!(
            managed_fs::directory(&repo)?.is_some(),
            "repo_ref is not a local directory"
        );
        let commit = repo_ref.commit.to_ascii_lowercase();
        let wanted = format!("{commit}^{{commit}}");
        ensure!(
            git_text(
                &repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &wanted
                ],
            )?
            .as_deref()
                == Some(commit.as_str()),
            "repo_ref is not a Git repository containing the pinned commit"
        );
        if let Some(script) = worktree_path(&verifier[0])? {
            let object = format!("{commit}:{}", script.display());
            ensure!(
                git_text(&repo, &["cat-file", "-t", &object])?.as_deref() == Some("blob"),
                "verifier script is not in the pinned commit"
            );
        }
        Ok(Self {
            repo,
            commit,
            prompt: prompt.clone(),
            verifier: verifier.clone(),
            verifier_timeout_seconds: spec.verifier_timeout_seconds.unwrap_or(VERIFIER_SECONDS.0),
            max_attempt_seconds: spec.max_attempt_seconds.unwrap_or(ATTEMPT_SECONDS.0),
            agent_command: spec.agent_command.clone(),
        })
    }
}

/// The exact components and configuration one side of a pair receives.
#[derive(Serialize)]
pub(crate) struct Arm {
    name: &'static str,
    components: Vec<Component>,
    #[serde(skip_serializing_if = "Option::is_none")]
    configuration: Option<Value>,
}

impl Arm {
    pub(crate) fn new(
        name: &'static str,
        components: Vec<Component>,
        configuration: Option<Value>,
    ) -> Result<Self> {
        for component in &components {
            component.load()?;
        }
        Ok(Self {
            name,
            components,
            configuration,
        })
    }
}

pub(crate) struct Trial<'a> {
    pub case: &'a str,
    pub pair: u8,
    pub task: &'a Task,
    pub arm: &'a Arm,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Accepted,
    Rejected,
    Timeout,
    InfrastructureError,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Timeout,
    VerifierTimeout,
    VerifierFailed,
    VerifierChanged,
    CostCap,
    AgentError,
}

#[derive(Serialize)]
pub(crate) struct Record {
    pub case: String,
    pub pair: u8,
    pub arm: &'static str,
    pub outcome: Outcome,
    pub failure: Option<Failure>,
    pub verifier_exit: Option<i32>,
    pub elapsed_ms: u32,
    pub first_useful_ms: Option<u32>,
    pub cost_microdollars: Option<u64>,
    pub retries: Option<u32>,
    pub tool_calls: Option<u32>,
    /// Redacted tail of the program that decided the outcome.
    pub summary: String,
    #[serde(skip)]
    charged: u64,
}

pub(crate) struct Execution {
    pub records: Vec<Record>,
    /// Why the remaining attempts were not started.
    pub stopped: Option<&'static str>,
    pub charged: u64,
}

// ------------------------------------------------------------------- metrics

/// Optional figures an agent reports as one JSON object on its last stdout line.
#[derive(Default)]
struct Metrics {
    cost: Option<u64>,
    cost_invalid: bool,
    first_useful_ms: Option<u32>,
    retries: Option<u32>,
    tool_calls: Option<u32>,
}

impl Metrics {
    fn parse(stdout: &[u8]) -> Self {
        // A truncated stream has lost its last line.
        if stdout.len() > OUTPUT_BYTES {
            return Self::default();
        }
        let text = String::from_utf8_lossy(stdout);
        let Some(value) = text
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .and_then(|line| serde_json::from_str::<Value>(line).ok())
            .filter(Value::is_object)
        else {
            return Self::default();
        };
        let small = |key: &str| value[key].as_u64().and_then(|n| u32::try_from(n).ok());
        let (reported, cost) = if value["cost_microdollars"].is_null() {
            let usd = &value["total_cost_usd"];
            let cost = usd
                .as_f64()
                .filter(|usd| *usd >= 0.0)
                .map(|usd| (usd * 1e6).ceil() as u64);
            (!usd.is_null(), cost)
        } else {
            (true, value["cost_microdollars"].as_u64())
        };
        // No plan has more than 512 attempts, so a sum of valid costs stays exact.
        let cost = cost.filter(|cost| *cost <= MAX_SAFE_INTEGER / 1024);
        Self {
            cost_invalid: reported && cost.is_none(),
            cost,
            first_useful_ms: small("first_useful_ms"),
            retries: small("retries"),
            tool_calls: small("tool_calls"),
        }
    }

    /// An unreported cost counts as the full ceiling. An unusable one ends the run.
    fn charge(&self, ceiling: u64) -> u64 {
        if self.cost_invalid {
            MAX_SAFE_INTEGER
        } else {
            self.cost.unwrap_or(ceiling)
        }
    }
}

// ------------------------------------------------------------------ isolation

fn private_directory(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .context("create isolated directory")
}

struct Scratch {
    root: PathBuf,
    task: String,
}

impl Scratch {
    fn new(state_dir: &Path, plan_sha256: &str) -> Result<Self> {
        let root = managed_fs::absolute(&state_dir.join("experiment-tmp"))?;
        managed_fs::create_private_directory(&root)?;
        Ok(Self {
            root,
            task: format!("exp-{}-{}", &plan_sha256[..12], unique_suffix()?),
        })
    }

    fn dir(&self) -> PathBuf {
        self.root.join(&self.task)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir().join(name)
    }

    fn remove_worktree(&self, repo: &Path) -> bool {
        let worktree = self.path("worktree");
        let args = ["worktree", "remove", "--force", "--force"].map(std::ffi::OsStr::new);
        let args = [&args[..], &[worktree.as_os_str()]].concat();
        git(repo, &args).is_ok_and(|run| run.status.is_some_and(|status| status.success()))
    }

    fn clean(&self, repo: &Path, has_worktree: bool) -> Result<()> {
        let removed = !has_worktree || self.remove_worktree(repo);
        let mut command = Command::new("/usr/bin/python3");
        command
            .env_clear()
            .args(["-IBS", "-c", SCRATCH])
            .arg(&self.root)
            .arg(&self.task);
        let run = run_bounded(&mut command, Duration::from_secs(CLEANUP_SECONDS))?;
        ensure!(
            run.status.is_some_and(|status| status.success()),
            "cleanup_failed: scratch directory was not removed"
        );
        // Git drops the registration of a missing worktree, so a damaged one
        // can still be deregistered after its files are gone.
        ensure!(
            removed || self.remove_worktree(repo),
            "cleanup_failed: temporary worktree is still registered"
        );
        Ok(())
    }
}

fn unique_suffix() -> Result<String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    Ok(format!(
        "{nanos:x}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Ambient instruction files above the scratch root, by name only.
fn ambient_instructions(root: &Path) -> Vec<&'static str> {
    AMBIENT_FILES
        .into_iter()
        .filter(|name| {
            root.ancestors()
                .any(|dir| dir.join(name).symlink_metadata().is_ok())
        })
        .collect()
}

// ------------------------------------------------------------------ admission

#[derive(Deserialize)]
struct ControlFile {
    paused: bool,
    block_new: bool,
}

/// The kill switch on disk is read again, whatever the supplied check reports.
fn control_stopped(state_dir: &Path) -> Result<bool> {
    let path = managed_fs::absolute(&state_dir.join("control.json"))?;
    if managed_fs::regular_file(&path)?.is_none() {
        return Ok(false);
    }
    let bytes = managed_fs::read_prefix(&path, CONTROL_BYTES + 1)?;
    ensure!(bytes.len() <= CONTROL_BYTES, "oversized control state");
    let control: ControlFile = serde_json::from_slice(&bytes)?;
    Ok(control.paused || control.block_new)
}

fn admission(ctx: &ExecutionContext<'_>) -> std::result::Result<(), &'static str> {
    if control_stopped(&ctx.state_dir).unwrap_or(true) {
        return Err("control_stop_active");
    }
    let Ok(ready) = (ctx.check_readiness)() else {
        return Err("governor_held");
    };
    if ready.control_paused || ready.control_block_new {
        return Err("control_stop_active");
    }
    let admitted = matches!(ready.governor_state.as_str(), "GREEN" | "YELLOW");
    if !admitted || !ready.allow_background_spawns {
        return Err("governor_held");
    }
    Ok(())
}

// ------------------------------------------------------------------ execution

struct Attempt<'a> {
    trial: &'a Trial<'a>,
    scratch: &'a Scratch,
    ctx: &'a ExecutionContext<'a>,
    ceiling: u64,
}

impl Attempt<'_> {
    fn add_worktree(&self) -> Result<()> {
        let worktree = self.scratch.path("worktree");
        let run = git(
            &self.trial.task.repo,
            &[
                "worktree".as_ref(),
                "add".as_ref(),
                "--quiet".as_ref(),
                "--detach".as_ref(),
                worktree.as_os_str(),
                self.trial.task.commit.as_ref(),
            ],
        )?;
        ensure!(
            run.status.is_some_and(|status| status.success()),
            "could not create the temporary worktree: {}",
            self.summary(&run.stderr)
        );
        Ok(())
    }

    fn populate(&self) -> Result<()> {
        for name in ["home", "xdg", "claude", "codex"] {
            private_directory(&self.scratch.path(name))?;
        }
        let skills =
            ["claude/skills", "codex/skills", "xdg/agents/skills"].map(|p| self.scratch.path(p));
        for dir in &skills {
            managed_fs::create_private_directory(dir)?;
        }
        for component in &self.trial.arm.components {
            component.materialize(&skills)?;
        }
        let mut manifest = serde_json::to_value(self.trial.arm)?;
        manifest["version"] = json!(1);
        manifest["case"] = json!(self.trial.case);
        managed_fs::atomic_write(
            &self.scratch.path("home/.keel-arm-manifest.json"),
            &serde_json::to_vec(&manifest)?,
            None,
        )
    }

    /// Build a child that inherits nothing from the operator except PATH.
    fn command(&self, argv: &[String]) -> Result<Command> {
        let worktree = self.scratch.path("worktree");
        let mut command = match worktree_path(&argv[0])? {
            Some(relative) => Command::new(worktree.join(relative)),
            None => Command::new(&argv[0]),
        };
        command
            .args(&argv[1..])
            .current_dir(&worktree)
            .env_clear()
            .env("PATH", search_path())
            .env("HOME", self.scratch.path("home"))
            .env("XDG_CONFIG_HOME", self.scratch.path("xdg"))
            .env("CLAUDE_CONFIG_DIR", self.scratch.path("claude"))
            .env("CODEX_HOME", self.scratch.path("codex"))
            .env("TERM", "dumb")
            .env("KEEL_EXPERIMENT_ARM", self.trial.arm.name)
            .env("KEEL_EXPERIMENT_CASE", self.trial.case)
            .env("KEEL_EXPERIMENT_PROMPT", &self.trial.task.prompt);
        Ok(command)
    }

    fn agent_argv(&self) -> Result<Vec<String>> {
        let argv = self
            .trial
            .task
            .agent_command
            .as_ref()
            .context("missing_agent_command")?;
        let model = self
            .trial
            .arm
            .configuration
            .as_ref()
            .and_then(|c| c["model_revision"].as_str());
        Ok(argv
            .iter()
            .map(|arg| {
                let arg = match model {
                    Some(model) => arg.replace("{model_revision}", model),
                    None => arg.clone(),
                };
                // Expand the prompt last so its own text is never a template.
                arg.replace("{prompt}", &self.trial.task.prompt)
            })
            .collect())
    }

    /// An agent must not pass by editing the script that grades it.
    fn verifier_script(&self) -> Result<Option<Vec<u8>>> {
        worktree_path(&self.trial.task.verifier[0])?
            .map(|path| {
                read_single_link(&self.scratch.path("worktree").join(path), COMPONENT_BYTES)
            })
            .transpose()
    }

    fn summary(&self, bytes: &[u8]) -> String {
        let text = String::from_utf8_lossy(bytes);
        let mut text =
            (self.ctx.redact)(&text).replace(&*self.scratch.dir().to_string_lossy(), "<scratch>");
        text = text.replace(&*self.trial.task.repo.to_string_lossy(), "<repo>");
        if let Some(home) = std::env::var_os("HOME").filter(|home| home.len() > 1) {
            text = text.replace(&*home.to_string_lossy(), "~");
        }
        let text: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let text = text.trim();
        // Check the whole text, because a cut can hide the marker before a value.
        if text.is_empty() {
            return String::new();
        }
        if display_metadata(text, 1).is_none() {
            return "[REDACTED]".into();
        }
        let skip = text.chars().count().saturating_sub(SUMMARY_CHARS);
        text.chars().skip(skip).collect()
    }

    fn run(&self) -> Result<Record> {
        self.populate()?;
        let task = self.trial.task;
        let script = self.verifier_script()?;
        let agent = run_bounded(
            &mut self.command(&self.agent_argv()?)?,
            Duration::from_secs(task.max_attempt_seconds),
        );
        let mut record = Record {
            case: self.trial.case.into(),
            pair: self.trial.pair,
            arm: self.trial.arm.name,
            outcome: Outcome::InfrastructureError,
            failure: Some(Failure::AgentError),
            verifier_exit: None,
            elapsed_ms: 0,
            first_useful_ms: None,
            cost_microdollars: None,
            retries: None,
            tool_calls: None,
            summary: String::new(),
            charged: self.ceiling,
        };
        let Ok(agent) = agent else {
            record.summary = "agent command could not be started".into();
            return Ok(record);
        };
        let metrics = Metrics::parse(&agent.stdout);
        record.charged = metrics.charge(self.ceiling);
        record.elapsed_ms = u32::try_from(agent.elapsed.as_millis()).unwrap_or(u32::MAX);
        record.first_useful_ms = metrics
            .first_useful_ms
            .filter(|ms| *ms <= record.elapsed_ms);
        record.cost_microdollars = metrics.cost;
        record.retries = metrics.retries;
        record.tool_calls = metrics.tool_calls;
        match agent.status {
            None => {
                record.outcome = Outcome::Timeout;
                record.failure = Some(Failure::Timeout);
            }
            Some(status) if !status.success() => {
                record.summary = self.summary(&agent.stderr);
                if record.summary.is_empty() {
                    record.summary = match (status.code(), status.signal()) {
                        (Some(code), _) => format!("agent exited with status {code}"),
                        (None, signal) => format!("agent ended by signal {}", signal.unwrap_or(0)),
                    };
                }
            }
            Some(_) if self.verifier_script().ok().flatten() != script => {
                record.outcome = Outcome::Rejected;
                record.failure = Some(Failure::VerifierChanged);
            }
            Some(_) => self.verify(&mut record)?,
        }
        Ok(record)
    }

    fn verify(&self, record: &mut Record) -> Result<()> {
        let task = self.trial.task;
        let run = run_bounded(
            &mut self.command(&task.verifier)?,
            Duration::from_secs(task.verifier_timeout_seconds),
        )
        .context("start verifier")?;
        record.verifier_exit = run.status.and_then(|status| status.code());
        (record.outcome, record.failure) = match run.status {
            None => (Outcome::Timeout, Some(Failure::VerifierTimeout)),
            Some(status) if status.success() => (Outcome::Accepted, None),
            Some(_) => (Outcome::Rejected, Some(Failure::VerifierFailed)),
        };
        let mut output = run.stdout;
        output.extend_from_slice(&run.stderr);
        record.summary = self.summary(&output);
        Ok(())
    }
}

fn attempt(
    trial: &Trial<'_>,
    ctx: &ExecutionContext<'_>,
    plan_sha256: &str,
    ceiling: u64,
) -> (Result<Record>, Result<()>) {
    let scratch = match Scratch::new(&ctx.state_dir, plan_sha256) {
        Ok(scratch) => scratch,
        Err(error) => return (Err(error), Ok(())),
    };
    if let Err(error) = private_directory(&scratch.dir()) {
        return (Err(error), Ok(()));
    }
    let attempt = Attempt {
        trial,
        scratch: &scratch,
        ctx,
        ceiling,
    };
    let added = attempt.add_worktree();
    let has_worktree = added.is_ok();
    let result = added.and_then(|()| attempt.run());
    (result, scratch.clean(&trial.task.repo, has_worktree))
}

/// Run every trial in order and stop at the first refusal.
///
/// A refusal before the first attempt is an error. A later one keeps the
/// observations already paid for, and scoring reports the rest as missing.
pub(crate) fn execute(
    trials: &[Trial<'_>],
    ceiling: u64,
    budget: u64,
    plan_sha256: &str,
    ctx: &ExecutionContext<'_>,
) -> Result<Execution> {
    let mut run = Execution {
        records: Vec::with_capacity(trials.len()),
        stopped: None,
        charged: 0,
    };
    for trial in trials {
        let refusal = admission(ctx).err().or_else(|| {
            (run.charged.saturating_add(ceiling) > budget).then_some("spend_ceiling_reached")
        });
        if let Some(reason) = refusal {
            ensure!(!run.records.is_empty(), "{reason}: no attempt was started");
            run.stopped = Some(reason);
            break;
        }
        let (result, cleaned) = attempt(trial, ctx, plan_sha256, ceiling);
        match result {
            Ok(record) => {
                run.charged = run.charged.saturating_add(record.charged);
                run.records.push(record);
            }
            Err(error) if run.records.is_empty() => {
                return Err(match cleaned {
                    Ok(()) => error,
                    Err(cleanup) => error.context(cleanup.to_string()),
                });
            }
            Err(_) => run.stopped = Some("setup_failed"),
        }
        if cleaned.is_err() {
            run.stopped = Some("cleanup_failed");
        }
        if run.stopped.is_some() {
            break;
        }
    }
    if run.stopped.is_none() && run.charged > budget {
        run.stopped = Some("spend_ceiling_reached");
    }
    Ok(run)
}

// ------------------------------------------------------------------- receipts

/// Everything a run needs that differs between an ablation and a benchmark.
pub(crate) struct Job<'a> {
    pub name: &'a str,
    /// Evidence directory that Studio reads scorecards from.
    pub evidence: &'static str,
    pub plan_sha256: &'a str,
    pub ceiling: u64,
    pub budget: u64,
    pub tasks: BTreeMap<&'a str, &'a Task>,
    pub arms: Value,
    pub trials: Vec<Trial<'a>>,
}

pub(crate) struct Outputs {
    pub(crate) results: PathBuf,
    pub(crate) score: PathBuf,
}

impl Outputs {
    fn plan(job: &Job<'_>, request: &Request<'_>, state_dir: &Path) -> Result<Self> {
        let run = format!(
            "{}-{}-{}",
            job.name,
            &job.plan_sha256[..12],
            unique_suffix()?
        );
        let path = |given: &Option<PathBuf>, default: PathBuf| {
            managed_fs::absolute(given.as_deref().unwrap_or(&default))
        };
        let outputs = Self {
            results: path(
                &request.out,
                state_dir
                    .join("experiment-runs")
                    .join(format!("{run}.json")),
            )?,
            score: path(
                &request.score_out,
                state_dir.join(job.evidence).join(format!("{run}.json")),
            )?,
        };
        ensure!(
            outputs.results != outputs.score,
            "results and score need different files"
        );
        for path in [&outputs.results, &outputs.score] {
            // Refuse before spending anything, and never replace earlier evidence.
            ensure!(
                managed_fs::regular_file(path)?.is_none(),
                "output already exists: {}",
                path.display()
            );
        }
        Ok(outputs)
    }
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    let mut bytes = Vec::new();
    crate::json_value(&mut bytes, value)?;
    reject_secrets(std::str::from_utf8(&bytes)?)?;
    managed_fs::atomic_write(path, &bytes, None)
}

pub(crate) fn scrubbed_path(path: &Path, ctx: &ExecutionContext<'_>) -> Result<String> {
    let raw = path.to_string_lossy();
    let scrubbed = (ctx.redact)(&raw);
    ensure!(scrubbed == raw, "experiment path rejected by secret filter");
    reject_secrets(&scrubbed)?;
    Ok(scrubbed)
}

/// Preview a job, or execute it and write its results and scorecard.
pub(crate) fn run_job<W: Write>(
    job: &Job<'_>,
    request: &Request<'_>,
    ctx: Option<&ExecutionContext<'_>>,
    out: &mut W,
    score: impl FnOnce(&Execution, &Outputs, &ExecutionContext<'_>) -> Result<(Value, Value)>,
) -> Result<ExitCode> {
    if !request.apply {
        let root = ctx
            .map_or(Path::new("<state>"), |ctx| &ctx.state_dir)
            .join("experiment-tmp");
        let isolated = ["worktree", "home", "xdg", "claude", "codex"]
            .map(|name| root.join("<task>").join(name));
        let order: Vec<_> = job
            .trials
            .iter()
            .map(|t| json!({"case": t.case, "pair": t.pair, "arm": t.arm.name}))
            .collect();
        if !request.json {
            writeln!(out, "Preview only. Add --apply to start attempts.")?;
        }
        crate::json_value(
            out,
            &json!({
                "version": 1, "status": "preview", "execution_authorized": false,
                "plan_sha256": job.plan_sha256, "attempts": job.trials.len(),
                "max_microdollars_per_attempt": job.ceiling, "max_microdollars": job.budget,
                "order": order, "arms": job.arms, "tasks": job.tasks,
                "isolated_paths": isolated,
                "ambient_instructions": ctx.map(|_| ambient_instructions(&root)),
            }),
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let ctx = ctx.context("missing_execution_gate: this entry point can only preview a run")?;
    ensure!(
        job.tasks.values().all(|task| task.agent_command.is_some()),
        "missing_agent_command: agent_command is required to apply a run"
    );
    let state_dir = managed_fs::absolute(&ctx.state_dir)?;
    let outputs = Outputs::plan(job, request, &state_dir)?;
    let run = execute(&job.trials, job.ceiling, job.budget, job.plan_sha256, ctx)?;
    let (results, scorecard) = score(&run, &outputs, ctx)?;
    write_json(&outputs.results, &results)?;
    write_json(&outputs.score, &scorecard)?;
    let status = if run.stopped.is_some() {
        "stopped"
    } else {
        "completed"
    };
    crate::json_value(
        out,
        &json!({
            "version": 1, "status": status, "stopped_reason": run.stopped,
            "plan_sha256": job.plan_sha256,
            "attempts_planned": job.trials.len(), "attempts_recorded": run.records.len(),
            "charged_microdollars": run.charged, "max_microdollars": job.budget,
            "ambient_instructions": ambient_instructions(&state_dir.join("experiment-tmp")),
            "results": outputs.results, "score": outputs.score,
            "attempts": run.records, "scorecard": scorecard,
        }),
    )?;
    Ok(if run.stopped.is_some() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

pub(crate) fn base_directory(descriptor: &Path) -> &Path {
    descriptor
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

// ------------------------------------------------------------------- ablation

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum AblationArm {
    Off,
    On,
}

/// The scored part of an attempt. The scorecard carries it so that the counts
/// can be recomputed before they support a proposal.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AblationAttempt {
    pair: u8,
    arm: AblationArm,
    outcome: Outcome,
    failure: Option<Failure>,
    elapsed_ms: u32,
    first_useful_ms: Option<u32>,
    cost_microdollars: Option<u64>,
    retries: Option<u32>,
    tool_calls: Option<u32>,
}

fn median(mut values: Vec<u32>) -> Option<f64> {
    values.sort_unstable();
    let n = values.len();
    (n > 0).then(|| (f64::from(values[(n - 1) / 2]) + f64::from(values[n / 2])) / 2.0)
}

struct ArmScore {
    accepted: usize,
    graded: usize,
    value: Value,
    rate: f64,
    retries: Option<f64>,
}

fn score_ablation(case: &Case, plan_sha256: &str, attempts: &[AblationAttempt]) -> Result<Value> {
    let planned = usize::from(case.pairs);
    let mut slots = BTreeMap::new();
    for attempt in attempts {
        ensure!(
            (1..=case.pairs).contains(&attempt.pair)
                && attempt
                    .first_useful_ms
                    .is_none_or(|ms| ms <= attempt.elapsed_ms),
            "invalid attempt"
        );
        ensure!(
            slots.insert((attempt.arm, attempt.pair), attempt).is_none(),
            "duplicate attempt"
        );
    }
    let accepted = |arm, pair| {
        slots
            .get(&(arm, pair))
            .is_some_and(|a| a.outcome == Outcome::Accepted)
    };
    let score = |arm: AblationArm, label: String| -> Result<ArmScore> {
        let rows: Vec<_> = attempts.iter().filter(|a| a.arm == arm).collect();
        let count = |outcome| rows.iter().filter(|a| a.outcome == outcome).count();
        let (passed, rejected) = (count(Outcome::Accepted), count(Outcome::Rejected));
        // Compare durations only where both sides finished the task.
        let elapsed = rows
            .iter()
            .filter(|a| accepted(AblationArm::Off, a.pair) && accepted(AblationArm::On, a.pair))
            .map(|a| a.elapsed_ms)
            .collect();
        let cost = rows
            .iter()
            .map(|a| a.cost_microdollars)
            .try_fold(0u64, |sum, cost| sum.checked_add(cost?))
            .filter(|_| rows.len() == planned);
        ensure!(
            cost.is_none_or(|cost| cost <= MAX_SAFE_INTEGER),
            "unsafe total spend"
        );
        let retries: Option<Vec<_>> = rows.iter().map(|a| a.retries).collect();
        let retries = retries.and_then(median);
        let rate = passed as f64 / planned as f64;
        Ok(ArmScore {
            accepted: passed,
            graded: passed + rejected,
            value: json!({
                "label": label, "accepted": passed, "planned": planned, "rate": rate,
                "rejected": rejected, "timeouts": count(Outcome::Timeout),
                "infrastructure_errors": count(Outcome::InfrastructureError),
                "missing": planned - rows.len(),
                "median_ms": median(elapsed), "median_retries": retries,
                "cost_microdollars": cost,
            }),
            rate,
            retries,
        })
    };
    let off = score(AblationArm::Off, format!("Without {}", case.vary))?;
    let on = score(AblationArm::On, format!("With {}", case.vary))?;
    let (mut on_wins, mut off_wins, mut ties, mut inconclusive) = (0, 0, 0, 0);
    for pair in 1..=case.pairs {
        let grade = |arm| match slots.get(&(arm, pair)).map(|a| a.outcome) {
            Some(Outcome::Accepted) => Some(true),
            Some(Outcome::Rejected) => Some(false),
            _ => None,
        };
        match (grade(AblationArm::Off), grade(AblationArm::On)) {
            (Some(a), Some(b)) if a == b => ties += 1,
            (Some(_), Some(true)) => on_wins += 1,
            (Some(_), Some(false)) => off_wins += 1,
            _ => inconclusive += 1,
        }
    }
    let regressions: &[&str] = if on.accepted < off.accepted {
        &[&case.vary]
    } else {
        &[]
    };
    Ok(json!({
        "version": 1,
        "id": format!("ablation-{}-{}", case.vary, &plan_sha256[..12]),
        "title": format!("Ablation: {} off and on", case.vary),
        "provenance": "ablation", "comparison": "ablation",
        "plan_sha256": plan_sha256, "sample_n": case.pairs,
        "complete": off.graded == planned && on.graded == planned,
        "arm_a": off.value, "arm_b": on.value,
        "pairs": {"on_wins": on_wins, "off_wins": off_wins, "ties": ties,
            "inconclusive": inconclusive},
        "regressions": regressions,
        "cases": [{
            "id": case.vary,
            "arm_a_accepted": off.accepted, "arm_a_planned": planned,
            "arm_b_accepted": on.accepted, "arm_b_planned": planned,
        }],
        "l0_lines_saved": case.l0_lines_saved,
        "pass_rate_delta": on.rate - off.rate,
        "retry_delta": on.retries.zip(off.retries).map(|(on, off)| on - off),
        "attempts": attempts,
        "cli_command": "keel experiment run --case case.json --dry-run --json",
    }))
}

/// Pair counts recomputed from a scorecard and the case it claims to score.
pub(crate) struct AblationEvidence {
    pub component: String,
    pub component_sha256: String,
    pub score_sha256: String,
    pub off: [usize; 2],
    pub on: [usize; 2],
    pub ceiling: u64,
    pub l0_lines_saved: Option<usize>,
}

pub(crate) fn verified_ablation(case: &str, score: &str) -> Result<AblationEvidence> {
    let (case, plan) = super::planned(case)?;
    reject_secrets(score)?;
    let mut score: Value =
        serde_json::from_str(score).map_err(|_| anyhow!("invalid experiment score schema"))?;
    if let Some(obj) = score.as_object_mut() {
        for key in ["case_path", "score_path", "results_path"] {
            if let Some(val) = obj.remove(key) {
                let text = val.as_str().context("invalid experiment score schema")?;
                reject_secrets(text)?;
            }
        }
    }
    let plan_sha256 = plan["plan_sha256"].as_str().unwrap_or_default();
    ensure!(
        score["plan_sha256"] == plan_sha256,
        "score does not match plan"
    );
    let attempts: Vec<AblationAttempt> = serde_json::from_value(score["attempts"].clone())
        .map_err(|_| anyhow!("invalid experiment score schema"))?;
    let expected = score_ablation(&case, plan_sha256, &attempts)?;
    // Normalize through text: both sides then have the same parsed floats.
    let expected: Value = serde_json::from_str(&expected.to_string())?;
    ensure!(
        score == expected,
        "score does not match its recorded attempts"
    );
    ensure!(score["complete"] == true, "incomplete comparison");
    let accepted = |arm: AblationArm| {
        let count = attempts
            .iter()
            .filter(|a| a.arm == arm && a.outcome == Outcome::Accepted)
            .count();
        [count, usize::from(case.pairs)]
    };
    let component_sha256 = case
        .optional
        .iter()
        .find(|pin| pin.id == case.vary)
        .map(|pin| pin.sha256.clone())
        .context("missing varied component")?;
    Ok(AblationEvidence {
        score_sha256: fingerprint(&score)?,
        off: accepted(AblationArm::Off),
        on: accepted(AblationArm::On),
        ceiling: case.max_microdollars_per_attempt,
        l0_lines_saved: case.l0_lines_saved,
        component_sha256,
        component: case.vary,
    })
}

/// Required controls for `off`. The same controls plus the varied one for `on`.
fn ablation_arms(case: &Case, spec: &CaseRunnerSpec, base: &Path) -> Result<[Arm; 2]> {
    let sources = spec
        .components
        .as_ref()
        .context("not runnable: components are required")?;
    ensure!(
        sources.keys().all(|id| {
            case.required
                .iter()
                .chain(&case.optional)
                .any(|pin| &pin.id == id)
        }),
        "components names an unpinned component"
    );
    let resolve = |pin: &Pin| -> Result<Component> {
        ensure!(digest(&pin.sha256), "invalid component digest");
        let source = sources
            .get(&pin.id)
            .with_context(|| format!("component {} has no local source", pin.id))?;
        Ok(Component::new(
            &pin.id,
            &pin.sha256,
            managed_fs::absolute(&base.join(source))?,
        ))
    };
    let off = case
        .required
        .iter()
        .map(resolve)
        .collect::<Result<Vec<_>>>()?;
    let mut on = off.clone();
    for pin in case.optional.iter().filter(|pin| pin.id == case.vary) {
        on.push(resolve(pin)?);
    }
    Ok([Arm::new("off", off, None)?, Arm::new("on", on, None)?])
}

pub(super) fn run_ablation(
    request: &Request<'_>,
    ctx: Option<&ExecutionContext<'_>>,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let case_path = managed_fs::absolute(request.descriptor)?;
    let (case, plan) = super::planned(&read_text(request.descriptor, CASE_BYTES)?)?;
    let spec = case.runner_spec();
    let base = base_directory(request.descriptor);
    let task = Task::prepare(&spec, base)?;
    let arms = ablation_arms(&case, &spec, base)?;
    let plan_sha256 = plan["plan_sha256"].as_str().context("missing plan")?;
    let mut trials = Vec::new();
    for (pair, order) in (1u8..).zip(plan["order"].as_array().into_iter().flatten()) {
        for name in order.as_array().into_iter().flatten() {
            let arm = arms
                .iter()
                .find(|arm| name == arm.name)
                .context("unknown planned arm")?;
            trials.push(Trial {
                case: &case.vary,
                pair,
                task: &task,
                arm,
            });
        }
    }
    let job = Job {
        name: &case.vary,
        evidence: "experiments",
        plan_sha256,
        ceiling: case.max_microdollars_per_attempt,
        budget: plan["max_microdollars"].as_u64().context("missing plan")?,
        tasks: BTreeMap::from([(case.vary.as_str(), &task)]),
        arms: serde_json::to_value(&arms)?,
        trials,
    };
    run_job(&job, request, ctx, out, |run, outputs, ctx| {
        let attempts: Vec<_> = run
            .records
            .iter()
            .map(|r| AblationAttempt {
                pair: r.pair,
                arm: if r.arm == "on" {
                    AblationArm::On
                } else {
                    AblationArm::Off
                },
                outcome: r.outcome,
                failure: r.failure,
                elapsed_ms: r.elapsed_ms,
                first_useful_ms: r.first_useful_ms,
                cost_microdollars: r.cost_microdollars,
                retries: r.retries,
                tool_calls: r.tool_calls,
            })
            .collect();
        let mut scorecard = score_ablation(&case, plan_sha256, &attempts)?;
        if let Some(obj) = scorecard.as_object_mut() {
            obj.insert("case_path".into(), json!(scrubbed_path(&case_path, ctx)?));
            obj.insert(
                "score_path".into(),
                json!(scrubbed_path(&outputs.score, ctx)?),
            );
            obj.insert(
                "results_path".into(),
                json!(scrubbed_path(&outputs.results, ctx)?),
            );
        }
        Ok((
            json!({
                "version": 1, "comparison": "ablation", "plan_sha256": plan_sha256,
                "stopped_reason": run.stopped, "arms": arms, "attempts": run.records,
            }),
            scorecard,
        ))
    })
}
