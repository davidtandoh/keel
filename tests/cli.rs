use std::process::Command;

#[test]
fn schema_command_emits_the_closed_v2_contract() {
    let output = Command::new(env!("CARGO_BIN_EXE_keel"))
        .arg("schema")
        .output()
        .unwrap();
    assert!(output.status.success());
    let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(schema["$id"], "urn:keel:fleet:v2");
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["schema_version"]["const"], "2");
}

mod fixture {
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use serde_json::Value;

    include!("support/fixture_disk.rs");

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let folder = std::env::temp_dir().join(format!(
                "keel-probe-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&folder).unwrap();
            let fixture = Self(folder.canonicalize().unwrap());
            for path in ["bin", "local", "remote", "remote/.codex"] {
                fs::create_dir(fixture.0.join(path)).unwrap();
            }
            fixture
        }

        fn write(&self, name: &str, contents: &str) {
            fs::write(self.0.join(name), contents).unwrap();
        }

        fn probe(&self, args: &[&str]) -> (bool, Value) {
            let output = Command::new(env!("CARGO_BIN_EXE_keel"))
                .args(args)
                // Inherited variables such as Cargo's CARGO_HOME relocate caches to the host.
                .env_clear()
                .env("HOME", self.0.join("local"))
                .env("KEEL_TEST_REMOTE_HOME", self.0.join("remote"))
                .env(
                    "PATH",
                    format!(
                        "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                        self.0.join("bin").display()
                    ),
                )
                .current_dir(&self.0)
                .output()
                .unwrap();
            let value = serde_json::from_slice(&output.stdout)
                .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&output.stderr)));
            (output.status.success(), value)
        }

        fn git(&self, args: &[&OsStr]) {
            let output = Command::new("git")
                .args(args)
                .current_dir(self.0.join("remote"))
                .env("HOME", self.0.join("remote"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn configured_status_and_inspect_reach_ssh_host_without_writes() {
        let fixture = Fixture::new();
        confine_disk_probes(&fixture.0.join("bin"));
        fixture.write(
            "fleet.yaml",
            r#"
schema_version: "2"
rung: 3
hosts:
  workstation:
    profile: laptop
    connection: {kind: local}
  worker:
    profile: linux-worker
    connection: {kind: ssh, identity: worker.example}
"#,
        );
        fixture.write(
            "bin/ssh",
            r#"#!/bin/sh
set -eu
if [ "$1" = '-V' ]; then printf '%s\n' 'OpenSSH fixture'; exit 0; fi
[ "$1" = '-o' ] && [ "$2" = 'BatchMode=yes' ] &&
  [ "$3" = '-o' ] && [ "$4" = 'ConnectTimeout=5' ] || exit 2
seen_options=
while [ "$1" != '--' ]; do
  if [ "$1" = '-o' ]; then seen_options="$seen_options $2"; shift; fi
  shift
done
case "$seen_options" in *'StrictHostKeyChecking=yes'*'UpdateHostKeys=no'*) ;; *) exit 3 ;; esac
shift
[ "$1" = 'worker.example' ] || exit 4
export HOME="$KEEL_TEST_REMOTE_HOME"
cd "$HOME"
exec sh -c "$2"
"#,
        );
        fs::set_permissions(fixture.0.join("bin/ssh"), fs::Permissions::from_mode(0o700)).unwrap();

        let stale = fixture.0.join("remote/.treehouse/stale task");
        let dead = fixture.0.join("remote/.treehouse/dead 'project'");
        let existing = fixture.0.join("remote/.npm");
        fs::create_dir_all(stale.parent().unwrap()).unwrap();
        fs::create_dir(&existing).unwrap();
        fixture.write("remote/.npm/payload", "cache bytes");
        let config = format!(
            "[projects.\"{}\"]\ntrust_level = 'trusted'\n[projects.\"{}\"]\ntrust_level = 'trusted'\n",
            dead.display(),
            existing.display()
        );
        fixture.write("remote/.codex/config.toml", &config);

        let args: Vec<_> = ["init", "-q"].iter().map(OsStr::new).collect();
        fixture.git(&args);
        let args: Vec<_> = [
            "-c",
            "user.name=Example",
            "-c",
            "user.email=example@example.invalid",
            "commit",
            "-qm",
            "seed",
            "--allow-empty",
        ]
        .iter()
        .map(OsStr::new)
        .collect();
        fixture.git(&args);
        fixture.git(&[
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("--detach"),
            stale.as_os_str(),
        ]);
        fs::remove_dir_all(&stale).unwrap();
        let metadata = fixture.0.join("remote/.git/worktrees");
        let before: Vec<_> = fs::read_dir(&metadata)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(before.len(), 1);

        let (success, status) = fixture.probe(&["status", "--config", "fleet.yaml", "--json"]);
        assert!(success, "{status}");
        assert_eq!(status["hosts"][0]["id"], "workstation");
        assert_eq!(status["hosts"][1]["id"], "worker");
        assert_eq!(status["hosts"][1]["connection"], "ssh");
        assert!(
            status["hosts"][1]["data"]["tools"]["git"]["present"]
                .as_bool()
                .unwrap()
        );

        let (success, inspect) = fixture.probe(&["inspect", "--config", "fleet.yaml", "--json"]);
        assert!(success, "{inspect}");
        let audit = &inspect["hosts"][1]["data"];
        let findings = audit["findings"].as_array().unwrap();
        assert!(
            findings
                .iter()
                .any(|finding| finding["kind"] == "prunable_git_worktree"
                    && finding["path"] == stale.to_str().unwrap()),
            "{audit}"
        );
        assert!(
            findings
                .iter()
                .any(|finding| finding["kind"] == "dead_codex_project"
                    && finding["path"] == dead.to_str().unwrap()),
            "{audit}"
        );
        assert!(
            audit["estimated_reclaimable_bytes"].as_u64().unwrap() > 0,
            "{audit}"
        );
        assert_eq!(
            fs::read_to_string(fixture.0.join("remote/.codex/config.toml")).unwrap(),
            config
        );
        assert_eq!(
            fs::read_to_string(existing.join("payload")).unwrap(),
            "cache bytes"
        );
        let after: Vec<_> = fs::read_dir(metadata)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(after, before);
        assert!(!stale.exists());
    }

    #[test]
    fn invalid_config_is_a_structured_failure() {
        let fixture = Fixture::new();
        fixture.write(
            "invalid.yaml",
            "schema_version: '2'\nrung: 1\nhosts: {}\nunknown: true\n",
        );
        let (success, status) = fixture.probe(&["status", "--config", "invalid.yaml", "--json"]);
        assert!(!success);
        assert!(status["error"].as_str().unwrap().contains("unknown"));
        let (success, doctor) = fixture.probe(&["doctor", "--config", "invalid.yaml", "--json"]);
        assert!(!success);
        assert_eq!(doctor["checks"][0]["id"], "fleet_config");
        assert_eq!(doctor["checks"][0]["outcome"], "fail");
        let checks = doctor["checks"].as_array().unwrap();
        for id in ["git", "free_disk", "swap", "governor", "isolation_posture"] {
            assert!(checks.iter().any(|check| check["id"] == id), "{doctor}");
        }
        assert_eq!(doctor["host_checks"].as_array().unwrap().len(), 1);
        assert_eq!(doctor["host_checks"][0]["host"], "local");
    }
}
