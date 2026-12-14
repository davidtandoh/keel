use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempWorkspace {
    root: PathBuf,
    home: PathBuf,
    scan_root: PathBuf,
    state_dir: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "keel-spec22-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let home = base.join("home");
        let scan_root = base.join("scan-root");
        let state_dir = base.join("state");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&scan_root).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        let root = base.canonicalize().unwrap();
        Self {
            home: root.join("home"),
            scan_root: root.join("scan-root"),
            state_dir: root.join("state"),
            root,
        }
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_keel(args: &[&str], home: Option<&PathBuf>) -> (std::process::Output, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_keel"));
    cmd.args(args);
    if let Some(dir) = home {
        cmd.env("HOME", dir);
    }
    let output = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    (output, stdout)
}

#[test]
fn root_help_shows_aliases_day0_order_and_start_here_summary() {
    let (output, help) = run_keel(&["--help"], None);
    assert!(
        output.status.success(),
        "keel --help failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    for needle in ["cleanup", "inbox", "skill-review", "Start here"] {
        assert!(
            help.contains(needle),
            "expected `{needle}` in `keel --help`:\n{help}"
        );
    }

    let commands_section = help
        .split_once("Commands:\n")
        .and_then(|(_, rest)| rest.split_once("\nOptions:"))
        .expect("Commands section in `keel --help`")
        .0;
    let listed: Vec<&str> = commands_section
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();

    let day0 = [
        "init",
        "governor",
        #[cfg(feature = "ui")]
        "ui",
        "workers",
        "doctor",
        "housekeep",
        "decisions",
        "proposals",
        "mcp",
        "demo",
    ];
    let mut positions = Vec::with_capacity(day0.len());
    for cmd in day0 {
        let pos = listed
            .iter()
            .position(|item| *item == cmd)
            .unwrap_or_else(|| panic!("missing Day-0 command `{cmd}` in `keel --help`"));
        positions.push(pos);
    }
    assert!(
        positions.windows(2).all(|w| w[0] < w[1]),
        "Day-0 commands not in expected order: {listed:?}"
    );
    let last_day0 = *positions.last().unwrap();
    let first_advanced = listed
        .iter()
        .position(|item| *item == "accounts")
        .expect("missing `accounts` command");
    assert!(
        last_day0 < first_advanced,
        "Day-0 commands should precede advanced commands: {listed:?}"
    );
}

#[test]
fn thin_aliases_help_exits_cleanly() {
    for alias in ["cleanup", "inbox", "skill-review"] {
        let (output, stdout) = run_keel(&[alias, "--help"], None);
        assert!(
            output.status.success(),
            "`keel {alias} --help` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !stdout.trim().is_empty(),
            "`keel {alias} --help` produced empty stdout"
        );
    }
}

#[test]
fn cleanup_dry_run_json_matches_housekeep_structure() {
    let ws = TempWorkspace::new("cleanup-json");
    let root_str = ws.scan_root.to_str().unwrap();
    let state_str = ws.state_dir.to_str().unwrap();

    let (cleanup_out, cleanup_stdout) = run_keel(
        &[
            "cleanup",
            "--root",
            root_str,
            "--state-dir",
            state_str,
            "--dry-run",
            "--json",
        ],
        Some(&ws.home),
    );
    assert!(
        cleanup_out.status.success(),
        "keel cleanup failed: {}",
        String::from_utf8_lossy(&cleanup_out.stderr)
    );
    let cleanup_json: Value =
        serde_json::from_str(&cleanup_stdout).expect("valid JSON from `keel cleanup`");

    let (housekeep_out, housekeep_stdout) = run_keel(
        &[
            "housekeep",
            "--root",
            root_str,
            "--state-dir",
            state_str,
            "--dry-run",
            "--json",
        ],
        Some(&ws.home),
    );
    assert!(
        housekeep_out.status.success(),
        "keel housekeep failed: {}",
        String::from_utf8_lossy(&housekeep_out.stderr)
    );
    let housekeep_json: Value =
        serde_json::from_str(&housekeep_stdout).expect("valid JSON from `keel housekeep`");

    assert_eq!(cleanup_json["mode"], "dry_run");
    assert_eq!(cleanup_json["tier"], "observe");
    assert!(
        cleanup_json["categories"].is_array(),
        "expected `categories` array in `cleanup` JSON: {cleanup_json}"
    );
    assert_eq!(cleanup_json["mode"], housekeep_json["mode"]);
    assert_eq!(cleanup_json["tier"], housekeep_json["tier"]);
    assert_eq!(cleanup_json["categories"], housekeep_json["categories"]);
}
