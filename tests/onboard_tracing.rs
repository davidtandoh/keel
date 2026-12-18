use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

static NEXT: AtomicUsize = AtomicUsize::new(0);
const FLEET: &str = "schema_version: '2'\nrung: 3\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n  relay: {profile: linux-worker, connection: {kind: ssh, identity: relay}}\ntopology:\n  tracing: {primary_host: relay, export_from: [local], retention_max_gb: 15}\n";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "keel-onboard-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root.canonicalize().unwrap());
        fs::create_dir(fixture.0.join("bin")).unwrap();
        fs::create_dir(fixture.0.join("home")).unwrap();
        fixture.mock("ssh", "printf called > ssh-called; exit 1");
        fixture.mock("ps", "exit 0");
        fixture.mock("tailscale", "printf '{\"BackendState\":\"NeedsLogin\"}\\n'");
        fixture
    }

    fn mock(&self, name: &str, script: &str) {
        let path = self.0.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn mock_inventory(&self) {
        // The probe also searches system tool directories outside the fixture PATH.
        for name in [
            "claude",
            "codex",
            "omnigent",
            "herdr",
            "treehouse",
            "no-mistakes",
            "gh",
            "agy",
            "kiro-cli",
            "firstmate",
            "fm-spawn.sh",
            "uv",
            "mlflow",
            "rex",
            "agent-kit",
        ] {
            self.mock(name, "printf 'fixture 1.0\\n'");
        }
    }

    fn run(&self, args: &[&str], success: bool) -> Value {
        // Each inventory launches four batches of tools. Keep concurrent onboarding
        // probes from consuming Doctor's deadline on busy test hosts.
        static INVENTORY: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let inventory =
            matches!(args, ["doctor" | "onboard", ..]).then(|| INVENTORY.lock().unwrap());
        let output = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .arg("--json")
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    self.0.join("bin").display()
                ),
            )
            .output()
            .unwrap();
        drop(inventory);
        assert_eq!(
            output.status.success(),
            success,
            "{args:?}: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn tracing_artifacts_use_loopback_and_render_offline_export_policy() {
    let f = Fixture::new();
    for (profile, unit) in [
        ("linux-worker", "keel-tracing-server.service"),
        ("station", "io.keel.tracing-server.plist"),
    ] {
        fs::write(
            f.0.join("fleet.yaml"),
            FLEET.replace("linux-worker", profile),
        )
        .unwrap();
        let state = format!("state-{profile}");
        let args = ["--config", "fleet.yaml", "--state-dir", &state];
        let plan = f.run(&[&["plan"], args.as_slice()].concat(), true);
        assert_eq!(plan, f.run(&[&["apply"], args.as_slice()].concat(), true));
        assert!(!f.0.join(&state).exists());
        f.run(&[&["apply", "--apply"], args.as_slice()].concat(), true);
        let rendered = f.0.join(state).join("rendered");
        let server = fs::read_to_string(rendered.join("relay/tracing-server.env")).unwrap();
        for value in [
            "KEEL_TRACING_ENGINE=mlflow",
            "KEEL_TRACING_PORT=5000",
            "KEEL_TRACING_BIND_MODE=tailnet-only",
            "KEEL_TRACING_RETENTION_MAX_GB=15",
        ] {
            assert!(server.contains(value), "{server}");
        }
        let service = fs::read_to_string(rendered.join("relay").join(unit)).unwrap();
        assert!(service.contains("127.0.0.1"), "{service}");
        assert!(!service.contains("0.0.0.0"), "{service}");
        let exporter = fs::read_to_string(rendered.join("local/tracing-exporter.env")).unwrap();
        for value in [
            "OTEL_EXPORTER_OTLP_ENDPOINT=http://relay:5000",
            "KEEL_OTEL_CONNECT_TIMEOUT_MS=2000",
            "KEEL_OTEL_SPOOL_DIR=${HOME}/.keel/spool/traces",
            "KEEL_OTEL_SPOOL_MAX_MB=50",
            "KEEL_OTEL_ON_UNREACHABLE=spool-then-drop",
        ] {
            assert!(exporter.contains(value), "{exporter}");
        }
    }
    assert!(!f.0.join("ssh-called").exists());
}

