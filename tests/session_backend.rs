use anyhow::Result;
use keel::session_backend::{
    BackendAvailability, BoundedFrameQueue, PtyRingBuffer, QueueFull, SessionBackendKind::*,
    resolve_backend,
};

#[test]
fn auto_prefers_native_backends_in_order() {
    for (herdr, rex, tmux, expected) in [
        (true, true, true, Herdr),
        (false, true, true, Rex),
        (false, false, true, Tmux),
        (false, false, false, None),
    ] {
        assert_eq!(
            resolve_backend(Auto, &BackendAvailability { herdr, rex, tmux }).kind,
            expected
        );
    }
    assert_eq!(
        resolve_backend(Herdr, &BackendAvailability::default()).kind,
        None
    );
}

#[test]
fn scrollback_retains_only_the_newest_bytes() {
    let mut ring = PtyRingBuffer::default();
    ring.push(&vec![1; 262_143]);
    ring.push(&[2, 3, 4]);
    let bytes = ring.snapshot();
    assert_eq!(bytes.len(), 262_144);
    assert_eq!(&bytes[..262_141], &vec![1; 262_141]);
    assert_eq!(&bytes[262_141..], &[2, 3, 4]);
    ring.push(&vec![5; 262_145]);
    assert_eq!(ring.snapshot(), vec![5; 262_144]);
}

#[test]
fn full_queue_preserves_order_and_applies_backpressure() -> Result<()> {
    let mut queue = BoundedFrameQueue::default();
    for value in 0..64 {
        queue.push(value)?;
    }
    assert_eq!(queue.push(64), Err(QueueFull));
    assert_eq!(queue.pop(), Some(0));
    queue.push(64)?;
    for value in 1..=64 {
        assert_eq!(queue.pop(), Some(value));
    }
    assert_eq!(queue.pop(), std::option::Option::None);
    Ok(())
}

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, ensure};
use keel::session_backend::{
    HerdrBackend, NoneBackend, PaneState, REX_CONTROL, REX_DATA, RexBackend, RexOsc,
    SessionBackend, TmuxBackend, build_ssh_loopback_forward,
};
use keel::takeover::{
    Action, AuditReceipt, NudgeKind, NudgeOutcome, ProtocolError, SessionMode, TakeoverGate,
};
use serde_json::Value;

const FLEET: &str = r#"
schema_version: "2"
rung: 1
hosts:
  local:
    profile: laptop
    connection: {kind: local}
