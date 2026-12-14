use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const OLD_SHA: &str = "1111111111111111111111111111111111111111";
const TARGET_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const UPSTREAM_URL: &str = "https://example.org/upstream/omnigent.git";
const FORK_URL: &str = "https://example.org/maintainer/omnigent.git";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "keel-spec21-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::create_dir_all(dir.join("home")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let fixture = Self(dir);
        // Keep worker probe deterministic on developer/CI machines with running agents.
        fixture.mock("ps", "exit 0");
        fixture
    }

    fn write(&self, rel: &str, contents: &str) -> PathBuf {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, contents).unwrap();
        path
    }

    fn mock(&self, name: &str, body: &str) -> PathBuf {
        let path = self.write(
            &format!("bin/{name}"),
            &format!("#!/bin/sh\nset -eu\n{body}\n"),
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn mock_in(&self, rel_dir: &str, name: &str, body: &str) -> PathBuf {
        let path = self.write(
            &format!("{rel_dir}/{name}"),
            &format!("#!/bin/sh\nset -eu\n{body}\n"),
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env("KEEL_TEST_HOME", self.0.join("home"))
            .env("KEEL_SPEC21_ROOT", &self.0)
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    self.0.join("bin").display()
                ),
            )
            .output()
            .unwrap()
    }

    fn run_json(&self, args: &[&str]) -> (bool, Value) {
        let output = self.run(args);
        let parsed = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
            panic!(
                "invalid JSON ({err}) stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        (output.status.success(), parsed)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn setup_ssh_dispatch(fixture: &Fixture) {
    fixture.mock(
        "ssh",
        r#"
if [ "$#" -eq 1 ] && [ "$1" = -V ]; then
  printf 'OpenSSH_9.9p2\n' >&2
  exit 0
fi
while [ "$1" != '--' ]; do shift; done
shift
host=$1
export HOME="$KEEL_SPEC21_ROOT/hosts/$host/home"
export PATH="$KEEL_SPEC21_ROOT/hosts/$host/bin:$KEEL_SPEC21_ROOT/bin:/usr/bin:/bin"
mkdir -p "$HOME"
if [ -f "$KEEL_SPEC21_ROOT/hosts/$host/offline" ]; then
  exit 255
fi
case "$2" in
  *'--status'*)
    cat "$KEEL_SPEC21_ROOT/hosts/$host/metrics"
    if [ -x "$KEEL_SPEC21_ROOT/hosts/$host/bin/omnigent" ]; then
      ver=$("$KEEL_SPEC21_ROOT/hosts/$host/bin/omnigent" --version 2>&1 | head -n 1) || ver=
      [ -z "$ver" ] || printf 'omnigent\t%s\n' "$ver"
    fi
    if [ -x "$KEEL_SPEC21_ROOT/hosts/$host/bin/t3" ]; then
      ver=$("$KEEL_SPEC21_ROOT/hosts/$host/bin/t3" --version 2>&1 | head -n 1) || ver=
      [ -z "$ver" ] || printf 't3\t%s\n' "$ver"
    fi
    if [ -x "$KEEL_SPEC21_ROOT/hosts/$host/bin/agent-kit" ]; then
      receipt=$("$KEEL_SPEC21_ROOT/hosts/$host/bin/agent-kit" observe --state-dir "$HOME/.agents/state/observation" serve cli-link --check --json 2>/dev/null) || receipt=
      [ -z "$receipt" ] || printf 'omnigent_commit\t%s\n' "$receipt"
    fi
    for f in commit origin hotfix manifest_parity; do
      if [ -f "$KEEL_SPEC21_ROOT/hosts/$host/opt_omnigent_current/$f" ]; then
        printf 'omnigent_%s\t%s\n' "$f" "$(cat "$KEEL_SPEC21_ROOT/hosts/$host/opt_omnigent_current/$f")"
      fi
    done
    exit 0
    ;;
esac
cmd=$(printf '%s' "$2" | sed "s|/usr/local/sbin/fleet-upgrade-|$KEEL_SPEC21_ROOT/hosts/$host/bin/fleet-upgrade-|g; s|/opt/omnigent/current|$KEEL_SPEC21_ROOT/hosts/$host/opt_omnigent_current|g")
exec sh -c "$cmd"
"#,
    );
}

fn seed_host(
    fixture: &Fixture,
    ssh_identity: &str,
    os_name: &str,
    disk_bytes: u64,
    omnigent_version: &str,
    omnigent_commit: &str,
    omnigent_origin: &str,
) {
    let host_dir = format!("hosts/{ssh_identity}");
    fixture.write(
        &format!("{host_dir}/metrics"),
        &format!(
            "os\t{os_name}\narch\tx86_64\nhostname\t{ssh_identity}\nram_total_bytes\t17179869184\nram_used_bytes\t4294967296\nswap_used_bytes\t0\nfree_disk_bytes\t{disk_bytes}\nactive_workers\t0\n"
        ),
    );
    fixture.mock_in(
        &format!("{host_dir}/bin"),
        "uname",
        &format!("printf '{os_name}\\n'"),
    );
    fixture.mock_in(
        &format!("{host_dir}/bin"),
        "omnigent",
        &format!(
            "if [ \"${{1:-}}\" = --version ]; then\n  printf 'omnigent %s\\n' '{omnigent_version}'\nelse\n  exit 0\nfi"
        ),
    );
    if os_name == "Darwin" {
        fixture.mock_in(
            &format!("{host_dir}/bin"),
            "agent-kit",
            &format!(
                r#"
if [ "${{5:-}}" = cli-link ]; then
  printf '{{"status":"current","first":{{"commit":"{omnigent_commit}","source_url":"{omnigent_origin}"}},"manifest_parity":true}}\n'
elif [ "${{3:-}}" = component ] && [ "${{5:-}}" = setup ]; then
  printf '%s\n' "{ssh_identity}:agent-kit" >> "$KEEL_SPEC21_ROOT/calls.log"
  exit 0
else
  exit 1
fi
"#
            ),
        );
    } else {
        fixture.write(
            &format!("{host_dir}/opt_omnigent_current/commit"),
            omnigent_commit,
        );
        fixture.write(
            &format!("{host_dir}/opt_omnigent_current/origin"),
            omnigent_origin,
        );
        fixture.mock_in(
            &format!("{host_dir}/bin"),
            "fleet-upgrade-omnigent",
            &format!(
                "printf '%s:%s\\n' '{ssh_identity}:wrapper' \"${{1:-}}\" >> \"$KEEL_SPEC21_ROOT/calls.log\"\n"
            ),
        );
    }
    fixture.mock_in(
        &format!("{host_dir}/bin"),
        "mise",
        &format!(
            "printf '%s:%s\\n' '{ssh_identity}:mise' \"${{2:-}}\" >> \"$KEEL_SPEC21_ROOT/calls.log\"\n"
        ),
    );
}

#[test]
fn case1_v1_lockfile_backwards_compatibility_preserved() {
    let fixture = Fixture::new();
    let bin_dir = fixture.0.join("local-bin");
    fs::create_dir(&bin_dir).unwrap();
    fixture.write("local-bin/tool-a", "hello");
    let sha = {
        // SHA-256("hello")
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    };
    let lock = json!({
        "schema_version": "1",
        "components": {
            "tool-a": {
                "version": "1.0.0",
                "sha256": sha,
                "source": "https://example.org/releases/tool-a/1.0.0",
                "binary_name": "tool-a",
                "optional": false
            }
        }
    });
    fixture.write("lock.json", &lock.to_string());

    let (ok, list) = fixture.run_json(&["component", "list", "--lock", "lock.json", "--json"]);
    assert!(ok, "{list}");
    assert_eq!(list["schema_version"], "1");

    let (ok, verify) = fixture.run_json(&[
        "component",
        "verify",
        "--lock",
        "lock.json",
        "--bin-dir",
        bin_dir.to_str().unwrap(),
        "--json",
    ]);
    assert!(ok, "{verify}");
    assert_eq!(verify["components"]["tool-a"]["status"], "ok");

    let (ok, check) =
        fixture.run_json(&["component", "check-pins", "--lock", "lock.json", "--json"]);
    assert!(ok, "{check}");
    assert_eq!(check["status"], "ok");
    assert!(check.get("schema_version").is_none());
}

#[test]
fn case2_example_v2_lockfile_parses_and_validates() {
    let fixture = Fixture::new();
    let example_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/components.lock.example.yaml");
    let (ok, list) = fixture.run_json(&[
        "component",
        "list",
        "--lock",
        example_path.to_str().unwrap(),
        "--json",
    ]);
    assert!(ok, "{list}");
    assert_eq!(list["schema_version"], "2");
    assert_eq!(list["components"].as_object().unwrap().len(), 5);

    let (ok, check) = fixture.run_json(&[
        "component",
        "check-pins",
        "--lock",
        example_path.to_str().unwrap(),
        "--json",
    ]);
    assert!(ok, "{check}");
    assert_eq!(check["schema_version"], "2");
    assert_eq!(check["status"], "ok");
    assert_eq!(check["pins_checked"], 5);
}

#[test]
fn case3_fork_track_without_fork_url_fails_validation_without_upstream_fallback() {
    let fixture = Fixture::new();
    let lock_missing_fork = r#"
schema_version: "2"
components:
  omnigent:
    track: fork
    version: "0.26.0.dev0"
    commit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    upstream: "https://example.org/upstream/omnigent.git"
    binary_name: "omnigent"
    optional: false
    owners:
      laptop: mise
"#;
    fixture.write("lock.yaml", lock_missing_fork);

    // Without fleet config: fails loudly, never falls back to upstream.
    let (ok, out) = fixture.run_json(&["component", "check-pins", "--lock", "lock.yaml", "--json"]);
    assert!(!ok);
    assert!(
        out["error"]
            .as_str()
            .unwrap()
            .contains("never falling back to upstream"),
        "{out}"
    );

    // With fleet.yaml that does NOT override fork: still fails loudly.
    fixture.write(
        "fleet-no-override.yaml",
        "schema_version: '2'\nrung: 1\nhosts:\n  laptop: {profile: laptop, connection: {kind: local}}\n",
    );
    let (ok, out) = fixture.run_json(&[
        "component",
        "check-pins",
        "--lock",
        "lock.yaml",
        "--config",
        "fleet-no-override.yaml",
        "--json",
    ]);
    assert!(!ok);
    assert!(
        out["error"]
            .as_str()
            .unwrap()
            .contains("never falling back to upstream"),
        "{out}"
    );

    // With fleet.yaml providing source_override.omnigent.fork: succeeds validation on any host OS!
    setup_ssh_dispatch(&fixture);
    seed_host(
        &fixture,
        "laptop.example",
        "Darwin",
        100 * 1024 * 1024 * 1024,
        "0.26.0.dev0",
        TARGET_SHA,
        FORK_URL,
    );
    fixture.write(
        "fleet-with-override.yaml",
        &format!(
            "schema_version: '2'\nrung: 2\nhosts:\n  station:\n    profile: station\n    connection: {{kind: ssh, identity: laptop.example}}\nsource_override:\n  omnigent:\n    track: fork\n    fork: '{FORK_URL}'\n"
        ),
    );
    let (ok, out) = fixture.run_json(&[
        "component",
        "check-pins",
        "--lock",
        "lock.yaml",
        "--config",
        "fleet-with-override.yaml",
        "--json",
    ]);
    assert!(ok, "{out}");
    assert_eq!(out["status"], "ok");

    // Invalid source_override (embedded credentials, bad track) and invalid v2 lock (symlink, timeout > 5, shell probe).
    fixture.write(
        "fleet-bad-cred.yaml",
        "schema_version: '2'\nrung: 1\nhosts:\n  laptop: {profile: laptop, connection: {kind: local}}\nsource_override:\n  omnigent:\n    track: fork\n    fork: 'https://user:secret@example.org/repo.git'\n",
    );
    let (ok, _) = fixture.run_json(&[
        "component",
        "check-pins",
        "--lock",
        "lock.yaml",
        "--config",
        "fleet-bad-cred.yaml",
        "--json",
    ]);
    assert!(!ok);

    symlink(
        fixture.0.join("lock.yaml"),
        fixture.0.join("lock-link.yaml"),
    )
    .unwrap();
    let (ok, _) = fixture.run_json(&["component", "list", "--lock", "lock-link.yaml", "--json"]);
    assert!(!ok);

    fixture.write(
        "lock-bad-probe.yaml",
        r#"
schema_version: "2"
components:
  omnigent:
    track: upstream
    version: "0.26.0"
    upstream: "https://example.org/upstream/omnigent.git"
    binary_name: "omnigent"
    probe:
      command: ["sh", "-c", "id"]
      timeout_s: 9
"#,
    );
    let (ok, _) = fixture.run_json(&[
        "component",
        "check-pins",
        "--lock",
        "lock-bad-probe.yaml",
        "--json",
    ]);
    assert!(!ok);
}

#[test]
fn case4_origin_mismatch_and_hotfix_are_classified_cleanly() {
    let fixture = Fixture::new();
    setup_ssh_dispatch(&fixture);
    seed_host(
        &fixture,
        "station.example",
        "Darwin",
        100 * 1024 * 1024 * 1024,
        "0.26.0.dev0",
        TARGET_SHA,
        UPSTREAM_URL,
    );
    fixture.write(
        "fleet.yaml",
        r#"
schema_version: "2"
rung: 2
hosts:
  station:
    profile: station
    connection: {kind: ssh, identity: station.example}
glass: {adapter: omnigent}
"#,
    );
    fixture.write(
        "lock.yaml",
        &format!(
            r#"
schema_version: "2"
components:
  omnigent:
    track: fork
    version: "0.26.0.dev0"
    commit: "{TARGET_SHA}"
    upstream: "{UPSTREAM_URL}"
    fork: "{FORK_URL}"
    binary_name: "omnigent"
    optional: false
    applies_to:
      profiles: ["station", "linux_worker", "laptop"]
      adapter: "glass=omnigent"
    probe:
      command: ["omnigent", "--version"]
      timeout_s: 3
    owners:
      station: agent-kit
      linux_worker: wrapper
      laptop: mise
"#
        ),
    );

    let (ok, report) = fixture.run_json(&[
        "component",
        "check-pins",
        "--lock",
        "lock.yaml",
        "--config",
        "fleet.yaml",
        "--json",
    ]);
    assert!(!ok, "{report}");
    assert_eq!(report["status"], "drifted");
    assert_eq!(report["host_drift"][0]["classification"], "source_drift");
    assert_eq!(report["host_drift"][0]["expected_track"], "fork");
    assert_eq!(report["host_drift"][0]["expected_source_url"], FORK_URL);
    assert_eq!(report["host_drift"][0]["observed_source_url"], UPSTREAM_URL);
    assert!(
        report["host_drift"][0]["remediation_command"]
            .as_str()
            .unwrap()
            .contains("'keel' 'component' 'sync'")
    );
    assert!(
        report["host_drift"][0]["owner_command"]
            .as_str()
            .unwrap()
            .contains("agent-kit")
    );

    // Also verify unmanaged_hotfix classification when manifest_parity is false.
    fixture.mock_in(
        "hosts/station.example/bin",
        "agent-kit",
        &format!(
            "printf '{{\"status\":\"current\",\"first\":{{\"commit\":\"{TARGET_SHA}\",\"source_url\":\"{FORK_URL}\"}},\"manifest_parity\":false}}\\n'"
        ),
    );
    let (ok, hotfix) = fixture.run_json(&[
        "component",
        "check-pins",
        "--lock",
        "lock.yaml",
        "--config",
        "fleet.yaml",
        "--json",
    ]);
    assert!(!ok);
    assert_eq!(
        hotfix["host_drift"][0]["classification"],
        "unmanaged_hotfix"
    );
}

#[test]
fn case5_and_case6_safety_preflight_and_plan_hash_mismatch_block_before_mutation() {
    let fixture = Fixture::new();
    setup_ssh_dispatch(&fixture);
    seed_host(
        &fixture,
        "station.example",
        "Darwin",
        100 * 1024 * 1024 * 1024,
        "0.25.0",
        OLD_SHA,
        UPSTREAM_URL,
    );
    fixture.write(
        "fleet.yaml",
        r#"
schema_version: "2"
rung: 2
hosts:
  station:
    profile: station
    connection: {kind: ssh, identity: station.example}
glass: {adapter: omnigent}
"#,
    );
    fixture.write(
        "lock.yaml",
        &format!(
            r#"
schema_version: "2"
components:
  omnigent:
    track: fork
    version: "0.26.0.dev0"
    commit: "{TARGET_SHA}"
    upstream: "{UPSTREAM_URL}"
    fork: "{FORK_URL}"
    binary_name: "omnigent"
    optional: false
    applies_to:
      profiles: ["station"]
      adapter: "glass=omnigent"
    probe:
      command: ["omnigent", "--version"]
      timeout_s: 3
    owners:
      station: agent-kit
"#
        ),
    );

    let (ok, plan) = fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--lock",
        "lock.yaml",
        "--state-dir",
        "state",
        "--json",
    ]);
    assert!(ok, "{plan}");
    let plan_hash = plan["plan_sha256"].as_str().unwrap().to_owned();

    // Case 6: mismatched plan_sha256 refuses before any mutation.
    let (ok, mismatch) = fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--lock",
        "lock.yaml",
        "--state-dir",
        "state",
        "--execute",
        "--plan-hash",
        "0000000000000000000000000000000000000000000000000000000000000000",
        "--json",
    ]);
    assert!(!ok);
    assert!(
        mismatch["error"]
            .as_str()
            .unwrap()
            .contains("plan_sha256 mismatch"),
        "{mismatch}"
    );
    assert!(!fixture.0.join("calls.log").exists());

    // Case 5a: Active worker blocks --execute before any mutation.
    fixture.mock("ps", "printf '9999999 S 00:05 1.0 4096 codex\\n'");
    let (ok, blocked_worker) = fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--lock",
        "lock.yaml",
        "--state-dir",
        "state",
        "--execute",
        "--plan-hash",
        &plan_hash,
        "--json",
    ]);
    assert!(!ok, "{blocked_worker}");
    assert_eq!(blocked_worker["status"], "preflight_failed");
    assert_eq!(blocked_worker["executed_hosts"], json!([]));
    assert!(!fixture.0.join("calls.log").exists());
    fixture.mock("ps", "exit 0");

    // Case 5b: Red host (critical free disk) blocks --execute before any mutation.
    seed_host(
        &fixture,
        "station.example",
        "Darwin",
        1024 * 1024, // 1 MiB -> Red
        "0.25.0",
        OLD_SHA,
        UPSTREAM_URL,
    );
    let (ok, blocked_red) = fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--lock",
        "lock.yaml",
        "--state-dir",
        "state",
        "--execute",
        "--plan-hash",
        &plan_hash,
        "--json",
    ]);
    assert!(!ok, "{blocked_red}");
    assert_eq!(blocked_red["status"], "preflight_failed");
    assert_eq!(blocked_red["executed_hosts"], json!([]));
    assert!(!fixture.0.join("calls.log").exists());
}

