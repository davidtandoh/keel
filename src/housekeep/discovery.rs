//! Find Git checkouts and scratch folders without trusting any location.
//!
//! Extra worktree roots only widen discovery. A checkout found below one is
//! resolved to its repository and gets the same approval rules as every other
//! linked worktree. A folder without Git is reported for review, never removed.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use keel::schema;

use super::{
    Candidate, Coverage, Findings, LeaseSnapshot, ScanBudget, ScanContext, build_tier2_proposal,
    check_no_symlinks_under_root, containers, measure_dir_bounded, workspace, worktrees,
};

const WORKTREES: &str = "unowned_worktrees";
const SCRATCH: &str = "scratch_clones";

/// Resolve the extra scan roots. Paths are absolute or start with `~/`, which
/// means the scanned home. A missing root is skipped, because one fleet file
/// serves several hosts. An unsafe root is refused.
pub(super) fn worktree_roots(
    raw: &[PathBuf],
    home: &Path,
    findings: &mut Findings,
) -> Result<Vec<PathBuf>> {
    let mut roots = Vec::new();
    for path in raw {
        ensure!(
            path.to_str().is_some_and(schema::valid_worktree_root),
            "worktree root must be absolute or start with ~/, without parent traversal: {}",
            path.display()
        );
        let path = match path.strip_prefix("~") {
            Ok(rest) => home.join(rest),
            Err(_) => path.clone(),
        };
        let meta = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            other => other,
        };
        let linked = meta.as_ref().is_ok_and(|m| m.file_type().is_symlink())
            || (path.starts_with(home) && check_no_symlinks_under_root(home, &path).is_err());
        if linked {
            findings.refuse(
                WORKTREES,
                &path,
                "symlink_target",
                "worktree root contains symlink".into(),
            );
            continue;
        }
        let canonical = path.canonicalize();
        match (meta, canonical) {
            (Ok(meta), Ok(canonical)) if meta.is_dir() => {
                let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
                if home.starts_with(&canonical) {
                    findings.refuse(
                        WORKTREES,
                        &path,
                        "unusable_worktree_root",
                        "worktree root must not contain the scanned home".into(),
                    );
                } else {
                    workspace::push_root(&mut roots, canonical);
                }
            }
            _ => {
                findings.cover(WORKTREES, Coverage::Unknown);
                findings.refuse(
                    WORKTREES,
                    &path,
                    "unusable_worktree_root",
                    "worktree root is not a readable directory".into(),
                );
            }
        }
    }
    Ok(roots)
}

/// Return every checkout below `roots` and report folders without Git as
/// review-only scratch candidates.
pub(super) fn scan_worktree_roots(
    roots: &[PathBuf],
    leases: &LeaseSnapshot,
    ctx: &ScanContext<'_>,
    budget: &mut ScanBudget,
    findings: &mut Findings,
) -> Vec<PathBuf> {
    let mut checkouts = Vec::new();
    findings.cover(WORKTREES, leases.coverage);
    findings.cover(SCRATCH, leases.coverage);
    let cover = |findings: &mut Findings, coverage| {
        findings.cover(SCRATCH, coverage);
        findings.cover("live_worktrees", coverage);
    };
    for root in roots {
        if fs::symlink_metadata(root.join(".git")).is_ok() {
            checkouts.push(root.clone());
            continue;
        }
        let Ok(entries) = fs::read_dir(root) else {
            cover(findings, Coverage::Unknown);
            continue;
        };
        let mut children = Vec::new();
        for entry in entries {
            if let Some(limit) = budget.visit() {
                cover(findings, limit);
                break;
            }
            match entry.and_then(|e| e.file_type().map(|kind| (e, kind))) {
                Ok((entry, kind)) if kind.is_symlink() => findings.refuse(
                    WORKTREES,
                    &entry.path(),
                    "symlink_target",
                    "worktree entry is a symlink".into(),
                ),
                Ok((entry, kind)) if kind.is_dir() => children.push(entry.path()),
                Ok(_) => {}
                Err(_) => cover(findings, Coverage::Unknown),
            }
        }
        children.sort();
        for child in children {
            let contents = containers::inspect(&child, budget);
            cover(findings, contents.coverage);
            let refusal = contents.refusal();
            let is_checkout = contents.nested.first() == Some(&child);
            checkouts.extend(contents.nested);
            if is_checkout {
                continue;
            }
            if let Some((reason, detail)) = refusal {
                findings.refuse(SCRATCH, &child, reason, detail);
                continue;
            }
            propose_scratch(root, &child, leases, ctx, budget, findings);
        }
    }
    checkouts
}

fn propose_scratch(
    root: &Path,
    folder: &Path,
    leases: &LeaseSnapshot,
    ctx: &ScanContext<'_>,
    budget: &mut ScanBudget,
    findings: &mut Findings,
) {
    let protection = if containers::is_state_path(folder) {
        Some(containers::STATE_FILES)
    } else if let Some(reason) = leases.protection(folder) {
        Some(reason)
    } else if !ctx.holders.complete() {
        Some("activity_unknown")
    } else if ctx.holders.holds(folder) {
        Some("active_process")
    } else {
        None
    };
    if let Some(reason) = protection {
        findings.refuse(SCRATCH, folder, reason, "scratch folder is in use".into());
        return;
    }
    let measured = measure_dir_bounded(root, folder, SCRATCH, budget, &mut findings.refusals);
    findings.cover(SCRATCH, measured.coverage);
    let state = findings.categories.entry(SCRATCH).or_default();
    state.candidate_count += 1;
    state.estimated_bytes = state.estimated_bytes.saturating_add(measured.bytes);
    propose(
        findings,
        SCRATCH,
        "scratch_folder",
        folder,
        measured.bytes,
        |name| format!("folder without Git at {name} requires owner review before manual removal"),
    );
}

