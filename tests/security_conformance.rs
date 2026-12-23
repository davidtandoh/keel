use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

include!("support/fixture_disk.rs");

static NEXT: AtomicUsize = AtomicUsize::new(0);
const LOCAL: &str =
    "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "keel-security-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root.canonicalize().unwrap());
        fs::create_dir(fixture.0.join("bin")).unwrap();
        fs::create_dir(fixture.0.join("home")).unwrap();
        fixture
    }

    fn write(&self, path: &str, contents: impl AsRef<[u8]>) {
        fs::write(self.0.join(path), contents).unwrap();
    }

    fn mock(&self, name: &str, script: &str) {
        let path = format!("bin/{name}");
        self.write(&path, format!("#!/bin/sh\nset -eu\n{script}\n"));
        fs::set_permissions(self.0.join(path), fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .args(args)
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env("KEEL_SSH_LOG", self.0.join("ssh.log"))
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    self.0.join("bin").display()
                ),
            )
            .current_dir(&self.0);
        command
    }

    fn run(&self, args: &[&str]) -> (Output, Value) {
        let output = self.command(args).output().unwrap();
        let value = json(&output);
        (output, value)
    }

    fn reject_manifest(&self, diagnostic: &str) {
        for subcommand in ["status", "inspect", "doctor"] {
            let (output, value) = self.run(&[subcommand, "--config", "fleet.yaml", "--json"]);
            assert_eq!(output.status.code(), Some(1), "{subcommand}: {value}");
            assert!(output.stderr.is_empty());
            let detail = if subcommand == "doctor" {
                let config = &value["checks"][0];
                assert_eq!(config["id"], "fleet_config");
                assert_eq!(config["outcome"], "fail");
                &config["detail"]
            } else {
                &value["error"]
            };
            assert!(detail.as_str().unwrap().contains(diagnostic), "{value}");
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

fn ssh_manifest(identity: &str) -> String {
    let identity = serde_json::to_string(identity).unwrap();
    format!(
        "schema_version: '2'\nrung: 3\nhosts:\n  worker:\n    profile: linux-worker\n    connection: {{kind: ssh, identity: {identity}}}\n"
    )
}

#[test]
fn rejects_invalid_ssh_identity_bytes_before_ssh_transport() {
    let fixture = Fixture::new();
    // A local version query is independent of any manifest identity. Record
    // every other invocation so the test still catches any attempted transport.
    fixture.mock(
        "ssh",
        r#"
if [ "$#" -eq 1 ] && [ "$1" = -V ]; then
  printf 'OpenSSH_9.9p2\n' >&2
  exit 0
fi
printf '%s\0' "$@" >> "$KEEL_SSH_LOG"
exit 1
"#,
    );
    for identity in [
        "-invalid",
        "--",
        "host;",
        "host|",
        "host&",
        "host`",
        "host$",
        "host(",
        "host)",
        "host'",
        "host\"",
        "host\\",
        "host name",
        "host\nname",
        "host\tname",
        "host\0name",
        "host\u{7f}",
        "user@-host",
        "host@host@host",
    ] {
        fixture.write("fleet.yaml", ssh_manifest(identity));
        for command in ["status", "inspect", "doctor"] {
            let (output, value) = fixture.run(&[command, "--config", "fleet.yaml", "--json"]);
            assert_eq!(
                output.status.code(),
                Some(1),
                "{command} accepted {identity:?}"
            );
            if command == "doctor" {
                assert_eq!(value["checks"][0]["id"], "fleet_config");
                assert_eq!(value["checks"][0]["outcome"], "fail");
            } else {
                assert!(value["error"].is_string());
            }
        }
        assert!(
            !fixture.0.join("ssh.log").exists(),
            "{identity:?} reached SSH"
        );
    }
    fixture.write("fleet.yaml", ssh_manifest("operator@worker.example"));
    let (_, value) = fixture.run(&["status", "--config", "fleet.yaml", "--json"]);
    assert_eq!(value["hosts"][1]["connection"], "ssh");
    let log = fs::read(fixture.0.join("ssh.log")).unwrap();
    let args: Vec<_> = log.split(|byte| *byte == 0).collect();
    assert_eq!(args[args.len() - 4], b"--");
    assert_eq!(args[args.len() - 3], b"operator@worker.example");
    assert!(args[args.len() - 2].starts_with(b"LC_ALL=C 'sh' '-c' '"));
}

#[test]
fn manifest_rejects_invalid_ids_paths_and_symlinked_files() {
    let fixture = Fixture::new();
    for (id, diagnostic) in [
        ("../escape", "path traversal"),
        ("a/b", "invalid host ID"),
        (".hidden", "invalid host ID"),
        ("", "invalid host ID"),
    ] {
        fixture.write(
            "fleet.yaml",
            LOCAL.replace("  local:", &format!("  '{id}':")),
        );
        fixture.reject_manifest(diagnostic);
    }
    for path in [r#""/safe/../outside""#, r#""/safe/bad\0path""#] {
        fixture.write(
            "fleet.yaml",
            format!("{LOCAL}knowledge: {{source_path: {path}}}\n"),
        );
        fixture.reject_manifest("path traversal and control characters");
    }

    fixture.write("regular.yaml", LOCAL);
    fs::remove_file(fixture.0.join("fleet.yaml")).unwrap();
    symlink("regular.yaml", fixture.0.join("fleet.yaml")).unwrap();
    fixture.reject_manifest("open fleet config");
    let (_, value) = fixture.run(&["doctor", "--config", "regular.yaml", "--json"]);
    assert_eq!(value["checks"][0]["outcome"], "pass");
}

#[test]
fn doctor_rejects_oversized_deep_and_repetitive_yaml_promptly() {
    let fixture = Fixture::new();
    let cases = [
        (format!("# {}", "a".repeat(1_300_000)), "exceeds 1 MiB"),
        (
            format!("extra: {}0{}", "[".repeat(64), "]".repeat(64)),
            "nesting exceeds",
        ),
        (
            format!("extra: [{}0]", "0, ".repeat(40_000)),
            "too many YAML events",
        ),
        (
            String::from("extra: &repeated [one, two]\nother: *repeated\n"),
            "anchors, aliases and tags",
        ),
    ];
    for (body, diagnostic) in cases {
        fixture.write("fleet.yaml", body);
        let start = Instant::now();
        let (output, value) = fixture.run(&["doctor", "--config", "fleet.yaml", "--json"]);
        assert_eq!(output.status.code(), Some(1));
        let config = &value["checks"][0];
        assert_eq!(config["id"], "fleet_config");
        assert!(
            config["detail"].as_str().unwrap().contains(diagnostic),
            "{value}"
        );
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "{diagnostic}: {:?}",
            start.elapsed()
        );
    }
}

#[test]
fn inspect_bounds_config_and_worktree_input() {
    let fixture = Fixture::new();
    confine_disk_probes(&fixture.0.join("bin"));
    fs::create_dir(fixture.0.join("home/.codex")).unwrap();
    fixture.write("home/.codex/config.toml", vec![b'x'; 1_300_000]);
    fixture.mock(
        "git",
        r#"
case "$1" in
  rev-parse) exit 0 ;;
  --no-optional-locks) head -c 4194305 /dev/zero ;;
esac
"#,
    );
    let (_, value) = fixture.run(&["inspect", "--json"]);
    let errors = value["hosts"][0]["data"]["errors"].as_array().unwrap();
    assert!(
        errors
            .iter()
            .any(|error| error == "Codex config: Codex config exceeds 1 MiB")
    );
    assert!(
        errors
            .iter()
            .any(|error| error == "Git worktrees: probe output exceeds 4 MiB")
    );
}