"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "keel-session-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn config(&self, body: &str) -> Result<&str> {
        fs::write(self.0.join("fleet.yaml"), body)?;
        Ok("fleet.yaml")
    }

    fn executable(&self, name: &str, contents: &str) -> Result<()> {
        let path = self.0.join(name);
        fs::write(&path, contents)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        let paths = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(self.0.clone()).chain(std::env::split_paths(&paths)),
        )
        .unwrap();
        command
            .env("HOME", &self.0)
            .env("KEEL_TEST_HOME", &self.0)
            .env("PATH", path)
            .current_dir(&self.0)
            .args(args);
        command
    }

    fn cli(&self, args: &[&str]) -> Result<Output> {
        let output = self.command(args).output()?;
        ensure!(
            output.status.success(),
            "CLI failed: {} {}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        Ok(output)
    }

    fn json(&self, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_slice(&self.cli(args)?.stdout)?)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn herdr_commands_and_native_state_fixture() -> Result<()> {
    let backend = HerdrBackend {
        bin: "/opt/bin/herdr".into(),
    };
    assert_eq!(backend.list(), ["/opt/bin/herdr", "pane", "list"]);
    assert_eq!(
        backend.state("w1:p1")?,
        ["/opt/bin/herdr", "pane", "get", "w1:p1"]
    );
    assert!(backend.state("--current").is_err());
    assert_eq!(
        backend.spawn("w1", "keel-build", "/work/project name")?,
        [
            "/opt/bin/herdr",
            "tab",
            "create",
            "--workspace",
            "w1",
            "--label",
            "keel-build",
            "--cwd",
            "/work/project name"
        ]
    );
    assert!(backend.spawn("w1", "personal", "/work").is_err());
    assert!(backend.spawn("w1", "keel-build", "/work/../other").is_err());
    assert_eq!(
        backend.attach_watch("w1:p1")?,
        ["/opt/bin/herdr", "terminal", "session", "observe", "w1:p1"]
    );
    for (status, expected) in [
        ("working", PaneState::Working),
        ("blocked", PaneState::Blocked),
        ("idle", PaneState::Idle),
    ] {
        let example = format!(r#"{{"result":{{"pane":{{"agent_status":"{status}"}}}}}}"#);
        assert_eq!(HerdrBackend::parse_state(example.as_bytes())?, expected);
    }
    assert!(HerdrBackend::parse_state(b"{").is_err());
    Ok(())
}

#[test]
fn rex_recognizes_native_endpoints_and_complete_osc_reports() {
    assert_eq!(REX_CONTROL, ("/api/control", "rex.control.v1"));
    assert_eq!(REX_DATA, ("/api/data", "rex.data.terminal.v1"));
    assert_eq!(
        RexBackend::parse_osc("\x1b]7501;app=build:state=blocked:kind=permission\x1b\\"),
        Some(RexOsc::Status(PaneState::Blocked))
    );
    assert_eq!(
        RexBackend::parse_osc("\x1b]7501;state=working\x07"),
        Some(RexOsc::Status(PaneState::Working))
    );
    let body = "pid=42:time=1795543200:argv=dG9vbA==:mac=0000000000000000000000000000000000000000000000000000000000000000";
    assert_eq!(
        RexBackend::parse_osc(&format!("\x1b]7577;{body}\x07")),
        Some(RexOsc::RestartMetadata(body))
    );
    assert!(RexBackend::parse_osc("\x1b]7501;state=working").is_none());
    assert!(RexBackend::parse_osc("\x1b]7501;state=working\x07\x1b]7501;state=idle\x07").is_none());
}

#[test]
fn tmux_targets_exact_managed_sessions() -> Result<()> {
    let backend = TmuxBackend;
    let panes = TmuxBackend::parse_panes("other\t%1\t1\nkeel-lane\t%2\t0\n")?;
    assert_eq!(panes.len(), 1);
    assert_eq!(
        (panes[0].session, panes[0].pane, panes[0].active),
        ("keel-lane", "%2", false)
    );
    assert!(TmuxBackend::parse_panes("keel-lane\t%2\tbogus").is_err());
    assert_eq!(
        backend.attach_watch("keel-lane")?,
        ["tmux", "attach-session", "-t", "=keel-lane", "-r"]
    );
    assert!(backend.attach_watch("other").is_err());
    assert!(backend.attach_watch("keel-lane:1").is_err());
    assert_eq!(
        backend.resize("keel-lane", 120, 40)?,
        [
            "tmux",
            "resize-window",
            "-t",
            "=keel-lane:",
            "-x",
            "120",
            "-y",
            "40"
        ]
    );
    assert!(backend.resize("keel-lane", 0, 40).is_err());
    assert!(!NoneBackend.can_takeover());
    Ok(())
}

#[test]
fn ssh_forward_binds_both_ends_to_loopback() -> Result<()> {
    let args = build_ssh_loopback_forward("operator@example.test", 9000, 3000)?;
    assert!(
        args.windows(2)
            .any(|args| args == ["-L", "127.0.0.1:9000:127.0.0.1:3000"])
    );
    assert!(!args.windows(2).any(|w| w == ["-F", "/dev/null"]));
    assert!(!args.iter().any(|a| a.contains("ClearAllForwardings=yes")));
    for required in [
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        "PermitLocalCommand=no",
        "ForwardAgent=no",
        "ProxyCommand=none",
        "ProxyJump=none",
        "RemoteCommand=none",
        "ExitOnForwardFailure=yes",
    ] {
        assert!(
            args.iter().any(|a| a == required),
            "missing {required}: {args:?}"
        );
    }
    for invalid in [
        "-oProxyCommand=anything",
        "host;false",
        "host port",
        "a@b@c",
        "host:22",
    ] {
        assert!(build_ssh_loopback_forward(invalid, 9000, 3000).is_err());
    }
    assert!(build_ssh_loopback_forward("example.test", 0, 3000).is_err());
    assert!(build_ssh_loopback_forward("example.test", 9000, 0).is_err());
    Ok(())
}

#[test]
fn schema_validates_loopback_and_idle_limits() -> Result<()> {
    let fixture = Fixture::new()?;
    for url in [
        "http://127.0.0.1:3000",
        "wss://[::1]:443/",
        "ws://localhost",
    ] {
        for idle in [60, 86_400] {
            fixture.config(&format!(
                "{FLEET}session_backend:\n  rex_url: '{url}'\n  idle_detach_secs: {idle}\n"
            ))?;
            let cfg = keel::schema::load(&fixture.0.join("fleet.yaml"))?;
            let backend = cfg.session_backend.context("missing backend config")?;
            assert_eq!(backend.default, Auto);
            assert_eq!(backend.herdr_bin.as_deref(), Some("herdr"));
            assert_eq!(backend.idle_detach_secs, idle);
        }
    }
    for block in [
        "rex_url: 'http://example.test:3000'",
        "rex_url: 'http://localhost@example.test'",
        "rex_url: 'http://localhost:0'",
        "rex_url: 'http://127.0.0.1:65536'",
        "rex_url: 'http://localhost/api'",
        "idle_detach_secs: 59",
        "idle_detach_secs: 86401",
    ] {
        fixture.config(&format!("{FLEET}session_backend:\n  {block}\n"))?;
        assert!(
            keel::schema::load(&fixture.0.join("fleet.yaml")).is_err(),
            "{block}"
        );
    }
    Ok(())
}

#[test]
fn backend_cli_uses_host_override_and_preserves_workers_entry_point() -> Result<()> {
    let fixture = Fixture::new()?;
    let config = fixture.config(&format!(
        "{FLEET}    session_backend: {{default: none, idle_detach_secs: 60}}\nsession_backend: {{default: herdr}}\n"
    ))?;
    let backends = fixture.json(&["workers", "backends", "--config", config, "--json"])?;
    assert_eq!(backends[0]["host"], "local");
    assert_eq!(backends[0]["resolved"]["configured"], "none");
    assert_eq!(backends[0]["resolved"]["kind"], "none");
    assert_eq!(backends[0]["idle_detach_secs"], 60);
    fixture.cli(&["workers", "--help"])?;
    Ok(())
}

#[test]
fn cli_schema_matches_checked_in_schema() -> Result<()> {
    let fixture = Fixture::new()?;
    assert_eq!(
        fixture.cli(&["schema"])?.stdout,
        include_bytes!("../schema/fleet-v2.json").as_slice()
    );
    Ok(())
}

#[test]
fn watch_to_takeover_pauses_both_loop_entry_points_until_handback() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::create_dir(fixture.0.join("repo"))?;
    fixture.cli(&[
        "loop",
        "init",
        "sample",
        "--repo",
        "repo",
        "--charter",
        "Verify worker pause",
        "--json",
    ])?;
    let config = fixture.config(FLEET)?;
    let directory = fixture.0.join(".keel/milestones/sample");
    let ledger = fs::read(directory.join("events.jsonl"))?;
    let gate = TakeoverGate::at_home(&fixture.0, "sample")?;
    assert_eq!(gate.mode("worker-a")?, SessionMode::Watch);
    assert!(matches!(
        gate.check_write("worker-a")
            .unwrap_err()
            .downcast_ref::<ProtocolError>(),
        Some(ProtocolError::WatchModeReadOnly)
    ));
    let mut forwarded = false;
    assert!(
        gate.with_write("worker-a", || {
            forwarded = true;
            Ok(())
        })
        .is_err()
    );
    assert!(!forwarded);
    assert!(gate.start("worker-a", "local", None, "inspect").is_err());
    gate.start("worker-a", "local", Herdr, "inspect")?;
    assert_eq!(gate.mode("worker-a")?, SessionMode::Takeover);
    {
        let lease = gate.write_lease("worker-a")?;
        let backend = HerdrBackend {
            bin: "herdr".into(),
        };
        assert_eq!(
            backend.attach_rw(&lease, "terminal-1")?,
            ["herdr", "terminal", "attach", "terminal-1"]
        );
        assert_eq!(
            TmuxBackend.attach_rw(&lease, "keel-lane")?,
            ["tmux", "attach-session", "-t", "=keel-lane"]
        );
        let error = gate
            .start("worker-b", "local", Herdr, "inspect")
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<ProtocolError>(),
            Some(&ProtocolError::Busy)
        );
    }
    assert!(matches!(
        gate.check_write("worker-b")
            .unwrap_err()
            .downcast_ref::<ProtocolError>(),
        Some(ProtocolError::WatchModeReadOnly)
    ));
    gate.with_write("worker-a", || {
        forwarded = true;
        Ok(())
    })?;
    assert!(forwarded);
    assert!(gate.start("worker-b", "local", Herdr, "inspect").is_err());
    assert!(
        gate.handback("worker-b", "resume", std::option::Option::None, false)
            .is_err()
    );
    assert!(
        gate.nudge(
            "worker-a",
            "local",
            Herdr,
            "continue",
            NudgeKind::Interrupt,
            |_| Ok(())
        )
        .is_err()
    );
    let feed = [
        "loop",
        "feed",
        "sample",
        "--event-json",
        r#"{"kind":"ambiguous_charter","reason":"Needs clarification"}"#,
        "--json",
    ];
    for command in [
        feed.to_vec(),
        vec!["loop", "resume", "sample", "--json"],
        vec!["loop", "tick", "sample", "--apply", "--json"],
        vec![
            "loop",
            "run",
            "--config",
            config,
            "--milestone",
            "sample",
            "--apply",
            "--json",
        ],
    ] {
        let paused = fixture.json(&command)?;
        assert_eq!(paused["status"], "paused_for_takeover");
        assert_eq!(paused["effects"][0]["worker_id"], "worker-a");
        assert_eq!(fs::read(directory.join("events.jsonl"))?, ledger);
    }
    TakeoverGate::at_home(&fixture.0, "sample")?.handback(
        "worker-a",
        "resume",
        Some("Check the new output".into()),
        false,
    )?;
    assert!(matches!(
        gate.check_write("worker-a")
            .unwrap_err()
            .downcast_ref::<ProtocolError>(),
        Some(ProtocolError::WatchModeReadOnly)
    ));
    let resumed = fixture.json(&["loop", "tick", "sample", "--dry-run", "--json"])?;
    assert_eq!(resumed["effects"][0]["kind"], "emit_planner");
    assert_eq!(
        fixture.json(&feed)?["state"]["phase"]["kind"],
        "awaiting_human"
    );
    assert!(
        gate.nudge(
            "worker-a",
            "local",
            Herdr,
            "continue",
            NudgeKind::Interrupt,
            |kind| {
                assert!(matches!(kind, NudgeKind::Interrupt));
                anyhow::bail!("worker disconnected");
            }
        )
        .is_err()
    );
    gate.nudge(
        "worker-a",
        "local",
        Herdr,
        "continue",
        NudgeKind::Prompt("Review output".into()),
        |kind| {
            assert!(matches!(kind, NudgeKind::Prompt(prompt) if prompt == "Review output"));
            Ok(())
        },
    )?;
    let audit = fs::read_to_string(directory.join("takeover.jsonl"))?;
    let receipts: Vec<AuditReceipt> = audit
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(
        receipts.iter().map(|r| r.event).collect::<Vec<_>>(),
        [Action::Start, Action::End, Action::Nudge, Action::Nudge]
    );
    assert_eq!(
        receipts[1].continuation.as_deref(),
        Some("Check the new output")
    );
    assert_eq!(receipts[2].outcome, Some(NudgeOutcome::Failed));
    assert_eq!(receipts[3].outcome, Some(NudgeOutcome::Sent));
    for receipt in receipts {
        assert!(receipt.timestamp > 0 && receipt.paused_loop);
        assert_eq!(
            (&*receipt.worker_id, &*receipt.host, receipt.backend),
            ("worker-a", "local", Herdr)
        );
    }
    Ok(())
}

