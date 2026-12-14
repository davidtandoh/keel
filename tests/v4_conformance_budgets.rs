use std::collections::BTreeSet;
use std::fs::{self, File};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

const CLI_BUDGET: Duration = Duration::from_millis(1500);
const OUTPUT_LIMIT: usize = 128 * 1024;
const LOCAL_FLEET: &str =
    "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n";

#[test]
fn failure_mode_register_references_existing_rust_files() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let document = fs::read_to_string(root.join("docs/failure-modes.md"))
        .context("read keel/docs/failure-modes.md")?;
    for prefix in ["keel/src/", "keel/tests/"] {
        let mut found = false;
        for path in document
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-')))
            .map(|word| word.trim_end_matches('.'))
            .filter(|word| word.starts_with(prefix) && word.ends_with(".rs"))
        {
            found = true;
            let relative = Path::new(path.trim_start_matches("keel/"));
            ensure!(
                relative
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
                    && root.join(relative).is_file(),
                "failure-mode register cites a missing Rust file: {path}"
            );
        }
        ensure!(found, "failure-mode register needs references to {prefix}");
    }
    Ok(())
}

#[test]
fn manifest_keeps_direct_dependencies_and_safety_lints_within_policy() -> Result<()> {
    let manifest: toml::Table = toml::from_str(&fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
    )?)?;
    let targets = manifest.get("target").and_then(toml::Value::as_table);
    let mut dependencies = BTreeSet::new();
    for table in std::iter::once(&manifest).chain(
        targets
            .into_iter()
            .flat_map(toml::Table::values)
            .filter_map(toml::Value::as_table),
    ) {
        for kind in ["dependencies", "build-dependencies", "dev-dependencies"] {
            if let Some(entries) = table.get(kind).and_then(toml::Value::as_table) {
                dependencies.extend(entries.keys());
            }
        }
    }
    ensure!(
        dependencies.len() <= 10,
        "at most 10 direct dependencies are allowed, found {dependencies:?}"
    );

    let lints = manifest.get("lints").context("missing [lints]")?;
    for (group, lint) in [
        ("rust", "unsafe_code"),
        ("clippy", "unwrap_used"),
        ("clippy", "expect_used"),
        ("clippy", "panic"),
    ] {
        ensure!(
            lints
                .get(group)
                .and_then(|table| table.get(lint))
                .and_then(toml::Value::as_str)
                == Some("deny"),
            "[lints.{group}] must set {lint} = \"deny\""
        );
    }
    Ok(())
}

struct OfflineHome(PathBuf);

impl OfflineHome {
    fn new() -> Result<Self> {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .canonicalize()?
            .join(format!("keel-v4-offline-{}", std::process::id()));
        fs::create_dir(&path)?;
        let home = Self(path);
        fs::create_dir(home.0.join("workspace"))?;
        fs::write(home.0.join("fleet.yaml"), LOCAL_FLEET)?;
        Ok(home)
    }

    fn run(&self, args: &[&str], expected_exit: i32) -> Result<Value> {
        let mut command = offline_command();
        let stdout = self.0.join("stdout.json");
        let stderr = self.0.join("stderr.txt");
        command
            .args(args)
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", "")
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .stdout(File::create(&stdout)?)
            .stderr(File::create(&stderr)?)
            .process_group(0);

        let started = Instant::now();
        let child = command.spawn().with_context(|| format!("start {args:?}"))?;
        let status =
            keel::job_wait::timed_wait(child, CLI_BUDGET.saturating_sub(started.elapsed()))
                .with_context(|| {
                    format!("{args:?} exceeded {CLI_BUDGET:?} or could not be reaped")
                })?;
        let elapsed = started.elapsed();
        ensure!(elapsed < CLI_BUDGET, "{args:?} took {elapsed:?}");
        let body = keel::input::read_bounded(File::open(stdout)?, OUTPUT_LIMIT)?;
        ensure!(
            body.len() <= OUTPUT_LIMIT,
            "{args:?} exceeded the stdout capture limit"
        );
        if status.code() != Some(expected_exit) {
            let errors = keel::input::read_bounded(File::open(stderr)?, OUTPUT_LIMIT)?;
            anyhow::bail!(
                "{args:?} exited with {status}, expected {expected_exit}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&body),
                String::from_utf8_lossy(&errors),
            );
        }
        let value: Value = serde_json::from_slice(&body)
            .with_context(|| format!("{args:?} must emit exactly one JSON value"))?;
        ensure!(value.is_object(), "{args:?} must emit a JSON object");
        eprintln!("{args:?}: {elapsed:?} (exit {expected_exit})");
        Ok(value)
    }
}

