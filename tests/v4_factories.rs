use std::fs;
#[cfg(feature = "ui")]
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(feature = "ui")]
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
#[cfg(feature = "ui")]
use std::process::Stdio;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

const FLEET: &str = "schema_version: '2'
rung: 2
hosts:
  backup: {profile: laptop, connection: {kind: local}, resources: {max_concurrent_workers: 1}}
  preferred: {profile: station, connection: {kind: ssh, identity: station-test}}
agent_profiles:
  - {id: codex-default, harness: codex, label: Coder}
  - {id: claude-work, harness: claude, label: Reviewer}
factories:
  - id: product-alpha
    label: product-alpha
    repos: ['~/repo-one', './repo-two']
    context_hub: '~/hub-alpha'
    coder_profile: codex-default
    reviewer_profile: claude-work
    host_affinity: preferred
    workload: light
    gate_command: 'git diff --check'
    max_concurrent_loops: 9
";

const METRICS: &str = r#"printf 'hostname\tfixture\nos\tLinux\narch\tx86_64\nram_total_bytes\t16000000000\nram_used_bytes\t4000000000\nfree_disk_bytes\t100000000000\ncpu_cores\t8\nload_1m\t0\nactive_workers\t0\npsi_some_avg10\t%s\nswap_used_bytes\t0\n' "${FIXTURE_PSI:-0}""#;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "keel-factories-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root);
        fixture.write("fleet.yaml", FLEET);
        fixture.stub(
            "sh",
            &format!(
                "#!/bin/sh\ncase \"$2\" in *ram_total_bytes*) {METRICS} ;; *) exec /bin/sh \"$@\" ;; esac\n"
            ),
        );
        fixture.stub(
            "ssh",
            r#"#!/bin/sh
for arg do last=$arg; done
export REMOTE=1
case "${REMOTE_HEALTH:-ok}" in
    offline) exit 1 ;;
    yellow) export FIXTURE_PSI=10 ;;
    red) export FIXTURE_PSI=25 ;;
esac
case "$last" in
    *ram_total_bytes*) exec sh -c ram_total_bytes ;;
    *) exec /bin/sh -c "$last" ;;
esac
"#,
        );
        fixture.stub(
            "quota-axi",
            r#"#!/bin/sh
status=fresh
remaining=80
if [ "${REMOTE:-}" = 1 ]; then
    case "${REMOTE_HEALTH:-ok}" in
        locked) status=keychain_access_denied ;;
        floor) remaining=10 ;;
    esac
elif [ "$2" = codex ]; then
    remaining=${LOCAL_CODEX_QUOTA:-80}
