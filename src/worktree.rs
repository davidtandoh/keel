//! Local, guarded leases for Git worktrees.
#[path = "completions.rs"]
pub mod completions;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{managed_fs, process};

// Bound local Git metadata and index queries when a repository stalls.
const GIT_QUERY_SECONDS: u64 = 10;
// Checkout and removal can take longer because they touch the working tree.
const GIT_WORKTREE_SECONDS: u64 = 30;
const MAX_LEASES: usize = 1024;
const MAX_METADATA: usize = 16 * 1024;
const MAX_BOOTSTRAP_ENTRIES: usize = 4096;
const MAX_BOOTSTRAP_DEPTH: usize = 32;
const MAX_PARALLEL_LANES: usize = 6;
const MAX_TREEHOUSE_STATE: usize = 1024 * 1024;

#[derive(Subcommand)]
pub enum Command {
    List {
        #[arg(long)]
        json: bool,
    },
    Status {
        #[arg(long)]
        json: bool,
    },
    Conflicts {
        #[arg(long)]
        repo: PathBuf,
        #[arg(long = "lane", required = true, num_args = 1..=6)]
        lanes: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    MigrateTreehouse {
        #[arg(long)]
        repo: PathBuf,
        #[arg(long)]
        legacy_root: Option<PathBuf>,
        #[command(flatten)]
        action: ActionOptions,
    },
    Completions {
        shell: completions::ShellKind,
    },
    Lease(LeaseOptions),
    Release(ReleaseOptions),
    Prune(ActionOptions),
}
#[derive(Args)]
pub struct LeaseOptions {
    #[arg(long)]
    repo: PathBuf,
    #[arg(long)]
    branch: String,
    #[arg(long, conflicts_with = "dry_run")]
    apply: bool,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    json: bool,
}
#[derive(Args)]
pub struct ReleaseOptions {
    #[arg(long)]
    id: String,
    #[arg(long, conflicts_with = "dry_run")]
    apply: bool,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    json: bool,
}
#[derive(Args)]
pub struct ActionOptions {
    #[arg(long, conflicts_with = "dry_run")]
    apply: bool,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    json: bool,
}
#[derive(Clone, Deserialize, Serialize)]
struct Lease {
    id: String,
    repo: PathBuf,
    branch: String,
    path: PathBuf,
    created_utc: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    imported: bool,
}
pub fn flat_branch_name(branch: &str) -> Result<String> {
    ensure!(
        !branch.is_empty()
            && !branch.starts_with('-')
            && branch.len() <= 128
            && !branch.contains("..")
            && branch != "@"
            && branch.split('/').all(|part| !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('.')
                && !part.ends_with(".lock"))
            && !branch.contains("@{")
            && !branch
                .bytes()
                .any(|b| b.is_ascii_control() || b" ~^:?*[\\".contains(&b)),
        "unsafe branch name"
    );
    Ok(branch
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect())
}

fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
fn pool() -> Result<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is required")?);
    managed_fs::absolute(&home.join(".keel/worktrees"))
}
fn private_dir(path: &Path) -> Result<()> {
    managed_fs::check_directory(path)?;
    if let Some(metadata) = managed_fs::directory(path)? {
        if path.starts_with(pool()?) {
            ensure!(
                metadata.permissions().mode() & 0o077 == 0,
                "managed pool directory must have mode 0700"
            );
        }
    } else {
        let parent = path.parent().context("directory has no parent")?;
        private_dir(parent)?;
        let mut builder = fs::DirBuilder::new();
        match builder.mode(0o700).create(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => private_dir(path)?,
            Err(error) => return Err(error).with_context(|| format!("create {}", path.display())),
        }
    }
    Ok(())
}
fn metadata_path(root: &Path, id: &str) -> PathBuf {
    root.join(".leases").join(format!("{id}.json"))
}
fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let bytes = process::bounded_output(process::git_command(repo).args(args), GIT_QUERY_SECONDS)?;
    Ok(String::from_utf8(bytes)?.trim().to_owned())
}
fn repo(path: &Path) -> Result<PathBuf> {
    let path = managed_fs::absolute(path)?;
    ensure!(
        managed_fs::directory(&path)?.is_some(),
        "repository must be a real, non-symlink directory"
    );
    let canonical = fs::canonicalize(&path)?;
    let git_marker = fs::symlink_metadata(canonical.join(".git"))
        .context("repository must contain a real .git marker")?;
    ensure!(
        !git_marker.file_type().is_symlink(),
        "repository .git marker must not be a symlink"
    );
    ensure!(
        git(&canonical, &["rev-parse", "--show-toplevel"])? == canonical.to_string_lossy(),
        "path must be a Git repository root"
    );
    Ok(canonical)
}
fn leases(root: &Path) -> Result<Vec<Lease>> {
    let mut result = Vec::new();
    for entry in managed_fs::bounded_entries(&root.join(".leases"), MAX_LEASES + 1)? {
        ensure!(result.len() < MAX_LEASES, "lease inventory exceeds limit");
        if entry.path().extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let bytes = managed_fs::read_prefix(&entry.path(), MAX_METADATA + 1)?;
        ensure!(bytes.len() <= MAX_METADATA, "lease metadata exceeds limit");
        let lease: Lease = serde_json::from_slice(&bytes)?;
        ensure!(
            safe_id(&lease.id) && metadata_path(root, &lease.id) == entry.path(),
            "invalid lease metadata"
        );
        let absolute = managed_fs::absolute(&lease.path)? == lease.path;
        if lease.imported {
            ensure!(
                absolute && lease.path != lease.repo,
                "invalid imported worktree path"
            );
        } else {
            let name = lease.path.file_name().and_then(|name| name.to_str());
            ensure!(
                absolute
                    && lease.path.parent().and_then(Path::parent) == Some(root)
                    && (name == Some(&lease.id)
                        || flat_branch_name(&lease.branch).is_ok_and(|flat| name == Some(&flat))),
                "lease path escapes pool"
            );
        }
        result.push(lease);
    }
    Ok(result)
}
fn dirty_count(path: &Path) -> Result<usize> {
    let status = process::bounded_output(
        process::git_command(path).args([
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ]),
        GIT_QUERY_SECONDS,
    )?;
    Ok(status.iter().filter(|byte| **byte == 0).count())
}
fn view(lease: &Lease) -> Result<serde_json::Value> {
    let present = managed_fs::directory(&lease.path)?.is_some();
    let dirty = if present {
        Some(dirty_count(&lease.path)?)
    } else {
        None
    };
    Ok(
        json!({"id": lease.id, "repo": lease.repo, "branch": lease.branch,
        "path": lease.path, "created_utc": lease.created_utc, "dirty": dirty.is_some_and(|n| n > 0),
        "dirty_file_count": dirty, "stale": !present, "orphaned": !present}),
    )
}
fn output(out: &mut impl Write, value: &serde_json::Value, _json: bool) -> Result<()> {
    crate::json(out, value)
}
impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::List { json } | Self::Status { json } | Self::Conflicts { json, .. } => *json,
            Self::MigrateTreehouse { action, .. } => action.json,
            Self::Completions { .. } => false,
            Self::Lease(o) => o.json,
            Self::Release(o) => o.json,
            Self::Prune(o) => o.json,
        }
    }
    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let self_command = match self {
            Self::Completions { shell } => {
                out.write_all(completions::render_completions(shell).as_bytes())?;
                return Ok(ExitCode::SUCCESS);
            }
            Self::Conflicts { repo, lanes, json } => {
                output(
                    out,
                    &serde_json::to_value(predict_conflicts(&repo, &lanes)?)?,
                    json,
                )?;
                return Ok(ExitCode::SUCCESS);
            }
            command => command,
        };
        let root = pool()?;
        match self_command {
            Self::Completions { .. } | Self::Conflicts { .. } => {
                anyhow::bail!("read-only command was already handled")
            }
            Self::MigrateTreehouse {
                repo,
                legacy_root,
                action,
            } => {
                let legacy_root = legacy_root
                    .or_else(|| std::env::var_os("TREEHOUSE_ROOT").map(PathBuf::from))
                    .map(Ok)
                    .unwrap_or_else(|| {
                        crate::sessions::home().map(|home| home.join(".treehouse"))
                    })?;
                let receipt = if action.apply {
                    apply_migrate_treehouse(&root, &repo, &legacy_root)?
                } else {
                    plan_migrate_treehouse(&root, &repo, &legacy_root)?
                };
                output(out, &serde_json::to_value(receipt)?, action.json)?;
            }
            Self::List { json } | Self::Status { json } => {
                let items = global_status(&root)?;
                output(out, &json!({"leases": items}), json)?;
            }
            Self::Lease(o) => {
                let flat = flat_branch_name(&o.branch)?;
                let repo = repo(&o.repo)?;
                let bootstrap = bootstrap_paths(&repo)?;
                let slug = keel::dispatch::sha256(repo.as_os_str().as_encoded_bytes());
                let parent = root.join(&slug[..16]);
                let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?;
                let id = format!("{}-{}", stamp.as_nanos(), std::process::id());
                let path = parent.join(flat);
                managed_fs::check_directory(&path)?;
                let created_utc = crate::utc::format_timestamp((
                    i64::try_from(stamp.as_secs())?,
                    stamp.subsec_nanos(),
                ))
                .context("invalid timestamp")?;
                let lease = Lease {
                    id,
                    repo: repo.clone(),
                    branch: o.branch.clone(),
                    path: path.clone(),
                    created_utc,
                    imported: false,
                };
                if o.apply {
                    let _lock = lock_leases(&root)?;
                    private_dir(&parent)?;
                    ensure!(
                        leases(&root)?.len() < MAX_LEASES,
                        "lease inventory exceeds limit"
                    );
                    ensure!(
                        managed_fs::directory(&path)?.is_none(),
                        "worktree path already exists"
                    );
                    let existing = process::bounded_output_status(
                        process::git_command(&repo).args([
                            "show-ref",
                            "--verify",
                            "--quiet",
                            &format!("refs/heads/{}", o.branch),
                        ]),
                        GIT_QUERY_SECONDS,
                    )?
                    .0
                    .success();
                    let mut command = process::git_command(&repo);
                    command.args(["-c", "core.hooksPath=/dev/null", "worktree", "add"]);
                    if !existing {
                        command.args(["-b", &o.branch]);
                    }
                    command.arg(&path);
                    if existing {
                        command.arg(&o.branch);
                    }
                    process::bounded_output(&mut command, GIT_WORKTREE_SECONDS)?;
                    let setup = (|| {
                        fs::set_permissions(&path, Permissions::from_mode(0o700))?;
                        sync_bootstrap(&repo, &path, &bootstrap)?;
                        write_lease(&root, &lease)
                    })();
                    if let Err(error) = setup {
                        remove_worktree(&lease)
                            .context("bootstrap failed and Git refused worktree rollback")?;
                        if !existing {
                            process::bounded_output(
                                process::git_command(&repo).args(["branch", "-d", "--", &o.branch]),
                                GIT_QUERY_SECONDS,
                            )
                            .context("bootstrap failed and Git refused branch rollback")?;
                        }
                        return Err(error);
                    }
                }
                output(out, &json!({"applied":o.apply,"lease":lease}), o.json)?;
            }
            Self::Release(o) => {
                ensure!(safe_id(&o.id), "invalid lease ID");
                let _lock = o.apply.then(|| lock_leases(&root)).transpose()?;
                let lease = leases(&root)?
                    .into_iter()
                    .find(|l| l.id == o.id)
                    .context("lease not found")?;
                ensure!(
                    managed_fs::directory(&lease.path)?.is_some(),
                    "worktree is missing; use prune for stale metadata"
                );
                let count = dirty_count(&lease.path)?;
                ensure!(
                    count == 0,
                    "dirty worktree: {count} dirty file(s); release refused"
                );
                if o.apply {
                    if !lease.imported {
                        remove_worktree(&lease)?;
                    }
                    private_dir(&root.join(".receipts"))?;
                    managed_fs::atomic_write(
                        &root.join(".receipts").join(format!("{}.json", o.id)),
                        &serde_json::to_vec(&json!({"released":lease,"dirty_file_count":0}))?,
                        Some(Permissions::from_mode(0o600)),
                    )?;
                    fs::remove_file(metadata_path(&root, &o.id))?;
                }
                output(
                    out,
                    &json!({"applied":o.apply,"released":lease,"dirty_file_count":0}),
                    o.json,
                )?;
            }
            Self::Prune(o) => {
                let _lock = o.apply.then(|| lock_leases(&root)).transpose()?;
                let stale = leases(&root)?
                    .into_iter()
                    .filter_map(|lease| match managed_fs::directory(&lease.path) {
                        Ok(None) => Some(Ok(lease)),
                        Ok(Some(_)) => None,
                        Err(error) => Some(Err(error)),
                    })
                    .collect::<Result<Vec<_>>>()?;
                if o.apply {
                    for lease in &stale {
                        fs::remove_file(metadata_path(&root, &lease.id))?;
                    }
                }
                output(out, &json!({"applied":o.apply,"pruned":stale}), o.json)?;
            }
        }
        Ok(ExitCode::SUCCESS)
    }
}

