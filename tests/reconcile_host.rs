use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

const FLEET: &str = r#"schema_version: '2'
rung: 3
hosts:
  relay-a:
    profile: station
    connection: {kind: local}
    capabilities: [trace-store]
    tracing_endpoint: 'http://relay-a.example:4318'
    resources: {max_concurrent_workers: 4, worker_idle_timeout_s: 120, supervisor_idle_timeout_s: 600, min_free_disk_gb: 25}
  relay-b:
    profile: station
    connection: {kind: ssh, identity: relay-b.example}
    tracing_endpoint: 'https://relay-b.example:9443'
    resources: {spotlight_exclude_managed_dirs: false}
  worker:
    profile: linux-worker
    connection: {kind: ssh, identity: probe@worker.example}
    capabilities: [collector]
topology:
  control_plane: {host: relay-a, exposure: localhost}
  tracing:
    primary_host: relay-a
    export_from: [worker]
"#;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn empty() -> Self {
        let path = std::env::temp_dir().join(format!(
            "keel-reconcile-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn new() -> Self {
        let fixture = Self::empty();
        fs::write(fixture.0.join("fleet.yaml"), FLEET).unwrap();
        fixture
    }

    fn run(&self, args: &[&str], success: bool) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .args(["--config", "fleet.yaml", "--json"])
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env(
                "PATH",
                format!("{0}:/usr/bin:/bin:/usr/sbin:/sbin", self.0.display()),
            )
            .output()
            .unwrap();
        assert_eq!(
            output.status.success(),
            success,
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

#[test]
fn plan_and_apply_dry_run_are_identical_and_read_only() {
    let fixture = Fixture::new();
    let plan = fixture.run(&["plan", "--state-dir", "state"], true);
    assert_eq!(plan, fixture.run(&["plan", "--state-dir", "state"], true));
    assert_eq!(
        plan,
        fixture.run(&["apply", "--state-dir", "state", "--dry-run"], true)
    );
    assert!(!fixture.0.join("state").exists());

    let actions = plan["actions"].as_array().unwrap();
    assert!(actions.iter().all(|action| action["operation"] == "create"));
    let paths: Vec<_> = actions
        .iter()
        .map(|a| a["path"].as_str().unwrap())
        .collect();
    for path in [
        "relay-a/tracing-server.env",
        "worker/tracing-exporter.env",
        "relay-a/host-policy.json",
        "relay-b/host-policy.json",
        "worker/host-policy.json",
        "relay-a/.npm/.metadata_never_index",
        "relay-a/.keel/worktrees/.metadata_never_index",
    ] {
        assert!(paths.iter().any(|actual| actual.ends_with(path)), "{path}");
    }
    assert!(
        paths
            .iter()
            .filter(|p| p.ends_with(".metadata_never_index"))
            .all(|p| p.contains("/relay-a/"))
    );
    fixture.run(&["plan"], true);
    assert!(!fixture.0.join(".keel").exists());
}

#[test]
fn apply_receipt_matches_disk_and_a_primary_move_updates_exporters() {
    let fixture = Fixture::new();
    let state = fixture.0.join("state");
    let apply = || fixture.run(&["apply", "--state-dir", "state", "--apply"], true);
    let first = apply();
    let receipt_path = state.join("receipts/apply-latest.json");
    assert_eq!(
        first,
        serde_json::from_slice::<Value>(&fs::read(&receipt_path).unwrap()).unwrap()
    );
    let touched = first["paths_touched"].as_array().unwrap();
    assert_eq!(first["created"], touched.len());
    assert!(
        touched
            .iter()
            .all(|path| PathBuf::from(path.as_str().unwrap()).is_file())
    );
    assert_eq!(first["updated"], 0);
    assert_eq!(first["noop"], 0);
    let exporter = state.join("rendered/worker/tracing-exporter.env");
    assert_eq!(
        fs::read_to_string(&exporter).unwrap().lines().next(),
        Some("OTEL_EXPORTER_OTLP_ENDPOINT=http://relay-a.example:4318")
    );
    assert!(state.join("rendered/relay-a/tracing-server.env").is_file());
    assert_eq!(
        serde_json::from_slice::<Value>(
            &fs::read(state.join("rendered/relay-a/host-policy.json")).unwrap()
        )
        .unwrap(),
        serde_json::json!({
            "max_concurrent_workers": 4, "worker_idle_timeout_s": 120,
            "supervisor_idle_timeout_s": 600, "min_free_disk_gb": 25
        })
    );
    let second = apply();
    assert_eq!(second["created"], 0);
    assert_eq!(second["updated"], 0);
    assert_eq!(second["noop"], first["created"]);
    assert_eq!(second["config_digest"], first["config_digest"]);
    assert_eq!(second["paths_touched"], serde_json::json!([]));

    fs::write(
        fixture.0.join("fleet.yaml"),
        FLEET.replace("primary_host: relay-a", "primary_host: relay-b"),
    )
    .unwrap();
    let plan = fixture.run(&["plan", "--state-dir", "state"], true);
    let updates: Vec<_> = plan["actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|action| action["operation"] == "update")
        .collect();
    assert_eq!(updates.len(), 3);
    let exporter_update = updates
        .iter()
        .find(|update| update["path"] == exporter.to_str().unwrap())
        .unwrap();
    assert_eq!(
        exporter_update["content"].as_str().unwrap().lines().next(),
        Some("OTEL_EXPORTER_OTLP_ENDPOINT=https://relay-b.example:9443")
    );
    assert!(
        fs::read_to_string(&exporter)
            .unwrap()
            .contains("relay-a.example")
    );
    let moved = apply();
    assert_eq!(moved["created"], 4);
    assert_eq!(moved["updated"], 3);
    assert!(
        moved["backups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path == &exporter.with_extension("env.bak").display().to_string())
    );
    assert_ne!(moved["config_digest"], first["config_digest"]);
    assert_eq!(
        fs::read_to_string(&exporter).unwrap(),
        exporter_update["content"].as_str().unwrap()
    );
}

#[test]
fn concurrent_applies_record_each_created_file_once() {
    let fixture = Fixture::new();
    let start = || {
        Command::new(env!("CARGO_BIN_EXE_keel"))
            .args([
                "apply",
                "--apply",
                "--config",
                "fleet.yaml",
                "--state-dir",
                "state",
                "--json",
            ])
            .current_dir(&fixture.0)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let children = [start(), start()];
    let mut receipts = children.map(|child| {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    });
    receipts.sort_by_key(|receipt| receipt["created"].as_u64().unwrap());
    assert_eq!(receipts[0]["created"], 0);
    assert_eq!(receipts[0]["updated"], 0);
    assert_eq!(receipts[1]["updated"], 0);
    assert_eq!(receipts[0]["noop"], receipts[1]["created"]);
    assert!(receipts[1]["created"].as_u64().unwrap() > 0);
    let latest = fs::read(fixture.0.join("state/receipts/apply-latest.json")).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&latest).unwrap(),
        receipts[0]
    );
}

#[test]
fn plan_and_apply_refuse_linked_destinations_and_receipts() {
    let fixture = Fixture::new();
    let outside = fixture.0.join("outside");
    fs::create_dir(&outside).unwrap();
    let state = fixture.0.join("state");
    fs::create_dir_all(state.join("rendered/relay-a")).unwrap();
    symlink(&outside, state.join("rendered/worker")).unwrap();
    for command in ["plan", "apply"] {
        let result = fixture.run(&[command, "--state-dir", "state"], false);
        assert!(result["error"].as_str().unwrap().contains("symlink"));
    }
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
    assert!(
        fs::read_dir(state.join("rendered/relay-a"))
            .unwrap()
            .next()
            .is_none()
    );

    let clean = fixture.0.join("clean");
    fs::create_dir_all(clean.join("receipts")).unwrap();
    symlink(
        outside.join("missing"),
        clean.join("receipts/apply-latest.json"),
    )
    .unwrap();
    assert!(
        fixture.run(&["apply", "--state-dir", "clean", "--apply"], false)["error"]
            .as_str()
            .unwrap()
            .contains("symlink")
    );
    assert!(!clean.join("rendered").exists());

    let leaf = fixture.0.join("leaf");
    fs::create_dir_all(leaf.join("rendered/worker")).unwrap();
    symlink(
        outside.join("missing"),
        leaf.join("rendered/worker/host-policy.json"),
    )
    .unwrap();
    assert!(
        fixture.run(&["plan", "--state-dir", "leaf"], false)["error"]
            .as_str()
            .unwrap()
            .contains("symlink")
    );
}

#[test]
fn host_list_and_probe_use_manifest_roles_and_read_only_ssh() {
    let fixture = Fixture::new();
    let hosts = fixture.run(&["host", "list"], true);
    assert_eq!(hosts["hosts"].as_array().unwrap().len(), 3);
    let primary = &hosts["hosts"][0];
    assert_eq!(primary["id"], "relay-a");
    assert_eq!(primary["profile"], "station");
    assert_eq!(primary["connection"], "local");
    assert_eq!(primary["capabilities"], serde_json::json!(["trace-store"]));
    assert_eq!(
        primary["roles"],
        serde_json::json!(["control_plane", "trace_store"])
    );
    assert_eq!(hosts["hosts"][2]["connection"], "ssh:probe@worker.example");
    assert_eq!(
        hosts["hosts"][2]["roles"],
        serde_json::json!(["trace_exporter"])
    );

    let ssh = fixture.0.join("ssh");
    fs::write(&ssh, r#"#!/bin/sh
set -eu
while [ "$1" != -- ]; do shift; done
shift
case "$1" in
  relay-b.example) exit 255 ;;
  probe@worker.example) ;;
  *) exit 2 ;;
esac
printf 'os\tLinux\narch\tx86_64\nhostname\tworker\nram_total_bytes\t1024\nram_used_bytes\t512\nswap_used_bytes\t0\nfree_disk_bytes\t4096\n'
"#).unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    let reports = fixture.run(&["host", "probe", "--host", "worker"], true);
    let host = &reports["hosts"][0];
    assert_eq!(reports["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(host["id"], "worker");
    assert_eq!(host["reachable"], true);
    assert_eq!(host["data"]["os"], "Linux");
    assert_eq!(host["data"]["arch"], "x86_64");
    assert_eq!(host["data"]["metrics"]["ram_total_bytes"], 1024);
    assert_eq!(host["data"]["metrics"]["swap_used_bytes"], 0);
    assert_eq!(host["data"]["metrics"]["free_disk_bytes"], 4096);
    let reports = fixture.run(&["host", "probe"], false);
    assert_eq!(reports["hosts"].as_array().unwrap().len(), 3);
    assert_eq!(reports["hosts"][1]["reachable"], false);
    assert!(reports["hosts"][1]["error"].is_string());
    assert!(fixture.run(&["host", "probe", "--host", "missing"], false)["error"].is_string());
    assert_eq!(
        fs::read_to_string(fixture.0.join("fleet.yaml")).unwrap(),
        FLEET
    );
}

#[test]
fn host_add_previews_then_writes_a_valid_config_and_exact_backup() {
    let fixture = Fixture::new();
    let args = [
        "host",
        "add",
        "--id",
        "new-worker",
        "--profile",
        "linux-worker",
        "--ssh",
        "probe@new-worker.example",
        "--capability",
        "core",
        "--capability",
        "collector",
    ];
    let preview = fixture.run(&args, true);
    assert_eq!(preview["applied"], false);
    let config = fixture.0.join("fleet.yaml");
    let backup = fixture.0.join("fleet.yaml.bak");
    assert_eq!(fs::read_to_string(&config).unwrap(), FLEET);
    assert!(!backup.exists());
    fs::set_permissions(&config, fs::Permissions::from_mode(0o640)).unwrap();
    let applied = fixture.run(&[args.as_slice(), &["--apply"]].concat(), true);
    assert_eq!(applied["applied"], true);
    assert_eq!(fs::read_to_string(&backup).unwrap(), FLEET);
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        preview["yaml"].as_str().unwrap()
    );
    assert_eq!(
        fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o640
    );
    let listed = fixture.run(&["host", "list"], true);
    assert_eq!(listed["hosts"][0]["id"], "new-worker");
    assert_eq!(
        listed["hosts"][0]["capabilities"],
        serde_json::json!(["core", "collector"])
    );
    let duplicate = fixture.run(&[args.as_slice(), &["--apply"]].concat(), false);
    assert!(
        duplicate["error"]
            .as_str()
            .unwrap()
            .contains("already exists")
    );
    assert_eq!(fs::read_to_string(&backup).unwrap(), FLEET);
}

fn install_interleaved_tailscale(fixture: &Fixture, nested_args: &str) {
    let script = fixture.0.join("tailscale");
    let marker = fixture.0.join("tailscale-fired");
    let keel_bin = env!("CARGO_BIN_EXE_keel");
    let body = format!(
        "#!/bin/sh\nset -eu\nif [ ! -e '{marker}' ]; then\n  : > '{marker}'\n  '{keel_bin}' {nested_args} >/dev/null\nfi\nprintf '{{\"BackendState\":\"Stopped\"}}\\n'\n",
        marker = marker.display(),
        keel_bin = keel_bin,
        nested_args = nested_args,
    );
    fs::write(&script, body).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn host_add_rejects_concurrent_peer_without_overwriting_or_corrupting_backup() {
    let fixture = Fixture::new();
    let config = fixture.0.join("fleet.yaml");
    let backup = fixture.0.join("fleet.yaml.bak");
    install_interleaved_tailscale(
        &fixture,
        "host add --id beta --profile linux-worker --ssh probe@beta.example --config fleet.yaml --apply --json",
    );
    let result = fixture.run(
        &[
            "host",
            "add",
            "alpha",
            "--profile",
            "linux-worker",
            "--ssh",
            "probe@alpha.example",
            "--apply",
        ],
        false,
    );
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("changed since preview"),
        "unexpected error: {result}"
    );
    let saved = fs::read_to_string(&config).unwrap();
    let parsed = keel::schema::parse(&saved).unwrap();
    assert!(parsed.hosts.contains_key("beta"));
    assert!(!parsed.hosts.contains_key("alpha"));
    assert_eq!(fs::read_to_string(&backup).unwrap(), FLEET);
}

#[test]
fn host_add_rejects_concurrent_initial_creation_without_backup() {
    let fixture = Fixture::empty();
    let config = fixture.0.join("fleet.yaml");
    let backup = fixture.0.join("fleet.yaml.bak");
    install_interleaved_tailscale(
        &fixture,
        "host add beta --profile linux-worker --ssh probe@beta.example --config fleet.yaml --apply --json",
    );
    let result = fixture.run(
        &[
            "host",
            "add",
            "alpha",
            "--profile",
            "linux-worker",
            "--ssh",
            "probe@alpha.example",
            "--apply",
        ],
        false,
    );
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("created since preview"),
        "unexpected error: {result}"
    );
    let saved = fs::read_to_string(&config).unwrap();
    let parsed = keel::schema::parse(&saved).unwrap();
    assert!(parsed.hosts.contains_key("local"));
    assert!(parsed.hosts.contains_key("beta"));
    assert!(!parsed.hosts.contains_key("alpha"));
    assert!(!backup.exists());
}

#[test]
fn host_add_rejects_concurrent_same_host_id_conflict() {
    let fixture = Fixture::new();
    let config = fixture.0.join("fleet.yaml");
    let backup = fixture.0.join("fleet.yaml.bak");
    install_interleaved_tailscale(
        &fixture,
        "host add --id peer-one --profile linux-worker --ssh probe@beta.example --config fleet.yaml --apply --json",
    );
    let result = fixture.run(
        &[
            "host",
            "add",
            "peer-one",
            "--profile",
            "linux-worker",
            "--ssh",
            "probe@alpha.example",
            "--apply",
        ],
        false,
    );
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("changed since preview"),
        "unexpected error: {result}"
    );
    let saved = fs::read_to_string(&config).unwrap();
    let parsed = keel::schema::parse(&saved).unwrap();
    assert!(parsed.hosts.contains_key("peer-one"));
    assert!(saved.contains("probe@beta.example"));
    assert!(!saved.contains("probe@alpha.example"));
    assert_eq!(fs::read_to_string(&backup).unwrap(), FLEET);
}

