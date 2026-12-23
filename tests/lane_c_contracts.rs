use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

struct TempHome(PathBuf);

impl TempHome {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "keel-lane-c-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("xdg")).unwrap();
        Self(root.canonicalize().unwrap())
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_keel"));
        cmd.current_dir(&self.0)
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", self.0.join("xdg"))
            .env_remove("REX_SERVER")
            .env_remove("XDG_RUNTIME_DIR");
        cmd
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn k10_version_and_cli_contract_smoke() {
    let home = TempHome::new("cli");

    let v_long = home.cmd().arg("--version").output().unwrap();
    let v_short = home.cmd().arg("-V").output().unwrap();
    assert!(v_long.status.success());
    assert!(v_short.status.success());
    assert!(v_long.stderr.is_empty());
    assert_eq!(v_long.stdout, v_short.stdout);
    let version_line = String::from_utf8(v_long.stdout).unwrap();
    let version_line = version_line.trim();
    assert!(
        version_line.starts_with(&format!("keel {}", env!("CARGO_PKG_VERSION"))),
        "unexpected version output: {version_line:?}"
    );
    let build_version = version_line.strip_prefix("keel ").unwrap();
    let bare = home.cmd().output().unwrap();
    assert!(bare.status.success());
    let bare_stdout = String::from_utf8(bare.stdout).unwrap();
    assert!(
        bare_stdout.contains(build_version),
        "bare keel output missing build version {build_version:?}: {bare_stdout:?}"
    );

    #[cfg(feature = "ui")]
    {
        let demo = home
            .cmd()
            .args(["ui", "--demo", "--once-json"])
            .output()
            .unwrap();
        assert!(demo.status.success(), "{demo:?}");
        let view: Value = serde_json::from_slice(&demo.stdout).unwrap();
        assert_eq!(view["meta"]["demo"], true);
    }

    let fleet_out = home.0.join("fleet.yaml");
    let init = home
        .cmd()
        .args([
            "init",
            "--profile",
            "laptop",
            "--output",
            fleet_out.to_str().unwrap(),
            "--apply",
            "--json",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    let receipt: Value = serde_json::from_slice(&init.stdout).unwrap();
    assert_eq!(receipt["applied"], true);
    assert!(fleet_out.is_file());

    for bad in [&["init", "--non-interactive"][..], &["init", "--apply"][..]] {
        let out = home.cmd().args(bad).output().unwrap();
        assert!(!out.status.success(), "expected failure for {bad:?}");
    }
}

#[test]
fn r01_mcp_fails_closed_on_missing_or_corrupt_explicit_config_without_path_leak() {
    let home = TempHome::new("mcp-r01");
    let missing = home.0.join("missing-explicit.yaml");
    let corrupt = home.0.join("corrupt-explicit.yaml");
    fs::write(&corrupt, "schema_version: [broken").unwrap();
    let root_str = home.0.to_string_lossy().into_owned();

    for (path, expected_code, filename) in [
        (&missing, "missing_fleet_config", "missing-explicit.yaml"),
        (&corrupt, "invalid_fleet_config", "corrupt-explicit.yaml"),
    ] {
        let mut child = home
            .cmd()
            .args(["mcp", "--config"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let stdin = child.stdin.as_mut().unwrap();
            writeln!(
                stdin,
                "{}",
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"keel_action_plan","arguments":{"action_id":"security.scan","params":{}}}})
            )
            .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let line = String::from_utf8(out.stdout).unwrap();
        let resp: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(resp["result"]["isError"], true, "{resp}");
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(expected_code), "{text}");
        assert!(!text.contains(&root_str), "leaked dir path: {text}");
        assert!(!text.contains(filename), "leaked filename: {text}");
    }
}