#[test]
fn forced_handback_repairs_a_torn_audit_record() -> Result<()> {
    use std::io::Write;

    let fixture = Fixture::new()?;
    let directory = fixture.0.join(".keel/milestones/sample");
    fs::create_dir_all(&directory)?;
    let gate = TakeoverGate::at_home(&fixture.0, "sample")?;
    gate.start("worker-a", "local", Tmux, "inspect")?;
    let path = directory.join("takeover.jsonl");
    let complete = fs::read(&path)?;
    fs::OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(b"{")?;
    {
        let lease = gate.lease()?;
        assert_eq!(
            lease.active().context("lost active takeover")?.worker_id,
            "worker-a"
        );
        assert!(lease.recovery_required());
    }
    let error = gate
        .handback("worker-a", "resume", std::option::Option::None, false)
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<ProtocolError>(),
        Some(&ProtocolError::RecoveryRequired)
    );
    let args = [
        "workers",
        "handback",
        "--milestone",
        "sample",
        "--worker-id",
        "worker-a",
        "--reason",
        "recover after crash",
        "--continuation",
        "Continue checks",
        "--force",
        "--json",
    ];
    assert_eq!(fixture.json(&args)?["status"], "planned");
    assert_eq!(&fs::read(&path)?[complete.len()..], b"{");
    let receipt = fixture.json(&[&args[..], &["--apply"]].concat())?;
    let repaired = fs::read(&path)?;
    let recovery: AuditReceipt = serde_json::from_slice(&repaired[complete.len()..])?;
    assert!(repaired.starts_with(&complete));
    assert_eq!(receipt["event"], "worker.takeover.recovery");
    assert_eq!(recovery.event, Action::Recovery);
    assert_eq!(recovery.continuation.as_deref(), Some("Continue checks"));
    assert_eq!(gate.mode("worker-a")?, SessionMode::Watch);
    gate.start("worker-b", "local", Tmux, "verify new takeover")?;
    Ok(())
}

