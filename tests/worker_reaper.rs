use keel::reaper::{
    CgroupScopeSpec, LeaseRecord, LeaseState, ObservedLease, ScopeLimits, evaluate_leases,
};
use std::process::Command;

fn lease() -> LeaseRecord {
    LeaseRecord {
        task_id: "task-a".into(),
        worker_id: "worker-a".into(),
        pid: 123,
        pgid: 123,
        cgroup_unit: None,
        cgroup_invocation_id: None,
        host_boot_id: "test-boot".into(),
        start_time_ticks: 1234,
        lease_expires_epoch_s: 100,
        lease_expires_boot_ns: 90_000_000_000,
        grace_secs: 5,
        state: LeaseState::Active,
        ephemeral_dir: None,
    }
}

#[test]
fn quiet_workers_expire_only_after_both_deadlines_and_grace() {
    // The roster labels this same process idle. CPU is absent from lease policy.
    let roster = keel::workers::parse_host_workers(
        "local",
        r#"[{"pid":123,"harness":"codex","elapsed":"00:09","cpu_percent":0,"rss_mb":1}]"#,
    );
    assert_eq!(roster[0].state.as_str(), "idle");
    let mut record = lease();
    for (epoch, boot, expected) in [(104, 95, 0), (900, 94, 0), (105, 95, 1)] {
        let view = ObservedLease {
            record: &record,
            owner_gone: false,
            boot_ns: boot * 1_000_000_000,
        };
        assert_eq!(evaluate_leases(&[view], epoch, 2).len(), expected);
    }
    let plan = evaluate_leases(
        &[ObservedLease {
            record: &record,
            owner_gone: true,
            boot_ns: 0,
        }],
        0,
        1,
    );
    assert!(record.finish_draining().is_err());
    let mut replacement = record.clone();
    replacement.start_time_ticks += 1;
    assert!(replacement.drain(&plan[0]).is_err());
    assert_eq!(replacement.state, LeaseState::Active);
    record.drain(&plan[0]).unwrap();
    assert_eq!(record.state, LeaseState::Draining);
    assert!(!record.can_assign());
    let view = ObservedLease {
        record: &record,
        owner_gone: false,
        boot_ns: 0,
    };
    assert_eq!(evaluate_leases(&[view], 0, 1).len(), 1);
    record.finish_draining().unwrap();
    assert!(record.can_assign());
    assert!(record.drain(&plan[0]).is_err());
    let view = ObservedLease {
        record: &record,
        owner_gone: true,
        boot_ns: 0,
    };
    assert!(evaluate_leases(&[view], 0, 1).is_empty());
}

#[test]
fn scope_and_group_command_contract() {
    let limits = ScopeLimits {
        memory_bytes: 4096,
        cpu_percent: 150,
        tasks: 16,
    };
    let spec = CgroupScopeSpec::for_task("task-a", true, limits).unwrap();
    assert_eq!(
        spec.launch_prefix(),
        [
            "systemd-run",
            "--user",
            "--scope",
            "--quiet",
            "--unit=keel-task-task-a.scope",
            "--property=MemoryMax=4096",
            "--property=CPUQuota=150%",
            "--property=TasksMax=16",
            "--property=Delegate=yes",
            "--property=TimeoutStopSec=2s",
            "--property=SendSIGKILL=yes",
            "--"
        ]
    );
    assert_eq!(
        spec.stop_argv().unwrap(),
        ["systemctl", "--user", "stop", "keel-task-task-a.scope"]
    );
    let pg = CgroupScopeSpec::for_task("task-a", false, limits).unwrap();
    assert!(pg.launch_prefix().is_empty());
    assert!(pg.stop_argv().is_none());
    assert!(CgroupScopeSpec::for_task("../elsewhere", true, limits).is_err());
}

