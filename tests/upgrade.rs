use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

const SHA: &str = "1234567890abcdef1234567890abcdef12345678";
const OLD_SHA: &str = "abcdef1234567890abcdef1234567890abcdef12";
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let folder = std::env::temp_dir().join(format!(
            "keel-upgrade-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&folder).unwrap();
        let fixture = Self(folder.canonicalize().unwrap());
        fixture.write(
            "fleet.yaml",
            r#"
schema_version: "2"
rung: 3
hosts:
  a-worker:
    profile: linux-worker
    connection: {kind: ssh, identity: worker.example}
    capabilities: [omnigent, firstmate]
  b-worker:
    profile: linux-worker
    connection: {kind: ssh, identity: second.example}
    capabilities: [omnigent, firstmate]
  opt-out:
    profile: laptop
    connection: {kind: ssh, identity: skip.example}
  z-station:
    profile: station
    connection: {kind: ssh, identity: station.example}
    capabilities: [omnigent, firstmate]
topology:
  control_plane: {omnigent_host: z-station, exposure: localhost}
"#,
        );
        fixture.write(
            "ssh",
            r#"#!/bin/sh
set -eu
[ "$1" = '-o' ] && [ "$2" = 'BatchMode=yes' ] &&
  [ "$3" = '-o' ] && [ "$4" = 'ConnectTimeout=5' ] || exit 2
seen_options=
while [ "$1" != '--' ]; do
  if [ "$1" = '-o' ]; then seen_options="$seen_options $2"; shift; fi
  shift
done
case "$seen_options" in *'StrictHostKeyChecking=yes'*'UpdateHostKeys=no'*) ;; *) exit 3 ;; esac
shift
host=$1
export HOME="$PWD/$host"
case "$2" in
  *'uname -s'*)
    printf 'probe %s\n' "$host" >>calls
    os=Linux
    [ "$host" != station.example ] || os=Darwin
    disk=107374182400
    [ "$KEEL_TEST_CASE:$host" != low_disk:second.example ] || disk=1024
    printf 'os\t%s\narch\tx86_64\nhostname\t%s\nfree_disk_bytes\t%s\n' "$os" "$host" "$disk"
    ;;
  *)
    # Run the real remote program with only the worker installation paths mapped
    # into the fixture. The executable, sudo policy and receipts are stubs.
    export KEEL_TEST_HOST="$host"
    command=$(printf '%s' "$2" | sed "s|/usr/local/sbin/fleet-upgrade-omnigent|$HOME/fleet-upgrade-omnigent|g; s|/opt/omnigent/current/commit|$HOME/commit|g")
    exec sh -c "$command"
    ;;
esac
"#,
        );
        fixture.write(
            "agent-kit",
            r#"#!/bin/sh
set -eu
[ "$1" = observe ] && [ "$2" = --state-dir ] && [ "$3" = "$HOME/.agents/state/observation" ] && [ "$4" = serve ]
case "$5:$6" in
  upgrade:--dry-run)
    printf 'preview station\n' >>calls
    printf '{"status":"planned"}\n'
    ;;
  upgrade:--ref)
    printf 'apply station %s\n' "$7" >>calls
    [ "$8" = --json ]
    case "$KEEL_TEST_CASE" in
      apply_failed) printf '{"status":"failed","reason":"candidate_build_failed"}\n'; exit 2 ;;
      queued|queued_rollback)
        job=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
        mkdir -p "$3/serve/upgrade-jobs/$job"
        if [ "$KEEL_TEST_CASE" = queued ]; then
          printf '{"status":"upgraded","commit":"%s","job":"%s"}\n' "$7" "$job"
        else
          printf '{"status":"rolled_back","rollback":"healthy","reason":"health_check_failed","job":"%s"}\n' "$job"
        fi >"$3/serve/upgrade-jobs/$job/result.json"
        printf '{"status":"queued","job":"%s"}\n' "$job"
        ;;
      *) printf '{"status":"upgraded","commit":"%s","health":{"info":"passed"}}\n' "$7" ;;
    esac
    ;;
  cli-link:--check)
    printf '{"status":"current","first":{"commit":"%s"}}\n' "$KEEL_TEST_OLD_SHA"
    ;;
  *) exit 4 ;;