#[test]
fn doctor_classifies_managed_listener_addresses() {
    let f = Fixture::new();
    f.mock_inventory();
    // Doctor also reports machine pressure. Keep the listener assertions
    // independent of the test machine's disk and swap usage.
    f.mock("df", "printf '%s\n' header 'fixture 100000000 0 100000000'");
    f.mock("git", "printf '%s\n' 'git version 2.0'");
    let manifest = FLEET.replace(
        "profile: laptop, connection: {kind: local}",
        "profile: laptop, connection: {kind: local}, resources: {max_swap_mb: 1000000}",
    );
    fs::write(f.0.join("fleet.yaml"), manifest).unwrap();
    for (addr, outcome) in [
        ("0.0.0.0", "warn"),
        ("*", "warn"),
        ("127.0.0.1", "pass"),
        ("100.64.0.10", "pass"),
        ("[::]", "warn"),
        ("[::1]", "pass"),
    ] {
        f.mock(
            "ss",
            &format!("printf '%s\\n' 'LISTEN 0 128 {addr}:5000 *:*'"),
        );
        f.mock(
            "lsof",
            &format!("printf '%s\\n' 'tool 1 user 2u IPv4 0 0t0 TCP {addr}:5000 (LISTEN)'"),
        );
        let report = f.run(&["doctor", "--config", "fleet.yaml"], true);
        let check = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "tailnet_listeners")
            .unwrap();
        assert_eq!(check["outcome"], outcome, "{check}");
        if outcome == "warn" {
            assert_eq!(
                check["fix_hint"],
                "Bind strictly to loopback + tailscale serve or Tailscale IP"
            );
        }
    }
}

#[test]
fn onboard_previews_then_writes_manifest_and_preserves_knowledge() {
    let f = Fixture::new();
    f.mock("codex", "printf 'codex-cli 1.0\\n'");
    let args = [
        "onboard",
        "--profile",
        "laptop",
        "--tracing-host",
        "relay",
        "--omnigent-url",
        "https://console.example.org",
        "--output",
        "fleet.yaml",
        "--kb-dir",
        "kb",
    ];
    let plan = f.run(&args, true);
    assert_eq!(plan["applied"], false);
    assert!(plan.to_string().contains("codex mcp add"));
    assert!(!f.0.join("fleet.yaml").exists());
    assert!(!f.0.join("kb").exists());
    f.run(&[args.as_slice(), &["--apply"]].concat(), true);
    let fleet = keel::schema::load(&f.0.join("fleet.yaml")).unwrap();
    assert_eq!(fleet.topology.tracing.unwrap().primary_host, "relay");
    assert_eq!(
        fleet
            .topology
            .control_plane
            .unwrap()
            .omnigent_url
            .as_deref(),
        Some("https://console.example.org")
    );
    for dir in ["decisions", "lessons"] {
        assert!(f.0.join("kb").join(dir).is_dir());
    }
    fs::write(f.0.join("kb/README.md"), "operator notes").unwrap();
    f.run(&[args.as_slice(), &["--apply"]].concat(), true);
    assert_eq!(
        fs::read_to_string(f.0.join("kb/README.md")).unwrap(),
        "operator notes"
    );
}