#[test]
fn inspect_rejects_symlinked_config_and_managed_workspaces() {
    let fixture = Fixture::new();
    confine_disk_probes(&fixture.0.join("bin"));
    for path in ["home/.codex", "outside", "outside/worktrees"] {
        fs::create_dir(fixture.0.join(path)).unwrap();
    }
    fixture.write("outside/config.toml", "[projects.\"/missing/example\"]");
    symlink(
        "../../outside/config.toml",
        fixture.0.join("home/.codex/config.toml"),
    )
    .unwrap();
    symlink("../outside", fixture.0.join("home/.keel")).unwrap();
    // Discovery skips a linked directory that no setting declares.
    symlink("../outside", fixture.0.join("home/.linked-pool")).unwrap();
    let (_, value) = fixture.run(&["inspect", "--json"]);
    let audit = &value["hosts"][0]["data"];
    assert!(
        audit["findings"].as_array().unwrap().iter().all(|finding| {
            // This independent Linux inventory may see a real system installation.
            finding["kind"] == "unreferenced_generation"
        }),
        "{audit}"
    );
    let errors = audit["errors"].as_array().unwrap();
    for diagnostic in [
        "Codex config: symlinked Codex config path",
        "Git worktrees: symlinked managed worktree path",
    ] {
        assert!(errors.iter().any(|error| error == diagnostic), "{audit}");
    }
    fs::remove_file(fixture.0.join("home/.codex/config.toml")).unwrap();
    fs::remove_dir(fixture.0.join("home/.codex")).unwrap();
    symlink("../outside", fixture.0.join("home/.codex")).unwrap();
    let (_, value) = fixture.run(&["inspect", "--json"]);
    assert_eq!(
        value["hosts"][0]["data"]["errors"][1],
        "Codex config: symlinked Codex config path"
    );
}