esac
"#,
        );
        fixture.write(
            "sudo",
            r#"#!/bin/sh
set -eu
[ "$1" = -n ]
shift
if [ "$1" = -l ]; then
  shift
  printf 'policy %s\n' "$KEEL_TEST_HOST" >>calls
  [ "$1" = "$HOME/fleet-upgrade-omnigent" ] && [ "$2" = "$KEEL_TEST_SHA" ]
  [ "$KEEL_TEST_CASE:$KEEL_TEST_HOST" != denied:second.example ]
else
  [ "$1" = "$HOME/fleet-upgrade-omnigent" ] && [ "$2" = "$KEEL_TEST_SHA" ]
  printf 'apply %s %s\n' "$KEEL_TEST_HOST" "$2" >>calls
  printf '{"old_sha":"%s","new_sha":"%s","status":"upgraded"}\n' "$KEEL_TEST_OLD_SHA" "$2"
fi
"#,
        );
        for name in ["ssh", "agent-kit", "sudo"] {
            fixture.executable(name);
        }
        for host in ["station.example", "worker.example", "second.example"] {
            fs::create_dir(fixture.0.join(host)).unwrap();
            fixture.write(&format!("{host}/commit"), OLD_SHA);
            let wrapper = format!("{host}/fleet-upgrade-omnigent");
            fixture.write(&wrapper, "#!/bin/sh\nexit 99\n");
            fixture.executable(&wrapper);
        }
        fixture.write("calls", "");
        fixture
    }

    fn write(&self, name: &str, contents: &str) {
        fs::write(self.0.join(name), contents).unwrap();
    }

    fn executable(&self, name: &str) {
        fs::set_permissions(self.0.join(name), fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn run(&self, component: &str, sha: &str, case: &str, apply: bool) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .args([
                "upgrade",
                component,
                "--config",
                "fleet.yaml",
                "--ref",
                sha,
                "--json",
            ])
            .env("KEEL_TEST_CASE", case)
            .env("KEEL_TEST_SHA", SHA)
            .env("KEEL_TEST_OLD_SHA", OLD_SHA)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.0.display()),
            )
            .current_dir(&self.0);
        if apply {
            command.arg("--apply");
        }
        command.output().unwrap()
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.0.join("calls")).unwrap()
    }

    fn git(&self, folder: &str, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.0.join(folder))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn firstmate_repos(&self) -> (String, String) {
        self.write(
            "fleet.yaml",
            r#"
schema_version: "2"
rung: 3
hosts:
  worker:
    profile: linux-worker
    connection: {kind: ssh, identity: worker.example}
    capabilities: [firstmate]
    firstmate_checkout: "~/custom worktree"
  station:
    profile: station
    connection: {kind: ssh, identity: station.example}
    capabilities: [firstmate]
"#,
        );
        fs::create_dir(self.0.join("origin")).unwrap();
        self.git("origin", &["init", "-q", "-b", "main"]);
        let commit = |message| {
            self.git(
                "origin",
                &[
                    "-c",
                    "user.name=Example",
                    "-c",
                    "user.email=example@example.invalid",
                    "commit",
                    "-qm",
                    message,
                    "--allow-empty",
                ],
            )
        };
        commit("seed");
        let before = self.git("origin", &["rev-parse", "HEAD"]);
        self.git("", &["clone", "-q", "origin", STATION_REPO]);
        self.git("", &["clone", "-q", "origin", WORKER_REPO]);
        commit("update");
        let after = self.git("origin", &["rev-parse", "HEAD"]);
        (before, after)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn receipt(output: &Output, success: bool) -> Value {
    assert_eq!(
        output.status.success(),
        success,
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        str::from_utf8(&output.stdout).unwrap(),
        format!("{}\n", serde_json::to_string_pretty(&value).unwrap())
    );
    value
}

#[test]
fn invalid_refs_never_contact_hosts() {
    let fixture = Fixture::new();
    for sha in [
        "main",
        "--apply",
        "$(id)",
        "A000000000000000000000000000000000000000",
        "123",
        " abc",
    ] {
        assert!(!fixture.run("omnigent", sha, "", true).status.success());
    }
    assert!(fixture.calls().is_empty());
}

#[test]
fn dry_run_preflights_in_order_without_applying() {
    let fixture = Fixture::new();
    let report = receipt(&fixture.run("omnigent", SHA, "", false), true);
    assert_eq!(report["mode"], "dry_run");
    assert_eq!(report["hosts"][0]["id"], "z-station");
    assert_eq!(report["hosts"][1]["id"], "a-worker");
    assert_eq!(report["hosts"][2]["id"], "b-worker");
    assert_eq!(report["hosts"][2]["old_sha"], OLD_SHA);
    assert_eq!(report["hosts"][2]["new_sha"], Value::Null);
    assert_eq!(
        fixture.calls(),
        "probe station.example\npreview station\nprobe worker.example\npolicy worker.example\nprobe second.example\npolicy second.example\n"
    );
}

#[test]
fn worker_preflight_failure_prevents_any_apply() {
    for (case, reason) in [
        ("denied", "sudo_wrapper_not_permitted"),
        ("low_disk", "insufficient_disk"),
    ] {
        let fixture = Fixture::new();
        let report = receipt(&fixture.run("omnigent", SHA, case, true), false);
        assert_eq!(report["status"], "preflight_failed");
        assert_eq!(report["hosts"][2]["preflight"], "failed");
        assert!(
            report["hosts"][2]["detail"]
                .as_str()
                .unwrap()
                .contains(reason)
        );
        assert!(!fixture.calls().contains("apply "));
    }
}

#[test]
fn missing_wrapper_does_not_invoke_sudo() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.0.join("worker.example/fleet-upgrade-omnigent")).unwrap();
    let report = receipt(&fixture.run("omnigent", SHA, "", true), false);
    assert_eq!(report["hosts"][1]["detail"], "sudo_wrapper_missing");
    assert!(!fixture.calls().contains("policy worker.example"));
    assert!(fixture.calls().contains("policy second.example"));
    assert!(!fixture.calls().contains("apply "));
}