#[test]
fn detects_local_herdr_and_inherits_fleet_binary() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.executable("herdr", "#!/bin/sh\nexit 0\n")?;
    let config = fixture.config(FLEET)?;
    let backends = fixture.json(&["workers", "backends", "--config", config, "--json"])?;
    assert_eq!(backends[0]["resolved"]["kind"], "herdr");

    fixture.executable("fixture-herdr", "#!/bin/sh\nexit 0\n")?;
    // Restrict detection to the fixture and the shell used to launch it.
    std::os::unix::fs::symlink("/bin/sh", fixture.0.join("sh"))?;
    fs::remove_file(fixture.0.join("herdr"))?;
    let config = fixture.config(&format!(
        "{FLEET}    session_backend: {{default: herdr}}\nsession_backend: {{herdr_bin: fixture-herdr, idle_detach_secs: 120}}\n"
    ))?;
    let output = fixture
        .command(&["workers", "backends", "--config", config, "--json"])
        .env("PATH", &fixture.0)
        .output()?;
    ensure!(output.status.success(), "backend probe failed");
    let backends: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(backends[0]["detected"]["herdr"], true);
    assert_eq!(backends[0]["resolved"]["kind"], "herdr");
    assert_eq!(backends[0]["idle_detach_secs"], 120);

    let config = fixture.config(&format!(
        "{FLEET}    session_backend: {{default: herdr, herdr_bin: null}}\nsession_backend: {{herdr_bin: fixture-herdr}}\n"
    ))?;
    let backends = fixture.json(&["workers", "backends", "--config", config, "--json"])?;
    assert_eq!(backends[0]["detected"]["herdr"], false);
    Ok(())
}

