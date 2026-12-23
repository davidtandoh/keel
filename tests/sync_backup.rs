use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const CONTROL_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const FLEET: &str = r#"
schema_version: "2"
rung: 3
hosts:
  control: {profile: station, connection: {kind: ssh, identity: control.example}, capabilities: [control-plane, coordinator]}
  worker-a: {profile: linux-worker, connection: {kind: ssh, identity: worker-a.example}, capabilities: [control-plane, coordinator]}
  worker-b: {profile: linux-worker, connection: {kind: ssh, identity: worker-b.example}, capabilities: [control-plane, coordinator]}
  laptop: {profile: laptop, connection: {kind: ssh, identity: laptop.example}}
topology:
  control_plane: {host: control, exposure: localhost}
knowledge: {source_path: knowledge}
"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "keel-sync-backup-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        fs::write(root.join("fleet.yaml"), FLEET).unwrap();
        Self(root)
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut command = Command::new(program.as_ref());
        command
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", format!("{}/bin:/usr/bin:/bin", self.0.display()))
            .env("LC_ALL", "C");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .output()
            .unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self
            .command("git")
            .args(["-C", "knowledge"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    fn knowledge(&self) -> String {
        fs::create_dir(self.0.join("knowledge")).unwrap();
        self.git(&["init", "-b", "main"]);
        self.git(&["config", "user.name", "Fixture"]);
        self.git(&["config", "user.email", "fixture@example.invalid"]);
        self.git(&["commit", "--allow-empty", "-m", "base"]);
        self.git(&["remote", "add", "origin", "https://example.invalid/fixture"]);
        self.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        self.git(&["branch", "--set-upstream-to=origin/main"]);
        self.git(&["commit", "--allow-empty", "-m", "local"]);
        fs::write(self.0.join("knowledge/draft.md"), "local").unwrap();
        self.git(&["rev-parse", "HEAD"])
    }

    fn mock(&self, name: &str, script: &str) {
        let path = self.0.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn read_json(output: &Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn sync_groups_lagging_hosts_and_only_writes_a_local_receipt_on_apply() {
    let fixture = Fixture::new();
    fixture.mock("uname", "printf 'FixtureOS\\n'");
    for tool in [
        "git",
        "claude",
        "codex",
        "tailscale",
        "gh",
        "agy",
        "kiro-cli",
    ] {
        fixture.mock(tool, "exit 0");
    }
    fixture.mock("ssh", &format!(r#"
[ "$1" != -V ] || {{ printf 'OpenSSH_9.9p2\n' >&2; exit 0; }}
for word do
  [ "$word" != -- ] || {{ shift; break; }}
  shift
done
case "$2" in
  *'--version'*) ;;
  *) : > "$HOME/unexpected-mutation"; exit 1;;
esac
case "$1" in
  control.example) os=Darwin; sha={CONTROL_SHA}; version=2.10.0;;
  worker-*.example) os=Linux; sha=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb; version=2.9.0;;
  laptop.example) os=Darwin; sha={CONTROL_SHA}; version=2.9.0;;
  *) exit 1;;
esac
printf 'os\t%s\narch\tx86_64\nhostname\t%s\ngh\tgh version %s\ncodex\tcodex-cli %s\nuv\tuv 0.8.0\nuv_commit\t%s\n' "$os" "$1" "$version" "$version" "$sha"
"#));
    let args = [
        "component",
        "sync",
        "--config",
        "fleet.yaml",
        "--state-dir",
        "state",
        "--json",
    ];
    let output = fixture.run(&args);
    let plan = read_json(&output);
    assert_eq!(fixture.run(&args).stdout, output.stdout);
    assert_eq!(plan["status"], "planned");
    let tools = &plan["tools"];
    assert_eq!(tools["gh"]["target_version"], "2.10.0");
    assert_eq!(
        tools["gh"]["hosts"]["laptop"]["argv"],
        json!(["brew", "upgrade", "gh"])
    );
    for host in ["worker-a", "worker-b"] {
        assert_eq!(
            tools["gh"]["hosts"][host]["argv"],
            json!(["apt-get", "install", "--only-upgrade", "gh"])
        );
        assert_eq!(
            tools["codex"]["hosts"][host]["argv"],
            json!(["npm", "install", "-g", "@openai/codex@2.10.0"])
        );
    }
    // Commit drift needs a declared upgrade owner before Keel suggests a rollout.
    assert_eq!(tools["uv"]["target_version"], Value::Null);
    assert_eq!(tools["uv"]["argv"], Value::Null);
    assert_eq!(tools["uv"]["hosts"]["worker-a"]["action"], "review");
    assert!(!fixture.0.join("state").exists());
    let filtered = read_json(&fixture.run(&[args.as_slice(), &["--tool", "gh"]].concat()));
    assert_eq!(filtered["tools"].as_object().unwrap().len(), 1);
    let applied = fixture.run(&[args.as_slice(), &["--apply"]].concat());
    assert_eq!(read_json(&applied)["status"], "recorded");
    assert_eq!(
        fs::read(fixture.0.join("state/drift-remediation-latest.json")).unwrap(),
        applied.stdout
    );
    assert!(!fixture.0.join("unexpected-mutation").exists());
}

