//! Bounded, read-only probe of paths that live processes hold.
//!
//! Linux reads `/proc/<pid>/{cwd,exe,fd/*}` links. macOS asks `lsof` for each
//! process's working directory and program text. Reclaim callers treat an
//! incomplete probe as unknown activity and protect the target.

use std::path::{Path, PathBuf};

use crate::process;

/// Upper bound on inspected processes; larger process tables report incomplete.
const MAX_PIDS: usize = 16384;
/// Upper bound on descriptors read per process, so one process cannot dominate RSS.
const MAX_FDS_PER_PID: usize = 4096;
/// `lsof -d cwd,txt` over every process normally completes in well under a second.
const LSOF_SECONDS: u64 = 5;

#[derive(Debug, Default)]
pub(crate) struct Holders {
    paths: Vec<PathBuf>,
    complete: bool,
}

impl Holders {
    pub(crate) fn probe() -> Self {
        let mut holders = if Path::new("/proc/self/cwd").exists() {
            probe_proc()
        } else {
            probe_lsof()
        };
        holders.paths.sort();
        holders.paths.dedup();
        holders
    }

    #[cfg(test)]
    pub(crate) fn from_paths(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            complete: true,
        }
    }

    pub(crate) fn complete(&self) -> bool {
        self.complete
    }

    /// Returns true when any live process holds `dir` or a path below it.
    pub(crate) fn holds(&self, dir: &Path) -> bool {
        self.paths.iter().any(|held| held.starts_with(dir))
    }
}

fn probe_proc() -> Holders {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Holders::default();
    };
    let mut holders = Holders {
        paths: Vec::new(),
        complete: true,
    };
    for (index, entry) in entries.flatten().enumerate() {
        if index >= MAX_PIDS {
            holders.complete = false;
            break;
        }
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let pid_dir = entry.path();
        for link in ["cwd", "exe"] {
            if let Ok(target) = std::fs::read_link(pid_dir.join(link)) {
                push_absolute(&mut holders.paths, target);
            }
        }
        // Other users' descriptors are unreadable without privileges; skip them.
        let Ok(fds) = std::fs::read_dir(pid_dir.join("fd")) else {
            continue;
        };
        for fd in fds.flatten().take(MAX_FDS_PER_PID) {
            if let Ok(target) = std::fs::read_link(fd.path()) {
                push_absolute(&mut holders.paths, target);
            }
        }
    }
    holders
}

fn probe_lsof() -> Holders {
    let mut cmd = std::process::Command::new("lsof");
    cmd.args(["-nPw", "-F", "n", "-d", "cwd,txt"]);
    match process::bounded_output_status(&mut cmd, LSOF_SECONDS) {
        // lsof exits 1 when a selection is empty; the output is still usable.
        Ok((status, output)) if status.success() || status.code() == Some(1) => Holders {
            paths: parse_lsof_names(&String::from_utf8_lossy(&output)),
            complete: true,
        },
        _ => Holders::default(),
    }
}

fn parse_lsof_names(text: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix('n') {
            push_absolute(&mut paths, PathBuf::from(name));
        }
    }
    paths
}

fn push_absolute(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if path.is_absolute() {
        paths.push(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsof_parser_keeps_absolute_names_and_holds_matches_descendants() {
        let paths =
            parse_lsof_names("p12\nfcwd\nn/work/app\nftxt\nn/work/app/target/debug/app\nnpipe\n");
        assert_eq!(paths.len(), 2);
        let holders = Holders::from_paths(paths);
        assert!(holders.holds(Path::new("/work/app")));
        assert!(holders.holds(Path::new("/work/app/target")));
        assert!(!holders.holds(Path::new("/work/other")));
        assert!(!holders.holds(Path::new("/work/ap")));
    }

    #[test]
    fn live_probe_sees_this_test_process_working_directory() {
        let holders = Holders::probe();
        let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert!(holders.complete());
        assert!(
            holders.holds(&cwd),
            "probe must see the current process cwd"
        );
    }
}