fn lock_leases(root: &Path) -> Result<fs::File> {
    let directory = root.join(".leases");
    private_dir(root)?;
    private_dir(&directory)?;
    managed_fs::lock_directory(&directory, false)
}

fn write_lease(root: &Path, lease: &Lease) -> Result<()> {
    managed_fs::atomic_write(
        &metadata_path(root, &lease.id),
        &serde_json::to_vec(lease)?,
        Some(Permissions::from_mode(0o600)),
    )
}

fn remove_worktree(lease: &Lease) -> Result<()> {
    process::bounded_output(
        process::git_command(&lease.repo).args([
            "worktree",
            "remove",
            "--",
            lease.path.to_str().context("non-UTF-8 worktree path")?,
        ]),
        GIT_WORKTREE_SECONDS,
    )?;
    Ok(())
}

pub fn global_status(root: &Path) -> Result<Vec<serde_json::Value>> {
    leases(root)?.iter().map(view).collect()
}

fn ignored(root: &Path, paths: &[&Path]) -> Result<bool> {
    // Git quotes embedded newlines and emits one line per ignored path.
    // A leading ./ makes even colon-prefixed filenames literal path arguments.
    let (status, output) = process::bounded_output_status(
        process::git_command(root)
            .args(["check-ignore", "--"])
            .args(paths.iter().map(|path| Path::new(".").join(path))),
        GIT_QUERY_SECONDS,
    )?;
    match status.code() {
        Some(0 | 1) => Ok(output.iter().filter(|byte| **byte == b'\n').count() == paths.len()),
        _ => anyhow::bail!("could not verify ignored bootstrap paths"),
    }
}