#[test]
fn host_onboard_moves_tracing_only_on_apply_and_rejects_bad_destinations() {
    let f = Fixture::new();
    let manifest = f.0.join("fleet.yaml");
    fs::write(&manifest, FLEET).unwrap();
    let args = [
        "host",
        "onboard",
        "--config",
        "fleet.yaml",
        "--id",
        "store",
        "--profile",
        "linux-worker",
        "--user",
        "worker",
        "--host",
        "100.64.12.34",
        "--set-tracing-primary",
    ];
    let plan = f.run(&args, true);
    assert!(plan.to_string().contains("tailscale up"));
    assert!(plan.to_string().contains("ForwardAgent no"));
    assert_eq!(fs::read_to_string(&manifest).unwrap(), FLEET);
    for (index, value) in [
        (9, "worker;exit"),
        (11, "host;exit"),
        (11, "8.8.8.8"),
        (11, "bad..domain"),
    ] {
        let mut invalid = args;
        invalid[index] = value;
        f.run(&[invalid.as_slice(), &["--apply"]].concat(), false);
        assert_eq!(fs::read_to_string(&manifest).unwrap(), FLEET);
    }
    f.run(&[args.as_slice(), &["--apply"]].concat(), true);
    assert_eq!(
        fs::read_to_string(f.0.join("fleet.yaml.bak")).unwrap(),
        FLEET
    );
    let tracing = keel::schema::load(&manifest)
        .unwrap()
        .topology
        .tracing
        .unwrap();
    assert_eq!(tracing.primary_host, "store");
    assert_eq!(
        tracing.export_from.into_iter().collect::<Vec<_>>(),
        ["local", "relay"]
    );
    assert!(!f.0.join("ssh-called").exists());
}

#[test]
fn component_install_preview_does_not_invoke_native_package_manager() {
    let f = Fixture::new();
    for name in ["brew", "apt-get", "sudo"] {
        f.mock(name, "printf called > installer-called; exit 1");
    }
    let plan = f.run(&["component", "install", "--tool", "git"], true);
    let plan = plan.to_string();
    assert!(plan.contains("brew") || plan.contains("apt-get"));
    assert!(!plan.contains("curl | sh"));
    assert!(!f.0.join("installer-called").exists());
}

#[test]
fn tracing_validates_enum_and_numeric_bounds_and_supports_otlp() {
    let f = Fixture::new();
    let manifest = f.0.join("fleet.yaml");
    let with_fields = |fields: &str| FLEET.replace("retention_max_gb: 15", fields);
    for fields in [
        "engine: custom",
        "bind_mode: public",
        "bind_mode: '0.0.0.0'",
        "port: 1023",
        "port: 65536",
        "export_timeout_ms: 199",
        "export_timeout_ms: 30001",
        "spool_max_mb: 0",
        "spool_max_mb: 1025",
    ] {
        assert!(
            keel::schema::parse(&with_fields(fields)).is_err(),
            "{fields}"
        );
    }
    for (port, timeout, cap) in [(1024, 200, 1), (65535, 30000, 1024)] {
        let source = with_fields(&format!(
            "engine: otlp, port: {port}, export_timeout_ms: {timeout}, spool_max_mb: {cap}"
        ));
        let fleet = keel::schema::parse(&source).unwrap();
        let tracing = fleet.topology.tracing.unwrap();
        assert_eq!(tracing.port, port);
        fs::write(&manifest, source).unwrap();
        let plan = f.run(&["plan", "--config", "fleet.yaml"], true);
        let actions = plan["actions"].as_array().unwrap();
        let collector = actions
            .iter()
            .find(|a| {
                a["path"]
                    .as_str()
                    .unwrap()
                    .ends_with("tracing-collector.yaml")
            })
            .unwrap();
        assert!(
            collector["content"]
                .as_str()
                .unwrap()
                .contains(&format!("127.0.0.1:{port}"))
        );
        let exporter = actions
            .iter()
            .find(|a| {
                a["path"]
                    .as_str()
                    .unwrap()
                    .ends_with("tracing-exporter.env")
            })
            .unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(!exporter.contains("mlflow-experiment-id"));
        assert!(exporter.contains(&format!("KEEL_OTEL_SPOOL_MAX_MB={cap}")));
        assert!(exporter.contains(&format!("KEEL_OTEL_CONNECT_TIMEOUT_MS={timeout}")));
    }
}

