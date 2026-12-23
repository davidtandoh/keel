//! Merge-aware live Git worktree hygiene (Tier 2 review buckets).
//!
//! `keel cleanup` and `keel inspect --clean` share this classifier. It lists
//! linked worktrees with `git worktree list --porcelain -z`, then sorts each
//! into one bucket:
//!
//! | Bucket | Meaning |
//! | --- | --- |
//! | `merged_clean` | merged into the base branch, clean, not locked or active |
//! | `unmerged_clean` | not merged, clean, not locked or active |
//! | `dirty_or_active` | dirty, untracked files, locked, active, or uncertain |
//! | `prunable` | Git reports the worktree directory missing |
//!
//! Merge detection accepts an ancestor (regular merge or fast-forward), a
//! `git cherry` match (rebase merge), or a patch-id match between the branch's
//! combined diff and a base commit (squash merge). Every query is read-only.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use super::holders::Holders;
use crate::{managed_fs, process};

/// Local Git metadata queries complete quickly; a slow answer is treated as uncertain.
const GIT_SECONDS: u64 = 10;
/// Pathspecs beyond this count make the base log query unfiltered but capped.
const MAX_PATHSPECS: usize = 256;
/// Base commits examined for a squash match when the pathspec filter is off.
const MAX_BASE_COMMITS: &str = "2000";
/// Git pointer files hold one path.
const MAX_POINTER_BYTES: u64 = 4096;
const BASE_CANDIDATES: &[&str] = &["origin/main", "main", "origin/master", "master"];

pub(crate) const MERGED_CLEAN: &str = "merged_clean";
pub(crate) const UNMERGED_CLEAN: &str = "unmerged_clean";
pub(crate) const DIRTY_OR_ACTIVE: &str = "dirty_or_active";
pub(crate) const PRUNABLE: &str = "prunable";

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct WorktreeRecord {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub locked: bool,
    pub prunable: bool,
    pub bare: bool,
}

#[derive(Debug, Serialize)]
pub struct LiveWorktree {
    pub path: String,
    pub repo: String,
    pub head: Option<String>,
    pub ignored_count: Option<usize>,
    pub branch: Option<String>,
    pub base: Option<String>,
    pub bytes: u64,
    pub size_coverage: &'static str,
    pub age_s: Option<u64>,
    pub locked: bool,
    pub active: bool,
    pub dirty: Option<bool>,
    /// How the merge was proven: `ancestor`, `cherry`, `squash`, or `empty_diff`.
    pub merged_by: Option<&'static str>,
    pub bucket: &'static str,
    pub reasons: Vec<&'static str>,
    pub removed: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct WorktreeBuckets {
    pub merged_clean: Vec<LiveWorktree>,
    pub unmerged_clean: Vec<LiveWorktree>,
    pub dirty_or_active: Vec<LiveWorktree>,
    pub prunable: Vec<LiveWorktree>,
}

impl WorktreeBuckets {
    /// Move clean worktrees that `reason_for` objects to into the protected bucket.
    pub(super) fn protect(
        &mut self,
        mut reason_for: impl FnMut(&LiveWorktree) -> Option<&'static str>,
    ) {
        for bucket in [&mut self.merged_clean, &mut self.unmerged_clean] {
            for mut worktree in std::mem::take(bucket) {
                if let Some(reason) = reason_for(&worktree) {
                    worktree.bucket = DIRTY_OR_ACTIVE;
                    worktree.reasons.push(reason);
                    self.dirty_or_active.push(worktree);
                } else {
                    bucket.push(worktree);
                }
            }
        }
    }