#[test]
fn backend_report_classifies_an_unreachable_ssh_host() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.executable("ssh", "#!/bin/sh\nexit 255\n")?;
    let config = fixture.config(
        &FLEET
            .replace("rung: 1", "rung: 2")
            .replace("profile: laptop", "profile: station")
            .replace("{kind: local}", "{kind: ssh, identity: example.test}"),
    )?;
    let backends = fixture.json(&["workers", "backends", "--config", config, "--json"])?;
    assert_eq!(backends[0]["error_class"], "host_unreachable");
    assert!(backends[0]["detected"].is_null());
    Ok(())
}

#[test]
fn takeover_starts_while_a_coder_command_is_still_running() -> Result<()> {
    let fixture = Fixture::new()?;
    for provider in ["claude", "codex"] {
        fs::create_dir(fixture.0.join(format!(".{provider}-test")))?;
    }
    // Use min_free_disk_gb: 2 (> red_free_disk_gb: 1) so real host probes on <20 GiB disks
    // stay Green after Spec 15 blocks Yellow hosts from background loop starts.
    let config = fixture.config(&format!(
        "{FLEET}    resources: {{min_free_disk_gb: 2, red_free_disk_gb: 1, max_swap_mb: 65535, max_ram_used_percent: 90, red_ram_used_percent: 99, max_concurrent_workers: 64}}\nagent_profiles:\n  - {{id: claude-test, harness: claude, label: Claude, config_dir: '~/.claude-test'}}\n  - {{id: codex-test, harness: codex, label: Codex, config_dir: '~/.codex-test'}}\n"
    ))?;
    fixture.executable("quota-axi", r#"#!/bin/sh
printf '{"providers":[{"provider":"%s","state":{"status":"fresh"},"windows":[{"percentRemaining":80}]}]}
' "$2"
"#)?;
    let repo = fixture.0.join("repo");
    fs::create_dir(&repo)?;
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "--allow-empty",
            "-qm",
            "Initial",
        ],
    ] {
        ensure!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()?
                .success(),
            "git setup failed"
        );
    }
    fixture.cli(&[
        "loop",
        "init",
        "sample",
        "--repo",
        "repo",
        "--charter",
        "Build an increment",
        "--quota-floor",
        "10",
    ])?;

    // The coder announces readiness, then waits for the test to finish start().
    // The receive deadlines bound both processes if the lock regresses.
    let socket = fixture.0.join("ready.sock");
    let ready = UnixDatagram::bind(&socket)?;
    ready.set_read_timeout(Some(Duration::from_secs(15)))?;
    fixture.executable(
        "coder",
        r#"#!/usr/bin/env python3
import os
import socket

address = os.path.join(os.environ["HOME"], "ready.sock")
with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as client:
    client.settimeout(15)
    client.bind(address + ".coder")
    client.connect(address)
    client.send(b"ready")
    client.recv(8)
"#,
    )?;
    let child = fixture
        .command(&[
            "loop",
            "run",
            "--config",
            config,
            "--milestone",
            "sample",
            "--coder-cmd",
            "coder",
            "--reviewer-cmd",
            "false",
            "--apply",
            "--json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let result = ready.recv_from(&mut [0; 8]);
    let start = match result {
        Ok((size, sender)) => {
            assert_eq!(size, 5);
            let gate = TakeoverGate::at_home(&fixture.0, "sample")?;
            let result = gate.start("worker-a", "local", Herdr, "pause live coder");
            ready.send_to(
                b"done",
                sender.as_pathname().context("missing coder address")?,
            )?;
            result
        }
        Err(error) => Err(error.into()),
    };
    let output = child.wait_with_output()?;
    let started = start.context(format!(
        "coder handshake failed: {}",
        String::from_utf8_lossy(&output.stderr)
    ))?;
    assert_eq!(started.event, Action::Start);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["status"], "paused_for_takeover");
    let status = fixture.json(&["loop", "status", "sample", "--json"])?;
    assert_eq!(status["state"]["phase"]["kind"], "building");
    Ok(())
}

