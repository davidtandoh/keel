use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use keel::schema;
use serde_json::{Value, json};

const FLEET: &str = "schema_version: '2'
rung: 1
hosts:
  local: {profile: laptop, connection: {kind: local}}
factories:
";
const FACTORY: &str = "  - id: product\n    label: product\n    repos: [repo]\n";
static NEXT: AtomicU64 = AtomicU64::new(0);

#[test]
fn ai_dlc_schema_accepts_every_mechanism() {
    for mechanism in [
        "keel-native",
        "kunchen-axi",
        "aws-aidlc",
        "anthropic-harness",
        "google-spec",
        "poteto",
        "custom",
    ] {
        let command = if mechanism == "custom" {
            ", plan_cmd: 'make plan'"
        } else {
            ""
        };
        let fleet = schema::parse(&format!(
            "{FLEET}{FACTORY}    ai_dlc: {{mechanism: {mechanism}{command}}}\n"
        ))
        .unwrap();
        let body = format!(
            "id: product\nlabel: product\nrepos: [repo]\nai_dlc: {{mechanism: {mechanism}{command}}}\n"
        );
        let hub = schema::parse_factory(&body, &fleet).unwrap();
        for factory in [&fleet.factories[0], &hub] {
            assert_eq!(
                serde_json::to_value(factory.ai_dlc.as_ref().unwrap().mechanism).unwrap(),
                mechanism
            );
        }
    }
    let command = "é".repeat(512);
    let artifacts: Vec<_> = (0..16).map(|index| format!("docs/{index}.md")).collect();
    let config =
        json!({"mechanism": "custom", "verify_cmd": command, "required_artifacts": artifacts});
    assert!(schema::parse(&format!("{FLEET}{FACTORY}    ai_dlc: {config}\n")).is_ok());
}

#[test]
fn ai_dlc_schema_rejects_unknown_and_invalid_settings() {
    let invalid = [
        json!({"mechanism": "unknown"}),
        json!({"mechanism": "custom"}),
        json!({"mechanism": "custom", "ship_cmd": "make ship"}),
        json!({"mechanism": "keel-native", "extra": true}),
        json!({"mechanism": "custom", "verify_cmd": "  "}),
        json!({"mechanism": "custom", "verify_cmd": "a".repeat(513)}),
        json!({"mechanism": "custom", "verify_cmd": "exit\n0"}),
        json!({"mechanism": "keel-native", "ship_cmd": "exit\u{0}"}),
        json!({"mechanism": "keel-native", "plan_cmd": "exit\u{85}"}),
        json!({"mechanism": "keel-native", "required_artifacts": vec!["doc"; 17]}),
    ];
    for config in invalid {
        assert!(
            schema::parse(&format!("{FLEET}{FACTORY}    ai_dlc: {config}\n")).is_err(),
            "{config}"
        );
    }
    for path in ["../doc", "a/../doc", "/doc", "C:/doc", "\\doc", "a\nb", ""] {
        let config = json!({"mechanism": "keel-native", "required_artifacts": [path]});
        assert!(
            schema::parse(&format!("{FLEET}{FACTORY}    ai_dlc: {config}\n")).is_err(),
            "{config}"
        );
    }
}

struct Fixture(PathBuf);

impl Fixture {
    fn new(factories: &str) -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "keel-aidlc-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root);
        fixture.config(factories);
        fs::create_dir(fixture.0.join("bin")).unwrap();
        let git = Command::new("/bin/sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap();
        assert!(git.status.success());
        let git = String::from_utf8(git.stdout).unwrap();
        symlink(git.trim(), fixture.0.join("bin/git")).unwrap();
        symlink("/bin/sh", fixture.0.join("bin/sh")).unwrap();
        fixture.tool("python3", "#!/bin/sh\nprintf '[]\\n'\n");
        fixture.repo("repo");
        fixture
    }

    fn config(&self, factories: &str) {
        fs::write(self.0.join("fleet.yaml"), format!("{FLEET}{factories}")).unwrap();
    }