    pub(crate) fn push(&mut self, worktree: LiveWorktree) {
        match worktree.bucket {
            MERGED_CLEAN => self.merged_clean.push(worktree),
            UNMERGED_CLEAN => self.unmerged_clean.push(worktree),
            PRUNABLE => self.prunable.push(worktree),
            _ => self.dirty_or_active.push(worktree),
        }
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = &LiveWorktree> {
        self.merged_clean
            .iter()
            .chain(&self.unmerged_clean)
            .chain(&self.dirty_or_active)
            .chain(&self.prunable)
    }

    pub(crate) fn truncate(&mut self, limit: usize) {
        for bucket in [
            &mut self.merged_clean,
            &mut self.unmerged_clean,
            &mut self.dirty_or_active,
            &mut self.prunable,
        ] {
            bucket.truncate(limit);
        }
    }
}

/// Facts observed about one worktree, before bucketing.
#[derive(Debug, Default)]
pub(crate) struct Observed {
    pub locked: bool,
    pub prunable: bool,
    pub active: Option<bool>,
    pub dirty: Option<bool>,
    pub on_base_branch: bool,
    pub merged: Option<&'static str>,
}

/// Pure bucket decision. Uncertainty always lands in `dirty_or_active`.
pub(crate) fn bucket(observed: &Observed) -> (&'static str, Vec<&'static str>) {
    if observed.prunable && !observed.locked {
        return (PRUNABLE, vec!["missing_directory"]);
    }
    let mut reasons = Vec::new();
    if observed.locked {
        reasons.push("locked");
    }
    match observed.active {
        Some(true) => reasons.push("active_process"),
        None => reasons.push("activity_unknown"),
        Some(false) => {}
    }
    match observed.dirty {
        Some(true) => reasons.push("dirty"),
        None => reasons.push("git_status_uncertain"),
        Some(false) => {}
    }
    if observed.on_base_branch {
        reasons.push("base_branch_checkout");
    }
    if !reasons.is_empty() {
        return (DIRTY_OR_ACTIVE, reasons);
    }
    if observed.merged.is_some() {
        (MERGED_CLEAN, reasons)
    } else {
        (UNMERGED_CLEAN, reasons)
    }
}

/// Parse `git worktree list --porcelain -z` output.
pub(crate) fn parse_porcelain(text: &str) -> Vec<WorktreeRecord> {
    let mut records = Vec::new();
    let mut current: Option<WorktreeRecord> = None;
    for field in text.split('\0') {
        if field.is_empty() {
            records.extend(current.take());
            continue;
        }
        if let Some(path) = field.strip_prefix("worktree ") {
            records.extend(current.take());
            current = Some(WorktreeRecord {
                path: PathBuf::from(path),
                ..WorktreeRecord::default()
            });
            continue;
        }
        let Some(record) = current.as_mut() else {
            continue;
        };
        let (key, value) = field.split_once(' ').unwrap_or((field, ""));
        match key {
            "HEAD" => record.head = Some(value.to_owned()),
            "branch" => record.branch = Some(value.to_owned()),
            "locked" => record.locked = true,
            "prunable" => record.prunable = true,
            "bare" => record.bare = true,
            _ => {}
        }
    }
    records.extend(current);
    records
}

fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = process::git_command(dir);
    cmd.args(args);
    process::bounded_output(&mut cmd, GIT_SECONDS)
}

fn git_text(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git(dir, args)?)?.trim().to_owned())
}

pub(crate) fn list(repo: &Path) -> Result<Vec<WorktreeRecord>> {
    let output = git(repo, &["worktree", "list", "--porcelain", "-z"])?;
    Ok(parse_porcelain(std::str::from_utf8(&output)?))
}

/// Detect the base branch: `origin/HEAD`, then the conventional names.
pub(crate) fn detect_base(repo: &Path) -> Option<String> {
    if let Ok(head) = git_text(
        repo,
        &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"],
    ) && !head.is_empty()
    {
        return Some(head);
    }
    BASE_CANDIDATES
        .iter()
        .find(|name| {
            git(
                repo,
                &["rev-parse", "--verify", "-q", &format!("{name}^{{commit}}")],
            )
            .is_ok()
        })
        .map(|name| (*name).to_owned())
}

pub(super) fn status(worktree: &Path) -> Result<(bool, usize)> {
    let output = git(
        worktree,
        &[
            "status",
            "--porcelain",
            "-z",
            "--ignored",
            "--untracked-files=all",
        ],
    )?;
    let ignored = output
        .split(|b| *b == 0)
        .filter(|entry| entry.starts_with(b"!! "))
        .count();
    Ok((!output.is_empty(), ignored))
}