#[test]
fn onboard_backs_up_manifest_and_refuses_symlinked_knowledge_paths() {
    let f = Fixture::new();
    let manifest = f.0.join("fleet.yaml");
    fs::write(&manifest, FLEET).unwrap();
    fs::create_dir(f.0.join("outside")).unwrap();
    std::os::unix::fs::symlink("outside", f.0.join("kb")).unwrap();
    let args = [
        "onboard",
        "--profile",
        "laptop",
        "--output",
        "fleet.yaml",
        "--kb-dir",
        "kb",
        "--apply",
    ];
    f.run(&args, false);
    assert_eq!(fs::read_to_string(&manifest).unwrap(), FLEET);
    assert!(!f.0.join("outside/README.md").exists());
    fs::remove_file(f.0.join("kb")).unwrap();
    f.run(&args, true);
    assert_eq!(
        fs::read_to_string(f.0.join("fleet.yaml.bak")).unwrap(),
        FLEET
    );
    let fleet = keel::schema::load(&manifest).unwrap();
    assert_eq!(fleet.rung, keel::schema::Rung::One);
    assert_eq!(
        fleet.topology.tracing.unwrap().bind_mode,
        keel::schema::TracingBindMode::Loopback
    );
}

#[test]
fn host_onboard_completes_a_declared_day_zero_trace_host() {
    let f = Fixture::new();
    f.run(
        &[
            "onboard",
            "--profile",
            "station",
            "--tracing-host",
            "relay",
            "--output",
            "fleet.yaml",
            "--apply",
        ],
        true,
    );
    f.run(
        &[
            "host",
            "onboard",
            "--id",
            "relay",
            "--config",
            "fleet.yaml",
            "--user",
            "operator",
            "--host",
            "relay.example.ts.net",
            "--profile",
            "linux-worker",
            "--ssh-alias",
            "relay-worker",
            "--apply",
        ],
        true,
    );
    let fleet = keel::schema::load(&f.0.join("fleet.yaml")).unwrap();
    assert_eq!(
        fleet.hosts["relay"].tracing_endpoint.as_deref(),
        Some("http://relay.example.ts.net:5000")
    );
    assert!(
        matches!(&fleet.hosts["relay"].connection, keel::schema::Connection::Ssh { identity } if identity == "relay-worker")
    );
}

#[test]
fn component_release_requires_verified_bytes_before_replacing_binary() {
    let f = Fixture::new();
    let lock = f.0.join("fleet.lock.json");
    let target = f.0.join("bin/sample");
    fs::write(&target, "previous").unwrap();
    let sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let write_pin = |source: &str, hash: &str| {
        fs::write(
            &lock,
            serde_json::json!({
                "schema_version": "1",
                "components": {"sample": {
                    "source": source,
                    "sha256": hash,
                    "binary_name": "sample",
                    "version": "1",
                    "optional": false,
                }},
            })
            .to_string(),
        )
        .unwrap();
    };
    let write_download = |contents| {
        f.mock("curl", &format!(
            "while [ \"$1\" != --output ]; do shift; done\nprintf %s '{contents}' > \"$2\"\nprintf called > curl-called"
        ));
    };
    let args = [
        "component",
        "install",
        "--tool",
        "sample",
        "--lock",
        "fleet.lock.json",
        "--bin-dir",
        "bin",
    ];
    let apply = [args.as_slice(), &["--apply"]].concat();
    write_download("abc");
    write_pin("http://example.org/sample", sha256);
    f.run(&apply, false);
    assert!(!f.0.join("curl-called").exists());
    write_pin("https://example.org/sample", &"0".repeat(64));
    f.run(&apply, false);
    assert!(!f.0.join("curl-called").exists());
    write_pin("https://example.org/sample", sha256);
    assert_eq!(f.run(&args, true)["steps"][0]["sha256"], sha256);
    assert!(!f.0.join("curl-called").exists());
    write_download("wrong");
    f.run(&apply, false);
    assert_eq!(fs::read_to_string(&target).unwrap(), "previous");
    assert!(!f.0.join("bin/sample.bak").exists());
    write_download("abc");
    f.run(&apply, true);
    assert_eq!(fs::read_to_string(&target).unwrap(), "abc");
    assert_eq!(
        fs::read_to_string(f.0.join("bin/sample.bak")).unwrap(),
        "previous"
    );
    assert_ne!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o111,
        0
    );
}

