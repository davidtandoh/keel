//! Fail-closed inspection of directories that may contain someone else's work.
//!
//! A folder without its own `.git` entry can still hold repositories, linked
//! worktrees, or the state files of a tool that Keel does not understand.
//! Such a folder is a container: it is never removed as a whole. The patterns
//! here are also sent to the reclaim script, which repeats the check on open
//! directory descriptors right before removal.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{Coverage, ScanBudget};

/// Entry names that look like pool, slot, lock or lease state (lower case).
const STATE_NAMES: &[&str] = &[
    "state.json",
    "lock",
    ".lock",
    "lock.json",
    "lease",
    "leases",
    ".leases",
    "lease.json",
    "leases.json",
];
/// Suffixes with the same meaning (lower case).
const STATE_SUFFIXES: &[&str] = &[
    "-state.json",
    "_state.json",
    ".state.json",
    ".lock",
    "-lock.json",
    "_lock.json",
    ".lock.json",
    ".lease",
    "-lease.json",
    "_lease.json",
    ".lease.json",
    "-leases.json",
    "_leases.json",
];
/// Package-manager lockfiles pin dependencies; they do not signal live use.
const DEPENDENCY_LOCKS: &[&str] = &[
    "bun.lock",
    "cargo.lock",
    "composer.lock",
    "deno.lock",
    "flake.lock",
    "gemfile.lock",
    "mix.lock",
    "package-lock.json",
    ".package-lock.json",
    "pdm.lock",
    "pipfile.lock",
    "podfile.lock",
    "poetry.lock",
    "pubspec.lock",
    "uv.lock",
    "yarn.lock",
];

pub(super) const NESTED_REPOS: &str = "container_with_nested_repos";
pub(super) const STATE_FILES: &str = "container_with_state_files";
pub(super) const SCAN_INCOMPLETE: &str = "nested_scan_incomplete";

/// Everything the reclaim script needs to repeat this check.
pub(super) fn guard_policy() -> serde_json::Value {
    serde_json::json!({
        "state_names": STATE_NAMES,
        "state_suffixes": STATE_SUFFIXES,
        "dependency_locks": DEPENDENCY_LOCKS,
        "refuse_directory_links": true,
    })
}

pub(super) fn is_git_entry(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git")
}

fn is_state_entry(name: &str) -> bool {
    let name = name.to_lowercase();
    !DEPENDENCY_LOCKS.contains(&name.as_str())
        && (STATE_NAMES.contains(&name.as_str())
            || STATE_SUFFIXES.iter().any(|suffix| name.ends_with(suffix)))
}

/// True when the folder itself is named like a state, lock or lease store.
pub(super) fn is_state_path(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| is_state_entry(&name.to_string_lossy()))
}

/// What one bounded, non-following walk found below a directory.
#[derive(Debug, Default)]
pub(super) struct Contents {
    /// Directories with their own `.git` entry. The walk does not enter them.
    pub nested: Vec<PathBuf>,
    /// First bare repository layout found (`HEAD`, `objects` and `refs`).
    bare_repo: Option<PathBuf>,
    /// First unrecognised state, lock or lease entry found.
    state_entry: Option<PathBuf>,
    /// First place the walk could not see through.
    blocked: Option<PathBuf>,
    pub coverage: Coverage,
}

impl Contents {
    /// Why the directory must not be removed as a whole, if any reason exists.
    pub(super) fn refusal(&self) -> Option<(&'static str, String)> {
        if let Some(path) = self.nested.first().or(self.bare_repo.as_ref()) {
            return Some((
                NESTED_REPOS,
                format!(
                    "contains Git repositories or worktrees, for example {}",
                    path.display()
                ),
            ));
        }
        self.unclear()
    }