#[test]
fn default_preview_is_canonical_and_does_not_create_state() {
    let dir = std::env::temp_dir().join(format!("keel-reap-preview-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    for args in [vec!["--dry-run", "--json"], vec!["--json"]] {
        let result = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(["workers", "reap"])
            .args(args)
            .env("KEEL_TEST_HOME", &dir)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(value["actions"], serde_json::json!([]));
        assert_eq!(value["dry_run"], true);
        assert_eq!(
            result.stdout,
            format!("{}\n", serde_json::to_string_pretty(&value).unwrap()).as_bytes()
        );
    }
    assert!(!dir.join(".keel").exists());
    std::fs::remove_dir(dir).unwrap();
}

use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "reap-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let home = Self(dir.canonicalize().unwrap());
        fs::create_dir_all(home.root().join("worker-leases")).unwrap();
        home
    }
    fn root(&self) -> PathBuf {
        self.0.join(".keel")
    }
    fn ledger(&self) -> PathBuf {
        self.root().join("worker-leases/leases.json")
    }
    fn scratch(&self, id: &str) -> PathBuf {
        self.root().join("worker-tmp").join(id)
    }
    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_keel"));
        cmd.env("HOME", &self.0).env("KEEL_TEST_HOME", &self.0);
        cmd
    }
    fn run(&self, args: &[&str]) -> (bool, Value) {
        let output = self
            .command()
            .args(["workers", "reap", "--json"])
            .args(args)
            .output()
            .unwrap();
        (
            output.status.success(),
            serde_json::from_slice(&output.stdout).unwrap(),
        )
    }
    fn store(&self, row: &LeaseRecord) {
        fs::write(self.ledger(), serde_json::to_vec(&[row]).unwrap()).unwrap();
    }
    fn read(&self) -> Value {
        serde_json::from_slice(&fs::read(self.ledger()).unwrap()).unwrap()
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn unsafe_scratch_rejects_then_retries_durable_draining() {
    let h = Home::new();
    let mut r = lease();
    let outside = h.0.join("keep");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("file"), b"keep").unwrap();
    let scratch = h.scratch(&r.task_id);
    fs::create_dir_all(&scratch).unwrap();
    fs::write(scratch.join("first"), b"temporary").unwrap();
    for path in [
        &outside,
        &scratch.join("../task-a"),
        &h.root().join("worker-tmp"),
    ] {
        r.ephemeral_dir = Some(path.to_path_buf());
        h.store(&r);
        let (ok, result) = h.run(&["--apply"]);
        assert!(!ok && result["error"].is_string(), "{result}");
        assert_eq!(h.read()[0]["state"], "active");
    }
    r.ephemeral_dir = Some(scratch.clone());
    h.store(&r);
    let link = scratch.join("link");
    symlink(&outside, &link).unwrap();
    let (ok, preview) = h.run(&["--dry-run"]);
    assert!(!ok && preview["errors"]["task-a"].is_string(), "{preview}");
    assert_eq!(h.read()[0]["state"], "active");
    let (ok, applied) = h.run(&["--apply"]);
    assert!(!ok && applied["errors"]["task-a"].is_string(), "{applied}");
    assert_eq!(h.read()[0]["state"], "draining");
    assert!(scratch.join("first").exists());
    fs::remove_file(&link).unwrap();
    fs::remove_dir_all(&scratch).unwrap();
    symlink(&outside, &scratch).unwrap();
    assert!(!h.run(&["--apply"]).0);
    fs::remove_file(&scratch).unwrap();
    fs::create_dir_all(scratch.join("nested")).unwrap();
    fs::write(scratch.join("nested/temp"), b"temporary").unwrap();
    let (ok, result) = h.run(&["--apply"]);
    assert!(ok, "{result}");
    assert_eq!(result["actions"][0]["previous_state"], "draining");
    assert_eq!(h.read()[0]["state"], "reaped");
    assert!(!scratch.exists());
    assert_eq!(fs::read(outside.join("file")).unwrap(), b"keep");
    assert_eq!(h.run(&["--apply"]).1["actions"], json!([]));
}