#[test]
fn declared_upgrades_turn_commit_drift_into_a_rollout_command() {
    let fixture = Fixture::new();
    fixture.mock(
        "ssh",
        &format!(
            r#"
for word do
  [ "$word" != -- ] || {{ shift; break; }}
  shift
done
case "$1" in
  control.example) sha={CONTROL_SHA};;
  *) sha=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb;;
esac
printf 'os\tLinux\narch\tx86_64\nhostname\t%s\nuv\tuv 0.8.0\nuv_commit\t%s\n' "$1" "$sha"
"#
        ),
    );
    fs::write(
        fixture.0.join("components.lock.yaml"),
        r#"
schema_version: "2"
components:
  packager:
    version: "0.8.0"
    upstream: https://example.org/upstream/packager.git
    binary_name: uv
    applies_to: {capabilities: [control-plane]}
    upgrade:
      linux: {apply: [packager-admin, install, "{ref}"]}
"#,
    )
    .unwrap();
    let packet = read_json(&fixture.run(&["advise", "--config", "fleet.yaml", "--json"]));
    let rows = packet["drift"]["tools"]["remediation"].as_array().unwrap();
    assert!(
        rows.iter().any(|row| row["argv"]
            == json!([
                "keel",
                "upgrade",
                "packager",
                "--config",
                "fleet.yaml",
                "--ref",
                CONTROL_SHA,
                "--apply"
            ])),
        "{rows:?}"
    );
}

#[test]
fn backup_previews_and_writes_a_valid_sqlite_snapshot_and_git_receipt() {
    let fixture = Fixture::new();
    let sqlite = |path: &Path, sql: &str| {
        fixture
            .command("sqlite3")
            .arg("-batch")
            .arg(path)
            .arg(sql)
            .output()
    };
    match fixture.command("sqlite3").arg("--version").output() {
        Ok(output) => assert!(output.status.success(), "{output:?}"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("sqlite3 unavailable, skipping SQLite integration case");
            return;
        }
        Err(error) => panic!("start sqlite3: {error}"),
    }
    let head = fixture.knowledge();
    let db = fixture.0.join("trace.sqlite");
    let mut writer = fixture
        .command("sqlite3")
        .args(["-batch", "-bail"])
        .arg(&db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = writer.stdin.take().unwrap();
    let mut output = BufReader::new(writer.stdout.take().unwrap());
    writeln!(input, "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE trace(id); INSERT INTO trace VALUES(42);\n.print ready").unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "wal");
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "0");
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "ready");
    assert!(fixture.0.join("trace.sqlite-wal").is_file());
    let args = [
        "backup",
        "--config",
        "fleet.yaml",
        "--dest",
        "back up'files",
        "--mlflow-db",
        "trace.sqlite",
        "--json",
    ];
    let preview = read_json(&fixture.run(&args));
    assert_eq!(preview["status"], "planned");
    assert_eq!(preview["knowledge"]["head"], head);
    assert_eq!(preview["knowledge"]["dirty"], true);
    assert_eq!(preview["knowledge"]["ahead"], 1);
    assert_eq!(preview["knowledge"]["behind"], 0);
    assert_eq!(preview["knowledge"]["unpushed"], true);
    assert_eq!(preview["mlflow"]["source"], json!(db));
    assert!(preview["mlflow"]["argv"].is_array());
    assert!(!fixture.0.join("back up'files").exists());

    let output = fixture.run(&[args.as_slice(), &["--apply"]].concat());
    let receipt = read_json(&output);
    let snapshot = Path::new(receipt["mlflow"]["snapshot"].as_str().unwrap());
    let result = sqlite(snapshot, "PRAGMA quick_check; SELECT id FROM trace;").unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"ok\n42\n");
    let mut sum = if cfg!(target_os = "macos") {
        let mut command = fixture.command("shasum");
        command.args(["-a", "256"]);
        command
    } else {
        fixture.command("sha256sum")
    };
    let sum = sum.arg(snapshot).output().unwrap();
    assert!(sum.status.success(), "{sum:?}");
    let sum = String::from_utf8(sum.stdout).unwrap();
    assert_eq!(
        receipt["mlflow"]["sha256"],
        sum.split_whitespace().next().unwrap()
    );
    assert_eq!(receipt["knowledge"], preview["knowledge"]);
    assert_eq!(
        fs::read(fixture.0.join("back up'files/backup-latest.json")).unwrap(),
        output.stdout
    );
    let second = read_json(&fixture.run(&[args.as_slice(), &["--apply"]].concat()));
    assert_ne!(second["mlflow"]["snapshot"], receipt["mlflow"]["snapshot"]);
    assert!(snapshot.is_file());
    drop(input);
    assert!(writer.wait().unwrap().success());

    fs::write(&db, "corrupt SQLite file").unwrap();
    let latest = fs::read(fixture.0.join("back up'files/backup-latest.json")).unwrap();
    let failed = fixture.run(&[args.as_slice(), &["--apply"]].concat());
    assert!(!failed.status.success());
    assert_eq!(
        fs::read(fixture.0.join("back up'files/backup-latest.json")).unwrap(),
        latest
    );
    assert!(snapshot.is_file());
}