#[test]
fn tracing_enrichment_validates_urls_paths_ports_and_experiment_id() {
    for field in [
        "experiment_id: ''",
        "experiment_id: 'bad space'",
        "experiment_id: '123456789012345678901234567890123'",
        "ingest_url: 'http://ingest.example'",
        "ingest_url: 'https://user@ingest.example'",
        "ingest_url: 'https://ingest.example/path'",
        "ui_url: 'https://ui.example/bad'",
        "redactor_port: 0",
        "redactor_port: 5000",
        "remote_state_dir: 'relative'",
        "remote_state_dir: '/srv/../bad'",
        "remote_state_dir: '/srv/bad path'",
        "remote_state_dir: '/srv/bad\\'",
    ] {
        assert!(
            keel::schema::parse(&FLEET.replace("retention_max_gb: 15", field)).is_err(),
            "{field}"
        );
    }
    let valid = FLEET.replace("retention_max_gb: 15", "experiment_id: exp_2, ingest_url: 'https://ingest.example.ts.net', ui_url: 'https://ui.example.ts.net', redactor_port: 5052, remote_state_dir: '/var/lib/keel-tracing'");
    let tracing = keel::schema::parse(&valid)
        .unwrap()
        .topology
        .tracing
        .unwrap();
    assert_eq!(tracing.experiment_id.as_deref(), Some("exp_2"));
    assert_eq!(tracing.redactor_port, Some(5052));
}