#[test]
fn rex_uses_owned_unix_socket_only_when_no_url_is_configured() -> Result<()> {
    use std::os::unix::net::UnixListener;
    let fixture = Fixture::new()?;
    fs::create_dir(fixture.0.join("rex"))?;
    let socket = fixture.0.join("rex/control.sock");
    let config = fixture.config(&format!("{FLEET}session_backend: {{default: rex}}\n"))?;
    let detect = || -> Result<Value> {
        let output = fixture
            .command(&["workers", "backends", "--config", config, "--json"])
            .env_remove("REX_SERVER")
            .env("XDG_RUNTIME_DIR", &fixture.0)
            .output()?;
        ensure!(
            output.status.success(),
            "backend detection failed: {output:?}"
        );
        Ok(serde_json::from_slice::<Value>(&output.stdout)?[0].clone())
    };
    fs::write(&socket, "ordinary file")?;
    assert_eq!(detect()?["detected"]["rex"], false);
    fs::remove_file(&socket)?;
    let listener = UnixListener::bind(&socket)?;
    assert_eq!(detect()?["resolved"]["kind"], "rex");
    fixture.executable("tmux", "#!/bin/sh\nexit 0\n")?;
    fixture.config(&format!(
        "{FLEET}session_backend: {{default: auto, herdr_bin: null}}\n"
    ))?;
    assert_eq!(detect()?["resolved"]["kind"], "rex");
    drop(listener);
    let stale = detect()?;
    assert_eq!(stale["detected"]["rex"], false);
    assert_eq!(stale["resolved"]["kind"], "tmux");
    fs::remove_file(&socket)?;
    let _listener = UnixListener::bind(&socket)?;

    // An explicit endpoint must complete the existing control protocol upgrade.
    fixture.config(&format!(
        "{FLEET}session_backend: {{default: rex, rex_url: 'ws://127.0.0.1:9876'}}\n"
    ))?;
    fixture.executable("curl", "#!/bin/sh\necho 200\n")?;
    assert_eq!(detect()?["detected"]["rex"], false);
    fixture.executable("curl", r#"#!/bin/sh
case "$*" in
    *"--max-time 2"*"Upgrade: websocket"*"Sec-WebSocket-Protocol: rex.control.v1"*"http://127.0.0.1:9876/api/control") echo 101 ;;
    *) exit 1 ;;
esac
"#)?;
    assert_eq!(detect()?["resolved"]["kind"], "rex");
    Ok(())
}