#[test]
fn owner_exit_batch_limit_and_overflow_are_deterministic() {
    let mut r = lease();
    r.lease_expires_epoch_s = u64::MAX;
    r.grace_secs = u64::MAX;
    let live = ObservedLease {
        record: &r,
        owner_gone: false,
        boot_ns: u64::MAX,
    };
    let gone = ObservedLease {
        owner_gone: true,
        ..live
    };
    assert!(evaluate_leases(&[live], u64::MAX, 8).is_empty());
    assert!(evaluate_leases(&[gone], 0, 0).is_empty());
    let actions = evaluate_leases(&[gone, gone], 0, 1);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].reason, "owner_gone");
}

#[test]
fn local_job_publishes_lease_before_work_and_reaps_its_group() {
    let h = Home::new();
    let id = "worker001";
    let dir = h.root().join("jobs").join(id);
    let cwd = h.0.join("workspace/project");
    let bin = h.0.join("bin");
    for d in [&bin, &dir, &cwd] {
        fs::create_dir_all(d).unwrap();
    }
    // Exercise the fallback even on a Linux CI host with a user manager.
    let manager = bin.join("systemctl");
    fs::write(&manager, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&manager, fs::Permissions::from_mode(0o700)).unwrap();
    let ready = cwd.join("ready");
    let codex = bin.join("codex");
    fs::write(&codex, "#!/bin/sh\nset -eu\ntrap '' TERM\nprintf scratch > \"$TMPDIR/data\"\nprintf ready > ready\nexec /bin/cat < gate\n").unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(cwd.join("gate"))
            .status()
            .unwrap()
            .success()
    );
    let log = dir.join("output.log");
    fs::write(&log, b"").unwrap();
    fs::write(dir.join("spec.json"), json!({"kind":"worker_dispatch","agent":"codex","cwd":cwd,"prompt":"test worker","profile_config_dir":null}).to_string()).unwrap();
    fs::write(dir.join("job.json"), json!({"job_id":id,"kind":"worker_dispatch","status":"running","command_preview":"test","cwd":cwd,"log_path":log}).to_string()).unwrap();
    let mut cmd = h.command();
    cmd.args(["_run-job", id])
        .env("KEEL_JOB_STATE_DIR", h.root())
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()));
    let mut runner = cmd.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !ready.is_file() {
        assert!(
            runner.try_wait().unwrap().is_none() && Instant::now() < deadline,
            "worker did not start: {}",
            fs::read_to_string(&log).unwrap()
        );
        std::thread::yield_now();
    }
    let mut rows = h.read();
    assert_eq!(rows[0]["state"], "active");
    assert_eq!(
        rows[0]["ephemeral_dir"],
        h.scratch(id).display().to_string()
    );
    assert_eq!(h.run(&["--apply"]).1["actions"], json!([]));
    // Set both deadlines in the fixture. The gate holds the process quiet.
    rows[0]["lease_expires_epoch_s"] = json!(0);
    rows[0]["lease_expires_boot_ns"] = json!(0);
    fs::write(h.ledger(), rows.to_string()).unwrap();
    let (ok, preview) = h.run(&["--dry-run", "--grace-secs", "0"]);
    assert!(ok, "{preview}");
    assert_eq!(preview["actions"][0]["previous_state"], "active");
    assert_eq!(h.read()[0]["state"], "active");
    // Refuse a substituted endpoint. This holds Draining across CLI invocations
    // without a timing window while the quiet worker is still alive.
    let socket = dir.join("worker-group.sock");
    let saved = dir.join("original.sock");
    fs::rename(&socket, &saved).unwrap();
    symlink(&saved, &socket).unwrap();
    let (ok, blocked) = h.run(&["--apply", "--grace-secs", "0"]);
    assert!(!ok && blocked["errors"][id].is_string(), "{blocked}");
    assert_eq!(blocked["actions"][0]["reason"], "lease_expired");
    assert_eq!(h.read()[0]["state"], "draining");
    assert!(runner.try_wait().unwrap().is_none());
    let duplicate = cmd.output().unwrap();
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("worker already assigned"));
    fs::remove_file(&socket).unwrap();
    fs::rename(&saved, &socket).unwrap();
    let (ok, result) = h.run(&["--apply"]);
    assert!(ok, "{result}");
    assert_eq!(result["actions"][0]["previous_state"], "draining");
    assert_eq!(result["actions"][0]["state"], "reaped");
    assert!(runner.wait().unwrap().success());
    assert_eq!(h.read()[0]["state"], "reaped");
    assert!(log.is_file() && ready.is_file());
    assert!(!h.scratch(id).exists());
    assert!(!dir.join("worker-group.sock").exists());
}