#[test]
fn host_add_rejects_invalid_values_and_a_linked_backup() {
    let fixture = Fixture::new();
    let args = |id, profile, ssh, capability| {
        [
            "host",
            "add",
            "--id",
            id,
            "--profile",
            profile,
            "--ssh",
            ssh,
            "--capability",
            capability,
            "--apply",
        ]
    };
    for invalid in [
        args("../escaped", "linux-worker", "worker.example", "core"),
        args("extra", "linux-worker", "-invalid", "core"),
        args("extra", "other", "worker.example", "core"),
        args("extra", "linux-worker", "worker.example", "unknown"),
    ] {
        assert!(fixture.run(&invalid, false)["error"].is_string());
    }
    let rung_two = "schema_version: '2'\nrung: 2\nhosts: {relay: {profile: station, connection: {kind: local}}}\n";
    let config = fixture.0.join("fleet.yaml");
    fs::write(&config, rung_two).unwrap();
    let invalid = fixture.run(
        &args("extra", "laptop", "worker.example", "collector"),
        false,
    );
    assert!(invalid["error"].as_str().unwrap().contains("higher rung"));
    assert_eq!(fs::read_to_string(&config).unwrap(), rung_two);
    let backup = fixture.0.join("fleet.yaml.bak");
    symlink(fixture.0.join("outside"), backup).unwrap();
    let result = fixture.run(&args("extra", "laptop", "worker.example", "core"), false);
    assert!(result["error"].as_str().unwrap().contains("symlink"));
    assert_eq!(fs::read_to_string(&config).unwrap(), rung_two);
    assert!(!fixture.0.join("outside").exists());
}