fn bootstrap_paths(root: &Path) -> Result<Vec<PathBuf>> {
    let manifest = root.join(".worktreeinclude");
    if managed_fs::regular_file(&manifest)?.is_none() {
        return Ok(Vec::new());
    }
    let bytes = managed_fs::read_prefix(&manifest, MAX_METADATA + 1)?;
    ensure!(
        bytes.len() <= MAX_METADATA,
        "bootstrap manifest exceeds limit"
    );
    let mut pending = Vec::new();
    for line in std::str::from_utf8(&bytes)?.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let path = Path::new(line);
        ensure!(
            path.components()
                .all(|part| matches!(part, Component::Normal(name)
            if !name.eq_ignore_ascii_case(".git") && !name.eq_ignore_ascii_case(".jj")))
                && !line.contains(['\\', '\0']),
            "invalid bootstrap path"
        );
        pending.push(path.to_owned());
    }
    check_bootstrap_ignored(root, &pending)?;
    let mut visited = BTreeSet::new();
    let mut files = Vec::new();
    while let Some(path) = pending.pop() {
        ensure!(
            path.components().count() <= MAX_BOOTSTRAP_DEPTH,
            "bootstrap directory nesting exceeds limit"
        );
        if visited.contains(&path) {
            continue;
        }
        ensure!(
            visited.len() < MAX_BOOTSTRAP_ENTRIES,
            "bootstrap inventory exceeds limit"
        );
        visited.insert(path.clone());
        let source = root.join(&path);
        let kind = fs::symlink_metadata(&source)?.file_type();
        if kind.is_dir() {
            let entries = managed_fs::bounded_entries(&source, MAX_BOOTSTRAP_ENTRIES + 1)?;
            ensure!(
                pending.len() + entries.len() <= MAX_BOOTSTRAP_ENTRIES,
                "bootstrap inventory exceeds limit"
            );
            for entry in entries {
                let name = entry.file_name();
                ensure!(
                    !name.eq_ignore_ascii_case(".git") && !name.eq_ignore_ascii_case(".jj"),
                    "bootstrap contains repository metadata"
                );
                pending.push(path.join(name));
            }
        } else {
            ensure!(
                managed_fs::regular_file(&source)?.is_some(),
                "bootstrap source must be a regular file"
            );
            files.push(path);
        }
    }
    files.sort_unstable();
    check_bootstrap_ignored(root, &files)?;
    Ok(files)
}