#[test]
fn backup_rejects_linked_inputs_and_outputs() {
    let fixture = Fixture::new();
    fixture.knowledge();
    fs::create_dir(fixture.0.join("real")).unwrap();
    fs::write(fixture.0.join("real/source"), "fixture").unwrap();
    symlink("real/source", fixture.0.join("linked-db")).unwrap();
    symlink("real", fixture.0.join("linked-dest")).unwrap();
    fs::write(fixture.0.join("other-receipt"), "keep").unwrap();
    symlink(
        "../other-receipt",
        fixture.0.join("real/backup-latest.json"),
    )
    .unwrap();
    for args in [
        &["--mlflow-db", "linked-db", "--dest", "unused"][..],
        &["--dest", "linked-dest/child", "--apply"][..],
        &["--dest", "real", "--apply"][..],
    ] {
        let output =
            fixture.run(&[&["backup", "--config", "fleet.yaml", "--json"][..], args].concat());
        assert!(!output.status.success());
        let error: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(error["error"].as_str().unwrap().contains("symlink"));
    }
    assert!(!fixture.0.join("unused").exists());
    assert!(!fixture.0.join("real/child").exists());
    assert_eq!(fs::read(fixture.0.join("other-receipt")).unwrap(), b"keep");
}

#[test]
fn backup_reports_missing_db_and_unknown_upstream() {
    let fixture = Fixture::new();
    fixture.knowledge();
    fixture.git(&["branch", "--unset-upstream"]);
    let receipt = read_json(&fixture.run(&[
        "backup",
        "--config",
        "fleet.yaml",
        "--mlflow-db",
        "missing.sqlite",
        "--apply",
        "--json",
    ]));
    assert_eq!(receipt["mlflow"]["status"], "source_missing");
    assert!(receipt["mlflow"]["sha256"].is_null());
    assert!(receipt["knowledge"]["ahead"].is_null());
    assert!(receipt["knowledge"]["behind"].is_null());
    assert!(receipt["knowledge"]["unpushed"].is_null());
    assert!(!fixture.0.join("missing.sqlite").exists());
    assert!(fixture.0.join(".keel/backups/backup-latest.json").is_file());
}

#[test]
fn state_backup_renders_launchd_and_systemd_with_explicit_apply() {
    let fixture = Fixture::new();
    let config = format!(
        "{FLEET}schedules:\n  - id: nightly\n    host: all\n    kind: state-backup\n    cron: '15 3 * * *'\n    dry_run: false\n    mlflow_db: trace.sqlite\n    backup_dest: snapshots\n"
    );
    let path = fixture.0.join("fleet.yaml");
    fs::write(&path, &config).unwrap();
    keel::schema::load(&path).unwrap();
    let args = ["schedule", "render", "--config", "fleet.yaml", "--json"];
    let rendered = read_json(&fixture.run(&args));
    let files = rendered["files"].as_array().unwrap();
    let content = |suffix: &str| {
        files
            .iter()
            .find(|unit| unit["path"].as_str().unwrap().ends_with(suffix))
            .unwrap()["content"]
            .as_str()
            .unwrap()
    };
    let plist = content("control/io.keel.nightly.plist");
    assert!(plist.contains("<string>backup</string><string>--config</string>"));
    assert!(plist.contains("<string>--apply</string>"));
    assert!(plist.contains("<string>--mlflow-db</string>"));
    let service = content("worker-a/io.keel.nightly.service");
    assert!(service.contains("ExecStart=\"/usr/bin/env\" \"keel\" \"backup\""));
    assert!(service.contains("\"--dest\"") && service.contains("\"--apply\""));
    assert!(content("worker-a/io.keel.nightly.timer").contains("OnCalendar="));
    if cfg!(target_os = "macos") {
        let rendered = fixture.0.join("rendered.plist");
        fs::write(&rendered, plist).unwrap();
        let check = fixture
            .command("/usr/bin/plutil")
            .arg("-lint")
            .arg(rendered)
            .output()
            .unwrap();
        assert!(check.status.success(), "{check:?}");
    }

    fs::write(&path, config.replace("    dry_run: false\n", "")).unwrap();
    let preview = read_json(&fixture.run(&args));
    assert!(
        preview["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|unit| !unit["content"].as_str().unwrap().contains("--apply"))
    );
}