fn secret_markers() -> [String; 4] {
    [
        format!("{}{}", "ghp", "_synthetic_fixture_only"),
        format!("{}{}", "sk", "-synthetic_fixture_only"),
        ["-----BEGIN OPENSSH", "PRIVATE KEY-----"].join(" "),
        format!("{}{}", "AK", "IA0000000000000000"),
    ]
}

#[test]
fn unrelated_environment_and_probe_stderr_stay_out_of_json() {
    let fixture = Fixture::new();
    fixture.mock("ssh", r#"printf '%s\n' "$KEEL_TEST_NOISE" >&2; exit 1"#);
    fixture.write("fleet.yaml", ssh_manifest("worker.example"));
    let markers = secret_markers();
    for command in ["doctor", "status"] {
        let output = fixture
            .command(&[command, "--config", "fleet.yaml", "--json"])
            .env("KEEL_TEST_NOISE", markers.join("\n"))
            .output()
            .unwrap();
        assert!(json(&output).is_object());
        assert!(output.stderr.is_empty());
        let body = String::from_utf8(output.stdout).unwrap();
        for marker in &markers {
            assert!(!body.contains(marker));
        }
    }

    let output = fixture
        .command(&["status", "--json"])
        .env("KEEL_TEST_NOISE", markers.join("\n"))
        .output()
        .unwrap();
    let ssh = &json(&output)["hosts"][0]["data"]["tools"]["ssh"];
    assert_eq!(ssh["present"], true);
    assert!(ssh["version"].is_null());
}

#[test]
fn manifest_diagnostics_do_not_echo_unknown_duplicate_or_invalid_input() {
    let fixture = Fixture::new();
    let marker = &secret_markers()[0];
    for body in [
        format!("{LOCAL}{marker}: true\n"),
        format!("{LOCAL}knowledge: {{adapter: '{marker}'}}\n"),
        format!("{LOCAL}knowledge: {{'{marker}': 0, '{marker}': 1}}\n"),
        LOCAL.replace("  local:", &format!("  '{marker}':")),
    ] {
        fixture.write("fleet.yaml", body);
        for command in ["status", "doctor"] {
            let (output, value) = fixture.run(&[command, "--config", "fleet.yaml", "--json"]);
            assert_eq!(output.status.code(), Some(1));
            assert!(!value.to_string().contains(marker));
            assert!(output.stderr.is_empty());
        }
    }
}

#[test]
fn cold_cli_schema_and_governor_complete_within_budget() {
    let fixture = Fixture::new();
    for (args, field) in [
        (&["schema"][..], "$id"),
        (&["governor", "status", "--json"][..], "state"),
    ] {
        let start = Instant::now();
        let (output, value) = fixture.run(args);
        assert!(output.status.success());
        assert!(value[field].is_string(), "{value}");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "{args:?}: {elapsed:?}"
        );
    }
}

#[test]
fn dependency_budget_and_public_source_boundary() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest: toml::Table =
        toml::from_str(&fs::read_to_string(root.join("Cargo.toml")).unwrap()).unwrap();
    let dependencies = manifest["dependencies"].as_table().unwrap();
    assert!(dependencies.len() <= 10);
    for name in ["tokio", "reqwest", "rusqlite", "axum"] {
        assert!(!dependencies.contains_key(name));
    }

    let forbidden = [
        ["../", "estate"].concat(),
        ["g", "hp", "_"].concat(),
        ["-----BEGIN ", "OPENSSH ", "PRIVATE KEY-----"].concat(),
        ["A", "KIA"].concat(),
    ];
    let key_prefix = ["s", "k-"].concat();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.path() == root.join("target") {
                continue;
            }
            let kind = entry.file_type().unwrap();
            assert!(!kind.is_symlink(), "{}", entry.path().display());
            if kind.is_dir() {
                dirs.push(entry.path());
            } else if kind.is_file() {
                let bytes = fs::read(entry.path()).unwrap();
                let path = entry.path();
                let relative = path.strip_prefix(root).unwrap();
                assert!(
                    !bytes
                        .split(|byte| !byte.is_ascii_alphanumeric() && !b"-_".contains(byte))
                        .any(|token| token.len() >= 23 && token.starts_with(key_prefix.as_bytes())),
                    "unexpected credential marker in {}",
                    relative.display()
                );
                for pattern in &forbidden {
                    assert!(
                        !bytes
                            .windows(pattern.len())
                            .any(|word| word == pattern.as_bytes()),
                        "unexpected private content in {}",
                        relative.display()
                    );
                }
            }
        }
    }
}