#[test]
fn validates_config_and_rejects_conflicting_modes() {
    let h = Home::new();
    let config = h.0.join("fleet.yaml");
    let path = config.to_str().unwrap();
    fs::write(&config, "schema_version: '2'\nrung: 1\nhosts:\n  laptop: {profile: laptop, connection: {kind: local}}\n").unwrap();
    assert!(h.run(&["--config", path]).0);
    fs::write(&config, "not-a-fleet").unwrap();
    assert!(!h.run(&["--apply", "--config", path]).0);
    let result = h
        .command()
        .args(["workers", "reap", "--dry-run", "--apply"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(!h.ledger().exists());
}

#[test]
fn systemd_teardown_requires_the_original_invocation() {
    let h = Home::new();
    let mut r = lease();
    // Only the manager transport is stubbed. Exercise the CLI and durable transitions.
    r.host_boot_id = if cfg!(target_os = "linux") {
        fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .unwrap()
            .trim()
            .into()
    } else {
        let output = Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.bootsessionuuid"])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().into()
    };
    r.pid = std::process::id();
    r.state = LeaseState::Draining;
    r.cgroup_unit = Some("keel-task-task-a.scope".into());
    r.cgroup_invocation_id = Some("a".repeat(32));
    h.store(&r);
    let manager = h.0.join("systemctl");
    fs::write(&manager, "#!/bin/sh\nset -eu\ncase \"$2\" in\nshow) printf 'LoadState=loaded\\nInvocationID=%s\\n' \"$INVOCATION\";;\nstop) printf '%s\\n' \"$@\" > \"$HOME/stopped\";;\n*) exit 1;;\nesac\n").unwrap();
    fs::set_permissions(&manager, fs::Permissions::from_mode(0o700)).unwrap();
    let apply = |invocation: &str| {
        h.command()
            .args(["workers", "reap", "--apply", "--json"])
            .env("INVOCATION", invocation)
            .env("PATH", format!("{}:/usr/bin:/bin", h.0.display()))
            .output()
            .unwrap()
    };
    let wrong = apply(&"b".repeat(32));
    assert!(!wrong.status.success());
    assert!(!h.0.join("stopped").exists());
    assert_eq!(h.read()[0]["state"], "draining");
    let matched = apply(&"a".repeat(32));
    assert!(
        matched.status.success(),
        "{}",
        String::from_utf8_lossy(&matched.stdout)
    );
    assert_eq!(
        fs::read_to_string(h.0.join("stopped")).unwrap(),
        "--user\nstop\nkeel-task-task-a.scope\n"
    );
    assert_eq!(h.read()[0]["state"], "reaped");
}

#[test]
fn readonly_scratch_subdir_is_cleaned_safely() {
    let h = Home::new();
    let scratch_root = h.0.join("Library/Caches/keel-scratch-test");
    let task_dir = scratch_root.join("task-ro");
    let readonly_sub = task_dir.join("modcache");
    fs::create_dir_all(&readonly_sub).unwrap();
    fs::write(readonly_sub.join("pkg.txt"), "cached").unwrap();
    fs::set_permissions(&readonly_sub, fs::Permissions::from_mode(0o555)).unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/worker_scratch.py");
    let preview = Command::new("/usr/bin/python3")
        .args([
            script.to_str().unwrap(),
            scratch_root.to_str().unwrap(),
            "task-ro",
            "preview",
        ])
        .output()
        .unwrap();
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(readonly_sub.exists());
    let applied = Command::new("/usr/bin/python3")
        .args([
            script.to_str().unwrap(),
            scratch_root.to_str().unwrap(),
            "task-ro",
            "apply",
        ])
        .output()
        .unwrap();
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    assert!(!task_dir.exists());
}