    /// Why an owner that Keel cannot interpret may be using the contents.
    pub(super) fn unclear(&self) -> Option<(&'static str, String)> {
        if let Some(path) = &self.state_entry {
            return Some((
                STATE_FILES,
                format!(
                    "contains an unrecognised state or lock entry: {}",
                    path.display()
                ),
            ));
        }
        (self.coverage != Coverage::Complete).then(|| {
            let place = self
                .blocked
                .as_ref()
                .map(|path| format!(" at {}", path.display()))
                .unwrap_or_default();
            (
                SCAN_INCOMPLETE,
                format!(
                    "cannot rule out nested repositories: scan {}{place}",
                    self.coverage.label()
                ),
            )
        })
    }

    fn block(&mut self, path: &Path, coverage: Coverage) {
        self.coverage = self.coverage.combine(coverage);
        self.blocked.get_or_insert_with(|| path.to_path_buf());
    }
}

/// Look for state entries directly inside `dir`, without entering subfolders.
pub(super) fn inspect_entries(dir: &Path, budget: &mut ScanBudget) -> Contents {
    let mut found = Contents::default();
    let Ok(entries) = fs::read_dir(dir) else {
        found.block(dir, Coverage::Unknown);
        return found;
    };
    for entry in entries {
        if let Some(limit) = budget.visit() {
            found.block(dir, limit);
            break;
        }
        match entry {
            Ok(entry) if is_state_entry(&entry.file_name().to_string_lossy()) => {
                found.state_entry.get_or_insert_with(|| entry.path());
            }
            Ok(_) => {}
            Err(_) => found.block(dir, Coverage::Unknown),
        }
    }
    found
}

/// Look for repositories and state entries below `dir`, including `dir` itself.
pub(super) fn inspect(dir: &Path, budget: &mut ScanBudget) -> Contents {
    let mut found = Contents::default();
    let mut stack = vec![(dir.to_path_buf(), 0_usize)];
    'walk: while let Some((dir, depth)) = stack.pop() {
        if let Some(limit) = budget.visit() {
            found.block(&dir, limit);
            break;
        }
        if depth > budget.max_depth {
            found.block(&dir, Coverage::Truncated);
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            found.block(&dir, Coverage::Unknown);
            continue;
        };
        let mut subdirs = Vec::new();
        let (mut has_git, mut bare_parts) = (false, 0);
        for entry in entries {
            if let Some(limit) = budget.visit() {
                found.block(&dir, limit);
                if has_git {
                    found.nested.push(dir);
                }
                break 'walk;
            }
            let Ok((entry, kind)) = entry.and_then(|e| e.file_type().map(|kind| (e, kind))) else {
                found.block(&dir, Coverage::Unknown);
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if is_git_entry(&name) {
                has_git = true;
                continue;
            }
            if matches!(&*name, "HEAD" | "objects" | "refs") {
                bare_parts += 1;
            }
            let path = entry.path();
            if is_state_entry(&name) {
                found.state_entry.get_or_insert_with(|| path.clone());
            }
            if kind.is_dir() {
                subdirs.push(path);
            } else if kind.is_symlink() && hides_directory(&path) {
                found.block(&path, Coverage::Unknown);
            }
        }
        if has_git {
            found.nested.push(dir);
            continue;
        }
        if bare_parts == 3 {
            found.bare_repo.get_or_insert(dir);
        }
        stack.extend(subdirs.into_iter().map(|path| (path, depth + 1)));
    }
    found.nested.sort();
    found
}

/// A link to a directory leaves part of the tree unseen. Links to files, and
/// dangling links, hide nothing.
fn hides_directory(link: &Path) -> bool {
    match fs::metadata(link) {
        Ok(meta) => meta.is_dir(),
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_entries_are_recognised_by_shape_and_dependency_locks_are_not() {
        for name in [
            "pool-state.json",
            "state.json",
            "Slot_State.JSON",
            "slot-a.lock",
            "worker.lease",
            "leases.json",
            ".leases",
        ] {
            assert!(is_state_entry(name), "{name}");
        }
        for name in [
            "Cargo.lock",
            "package-lock.json",
            "uv.lock",
            "estate.json",
            "notes.json",
            "block",
            "data.bin",
        ] {
            assert!(!is_state_entry(name), "{name}");
        }
    }
}