fn referenced(repo: &Path, record: &WorktreeRecord) -> bool {
    let Some(head) = &record.head else {
        return false;
    };
    git(
        repo,
        &[
            "for-each-ref",
            "--count=1",
            "--contains",
            head,
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    )
    .is_ok_and(|out| !out.is_empty())
}

pub(super) fn registered(repo: &Path, path: &Path) -> Result<WorktreeRecord> {
    list(repo)?
        .into_iter()
        .skip(1)
        .find(|r| r.path == path && !r.bare && !r.prunable)
        .context("linked worktree is no longer registered")
}

/// What the `.git` entry of a checkout says about its repository.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Checkout {
    /// Main checkout, with the repository directory.
    Primary(PathBuf),
    /// Linked worktree, with the common directory of its repository.
    Linked(PathBuf),
    /// Submodule, separate Git directory or empty marker. Never a removal candidate.
    Standalone,
    /// The Git directory that the `.git` file names is gone.
    Broken,
}

/// Resolve a checkout to its repository from Git's own metadata files.
pub(super) fn resolve(checkout: &Path) -> Result<Checkout> {
    let marker = checkout.join(".git");
    let kind = fs::symlink_metadata(&marker)?.file_type();
    ensure!(!kind.is_symlink(), ".git marker is a symlink");
    if kind.is_dir() {
        return Ok(Checkout::Primary(marker.canonicalize()?));
    }
    // Some tools leave an empty marker in a cache to stop Git's upward search.
    if fs::symlink_metadata(&marker)?.len() == 0 {
        return Ok(Checkout::Standalone);
    }
    let raw = pointer(&marker)?;
    let gitdir = raw
        .strip_prefix("gitdir:")
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .context(".git file has no gitdir pointer")?;
    let gitdir = checkout.join(gitdir);
    match fs::symlink_metadata(&gitdir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Checkout::Broken),
        other => other?,
    };
    let common = gitdir.join("commondir");
    match fs::symlink_metadata(&common) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Checkout::Standalone),
        Err(error) => Err(error.into()),
        Ok(_) => Ok(Checkout::Linked(
            gitdir.join(pointer(&common)?).canonicalize()?,
        )),
    }
}

/// Read one bounded, single-path Git metadata file.
fn pointer(path: &Path) -> Result<String> {
    let meta = managed_fs::regular_file_without_links(path)?
        .with_context(|| format!("{} is not a regular file", path.display()))?;
    ensure!(meta.len() <= MAX_POINTER_BYTES, "Git pointer file too long");
    let bytes = managed_fs::read_prefix(path, MAX_POINTER_BYTES as usize)?;
    let text = std::str::from_utf8(&bytes)?.trim();
    ensure!(
        !text.is_empty() && !text.contains('\0'),
        "invalid Git pointer file"
    );
    Ok(text.to_owned())
}

fn patch_ids(repo: &Path, patch: &[u8]) -> Result<BTreeSet<String>> {
    let mut cmd = process::git_command(repo);
    cmd.args(["patch-id", "--stable"]);
    let (status, output, _) =
        process::bounded_output_with_stdin_bytes(&mut cmd, patch, GIT_SECONDS)?;
    ensure!(status.success(), "git patch-id failed");
    Ok(String::from_utf8_lossy(&output)
        .lines()
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect())
}

/// Prove whether `head` is merged into `base`. `Ok(None)` means not merged.
pub(crate) fn merged_by(repo: &Path, head: &str, base: &str) -> Result<Option<&'static str>> {
    let mut ancestor = process::git_command(repo);
    ancestor.args(["merge-base", "--is-ancestor", head, base]);
    let (status, _) = process::bounded_output_status(&mut ancestor, GIT_SECONDS)?;
    match status.code() {
        Some(0) => return Ok(Some("ancestor")),
        Some(1) => {}
        _ => anyhow::bail!("git merge-base --is-ancestor failed"),
    }
    let cherry = git_text(repo, &["cherry", base, head])?;
    if !cherry.is_empty() && cherry.lines().all(|line| line.starts_with('-')) {
        return Ok(Some("cherry"));
    }
    let fork = git_text(repo, &["merge-base", base, head])?;
    ensure!(!fork.is_empty(), "no merge base");
    let names = git(repo, &["diff", "--name-only", "-z", &fork, head])?;
    let names: Vec<&str> = std::str::from_utf8(&names)?
        .split('\0')
        .filter(|name| !name.is_empty())
        .collect();
    if names.is_empty() {
        return Ok(Some("empty_diff"));
    }
    let branch_diff = git(repo, &["diff", "--no-color", "--no-ext-diff", &fork, head])?;
    let Some(branch_id) = patch_ids(repo, &branch_diff)?.into_iter().next() else {
        return Ok(None);
    };
    let range = format!("{fork}..{base}");
    let mut log_args = vec!["log", "-p", "--no-color", "--no-ext-diff", "--no-merges"];
    if names.len() > MAX_PATHSPECS {
        log_args.extend(["--max-count", MAX_BASE_COMMITS, &range]);
    } else {
        log_args.extend([range.as_str(), "--"]);
        log_args.extend(names.iter().copied());
    }
    let base_log = git(repo, &log_args)?;
    Ok(patch_ids(repo, &base_log)?
        .contains(&branch_id)
        .then_some("squash"))
}