fi
printf '{"providers":[{"provider":"%s","state":{"status":"%s"},"windows":[{"percentRemaining":%s}]}]}\n' "$2" "$status" "$remaining"
"#,
        );
        fixture
    }

    fn write(&self, path: &str, body: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn stub(&self, name: &str, body: &str) {
        let path = format!("bin/{name}");
        self.write(&path, body);
        fs::set_permissions(self.0.join(path), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn git_init(&self, directory: &str) {
        fs::create_dir(self.0.join(directory)).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .current_dir(self.0.join(directory))
                .env("HOME", &self.0)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .unwrap()
                .success()
        );
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.process();
        command.args(args).args(["--config", "fleet.yaml"]);
        command
    }

    fn process(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("KEEL_TEST_HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "PATH",
                std::env::join_paths([self.0.join("bin")].into_iter().chain(
                    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
                ))
                .unwrap(),
            );
        command
    }

    fn run(&self, args: &[&str]) -> Value {
        json_success(self.command(args).arg("--json").output().unwrap())
    }

    fn start(&self, id: &str, repo: &Path, overrides: &[&str]) -> Output {
        self.command(&[
            "loop",
            "start",
            id,
            "--factory",
            "product-alpha",
            "--charter",
            "Finish",
        ])
        .arg("--repo")
        .arg(repo)
        .args(overrides)
        .arg("--json")
        .output()
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn json_success(output: Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn factory_schema_validates_and_rejects_unknown_host_or_profile_or_traversal() {
    let fixture = Fixture::new();
    let config_check = || {
        let result = fixture.command(&["doctor", "--json"]).output().unwrap();
        let report: Value = serde_json::from_slice(&result.stdout).unwrap();
        let check = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|check| check["id"] == "fleet_config")
            .unwrap();
        (result, check.clone())
    };
    assert_eq!(config_check().1["outcome"], "pass");
    for (from, to) in [
        (
            "host_affinity: preferred",
            "host_affinity: synthetic-secret",
        ),
        (
            "coder_profile: codex-default",
            "coder_profile: synthetic-secret",
        ),
        (
            "reviewer_profile: claude-work",
            "reviewer_profile: synthetic-secret",
        ),
        ("./repo-two", "../synthetic-secret"),
        ("./repo-two", "./synthetic-secret\\../repo-two"),
        (
            "gate_command: 'git diff --check'",
            "unknown: synthetic-secret",
        ),
        (
            "gate_command: 'git diff --check'",
            "deploy_url: 'https://synthetic-secret@stage.example.invalid/'",
        ),
        (
            "gate_command: 'git diff --check'",
            "deploy_url: 'http://localhost:0/'",
        ),
        (
            "max_concurrent_loops: 9",
            "max_concurrent_loops: 9\n  - {id: product-alpha, label: duplicate, repos: [repo]}",
        ),
    ] {
        fixture.write("fleet.yaml", &FLEET.replace(from, to));
        let (result, check) = config_check();
        assert!(!result.status.success(), "{to}");
        assert_eq!(check["outcome"], "fail", "{to}");
        assert!(!format!("{result:?}").contains("synthetic-secret"));
    }
}

#[cfg(feature = "ui")]
fn request(address: SocketAddr, method: &str, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    (
        headers.split_whitespace().nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(body).unwrap_or(Value::Null),
    )
}

#[test]
fn factory_list_status_doctor_and_api_route() {
    let fixture = Fixture::new();
    fixture.write(
        "fleet.yaml",
        &format!("{FLEET}    ai_dlc: {{mechanism: poteto, verify_cmd: 'make verify'}}\n"),
    );
    fixture.git_init("repo-one");
    fixture.git_init("repo-two");
    fixture.write("repo-two/pending", "dirty");
    fixture.write(
        "hub-alpha/.keel/factory.yaml",
        "id: product-alpha\nlabel: product-alpha\nrepos: [outside]\n",
    );

    let list = fixture.run(&["factory", "list"]);
    assert_eq!(list["factories"][0]["repo_count"], 2);
    assert_eq!(list["factories"][0]["repos"][0]["branch"], "main");
    assert_eq!(list["factories"][0]["repos"][0]["dirty"], false);
    assert_eq!(list["factories"][0]["repos"][1]["dirty"], true);
    let nested_list = json_success(
        fixture
            .process()
            .current_dir(fixture.0.join("repo-one"))
            .args(["factory", "list", "--config", "../fleet.yaml", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(nested_list, list);
    let status = fixture.run(&["factory", "status", "product-alpha"]);
    assert_eq!(status["factory"]["context_hub"], "~/hub-alpha");
    assert_eq!(status["factory"]["hub_manifest"], "discovered");
    assert_eq!(status["factory"]["max_concurrent_loops"], 1);
    assert_eq!(status["factory"]["attention_budget_per_day"], 3);
    assert_eq!(status["recommended_route"]["host"], "preferred");
    assert_eq!(status["recommended_route"]["profile_id"], "codex-default");
    assert_eq!(status["profile_health"]["reviewer"]["status"], "signed_in");
    let doctor = fixture.run(&["factory", "doctor", "product-alpha"]);
    assert_eq!(doctor["status"], "healthy");
    assert_eq!(doctor["profile_health"]["coder"]["status"], "signed_in");

    let manifest = fixture.0.join("hub-alpha/.keel/factory.yaml");
    let discovered = fs::read_to_string(&manifest).unwrap();
    for invalid in [
        format!("{discovered}unexpected: secret-value\n"),
        format!("{discovered}#{}", "x".repeat(64 * 1024)),
    ] {
        fs::write(&manifest, invalid).unwrap();
        let report = fixture.run(&["factory", "list"]);
        assert_eq!(report["factories"][0]["hub_manifest"], "invalid");
        assert!(!report.to_string().contains("secret-value"));
    }
    fs::remove_file(&manifest).unwrap();
    fixture.write("hub-manifest.yaml", &discovered);
    symlink(fixture.0.join("hub-manifest.yaml"), &manifest).unwrap();
    let report = fixture.run(&["factory", "list"]);
    assert_eq!(report["factories"][0]["hub_manifest"], "invalid");
    fs::remove_file(&manifest).unwrap();
    fs::write(&manifest, discovered).unwrap();

    #[cfg(feature = "ui")]
    {
        let mut child = fixture
            .command(&["ui", "--bind", "127.0.0.1:0", "--shutdown-on-eof"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let address = line
            .trim()
            .strip_prefix("Listening on http://")
            .unwrap()
            .parse()
            .unwrap();
        let (code, body) = request(address, "GET", "/api/factories");
        assert_eq!(code, 200);
        assert_eq!(body["summary"]["healthy"], 1);
        assert_eq!(
            body["factories"][0]["ai_dlc"],
            list["factories"][0]["ai_dlc"]
        );
        assert_eq!(body["factories"][0]["ai_dlc"]["mechanism"], "poteto");
        assert_eq!(body["factories"][0]["ai_dlc"]["verify_cmd"], "make verify");
        assert_eq!(body["cached"], false);
        assert_eq!(request(address, "GET", "/api/factories").1["cached"], true);
        assert_eq!(request(address, "POST", "/api/factories").0, 405);
        json_success(fixture.start("sample-loop", Path::new("~/repo-one"), &[]));
        assert_eq!(
            request(address, "GET", "/api/loops").1["milestones"][0]["factory"],
            "product-alpha"
        );
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }
}

#[test]
fn background_route_skips_the_preferred_yellow_factory_account() {
    let fixture = Fixture::new();
    let route = |priority| {
        json_success(
            fixture
                .command(&[
                    "route",
                    "--factory",
                    "product-alpha",
                    "--priority",
                    priority,
                    "--json",
                ])
                .env("REMOTE_HEALTH", "yellow")
                .env("LOCAL_CODEX_QUOTA", "10")
                .output()
                .unwrap(),
        )
    };
    let foreground = route("p1");
    assert_eq!(foreground["host"], "preferred");
    assert_eq!(foreground["profile_id"], "codex-default");

    let background = route("p2");
    assert_eq!(background["host"], "backup");
    assert_eq!(background["profile_id"], "claude-work");
    assert!(
        background["alternatives_rejected"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "preferred:codex-default:governor_yellow")
    );

    fixture.git_init("repo-one");
    json_success(fixture.start("pinned", Path::new("~/repo-one"), &[]));
    let pinned = json_success(
        fixture
            .command(&[
                "loop",
                "run",
                "--milestone",
                "pinned",
                "--host",
                "preferred",
                "--json",
            ])
            .env("REMOTE_HEALTH", "yellow")
            .output()
            .unwrap(),
    );
    assert_eq!(pinned["would_execute"], false);
    assert!(pinned["selected_host"].is_null());
    assert_eq!(pinned["halt_reason"], "no_eligible_host");
}

#[test]
fn factory_enforces_repo_write_boundary_on_loop_start_and_route() {
    let fixture = Fixture::new();
    fixture.git_init("repo-one");
    fixture.git_init("repo-two");
    fixture.git_init("outside");
    fixture.write(
        "hub-alpha/.keel/factory.yaml",
        "id: product-alpha\nlabel: product-alpha\nrepos: [outside]\n",
    );
    symlink(fixture.0.join("repo-one"), fixture.0.join("alias")).unwrap();
    let started = json_success(fixture.start("sample-loop", Path::new("~/repo-one"), &[]));
    assert_eq!(started["factory"], "product-alpha");
    assert_eq!(started["coder_profile"], "codex-default");
    assert_eq!(started["reviewer_profile"], "claude-work");
    let state_dir = fixture.0.join(".keel/milestones/sample-loop");
    assert_eq!(
        fs::read_to_string(state_dir.join("gate-command.txt")).unwrap(),
        "git diff --check"
    );
    let record: Value =
        serde_json::from_str(&fs::read_to_string(state_dir.join("events.jsonl")).unwrap()).unwrap();
    assert_eq!(record["state"]["factory"], "product-alpha");
    for repo in ["outside", "alias", "repo-one/../repo-one", "repo-one/.git"] {
        let result = fixture.start("other-loop", Path::new(repo), &[]);
        assert!(!result.status.success(), "{repo}");
        assert!(
            String::from_utf8_lossy(&result.stdout).contains("allowlist"),
            "{result:?}"
        );
    }
    let limit = fixture.start("other-loop", Path::new("repo-two"), &[]);
    assert!(!limit.status.success());
    assert!(String::from_utf8_lossy(&limit.stdout).contains("concurrent"));
    let status = fixture.run(&["factory", "status", "product-alpha"]);
    assert_eq!(status["active_loops"][0]["milestone_id"], "sample-loop");
    json_success(
        fixture
            .process()
            .args([
                "loop",
                "feed",
                "sample-loop",
                "--event-json",
                r#"{"kind":"charter_satisfied","final_commit_sha":"abc1234"}"#,
                "--json",
            ])
            .output()
            .unwrap(),
    );
    let explicit = json_success(fixture.start(
        "other-loop",
        Path::new("repo-two"),
        &[
            "--coder-profile",
            "claude-work",
            "--reviewer-profile",
            "codex-default",
            "--gate-command",
            "true",
        ],
    ));
    assert_eq!(explicit["coder_profile"], "claude-work");
    assert_eq!(explicit["reviewer_profile"], "codex-default");
    assert_eq!(
        fs::read_to_string(
            fixture
                .0
                .join(".keel/milestones/other-loop/gate-command.txt")
        )
        .unwrap(),
        "true",
    );

    let route = |health| {
        json_success(
            fixture
                .command(&[
                    "route",
                    "--factory",
                    "product-alpha",
                    "--floor",
                    "0",
                    "--json",
                ])
                .env("REMOTE_HEALTH", health)
                .output()
                .unwrap(),
        )
    };
    assert_eq!(route("ok")["host"], "preferred");
    for health in ["locked", "offline", "red", "floor"] {
        assert_eq!(route(health)["host"], "backup", "{health}");
    }
    fixture.write(
        "fleet.yaml",
        &FLEET
            .replace("rung: 2", "rung: 3")
            .replace("profile: laptop", "profile: linux-worker")
            .replace("workload: light", "workload: heavy"),
    );
    assert_eq!(route("ok")["host"], "backup");
    assert_eq!(
        fixture.run(&[
            "route",
            "--factory",
            "product-alpha",
            "--workload",
            "standard"
        ])["host"],
        "preferred"
    );
    assert!(
        !fixture
            .command(&["route", "--factory", "unknown"])
            .output()
            .unwrap()
            .status
            .success()
    );
}