    fn repo(&self, name: &str) {
        let output = self
            .command(self.0.join("bin/git"))
            .args(["init", "-q", "-b", "main", name])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    fn tool(&self, name: &str, body: &str) {
        let path = self.0.join("bin").join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(program.as_ref());
        cmd.current_dir(&self.0)
            .env("HOME", &self.0)
            .env("KEEL_TEST_HOME", &self.0)
            .env("PATH", self.0.join("bin"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        cmd
    }

    fn run(&self, args: &[&str], succeeds: bool) -> Value {
        let Output {
            status,
            stdout,
            stderr,
        } = self
            .command(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .args(["--config", "fleet.yaml", "--json"])
            .output()
            .unwrap();
        assert_eq!(
            status.success(),
            succeeds,
            "{args:?}\n{}\n{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        serde_json::from_slice(&stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn factory_reports_delivery_metadata_and_checks_only_the_selected_mechanism() {
    let fixture = Fixture::new(
        "  - id: axi
    label: axi
    repos: [repo]
    ai_dlc: {mechanism: kunchen-axi}
  - id: aws
    label: aws
    repos: [repo]
    ai_dlc: {mechanism: aws-aidlc, require_human_phase_gates: true}
  - id: harness
    label: harness
    repos: [repo, other]
    ai_dlc: {mechanism: anthropic-harness, required_artifacts: [progress]}
",
    );
    fixture.repo("other");
    fs::create_dir(fixture.0.join("repo/progress")).unwrap();
    fs::create_dir(fixture.0.join("other/progress")).unwrap();
    fixture.tool(
        "lavish",
        "#!/bin/sh\nprintf invoked > tool-was-run\nexit 1\n",
    );
    fs::write(fixture.0.join("bin/no-mistakes"), "").unwrap();

    let list = fixture.run(&["factory", "list"], true);
    let axi = &list["factories"][0]["ai_dlc"];
    assert_eq!(axi["mechanism"], "kunchen-axi");
    assert_eq!(axi["expected_tools"], json!(["lavish", "no-mistakes"]));
    assert_eq!(
        fixture.run(&["factory", "status", "axi"], true)["factory"]["ai_dlc"],
        *axi
    );
    let report = fixture.run(&["factory", "doctor", "axi"], false);
    assert_eq!(
        report["ai_dlc_checks"]["tools"],
        json!([{"tool": "lavish", "present": true}, {"tool": "no-mistakes", "present": false}])
    );
    assert!(
        report["remediation"]
            .to_string()
            .contains("command -v no-mistakes")
    );
    let aws = fixture.run(&["factory", "doctor", "aws"], true);
    assert_eq!(aws["factory"]["ai_dlc"]["mechanism"], "aws-aidlc");
    assert_eq!(aws["factory"]["ai_dlc"]["require_human_phase_gates"], true);
    assert_eq!(aws["ai_dlc_checks"]["tools"], json!([]));

    fs::write(fixture.0.join("repo/FEATURES.md"), "Tasks").unwrap();
    symlink("../repo/FEATURES.md", fixture.0.join("other/FEATURES.md")).unwrap();
    let harness = fixture.run(&["factory", "doctor", "harness"], false);
    assert_eq!(
        harness["factory"]["ai_dlc"]["required_artifacts"],
        json!(["FEATURES.md", "progress"])
    );
    assert_eq!(
        harness["ai_dlc_checks"]["artifacts"],
        json!([
            {"repo": "repo", "artifact": "FEATURES.md", "present": true},
            {"repo": "repo", "artifact": "progress", "present": true},
            {"repo": "other", "artifact": "FEATURES.md", "present": false},
            {"repo": "other", "artifact": "progress", "present": true}
        ])
    );
    assert!(harness["remediation"].to_string().contains("FEATURES.md"));
    fs::remove_file(fixture.0.join("other/FEATURES.md")).unwrap();
    fs::write(fixture.0.join("other/FEATURES.md"), "Tasks").unwrap();
    fixture.run(&["factory", "doctor", "harness"], true);
    fixture.tool("no-mistakes", "#!/bin/sh\nexit 1\n");
    fixture.run(&["factory", "doctor", "axi"], true);
    assert!(!fixture.0.join("tool-was-run").exists());
}

#[test]
fn loop_init_uses_gate_precedence_and_dry_run_reports_the_saved_mechanism() {
    let fixture = Fixture::new(
        "  - id: product
    label: product
    repos: [repo]
    gate_command: make legacy
    ai_dlc: {mechanism: custom, verify_cmd: 'make verify'}
  - id: override
    label: override
    repos: [repo]
    gate_command: make legacy
    ai_dlc: {mechanism: custom, verify_cmd: 'make verify'}
  - id: fallback
    label: fallback
    repos: [repo]
    gate_command: make legacy
",
    );
    let list = fixture.run(&["factory", "list"], true);
    assert_eq!(list["factories"][0]["ai_dlc"]["verify_cmd"], "make verify");
    assert_eq!(list["factories"][2]["ai_dlc"]["mechanism"], "keel-native");
    assert_eq!(list["factories"][2]["ai_dlc"]["verify_cmd"], "make legacy");
    for (id, options, expected) in [
        ("product", [].as_slice(), "make verify"),
        (
            "override",
            ["--gate-command", "make explicit"].as_slice(),
            "make explicit",
        ),
        ("fallback", [].as_slice(), "make legacy"),
    ] {
        let mut args = vec![
            "loop",
            "init",
            id,
            "--factory",
            id,
            "--repo",
            "repo",
            "--charter",
            "Verify increments",
        ];
        args.extend_from_slice(options);
        fixture.run(&args, true);
        assert_eq!(
            fs::read_to_string(
                fixture
                    .0
                    .join(format!(".keel/milestones/{id}/gate-command.txt"))
            )
            .unwrap(),
            expected
        );
    }
    fixture.config(&format!("{FACTORY}    ai_dlc: {{mechanism: poteto}}\n"));
    let ledger = fixture.0.join(".keel/milestones/product/events.jsonl");
    let before = fs::read(&ledger).unwrap();
    let run = fixture.run(
        &["loop", "run", "--milestone", "product", "--dry-run"],
        true,
    );
    assert_eq!(run["ai_dlc_mechanism"], "custom");
    assert_eq!(run["status"], "planned");
    assert_eq!(fs::read(ledger).unwrap(), before);

    fixture.run(
        &[
            "loop",
            "init",
            "unscoped",
            "--repo",
            "repo",
            "--charter",
            "Verify",
        ],
        true,
    );
    let unscoped = fixture.run(
        &["loop", "run", "--milestone", "unscoped", "--dry-run"],
        true,
    );
    assert_eq!(unscoped["ai_dlc_mechanism"], "keel-native");
}