/// Measure a directory: `(bytes, coverage label, newest mtime age in seconds)`.
pub(crate) type Measure<'a> = dyn FnMut(&Path) -> (u64, &'static str, Option<u64>) + 'a;

/// Inputs shared by every worktree in one classification pass.
pub(crate) struct ClassifyContext<'a> {
    pub holders: &'a Holders,
    pub(super) leases: &'a super::LeaseSnapshot,
    pub measure: &'a mut Measure<'a>,
}

/// Classify every linked worktree of `repo` into `buckets`, wherever it lives.
/// `seen` holds the paths already classified through another checkout.
pub(crate) fn classify_repo(
    repo: &Path,
    ctx: &mut ClassifyContext<'_>,
    buckets: &mut WorktreeBuckets,
    seen: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    let records = list(repo).with_context(|| format!("git worktree list in {}", repo.display()))?;
    let base = detect_base(repo);
    // The first record is the main worktree; it is never a removal candidate.
    for record in records.into_iter().skip(1) {
        if record.bare || !seen.insert(record.path.clone()) {
            continue;
        }
        buckets.push(classify(repo, record, base.as_deref(), ctx));
    }
    Ok(())
}

fn classify(
    repo: &Path,
    record: WorktreeRecord,
    base: Option<&str>,
    ctx: &mut ClassifyContext<'_>,
) -> LiveWorktree {
    let exists = !record.prunable && record.path.is_dir();
    let held_path = record
        .path
        .canonicalize()
        .unwrap_or_else(|_| record.path.clone());
    let (bytes, size_coverage, age_s) = if exists {
        (ctx.measure)(&record.path)
    } else {
        (0, "complete", None)
    };
    let base_branch = base.map(|b| b.rsplit('/').next().unwrap_or(b));
    let merged = record
        .head
        .as_deref()
        .zip(base)
        .and_then(|(head, base)| merged_by(repo, head, base).ok());
    let status = exists.then(|| status(&record.path).ok()).flatten();
    let observed = Observed {
        locked: record.locked,
        prunable: record.prunable || !exists,
        active: ctx
            .holders
            .complete()
            .then(|| ctx.holders.holds(&held_path)),
        dirty: status.map(|s| s.0),
        on_base_branch: record
            .branch
            .as_deref()
            .zip(base_branch)
            .is_some_and(|(branch, name)| branch == format!("refs/heads/{name}")),
        merged: merged.flatten(),
    };
    let (mut bucket, mut reasons) = bucket(&observed);
    let lease = ctx.leases.protection(&held_path);
    if let Some(reason) = lease {
        reasons.push(reason);
        bucket = DIRTY_OR_ACTIVE;
    }
    if exists {
        if merged.is_none() {
            reasons.push("merge_status_unknown");
            bucket = DIRTY_OR_ACTIVE;
        }
        if record.branch.is_none() && !referenced(repo, &record) {
            reasons.push("detached_unreachable");
            bucket = DIRTY_OR_ACTIVE;
        }
        if status.is_some_and(|s| s.1 > 0) {
            reasons.push("ignored_files");
        }
    }
    LiveWorktree {
        path: record.path.display().to_string(),
        repo: repo.display().to_string(),
        head: record.head,
        ignored_count: status.map(|s| s.1),
        branch: record.branch.map(|b| {
            b.strip_prefix("refs/heads/")
                .map(str::to_owned)
                .unwrap_or(b)
        }),
        base: base.map(str::to_owned),
        bytes,
        size_coverage,
        age_s,
        locked: observed.locked,
        active: lease.is_some() || observed.active.unwrap_or(true),
        dirty: observed.dirty,
        merged_by: observed.merged,
        bucket,
        reasons,
        removed: false,
    }
}