#[test]
fn case7_ordered_fail_closed_delegation_and_adapter_alignment() {
    let fixture = Fixture::new();
    setup_ssh_dispatch(&fixture);

    // Intentionally name hosts so alphabetical order (a-laptop, m-worker, z-station)
    // differs from execution order (Station -> LinuxWorker -> Laptop).
    seed_host(
        &fixture,
        "station.example",
        "Darwin",
        100 * 1024 * 1024 * 1024,
        "0.25.0",
        OLD_SHA,
        UPSTREAM_URL,
    );
    seed_host(
        &fixture,
        "worker.example",
        "Linux",
        100 * 1024 * 1024 * 1024,
        "0.25.0",
        OLD_SHA,
        UPSTREAM_URL,
    );
    seed_host(
        &fixture,
        "laptop.example",
        "Darwin",
        100 * 1024 * 1024 * 1024,
        "0.25.0",
        OLD_SHA,
        UPSTREAM_URL,
    );

    // Make LinuxWorker post-probe fail AFTER wrapper runs!
    fixture.mock_in(
        "hosts/worker.example/bin",
        "fleet-upgrade-omnigent",
        r#"
printf 'worker.example:wrapper:%s\n' "${1:-}" >> "$KEEL_SPEC21_ROOT/calls.log"
: > "$KEEL_SPEC21_ROOT/worker_upgraded"
"#,
    );
    fixture.mock_in(
        "hosts/worker.example/bin",
        "omnigent",
        r#"
if [ "${1:-}" = --version ]; then
  if [ -f "$KEEL_SPEC21_ROOT/worker_upgraded" ]; then
    exit 42
  fi
  printf 'omnigent 0.25.0\n'
fi
"#,
    );

    fixture.write(
        "fleet.yaml",
        r#"
schema_version: "2"
rung: 3
hosts:
  a-laptop:
    profile: laptop
    connection: {kind: ssh, identity: laptop.example}
  m-worker:
    profile: linux-worker
    connection: {kind: ssh, identity: worker.example}
  z-station:
    profile: station
    connection: {kind: ssh, identity: station.example}
glass: {adapter: omnigent}
"#,
    );
    fixture.write(
        "lock.yaml",
        &format!(
            r#"
schema_version: "2"
components:
  omnigent:
    track: fork
    version: "0.26.0.dev0"
    commit: "{TARGET_SHA}"
    upstream: "{UPSTREAM_URL}"
    fork: "{FORK_URL}"
    binary_name: "omnigent"
    optional: false
    applies_to:
      profiles: ["station", "linux_worker", "laptop"]
      adapter: "glass=omnigent"
    probe:
      command: ["omnigent", "--version"]
      timeout_s: 3
    owners:
      station: agent-kit
      linux_worker: wrapper
      laptop: mise
  t3code:
    track: upstream
    version: "0.1.0"
    upstream: "https://example.org/releases/t3code/v0.1.0"
    binary_name: "t3"
    optional: true
    applies_to:
      profiles: ["station", "laptop"]
      adapter: "glass=t3code"
    probe:
      command: ["t3", "--version"]
      timeout_s: 3
    owners:
      darwin: mise
"#
        ),
    );

    let (ok, plan) = fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--lock",
        "lock.yaml",
        "--state-dir",
        "state",
        "--json",
    ]);
    assert!(ok, "{plan}");
    let targets = plan["targets"].as_array().unwrap();
    assert_eq!(targets[0]["host"], "z-station");
    assert_eq!(targets[1]["host"], "m-worker");
    assert_eq!(targets[2]["host"], "a-laptop");

    // Verify --apply only writes receipt without invoking hosts.
    let (ok, recorded) = fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--lock",
        "lock.yaml",
        "--state-dir",
        "state",
        "--apply",
        "--json",
    ]);
    assert!(ok, "{recorded}");
    assert_eq!(recorded["status"], "recorded");
    assert!(!fixture.0.join("calls.log").exists());

    // Now run --execute: Station succeeds, LinuxWorker post-probe fails -> halts BEFORE Laptop!
    let plan_hash = plan["plan_sha256"].as_str().unwrap();
    let (ok, exec_res) = fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--lock",
        "lock.yaml",
        "--state-dir",
        "state",
        "--execute",
        "--plan-hash",
        plan_hash,
        "--json",
    ]);
    assert!(!ok, "{exec_res}");
    assert_eq!(exec_res["status"], "halted");
    assert_eq!(exec_res["executed_hosts"], json!(["z-station"]));
    assert_eq!(exec_res["halted_on"], "m-worker");
    assert_eq!(exec_res["plan_sha256"], plan_hash);
    assert_eq!(exec_res["steps"][0]["status"], "succeeded");
    assert_eq!(exec_res["steps"][1]["status"], "failed");
    assert_eq!(exec_res["steps"][1]["probe_ok"], false);
    assert_eq!(exec_res["steps"][2]["status"], "skipped");
    assert_eq!(exec_res["audit"][0]["old_ref"], OLD_SHA);
    assert_eq!(exec_res["audit"][0]["old_source_url"], UPSTREAM_URL);
    assert_eq!(exec_res["audit"][0]["owner"], "agent-kit");
    assert!(
        exec_res["audit"][0]["rollback_hint"]
            .as_str()
            .unwrap()
            .contains("agent-kit")
    );
    assert_eq!(exec_res["audit"][1]["old_ref"], OLD_SHA);
    assert_eq!(exec_res["audit"][1]["old_source_url"], UPSTREAM_URL);
    assert_eq!(exec_res["audit"][1]["owner"], "wrapper");
    assert!(
        exec_res["audit"][1]["rollback_hint"]
            .as_str()
            .unwrap()
            .contains("fleet-upgrade-omnigent")
    );

    let calls = fs::read_to_string(fixture.0.join("calls.log")).unwrap();
    assert!(calls.contains("station.example:agent-kit"));
    assert!(calls.contains("worker.example:wrapper"));
    assert!(!calls.contains("laptop.example"));
    assert!(fixture.0.join("state/sync-execute-latest.json").is_file());

    // Also test happy-path local loopback http_health execution without host RAM/swap flakiness.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        for _ in 0..2 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 256];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        }
    });
    let local_fixture = Fixture::new();
    local_fixture.write(
        "local-metrics",
        "os\tDarwin\narch\tarm64\nhostname\tlocal-box\nram_total_bytes\t17179869184\nram_used_bytes\t4294967296\nswap_used_bytes\t0\nfree_disk_bytes\t107374182400\nactive_workers\t0\nsidecar\tsidecar 0.9.0\n",
    );
    local_fixture.mock(
        "sh",
        r#"case "${2:-}" in
*--status*) cat "$KEEL_SPEC21_ROOT/local-metrics" ;;
*) exec /bin/sh "$@" ;;
esac"#,
    );
    local_fixture.write(
        "fleet-local.yaml",
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n",
    );
    local_fixture.mock("sidecar", "printf 'sidecar 0.9.0\\n'");
    local_fixture.mock(
        "mise",
        "printf 'local:mise:%s\\n' \"${2:-}\" >> \"$KEEL_SPEC21_ROOT/local.log\"",
    );
    local_fixture.write(
        "lock-http.yaml",
        &format!(
            r#"
schema_version: "2"
components:
  sidecar:
    track: upstream
    version: "1.0.0"
    upstream: "https://example.org/releases/sidecar/v1.0.0"
    binary_name: "sidecar"
    probe:
      command: ["sidecar", "--version"]
      http_health: "http://127.0.0.1:{port}/health"
      timeout_s: 3
    owners:
      laptop: mise
"#
        ),
    );
    let (ok, local_plan) = local_fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet-local.yaml",
        "--lock",
        "lock-http.yaml",
        "--state-dir",
        "state-local",
        "--json",
    ]);
    assert!(ok, "{local_plan}");
    let (ok, local_exec) = local_fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet-local.yaml",
        "--lock",
        "lock-http.yaml",
        "--state-dir",
        "state-local",
        "--execute",
        "--plan-hash",
        local_plan["plan_sha256"].as_str().unwrap(),
        "--json",
    ]);
    assert!(ok, "{local_exec}");
    assert_eq!(local_exec["status"], "executed");
    assert_eq!(local_exec["executed_hosts"], json!(["local"]));
    drop(server);

    // Adapter alignment check: glass.adapter = t3code with missing `t3` binary.
    fixture.write(
        "fleet-t3.yaml",
        r#"
schema_version: "2"
rung: 2
hosts:
  z-station:
    profile: station
    connection: {kind: ssh, identity: station.example}
glass: {adapter: t3code}
"#,
    );
    let (_, adapter_only) =
        fixture.run_json(&["adapter", "check", "--config", "fleet-t3.yaml", "--json"]);
    let glass_slot = adapter_only["adapters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["slot"] == "glass")
        .unwrap();
    assert_eq!(glass_slot["choice"], "t3code");
    assert_eq!(glass_slot["status"], "unavailable");

    let (ok, adapter_with_lock) = fixture.run_json(&[
        "adapter",
        "check",
        "--config",
        "fleet-t3.yaml",
        "--lock",
        "lock.yaml",
        "--json",
    ]);
    assert!(!ok, "{adapter_with_lock}");
    assert_eq!(adapter_with_lock["adapter_alignment"][0]["slot"], "glass");
    assert_eq!(
        adapter_with_lock["adapter_alignment"][0]["choice"],
        "t3code"
    );
    assert_eq!(adapter_with_lock["adapter_alignment"][0]["aligned"], false);

    let (ok, pins_t3) = fixture.run_json(&[
        "component",
        "check-pins",
        "--lock",
        "lock.yaml",
        "--config",
        "fleet-t3.yaml",
        "--json",
    ]);
    assert!(!ok, "{pins_t3}");
    assert_eq!(pins_t3["host_drift"][0]["tool"], "t3code");
    assert_eq!(pins_t3["host_drift"][0]["classification"], "missing");
    assert_eq!(pins_t3["adapter_alignment"][0]["aligned"], false);
}