fn check_bootstrap_ignored(root: &Path, files: &[PathBuf]) -> Result<()> {
    for batch in files.chunks(32) {
        let paths: Vec<_> = batch.iter().map(PathBuf::as_path).collect();
        ensure!(ignored(root, &paths)?, "bootstrap files must be gitignored");
    }
    Ok(())
}

fn sync_bootstrap(source: &Path, destination: &Path, files: &[PathBuf]) -> Result<()> {
    check_bootstrap_ignored(destination, files)?;
    for path in files {
        let target = destination.join(path);
        private_dir(target.parent().context("bootstrap path has no parent")?)?;
        reflink_copy(&source.join(path), &target)?;
    }
    Ok(())
}

fn reflink_copy(source: &Path, destination: &Path) -> Result<()> {
    let metadata = managed_fs::regular_file(source)?.context("bootstrap source is missing")?;
    ensure!(
        managed_fs::regular_file(destination)?.is_none(),
        "bootstrap destination already exists"
    );
    let flag = if cfg!(target_os = "macos") {
        "-c"
    } else {
        "--reflink=auto"
    };
    let copied = process::bounded_output(
        std::process::Command::new("cp")
            .args([flag, "-n", "--"])
            .arg(source)
            .arg(destination),
        GIT_WORKTREE_SECONDS,
    )
    .is_ok()
        && managed_fs::regular_file(destination)?.is_some();
    if copied {
        fs::set_permissions(
            destination,
            Permissions::from_mode(metadata.permissions().mode() & 0o700),
        )?;
    } else {
        let mut input = std::io::Read::take(managed_fs::open_regular(source)?, metadata.len());
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(metadata.permissions().mode() & 0o700)
            .open(destination)?;
        ensure!(
            std::io::copy(&mut input, &mut output)? == metadata.len(),
            "bootstrap source changed during copy"
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct ConflictPair {
    pub left: String,
    pub right: String,
    pub conflict_paths: Vec<PathBuf>,
}

pub fn predict_conflicts(repo_root: &Path, lanes: &[String]) -> Result<Vec<ConflictPair>> {
    ensure!(
        lanes.len() <= MAX_PARALLEL_LANES,
        "conflict prediction supports at most six lanes"
    );
    let root = repo(repo_root)?;
    let mut seen = BTreeSet::new();
    let mut commits = Vec::new();
    for lane in lanes {
        flat_branch_name(lane)?;
        ensure!(seen.insert(lane), "duplicate conflict lane");
        commits.push(git(
            &root,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{lane}^{{commit}}"),
            ],
        )?);
    }
    // Git may execute custom merge drivers inside the worktree. Decline those
    // repositories to keep prediction free of worktree side effects.
    let (drivers, _) = process::bounded_output_status(
        process::git_command(&root).args(["config", "--get-regexp", "^merge\\..*\\.driver$"]),
        GIT_QUERY_SECONDS,
    )?;
    ensure!(
        drivers.code() == Some(1),
        "conflict prediction requires built-in Git merge drivers"
    );
    let mut matrix = Vec::new();
    for (index, left) in commits.iter().enumerate() {
        for (offset, right) in commits[index + 1..].iter().enumerate() {
            let (status, output) = process::bounded_output_status(
                process::git_command(&root).args([
                    "merge-tree",
                    "--write-tree",
                    "--name-only",
                    "-z",
                    left,
                    right,
                ]),
                GIT_QUERY_SECONDS,
            )?;
            let conflict_paths = match status.code() {
                Some(0) => Vec::new(),
                Some(1) => {
                    use std::os::unix::ffi::OsStrExt;
                    output
                        .split(|byte| *byte == 0)
                        .skip(1)
                        .take_while(|part| !part.is_empty())
                        .map(|part| PathBuf::from(std::ffi::OsStr::from_bytes(part)))
                        .collect()
                }
                _ => anyhow::bail!("Git could not predict the merge"),
            };
            matrix.push(ConflictPair {
                left: lanes[index].clone(),
                right: lanes[index + 1 + offset].clone(),
                conflict_paths,
            });
        }
    }
    Ok(matrix)
}

#[derive(Deserialize)]
struct TreehouseState {
    #[serde(default)]
    version: u8,
    worktrees: Option<Vec<TreehouseEntry>>,
}

#[derive(Deserialize)]
struct TreehouseEntry {
    path: PathBuf,
    #[serde(default)]
    destroying: bool,
    #[serde(default)]
    owner_pid: u32,
    #[serde(default)]
    leased: bool,
}

#[derive(Serialize)]
pub struct MigrationReceipt {
    pub applied: bool,
    candidates: Vec<Lease>,
    pub warnings: Vec<MigrationWarning>,
}

#[derive(Serialize)]
pub struct MigrationWarning {
    pub path: PathBuf,
    pub reason: &'static str,
}

fn registered_branches(root: &Path) -> Result<BTreeMap<PathBuf, Option<String>>> {
    let output = process::bounded_output(
        process::git_command(root).args(["worktree", "list", "--porcelain", "-z"]),
        GIT_QUERY_SECONDS,
    )?;
    let mut registrations = BTreeMap::new();
    let mut path = None;
    let mut branch = None;
    for data in output.split(|byte| *byte == 0) {
        use std::os::unix::ffi::OsStrExt;
        if let Some(value) = data.strip_prefix(b"worktree ") {
            path = Some(managed_fs::absolute(Path::new(
                std::ffi::OsStr::from_bytes(value),
            ))?);
        } else if let Some(value) = data.strip_prefix(b"branch refs/heads/") {
            branch = Some(std::str::from_utf8(value)?.to_owned());
        } else if data.is_empty()
            && let Some(path) = path.take()
        {
            registrations.insert(path, branch.take());
        }
    }
    Ok(registrations)
}

pub fn plan_migrate_treehouse(
    root: &Path,
    repo_root: &Path,
    legacy_root: &Path,
) -> Result<MigrationReceipt> {
    let mut receipt = MigrationReceipt {
        applied: false,
        candidates: Vec::new(),
        warnings: Vec::new(),
    };
    let pools = managed_fs::bounded_entries(legacy_root, MAX_LEASES + 1)?;
    if pools.is_empty() {
        return Ok(receipt);
    }
    let repo = repo(repo_root)?;
    let registered = registered_branches(&repo)?;
    let existing = leases(root)?;
    let mut seen = BTreeSet::new();
    ensure!(
        pools.len() <= MAX_LEASES,
        "treehouse pool inventory exceeds limit"
    );
    for pool in pools {
        if !pool.file_type()?.is_dir() {
            continue;
        }
        let state_path = pool.path().join("treehouse-state.json");
        if managed_fs::regular_file(&state_path)?.is_none() {
            continue;
        }
        let data = managed_fs::read_prefix(&state_path, MAX_TREEHOUSE_STATE + 1)?;
        ensure!(
            data.len() <= MAX_TREEHOUSE_STATE,
            "treehouse state exceeds limit"
        );
        let state: TreehouseState = serde_json::from_slice(&data)?;
        ensure!(state.version <= 4, "unsupported treehouse state version");
        for entry in state.worktrees.into_iter().flatten() {
            let path = managed_fs::absolute(&pool.path().join(entry.path))?;
            ensure!(
                path.parent() == Some(pool.path().as_path()),
                "treehouse registration escapes its pool"
            );
            if path == repo || !registered.contains_key(&path) || !seen.insert(path.clone()) {
                continue;
            }
            ensure!(
                seen.len() <= MAX_LEASES,
                "treehouse worktree inventory exceeds limit"
            );
            let branch = registered.get(&path).and_then(Option::as_ref);
            let warning = if managed_fs::directory(&path)?.is_none() {
                Some("missing_worktree")
            } else if dirty_count(&path)? > 0 {
                Some("dirty_worktree")
            } else if entry.destroying || entry.owner_pid != 0 || entry.leased {
                Some("treehouse_worktree_in_use")
            } else if branch.is_none() {
                Some("detached_worktree")
            } else {
                None
            };
            if let Some(reason) = warning {
                receipt.warnings.push(MigrationWarning { path, reason });
            } else if let Some(branch) = branch
                && !existing.iter().any(|lease| lease.path == path)
            {
                let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?;
                receipt.candidates.push(Lease {
                    id: format!(
                        "treehouse-{}",
                        keel::dispatch::sha256(path.as_os_str().as_encoded_bytes())
                    ),
                    repo: repo.clone(),
                    branch: branch.clone(),
                    path,
                    created_utc: crate::utc::format_timestamp((
                        i64::try_from(stamp.as_secs())?,
                        stamp.subsec_nanos(),
                    ))
                    .context("invalid timestamp")?,
                    imported: true,
                });
            }
        }
    }
    ensure!(
        existing.len() + receipt.candidates.len() <= MAX_LEASES,
        "lease inventory exceeds limit"
    );
    Ok(receipt)
}

pub fn apply_migrate_treehouse(
    root: &Path,
    repo: &Path,
    legacy_root: &Path,
) -> Result<MigrationReceipt> {
    let _lock = lock_leases(root)?;
    let mut receipt = plan_migrate_treehouse(root, repo, legacy_root)?;
    for lease in std::mem::take(&mut receipt.candidates) {
        if dirty_count(&lease.path)? > 0 {
            receipt.warnings.push(MigrationWarning {
                path: lease.path,
                reason: "dirty_worktree",
            });
            continue;
        }
        write_lease(root, &lease)?;
        receipt.candidates.push(lease);
    }
    receipt.applied = true;
    Ok(receipt)
}