/// Record a Tier 2 candidate with its proposal.
fn propose(
    findings: &mut Findings,
    category: &'static str,
    proposal: &'static str,
    path: &Path,
    bytes: u64,
    summary: impl Fn(&str) -> String,
) {
    findings.candidates.push(Candidate {
        category,
        path: path.display().to_string(),
        estimated_bytes: bytes,
        action: "tier2_propose",
        reclaimed: false,
        ecosystem: None,
    });
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("folder");
    findings
        .tier2_proposals
        .push(build_tier2_proposal(proposal, &summary(name), bytes));
}

/// Repositories to classify, and the linked checkouts that led to them.
#[derive(Default)]
pub(super) struct Repositories {
    pub repos: Vec<PathBuf>,
    pub linked: BTreeSet<PathBuf>,
}

/// Resolve each checkout to its repository, wherever that repository lives.
/// Broken and unreadable checkouts are refused here.
pub(super) fn repositories(
    checkouts: &[PathBuf],
    budget: &mut ScanBudget,
    findings: &mut Findings,
) -> Repositories {
    let mut found = Repositories::default();
    let mut common_dirs = BTreeSet::new();
    let unique: BTreeSet<&PathBuf> = checkouts.iter().collect();
    for checkout in unique {
        let common = match worktrees::resolve(checkout) {
            Ok(worktrees::Checkout::Primary(common)) => common,
            Ok(worktrees::Checkout::Linked(common)) => {
                found.linked.insert(checkout.clone());
                common
            }
            Ok(worktrees::Checkout::Standalone) => continue,
            Ok(worktrees::Checkout::Broken) => {
                refuse_broken(checkout, budget, findings);
                continue;
            }
            Err(error) => {
                findings.cover(WORKTREES, Coverage::Unknown);
                findings.refuse(
                    WORKTREES,
                    checkout,
                    "git_status_uncertain",
                    format!("cannot resolve the repository: {error:#}"),
                );
                continue;
            }
        };
        if common_dirs.insert(common.clone()) {
            found.repos.push(match common.parent() {
                Some(parent) if common.ends_with(".git") => parent.to_path_buf(),
                _ => common,
            });
        }
    }
    found
}

fn refuse_broken(checkout: &Path, budget: &mut ScanBudget, findings: &mut Findings) {
    let measured = measure_dir_bounded(
        checkout,
        checkout,
        WORKTREES,
        budget,
        &mut findings.refusals,
    );
    findings.cover(WORKTREES, measured.coverage);
    findings.refuse(
        WORKTREES,
        checkout,
        "git_status_uncertain",
        "broken Git worktree refused by Tier 1 (uncertain Git status); emitted Tier 2 proposal"
            .into(),
    );
    propose(
        findings,
        WORKTREES,
        "uncertain_git_status",
        checkout,
        measured.bytes,
        |name| {
            format!(
                "broken Git worktree at {name} has uncertain Git status and requires owner review before removal"
            )
        },
    );
}

/// Shared directories that end the search for a worktree's container folder.
pub(super) struct ContainerBounds {
    workspace_roots: Vec<PathBuf>,
    shared: Vec<PathBuf>,
}

/// The folders around one worktree whose state may say that it is in use.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Container {
    /// Highest private folder above the worktree, scanned in full.
    folder: Option<PathBuf>,
    /// Workspace root above it. Only its direct entries are checked, because
    /// it holds unrelated projects.
    workspace_root: Option<PathBuf>,
}

impl ContainerBounds {
    /// Extra worktree roots are deliberately not bounds: naming a pool folder
    /// as a root must not hide the state files directly inside it.
    pub(super) fn new(home: &Path, workspace_roots: &[PathBuf], state_dir: &Path) -> Self {
        let shared = [
            home.to_path_buf(),
            // Keel's own stores. Their leases are read directly.
            state_dir.join("worktrees"),
            keel::state_dir::default_in(home).join("worktrees"),
            std::env::temp_dir(),
            PathBuf::from("/tmp"),
        ];
        Self {
            workspace_roots: workspace_roots.to_vec(),
            shared: shared
                .into_iter()
                .map(|path| path.canonicalize().unwrap_or(path))
                .collect(),
        }
    }

    pub(super) fn container_of(&self, worktree: &Path, owner_uid: u32) -> Container {
        let mut found = Container::default();
        for dir in worktree.ancestors().skip(1) {
            // A checkout explains its own contents.
            if fs::symlink_metadata(dir.join(".git")).is_ok() {
                break;
            }
            if self.workspace_roots.iter().any(|root| root == dir) {
                found.workspace_root = Some(dir.to_path_buf());
                break;
            }
            if self
                .workspace_roots
                .iter()
                .chain(&self.shared)
                .any(|stop| stop.starts_with(dir))
            {
                break;
            }
            // Past the direct parent, another owner's folder is a shared location.
            if found.folder.is_some() && fs::metadata(dir).map_or(true, |m| m.uid() != owner_uid) {
                break;
            }
            found.folder = Some(dir.to_path_buf());
        }
        found
    }
}

impl Container {
    /// Why the surroundings of a worktree cannot be interpreted, if at all.
    pub(super) fn unclear(&self, budget: &mut ScanBudget) -> Option<String> {
        self.folder
            .as_deref()
            .and_then(|dir| containers::inspect(dir, budget).unclear())
            .or_else(|| {
                self.workspace_root
                    .as_deref()
                    .and_then(|dir| containers::inspect_entries(dir, budget).unclear())
            })
            .map(|(_, detail)| detail)
    }
}