/// Remove one approved clean worktree with Git's own safety checks.
///
/// The worktree is revalidated first. `git worktree remove` without `--force`
/// still refuses locked, dirty, or untracked worktrees.
pub(super) fn remove(
    scanned: &LiveWorktree,
    leases: &super::LeaseSnapshot,
    holders: &Holders,
) -> Result<()> {
    let repo = Path::new(&scanned.repo);
    let path = Path::new(&scanned.path);
    let record = registered(repo, path)?;
    ensure!(record.head == scanned.head, "worktree HEAD changed");
    let mut ctx = ClassifyContext {
        holders,
        leases,
        measure: &mut |_| (0, "complete", None),
    };
    let fresh = classify(repo, record, detect_base(repo).as_deref(), &mut ctx);
    ensure!(
        fresh.branch == scanned.branch && fresh.base == scanned.base,
        "worktree branch or base changed"
    );
    ensure!(
        fresh.reasons.is_empty(),
        "worktree protected: {}",
        fresh.reasons.join(", ")
    );
    ensure!(
        fresh.bucket == scanned.bucket && matches!(fresh.bucket, MERGED_CLEAN | UNMERGED_CLEAN),
        "worktree merge classification changed"
    );
    // Re-read the checkout itself after potentially slow merge queries.
    let current = registered(path, path)?;
    ensure!(
        current.head == scanned.head && !current.locked,
        "worktree HEAD or lock changed"
    );
    git(repo, &["worktree", "remove", &scanned.path])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_parser_reads_locked_prunable_bare_and_branch_fields() {
        let text = concat!(
            "worktree /repo\0HEAD aaa\0branch refs/heads/main\0\0",
            "worktree /wt/one\0HEAD bbb\0branch refs/heads/feature\0locked reason here\0\0",
            "worktree /wt/gone\0HEAD ccc\0detached\0prunable gitdir file points to non-existent location\0\0",
        );
        let records = parse_porcelain(text);
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].branch.as_deref(), Some("refs/heads/main"));
        assert!(records[1].locked && !records[1].prunable);
        assert!(records[2].prunable && records[2].branch.is_none());
        assert_eq!(records[2].head.as_deref(), Some("ccc"));
        assert!(parse_porcelain("").is_empty());
    }

    #[test]
    fn bucket_rules_protect_uncertainty_and_split_merged_from_unmerged() {
        let clean = Observed {
            active: Some(false),
            dirty: Some(false),
            ..Observed::default()
        };
        assert_eq!(bucket(&clean).0, UNMERGED_CLEAN);
        let merged = Observed {
            merged: Some("squash"),
            ..clean
        };
        assert_eq!(bucket(&merged).0, MERGED_CLEAN);
        for (observed, reason) in [
            (
                Observed {
                    locked: true,
                    merged: Some("ancestor"),
                    active: Some(false),
                    dirty: Some(false),
                    ..Observed::default()
                },
                "locked",
            ),
            (
                Observed {
                    active: Some(true),
                    dirty: Some(false),
                    ..Observed::default()
                },
                "active_process",
            ),
            (
                Observed {
                    active: None,
                    dirty: Some(false),
                    ..Observed::default()
                },
                "activity_unknown",
            ),
            (
                Observed {
                    active: Some(false),
                    dirty: Some(true),
                    ..Observed::default()
                },
                "dirty",
            ),
            (
                Observed {
                    active: Some(false),
                    dirty: None,
                    ..Observed::default()
                },
                "git_status_uncertain",
            ),
            (
                Observed {
                    active: Some(false),
                    dirty: Some(false),
                    on_base_branch: true,
                    ..Observed::default()
                },
                "base_branch_checkout",
            ),
        ] {
            let (name, reasons) = bucket(&observed);
            assert_eq!(name, DIRTY_OR_ACTIVE, "{reason}");
            assert!(reasons.contains(&reason), "{reason}");
        }
        let gone = Observed {
            prunable: true,
            ..Observed::default()
        };
        assert_eq!(bucket(&gone).0, PRUNABLE);
        let held = Observed {
            prunable: true,
            locked: true,
            ..Observed::default()
        };
        assert_eq!(bucket(&held).0, DIRTY_OR_ACTIVE);
    }
}