#[test]
fn station_apply_failure_stops_before_worker_apply() {
    let fixture = Fixture::new();
    let report = receipt(&fixture.run("omnigent", SHA, "apply_failed", true), false);
    assert_eq!(report["status"], "apply_failed");
    assert_eq!(report["hosts"][0]["status"], "failed");
    assert_eq!(report["hosts"][1]["status"], "skipped");
    assert!(!fixture.calls().contains("apply worker.example"));
}

#[test]
fn successful_apply_emits_one_ordered_receipt() {
    let fixture = Fixture::new();
    let report = receipt(&fixture.run("omnigent", SHA, "", true), true);
    assert_eq!(report["component"], "omnigent");
    assert_eq!(report["target_sha"], SHA);
    assert_eq!(report["mode"], "apply");
    assert_eq!(report["status"], "upgraded");
    for host in report["hosts"].as_array().unwrap() {
        assert_eq!(host["new_sha"], SHA);
        assert_eq!(host["status"], "upgraded");
    }
    assert!(fixture.calls().ends_with(&format!(
        "apply station {SHA}\napply worker.example {SHA}\napply second.example {SHA}\n"
    )));
}

#[test]
fn queued_station_result_controls_worker_apply() {
    let fixture = Fixture::new();
    let report = receipt(
        &fixture.run("omnigent", SHA, "queued_rollback", true),
        false,
    );
    assert_eq!(report["status"], "apply_failed");
    assert_eq!(report["hosts"][0]["new_sha"], OLD_SHA);
    assert!(
        report["hosts"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("health_check_failed")
    );
    assert!(!fixture.calls().contains("apply worker.example"));

    let report = receipt(&fixture.run("omnigent", SHA, "queued", true), true);
    assert_eq!(report["hosts"][0]["new_sha"], SHA);
    assert!(fixture.calls().contains("apply worker.example"));
}

const STATION_REPO: &str = "station.example/workspace/firstmate";
const WORKER_REPO: &str = "worker.example/custom worktree";

#[test]
fn firstmate_dirty_worker_blocks_even_the_station_fetch() {
    let fixture = Fixture::new();
    let (old, new) = fixture.firstmate_repos();
    fixture.write(&format!("{WORKER_REPO}/untracked"), "local changes");
    let report = receipt(&fixture.run("firstmate", &new, "", true), false);
    assert_eq!(report["status"], "preflight_failed");
    assert_eq!(report["hosts"][0]["old_sha"], old);
    assert!(
        report["hosts"][1]["detail"]
            .as_str()
            .unwrap()
            .contains("firstmate_dirty_worktree")
    );
    assert_eq!(
        fixture.git(STATION_REPO, &["rev-parse", "origin/main"]),
        old
    );
    assert_eq!(fixture.git(STATION_REPO, &["rev-parse", "HEAD"]), old);
}

#[test]
fn firstmate_applies_only_with_apply_and_refuses_to_move_head_backward() {
    let fixture = Fixture::new();
    let (old, new) = fixture.firstmate_repos();
    let dry = receipt(&fixture.run("firstmate", &new, "", false), true);
    assert_eq!(dry["hosts"][0]["old_sha"], old);
    assert_eq!(
        fixture.git(STATION_REPO, &["rev-parse", "origin/main"]),
        old
    );
    let applied = receipt(&fixture.run("firstmate", &new, "", true), true);
    for (i, repo) in [STATION_REPO, WORKER_REPO].iter().enumerate() {
        assert_eq!(applied["hosts"][i]["new_sha"], new);
        assert_eq!(fixture.git(repo, &["rev-parse", "HEAD"]), new);
    }
    let backwards = receipt(&fixture.run("firstmate", &old, "", true), false);
    assert_eq!(backwards["status"], "apply_failed");
    assert!(
        backwards["hosts"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("firstmate_not_fast_forward")
    );
    assert_eq!(backwards["hosts"][1]["status"], "skipped");
}