#[test]
fn case8_unavailable_host_and_worker_lease_block_execute_and_decisions_surfaces_drift() {
    let fixture = Fixture::new();
    setup_ssh_dispatch(&fixture);
    seed_host(
        &fixture,
        "station.example",
        "Darwin",
        100 * 1024 * 1024 * 1024,
        "0.25.0",
        OLD_SHA,
        UPSTREAM_URL,
    );
    seed_host(
        &fixture,
        "worker.example",
        "Linux",
        100 * 1024 * 1024 * 1024,
        "0.25.0",
        OLD_SHA,
        UPSTREAM_URL,
    );
    fixture.write("hosts/worker.example/offline", "1");
    fixture.write(
        "fleet.yaml",
        r#"
schema_version: "2"
rung: 3
hosts:
  station:
    profile: station
    connection: {kind: ssh, identity: station.example}
  worker:
    profile: linux-worker
    connection: {kind: ssh, identity: worker.example}
glass: {adapter: omnigent}
"#,
    );
    fixture.write(
        "components.lock.yaml",
        &format!(
            r#"
schema_version: "2"
components:
  omnigent:
    track: fork
    version: "0.26.0.dev0"
    commit: "{TARGET_SHA}"
    upstream: "{UPSTREAM_URL}"
    fork: "{FORK_URL}"
    binary_name: "omnigent"
    optional: false
    applies_to:
      profiles: ["station", "linux_worker"]
      adapter: "glass=omnigent"
    probe:
      command: ["omnigent", "--version"]
      timeout_s: 3
    owners:
      station: agent-kit
      linux_worker: wrapper
"#
        ),
    );

    let (ok, plan) = fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--lock",
        "components.lock.yaml",
        "--state-dir",
        "state",
        "--json",
    ]);
    assert!(ok, "{plan}");
    assert_eq!(plan["unavailable_hosts"], json!(["worker"]));

    // Unavailable target host must block --execute before touching station.
    let (ok, blocked_unavail) = fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--lock",
        "components.lock.yaml",
        "--state-dir",
        "state",
        "--execute",
        "--plan-hash",
        plan["plan_sha256"].as_str().unwrap(),
        "--json",
    ]);
    assert!(!ok, "{blocked_unavail}");
    assert_eq!(blocked_unavail["status"], "preflight_failed");
    assert!(!fixture.0.join("calls.log").exists());

    // Bring worker online and verify active worker lease blocks --execute.
    fs::remove_file(fixture.0.join("hosts/worker.example/offline")).unwrap();
    let (_, plan_online) = fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--lock",
        "components.lock.yaml",
        "--state-dir",
        "state",
        "--json",
    ]);
    fixture.write(
        "state/worker-leases/leases.json",
        &json!([{
            "task_id": "t-active",
            "worker_id": "w-1",
            "pid": 4242,
            "pgid": 4242,
            "start_time_ticks": 100,
            "host_boot_id": "boot-1",
            "cgroup_unit": null,
            "cgroup_invocation_id": null,
            "scratch_dir": fixture.0.join("state/worker-tmp/t-active"),
            "lease_expires_epoch_s": 9999999999u64,
            "lease_expires_boot_ns": 9999999999u64,
            "state": "active"
        }])
        .to_string(),
    );
    let (ok, blocked_lease) = fixture.run_json(&[
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--lock",
        "components.lock.yaml",
        "--state-dir",
        "state",
        "--execute",
        "--plan-hash",
        plan_online["plan_sha256"].as_str().unwrap(),
        "--json",
    ]);
    assert!(!ok, "{blocked_lease}");
    assert_eq!(blocked_lease["status"], "preflight_failed");
    assert!(!fixture.0.join("calls.log").exists());

    // `keel decisions` surfaces component drift items cleanly.
    let (ok, decisions_report) =
        fixture.run_json(&["decisions", "--config", "fleet.yaml", "--json"]);
    assert!(ok, "{decisions_report}");
    let items = decisions_report["items"].as_array().unwrap();
    let comp_item = items
        .iter()
        .find(|item| item["source"] == "keel_component")
        .expect("expected keel_component item in decisions");
    assert!(comp_item["title"].as_str().unwrap().contains("omnigent"));
}