impl Drop for OfflineHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "install a Linux network filter in the test child only"
)]
fn offline_command() -> Command {
    use libc::{BPF_ABS, BPF_JEQ, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W, sock_filter};

    let instruction = |code: u32, jt, jf, k| sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    };
    let mut filter = vec![instruction(
        BPF_LD | BPF_W | BPF_ABS,
        0,
        0,
        std::mem::offset_of!(libc::seccomp_data, nr) as u32,
    )];
    let denied = [
        libc::SYS_socket,
        libc::SYS_socketpair,
        libc::SYS_connect,
        libc::SYS_io_uring_setup,
        #[cfg(target_arch = "x86")]
        libc::SYS_socketcall,
    ];
    for syscall in denied {
        filter.push(instruction(BPF_JMP | BPF_JEQ | BPF_K, 0, 1, syscall as u32));
        filter.push(instruction(
            BPF_RET | BPF_K,
            0,
            0,
            libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
        ));
    }
    filter.push(instruction(BPF_RET | BPF_K, 0, 0, libc::SECCOMP_RET_ALLOW));

    let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
    // SAFETY: The child calls prctl with a live, initialized filter. The kernel
    // copies the filter, and the closure uses only syscalls and errno after fork.
    unsafe {
        command.pre_exec(move || {
            let program = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_ptr().cast_mut(),
            };
            let enable: libc::c_ulong = 1;
            let unused: libc::c_ulong = 0;
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, enable, unused, unused, unused) == -1
                || libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                    &raw const program,
                    unused,
                    unused,
                ) == -1
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
}

#[cfg(target_os = "macos")]
fn offline_command() -> Command {
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.args([
        "-p",
        "(version 1) (allow default) (deny network*)",
        env!("CARGO_BIN_EXE_keel"),
    ]);
    command
}

#[test]
fn core_cli_reports_are_deterministic_within_the_offline_budget() -> Result<()> {
    let home = OfflineHome::new()?;
    for (args, expected_exit) in [
        (&["schema"][..], 0),
        (&["doctor", "--config", "fleet.yaml", "--json"][..], 1),
        (&["governor", "status", "--json"][..], 0),
        (&["projects", "--json"][..], 0),
        (&["slo", "status", "--json"][..], 0),
        (&["stop", "--status", "--json"][..], 0),
        (
            &["factory", "list", "--config", "fleet.yaml", "--json"][..],
            0,
        ),
        (&["decisions", "--config", "fleet.yaml", "--json"][..], 1),
    ] {
        let report = home.run(args, expected_exit)?;
        match args[0] {
            "schema" => assert_eq!(report["$id"], "urn:keel:fleet:v2"),
            "doctor" => {
                assert_eq!(report["outcome"], "fail");
                let checks = report["checks"].as_array().context("doctor checks")?;
                for (id, outcome) in [("fleet_config", "pass"), ("host_probe", "fail")] {
                    assert!(
                        checks
                            .iter()
                            .any(|check| check["id"] == id && check["outcome"] == outcome),
                        "doctor should report {id} as {outcome}: {report}"
                    );
                }
            }
            "governor" => {
                assert_eq!(report["state"], "RED");
                assert_eq!(report["allow_background_spawns"], false);
            }
            "projects" => assert_eq!(report["projects"], json!([])),
            "slo" => {
                assert_eq!(report["sample_sufficiency"], "low");
                assert_eq!(report["tier_2"]["sample_count"], 0);
            }
            "stop" => {
                for flag in ["paused", "block_new", "revoke_l3"] {
                    assert_eq!(report[flag], false, "stop flag {flag}");
                }
            }
            "factory" => assert_eq!(report["factories"], json!([])),
            "decisions" => {
                let items = report["items"].as_array().context("decision items")?;
                assert_eq!(report["total"], items.len());
                assert!(items.is_empty(), "{report}");
                assert_eq!(report["account_evidence"], "unavailable");
                assert_eq!(
                    report["pressure_coverage"],
                    json!([{"host": "local", "status": "unavailable"}])
                );
            }
            _ => anyhow::bail!("missing offline JSON contract for {args:?}"),
        }

        let mut first = report;
        let mut second = home.run(args, expected_exit)?;
        if args[0] == "decisions" {
            for report in [&mut first, &mut second] {
                let stamp = report
                    .as_object_mut()
                    .context("decisions report")?
                    .remove("generated_utc")
                    .context("decisions generation timestamp")?;
                assert!(stamp.as_str().is_some_and(|utc| utc.ends_with('Z')));
            }
        }
        assert_eq!(first, second, "{args:?} output changed on the same fixture");
    }
    assert!(!home.0.join(".keel").exists(), "offline reads wrote state");
    Ok(())
}
