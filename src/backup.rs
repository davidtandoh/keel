//! Preview and record local trace snapshots and knowledge-base Git state.

use std::env;
use std::fs::{self, DirBuilder};
use std::io::{BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::Serialize;

use crate::{ConfigOptions, adapters, component, json, managed_fs, ops_files, process, schema};

const GIT_SECONDS: u64 = 30;
// A busy SQLite writer may delay the online snapshot. Bound its total runtime.
const SQLITE_SECONDS: u64 = 600;
const SNAPSHOT_LIMIT: u64 = 64 * schema::GIB;

#[derive(Args)]
pub struct Options {
    #[command(flatten)]
    config: ConfigOptions,
    #[arg(long)]
    dest: Option<PathBuf>,
    #[arg(long)]
    mlflow_db: Option<PathBuf>,
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    #[arg(long)]
    apply: bool,
}

impl Options {
    pub fn json_requested(&self) -> bool {
        self.config.json
    }
}

#[derive(Serialize)]
struct BackupReport {
    status: &'static str,
    receipt_path: PathBuf,
    knowledge: Option<KnowledgeState>,
    mlflow: Option<SqliteSnapshot>,
}

#[derive(Serialize)]
struct KnowledgeState {
    path: PathBuf,
    head: String,
    dirty: bool,
    ahead: Option<u64>,
    behind: Option<u64>,
    unpushed: Option<bool>,
}

#[derive(Serialize)]
struct SqliteSnapshot {
    source: PathBuf,
    status: &'static str,
    snapshot: Option<PathBuf>,
    working_dir: Option<PathBuf>,
    argv: Option<Vec<String>>,
    sha256: Option<String>,
}

fn git(path: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new("git");
    for (key, _) in env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
        .arg(path)
        .args(arguments);
    command
}

fn commit(bytes: &[u8]) -> Result<&str> {
    let sha = std::str::from_utf8(bytes)?.trim();
    ensure!(
        matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Git did not return a full commit SHA"
    );
    Ok(sha)
}

fn knowledge_state(path: PathBuf) -> Result<KnowledgeState> {
    managed_fs::check_directory(&path)?;
    let head = process::bounded_output(
        &mut git(&path, &["rev-parse", "--verify", "HEAD^{commit}"]),
        GIT_SECONDS,
    )
    .context("read knowledge-base HEAD")?;
    let head = commit(&head)?;
    let changes = process::bounded_output(&mut git(&path, &["status", "--porcelain"]), GIT_SECONDS)
        .context("read knowledge-base Git status")?;
    let (status, upstream) = process::bounded_output_status(
        &mut git(
            &path,
            &["rev-parse", "--verify", "--quiet", "@{upstream}^{commit}"],
        ),
        GIT_SECONDS,
    )
    .context("read knowledge-base upstream")?;
    let (ahead, behind) = if status.success() {
        let range = format!("{head}...{}", commit(&upstream)?);
        let counts = process::bounded_output(
            &mut git(&path, &["rev-list", "--left-right", "--count", &range]),
            GIT_SECONDS,
        )
        .context("count knowledge-base commits against local upstream")?;
        let (ahead, behind) = std::str::from_utf8(&counts)?
            .trim()
            .split_once('\t')
            .context("Git did not return ahead and behind counts")?;
        (Some(ahead.parse()?), Some(behind.parse()?))
    } else {
        // Git returns 128 when no upstream is configured and 1 when the ref
        // is unresolved. Preserve the unknown state in the receipt.
        ensure!(
            matches!(status.code(), Some(1 | 128)),
            "Git upstream check exited with {status}"
        );
        (None, None)
    };
    let current = process::bounded_output(
        &mut git(&path, &["rev-parse", "--verify", "HEAD^{commit}"]),
        GIT_SECONDS,
    )
    .context("recheck knowledge-base HEAD")?;
    ensure!(
        commit(&current)? == head,
        "knowledge-base HEAD changed during inspection"
    );
    Ok(KnowledgeState {
        path,
        head: head.to_owned(),
        dirty: !changes.is_empty(),
        ahead,
        behind,
        unpushed: ahead.map(|count| count > 0),
    })
}

impl SqliteSnapshot {
    fn plan(source: PathBuf, dest: &Path) -> Result<Self> {
        if managed_fs::regular_file(&source)?.is_none() {
            return Ok(Self {
                source,
                status: "source_missing",
                snapshot: None,
                working_dir: None,
                argv: None,
                sha256: None,
            });
        }
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let working_dir = dest.join(format!("mlflow-{stamp}-{}", std::process::id()));
        let snapshot = working_dir.join("mlflow.sqlite");
        // SQLite receives a fixed relative output name in an exclusive private
        // directory. No operator path enters the dot command parser.
        let argv = [
            "sqlite3",
            "-batch",
            "-bail",
            "-init",
            "/dev/null",
            "-readonly",
            source
                .to_str()
                .context("MLflow database path must be UTF-8")?,
            ".backup .snapshot-in-progress",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        Ok(Self {
            source,
            status: "planned",
            snapshot: Some(snapshot),
            working_dir: Some(working_dir),
            argv: Some(argv),
            sha256: None,
        })
    }

    fn apply(&mut self) -> Result<()> {
        let Some((working_dir, (snapshot, argv))) = self
            .working_dir
            .as_ref()
            .zip(self.snapshot.as_ref().zip(self.argv.as_ref()))
        else {
            return Ok(());
        };
        ensure!(
            managed_fs::regular_file(&self.source)?.is_some(),
            "MLflow database disappeared"
        );
        managed_fs::open_regular(&self.source)?;
        DirBuilder::new()
            .mode(0o700)
            .create(working_dir)
            .with_context(|| format!("reserve new snapshot directory {}", working_dir.display()))?;
        let staged = working_dir.join(".snapshot-in-progress");
        ops_files::create_new(&staged, &[], 0o600)?;
        process::bounded_output(
            Command::new(&argv[0])
                .args(&argv[1..])
                .current_dir(working_dir),
            SQLITE_SECONDS,
        )
        .context("run SQLite online backup")?;
        let file = managed_fs::open_regular(&staged)?;
        let sha256 = component::digest(BufReader::new(&file), SNAPSHOT_LIMIT)?;
        file.sync_all()?;
        ensure!(
            managed_fs::regular_file(snapshot)?.is_none(),
            "snapshot already exists"
        );
        fs::rename(&staged, snapshot).context("publish SQLite snapshot")?;
        managed_fs::lock_directory(working_dir, false)?.sync_all()?;
        self.sha256 = Some(sha256);
        self.status = "snapshotted";
        Ok(())
    }
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let config = managed_fs::absolute(&options.config.config)?;
    let fleet = schema::load(&config)?;
    let dest = if let Some(path) = &options.dest {
        backup_path(path, &config)?
    } else {
        config.with_file_name(".keel").join("backups")
    };
    managed_fs::check_directory(&dest)?;
    let receipt_path = dest.join("backup-latest.json");
    managed_fs::regular_file(&receipt_path)?;
    let knowledge = fleet
        .knowledge
        .source_path
        .as_deref()
        .map(|source| {
            adapters::config_relative_path(source, &config)
                .and_then(|path| managed_fs::absolute(&path))
        })
        .transpose()?
        .map(knowledge_state)
        .transpose()?;
    let mlflow = options
        .mlflow_db
        .as_deref()
        .map(|path| SqliteSnapshot::plan(backup_path(path, &config)?, &dest))
        .transpose()?;
    let mut report = BackupReport {
        status: if options.apply { "applied" } else { "planned" },
        receipt_path,
        knowledge,
        mlflow,
    };
    if options.apply {
        let directory = managed_fs::lock_directory(&dest, true)?;
        managed_fs::regular_file(&report.receipt_path)?;
        if let Some(snapshot) = &mut report.mlflow {
            snapshot.apply()?;
        }
        let mut bytes = Vec::new();
        json(&mut bytes, &report)?;
        managed_fs::atomic_write(&report.receipt_path, &bytes, None)?;
        directory.sync_all()?;
    }
    if options.config.json {
        json(out, &report)?;
    } else {
        writeln!(out, "{}: {}", report.status, report.receipt_path.display())?;
        if let Some(knowledge) = &report.knowledge {
            writeln!(
                out,
                "knowledge: {} at {}, dirty={}, ahead={:?}, behind={:?} (local upstream ref)",
                knowledge.path.display(),
                knowledge.head,
                knowledge.dirty,
                knowledge.ahead,
                knowledge.behind,
            )?;
        }
        if let Some(snapshot) = &report.mlflow {
            writeln!(
                out,
                "MLflow: {} ({})",
                snapshot.source.display(),
                snapshot.status
            )?;
            if let Some(path) = &snapshot.snapshot {
                writeln!(out, "  snapshot: {}", path.display())?;
            }
            if let Some(argv) = &snapshot.argv {
                writeln!(out, "  {}", process::display_command(argv))?;
            }
            if let Some(digest) = &snapshot.sha256 {
                writeln!(out, "  SHA-256: {digest}")?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn backup_path(path: &Path, config: &Path) -> Result<PathBuf> {
    if let Some(path) = path.to_str().filter(|path| path.starts_with("~/")) {
        return managed_fs::absolute(&adapters::config_relative_path(path, config)?);
    }
    managed_fs::absolute(path)
}