#[test]
fn tracing_render_uses_remote_directory_and_projects_harnesses() {
    let f = Fixture::new();
    let source = FLEET.replace("retention_max_gb: 15", "experiment_id: exp_2, ingest_url: 'https://ingest.example.ts.net', ui_url: 'https://ui.example.ts.net', redactor_port: 5052, remote_state_dir: '/var/lib/keel-tracing'");
    fs::write(f.0.join("fleet.yaml"), source).unwrap();
    let plan = f.run(
        &["plan", "--config", "fleet.yaml", "--state-dir", "state"],
        true,
    );
    let actions = plan["actions"].as_array().unwrap();
    let content = |name: &str| {
        actions
            .iter()
            .find(|a| a["path"].as_str().unwrap().ends_with(name))
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let service = content("keel-tracing-server.service");
    assert!(service.contains("WorkingDirectory=/var/lib/keel-tracing"));
    assert!(!service.contains(&f.0.display().to_string()));
    assert!(service.contains("ui.example.ts.net"));
    assert!(
        content("tracing-exporter.env")
            .contains("OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:5052")
    );
    assert!(content("tracing-exporter.env").contains("x-mlflow-experiment-id=exp_2"));
    let claude: Value = serde_json::from_str(&content("claude-settings-patch.json")).unwrap();
    assert_eq!(claude["env"]["MLFLOW_EXPERIMENT_ID"], "exp_2");
    assert_eq!(
        claude["env"]["MLFLOW_TRACKING_URI"],
        "http://127.0.0.1:5052"
    );
    assert!(
        content("codex-otel-snippet.toml")
            .contains("endpoint = \"http://127.0.0.1:5052/v1/traces\"")
    );
    assert!(
        content("tailscale-serve.sh")
            .contains("--service=svc:mlflow-ingest --https=443 http://127.0.0.1:5052")
    );
    assert!(content("tailnet-acl-snippet.hujson").contains("autoApprovers"));
    assert!(content("io.keel.tracing-redactor.plist").contains("--upstream"));
    assert!(content("keel-tracing-redactor.service").contains("--upstream http://127.0.0.1:5000"));
    assert!(plan["quiet_point"]["active_processes"].is_array());
}

#[test]
fn onboarding_projects_tools_profile_and_export_enrolment() {
    let f = Fixture::new();
    let plan = f.run(
        &[
            "onboard",
            "--tracing-host",
            "relay",
            "--output",
            "fleet.yaml",
        ],
        true,
    );
    assert!(
        plan["steps"][0]
            .to_string()
            .contains("uv tool install mlflow")
    );
    assert!(plan["tools"].get("uv").is_some());
    if plan["tools"]["uv"]["present"] == false {
        // Darwin plans `brew install uv`; Linux plans `python3 -m pip install --user uv`.
        let commands = plan["steps"][0]["commands"].as_array().unwrap();
        assert!(
            commands.iter().any(|command| {
                command["tool"] == "uv"
                    && (command["command"] == "brew install uv"
                        || command["command"] == "python3 -m pip install --user uv")
            }),
            "missing uv must plan a brew or pip install: {commands:?}"
        );
    }
    assert!(
        plan["steps"][4]
            .to_string()
            .contains("--profile 'linux-worker'")
    );
    assert!(!plan["steps"][4].to_string().contains("WORKER_PROFILE"));
    assert!(
        plan["steps"][1]["yaml"]
            .as_str()
            .unwrap()
            .contains("experiment_id: '1'")
            || plan["steps"][1]["yaml"]
                .as_str()
                .unwrap()
                .contains("experiment_id: \"1\"")
    );
    fs::write(f.0.join("fleet.yaml"), FLEET).unwrap();
    let args = [
        "host",
        "onboard",
        "--config",
        "fleet.yaml",
        "--id",
        "newhost",
        "--profile",
        "station",
        "--user",
        "worker",
        "--host",
        "worker.example.ts.net",
        "--export-traces",
    ];
    let preview = f.run(&args, true);
    assert!(
        preview["tracing_next_step"]
            .as_str()
            .unwrap()
            .contains("keel tracing status")
    );
    assert_eq!(fs::read_to_string(f.0.join("fleet.yaml")).unwrap(), FLEET);
    f.run(&[args.as_slice(), &["--apply"]].concat(), true);
    let tracing = keel::schema::load(&f.0.join("fleet.yaml"))
        .unwrap()
        .topology
        .tracing
        .unwrap();
    assert!(tracing.export_from.contains("newhost"));
}

#[test]
fn tracing_status_detects_harness_alignment_and_name_warning() {
    let f = Fixture::new();
    let manifest = FLEET.replace(
        "retention_max_gb: 15",
        "redactor_port: 5052, experiment_id: exp_2",
    );
    fs::write(f.0.join("fleet.yaml"), manifest).unwrap();
    fs::create_dir_all(f.0.join("home/.claude")).unwrap();
    fs::create_dir_all(f.0.join("home/.codex")).unwrap();
    fs::write(
        f.0.join("home/.claude/settings.json"),
        r#"{"env":{"MLFLOW_TRACKING_URI":"http://127.0.0.1:5052","MLFLOW_EXPERIMENT_ID":"exp_2"}}"#,
    )
    .unwrap();
    fs::write(f.0.join("home/.codex/config.toml"), "[otel.trace_exporter.otlp-http]\nendpoint = \"http://127.0.0.1:5052/v1/traces\"\nheaders = { \"x-mlflow-experiment-id\" = \"exp_2\" }\n").unwrap();
    let aligned = f.run(&["tracing", "status", "--config", "fleet.yaml"], true);
    assert_eq!(aligned["harnesses"]["claude"]["aligned"], true);
    assert_eq!(aligned["harnesses"]["codex"]["aligned"], true);
    fs::write(f.0.join("home/.claude/settings.json"), r#"{"env":{"MLFLOW_TRACKING_URI":"http://wrong","MLFLOW_EXPERIMENT_ID":"exp_2","MLFLOW_EXPERIMENT_NAME":"wrong"}}"#).unwrap();
    fs::write(
        f.0.join("home/.codex/config.toml"),
        "[otel.trace_exporter.otlp-http]\nendpoint = \"http://wrong/v1/traces\"\n",
    )
    .unwrap();
    let drift = f.run(&["tracing", "status", "--config", "fleet.yaml"], true);
    assert_eq!(drift["harnesses"]["claude"]["aligned"], false);
    assert_eq!(drift["harnesses"]["codex"]["aligned"], false);
    assert!(
        drift["warnings"]
            .to_string()
            .contains("MLFLOW_EXPERIMENT_NAME")
    );
}

#[test]
fn tracing_status_checks_health_for_protected_ui_root() {
    let f = Fixture::new();
    fs::write(f.0.join("fleet.yaml"), "schema_version: '2'\nrung: 3\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\ntopology:\n  tracing: {primary_host: local, port: 5000, bind_mode: loopback, ui_url: 'https://ui.example.ts.net'}\n").unwrap();
    f.mock("curl", "case \"$*\" in *'/ready'*|*'/health'*) printf '{\"status\":\"ok\",\"delivered_batches\":2}\\n200' ;; *) printf '\\n403' ;; esac");
    let rejected = f.run(&["tracing", "status", "--config", "fleet.yaml"], true);
    assert_eq!(rejected["ui_host_check"]["http_status"], 200);
    assert!(!rejected["warnings"].to_string().contains("Host header"));
    f.mock("curl", "case \"$*\" in *'/ready'*|*'/health'*) printf '{\"status\":\"ok\",\"delivered_batches\":2}\\n200' ;; *) printf '\\n401' ;; esac");
    let allowed = f.run(&["tracing", "status", "--config", "fleet.yaml"], true);
    assert_eq!(allowed["ui_host_check"]["http_status"], 200);
    assert!(!allowed["warnings"].to_string().contains("Host header"));
}

#[test]
fn canary_preview_is_read_only_and_apply_posts_valid_protobuf() {
    let f = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let manifest = format!(
        "schema_version: '2'\nrung: 3\nhosts:\n  local: {{profile: laptop, connection: {{kind: local}}}}\ntopology:\n  tracing: {{primary_host: local, port: {port}, bind_mode: loopback, experiment_id: exp_2}}\n"
    );
    fs::write(f.0.join("fleet.yaml"), manifest).unwrap();
    let preview = f.run(&["tracing", "canary", "--config", "fleet.yaml"], true);
    assert_eq!(preview["applied"], false);
    assert_eq!(
        preview["preview"]["target_url"],
        format!("http://127.0.0.1:{port}/v1/traces")
    );
    let handle = std::thread::spawn(move || {
        let mut saw_canary = false;
        for _ in 0..5 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut bytes = vec![0u8; 8192];
            let mut count = stream.read(&mut bytes).unwrap();
            if bytes[..count].starts_with(b"POST /v1/traces") {
                while !bytes[..count]
                    .windows(b"service.name".len())
                    .any(|window| window == b"service.name")
                    && count < bytes.len()
                {
                    count += stream.read(&mut bytes[count..]).unwrap();
                }
            }
            let request = &bytes[..count];
            if request.starts_with(b"POST /v1/traces") {
                let text = String::from_utf8_lossy(request);
                assert!(text.contains("x-mlflow-experiment-id: exp_2"));
                assert!(
                    request
                        .windows(b"keel.tracing.canary".len())
                        .any(|window| window == b"keel.tracing.canary")
                );
                assert!(
                    request
                        .windows(b"service.name".len())
                        .any(|window| window == b"service.name")
                );
                saw_canary = true;
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 37\r\nConnection: close\r\n\r\n{\"status\":\"ok\",\"delivered_batches\":1}").unwrap();
        }
        saw_canary
    });
    let applied = f.run(
        &["tracing", "canary", "--config", "fleet.yaml", "--apply"],
        true,
    );
    assert_eq!(applied["http_status"], 200);
    assert!(handle.join().unwrap());
}

#[test]
fn omnigent_accepts_only_a_private_configured_https_origin() {
    let input = "schema_version: '2'\nrung: 2\nhosts:\n  local: {profile: station, connection: {kind: local}}\ntopology:\n  control_plane: {omnigent_host: local, exposure: tailscale-serve, omnigent_url: 'ORIGIN'}";
    assert!(keel::schema::parse(&input.replace("ORIGIN", "https://console.example.org")).is_ok());
    for origin in [
        "http://example.org",
        "https://user@example.org",
        "https://example.org/?token=secret",
        "javascript:alert(1)",
    ] {
        assert!(keel::schema::parse(&input.replace("ORIGIN", origin)).is_err());
    }
}
