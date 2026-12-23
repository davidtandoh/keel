#![cfg(feature = "ui")]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// Host field appended to the `local` host written by `Fixture::fleet`.
const COORDINATOR: &str = "    coordinator_checkout: ~/tools/coordinator\n";

fn transcript_slug(path: &std::path::Path) -> String {
    path.to_str()
        .unwrap()
        .replace(|ch: char| !ch.is_ascii_alphanumeric(), "-")
}

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "keel-v2-accounts-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("bin")).unwrap();
        Self {
            root: root.canonicalize().unwrap(),
        }
    }

    fn write(&self, path: &str, body: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .current_dir(&self.root)
            .env("HOME", &self.root)
            .env("KEEL_TEST_HOME", &self.root)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.root.join("bin").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            );
        command
    }

    fn run(&self, args: &[&str]) -> Value {
        let output = self.command().args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn fleet(&self, profiles: &str, rung: u8, capability: &str) {
        self.write("fleet.yaml", &format!("schema_version: '2'\nrung: {rung}\nhosts:\n  local:\n    profile: {}\n    connection: {{kind: local}}\n    capabilities: [{capability}]\n{profiles}", if rung == 2 { "station" } else { "laptop" }));
    }

    fn stub_quota(&self) {
        self.write("bin/quota-axi", r##"#!/bin/sh
case "$CLAUDE_CONFIG_DIR:$CODEX_HOME" in
  *good*) status=fresh ;;
  *locked*) status=auth_required; error=keychain_access_denied ;;
  *prompt*) status=auth_required; error=keychain_prompt_required ;;
  *refresh*) status=unavailable; error=expired_refreshable ;;
  *stale*) status=fresh; stale=true ;;
  *signin*) status=auth_required ;;
  *pak*) status=ok ;;
  *) status=auth_required ;;
esac
provider=claude
if [ "$2" = codex ]; then provider=codex; fi
printf '{"providers":[{"provider":"%s","state":{"status":"%s","stale":%s,"error":"%s"},"secret":"sk-fixture-secret"}]}\n' "$provider" "$status" "${stale:-false}" "${error:-}"
"##);
        fs::set_permissions(
            self.root.join("bin/quota-axi"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }

    #[cfg(target_os = "linux")]
    fn ui(&self) -> (Child, SocketAddr) {
        self.start_ui(false)
    }

    fn ui_with_quota_cli(&self) -> (Child, SocketAddr) {
        self.start_ui(true)
    }

    fn start_ui(&self, quota_cli: bool) -> (Child, SocketAddr) {
        let mut command = self.command();
        if quota_cli {
            command
                .env("KEEL_QUOTA_PROBE_MODE", "cli_only")
                .env("KEEL_QUOTA_CMD", "quota-axi");
        }
        let mut child = command
            .args([
                "ui",
                "--config",
                "fleet.yaml",
                "--bind",
                "127.0.0.1:0",
                "--shutdown-on-eof",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let address = line
            .trim()
            .strip_prefix("Listening on http://")
            .unwrap_or_else(|| {
                let mut error = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut error);
                }
                panic!("UI startup: {line:?}; {error}")
            })
            .parse()
            .unwrap();
        (child, address)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn request(address: SocketAddr, method: &str, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        address.port()
    )
    .unwrap();
    let mut body = String::new();
    stream.read_to_string(&mut body).unwrap();
    let (head, text) = body.split_once("\r\n\r\n").unwrap();
    (
        head.split_whitespace().nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(text).unwrap_or(Value::Null),
    )
}

#[test]
fn schema_profiles_are_optional_and_paths_are_closed() {
    let fixture = Fixture::new();
    fixture.fleet("", 1, "core");
    assert!(
        fixture
            .command()
            .args(["host", "list", "--config", "fleet.yaml", "--json"])
            .status()
            .unwrap()
            .success()
    );
    let valid = "agent_profiles:\n  - {id: alpha_1, harness: claude, label: Primary, config_dir: '~/.claude-alpha'}\n";
    fixture.fleet(valid, 1, "core");
    assert!(
        fixture
            .command()
            .args(["host", "list", "--config", "fleet.yaml", "--json"])
            .status()
            .unwrap()
            .success()
    );
    for invalid in [
        "agent_profiles:\n  - {id: alpha, harness: claude, label: Primary, config_dir: '~/a/../b'}\n",
        "agent_profiles:\n  - {id: alpha, harness: claude, label: Primary, config_dir: '/tmp/a'}\n",
        "agent_profiles:\n  - {id: alpha, harness: claude, label: A}\n  - {id: alpha, harness: codex, label: B}\n",
    ] {
        fixture.fleet(invalid, 1, "core");
        assert!(
            !fixture
                .command()
                .args(["host", "list", "--config", "fleet.yaml", "--json"])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn accounts_classify_states_and_never_echo_quota_secrets() {
    let fixture = Fixture::new();
    fixture.stub_quota();
    for name in [
        "good", "locked", "prompt", "refresh", "stale", "signin", "pak",
    ] {
        fixture.write(&format!(".claude-{name}/CLAUDE.md"), "unmanaged");
        fixture.write(&format!(".claude-{name}/settings.json"), "{\"otlp\": true}");
    }
    fixture.write(".claude_b/CLAUDE.md", "local notes");
    symlink(
        fixture.root.join(".claude-good"),
        fixture.root.join(".claude-linked"),
    )
    .unwrap();
    fixture.fleet("agent_profiles:\n  - {id: good, harness: claude, label: Good, config_dir: '~/.claude-good'}\n  - {id: locked, harness: claude, label: Locked, config_dir: '~/.claude-locked'}\n  - {id: prompt, harness: claude, label: Prompt, config_dir: '~/.claude-prompt'}\n  - {id: refresh, harness: claude, label: Refresh, config_dir: '~/.claude-refresh'}\n  - {id: stale, harness: claude, label: Stale, config_dir: '~/.claude-stale'}\n  - {id: signin, harness: claude, label: Signin, config_dir: '~/.claude-signin'}\n  - {id: missing, harness: claude, label: Missing, config_dir: '~/.claude-missing'}\n  - {id: pak, harness: claude, label: Pak, config_dir: '~/.claude-pak', sync_method: true}\n  - {id: linked, harness: claude, label: Linked, config_dir: '~/.claude-linked'}\nmethod: {kit_root: kit}\n", 1, "core");
    let output = fixture.run(&["accounts", "--config", "fleet.yaml", "--json"]);
    let rows = output["profiles"].as_array().unwrap();
    let row = |id: &str| rows.iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(row("good")["auth_state"], "signed_in");
    assert_eq!(row("locked")["auth_state"], "keychain_locked");
    assert_eq!(row("prompt")["auth_state"], "keychain_locked");
    assert_eq!(row("refresh")["auth_state"], "refresh_required");
    assert_eq!(row("stale")["auth_state"], "stale");
    assert_eq!(row("stale")["floor_untrusted"], true);
    assert_eq!(row("signin")["auth_state"], "sign_in_required");
    assert_eq!(row("missing")["auth_state"], "missing_profile");
    assert_eq!(row("missing")["path_drift"], true);
    assert_eq!(row("linked")["exists"], false);
    assert_eq!(row("pak")["pak_drifted"], true);
    // A profile that does not opt in never drifts from the kit.
    assert_eq!(row("good")["pak_drifted"], false);
    assert_eq!(row("good")["needs_attention"], false);
    assert_eq!(
        row("locked")["recovery_command"],
        "CLAUDE_CONFIG_DIR=~/.claude-locked quota-axi --allow-keychain-prompt"
    );
    assert_eq!(
        row("prompt")["recovery_command"],
        "CLAUDE_CONFIG_DIR=~/.claude-prompt quota-axi --allow-keychain-prompt"
    );
    assert_eq!(
        row("refresh")["recovery_command"],
        "CLAUDE_CONFIG_DIR=~/.claude-refresh claude auth status"
    );
    assert_eq!(
        row("signin")["recovery_command"],
        "CLAUDE_CONFIG_DIR=~/.claude-signin claude /login"
    );
    assert_eq!(
        row("missing")["recovery_command"],
        "mkdir -p ~/.claude-missing && CLAUDE_CONFIG_DIR=~/.claude-missing claude /login"
    );
    assert_eq!(
        row("pak")["recovery_command"],
        "keel method sync --source . --harness claude --target-dir ~/.claude-pak"
    );
    assert!(!output.to_string().contains("sk-fixture-secret"));
}

#[test]
fn method_drift_requires_a_configured_kit_an_opt_in_and_changed_managed_text() {
    let fixture = Fixture::new();
    fixture.stub_quota();
    let core = "# Shared core\n\nKeep changes small.\n";
    fixture.write("kit/global-instructions/core.md", core);
    let path = ".claude-good/CLAUDE.md";
    fixture.write(".claude-good/settings.json", "{\"otlp\": true}");
    let block = |prefix: &str, body: &str| {
        format!(
            "notes\r\n<!-- {prefix}:claude-global:begin -->\r\n{body}\n<!-- {prefix}:claude-global:end -->\r\nmore notes\n"
        )
    };
    let current = block("keel:method", core.trim_end());
    let legacy = block("agent-kit", core.trim_end());
    let stale = block("keel:method", "# Older core");
    for (method, option, text, drifted) in [
        ("", "", "unmanaged", false),
        ("", ", sync_method: true", "unmanaged", false),
        ("method: {path: kit}\n", "", "unmanaged", false),
        (
            "method: {path: kit}\n",
            ", sync_method: false",
            stale.as_str(),
            false,
        ),
        (
            "method: {path: kit}\n",
            ", sync_method: true",
            "unmanaged",
            true,
        ),
        (
            "method: {path: kit}\n",
            ", sync_method: true",
            stale.as_str(),
            true,
        ),
        (
            "method: {path: kit}\n",
            ", sync_method: true",
            current.as_str(),
            false,
        ),
        (
            "method: {path: kit}\n",
            ", sync_method: true",
            legacy.as_str(),
            false,
        ),
        ("method: {path: kit}\n", ", sync_method: true", core, false),
        // An unreadable kit cannot prove drift inside an existing block.
        (
            "method: {kit_root: absent}\n",
            ", sync_method: true",
            stale.as_str(),
            false,
        ),
        // The earlier option name still opts in.
        (
            "method: {path: kit}\n",
            ", sync_pak: true",
            stale.as_str(),
            true,
        ),
    ] {
        fixture.write(path, text);
        fixture.fleet(
            &format!("agent_profiles:\n  - {{id: good, harness: claude, label: Good, config_dir: '~/.claude-good'{option}}}\n{method}"),
            1,
            "core",
        );
        let report = fixture.run(&["accounts", "--config", "fleet.yaml", "--json"]);
        let row = &report["profiles"][0];
        assert_eq!(row["pak_drifted"], drifted, "{method}{option}\n{text}");
        assert_eq!(row["needs_attention"], drifted, "{method}{option}\n{text}");
    }
}

#[test]
fn aqua_accounts_receipt_resolves_fresh_locked_profile_and_rejects_stale_or_symlink() {
    let fixture = Fixture::new();
    fixture.stub_quota();
    fixture.write(".claude-locked/CLAUDE.md", "local notes");
    fixture.write(".claude-locked/settings.json", "{\"otlp\": true}");
    fixture.fleet(
        "agent_profiles:\n  - {id: locked, harness: claude, label: Locked, config_dir: '~/.claude-locked'}\n",
        1,
        "core",
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // Fresh receipt upgrades keychain_locked to signed_in with bounded windows.
    fixture.write(
        ".local/state/keel/accounts/latest.json",
        &json!({
            "version": 1,
            "timestamp": now,
            "profiles": {
                "locked": {
                    "auth_state": "signed_in",
                    "remaining_percent": 42,
                    "windows": [{"label": "5h", "remaining_percent": 100}, {"label": "7d", "remaining_percent": 42}]
                }
            }
        })
        .to_string(),
    );
    let fresh = fixture.run(&["accounts", "--config", "fleet.yaml", "--json"]);
    let row = &fresh["profiles"][0];
    assert_eq!(row["auth_state"], "signed_in");
    assert_eq!(row["remaining_percent"], 42);
    assert_eq!(row["windows"].as_array().unwrap().len(), 2);

    // Stale receipt (> 900s) is ignored and falls back to keychain_locked.
    fixture.write(
        ".local/state/keel/accounts/latest.json",
        &json!({
            "version": 1,
            "timestamp": now - 1200,
            "profiles": {"locked": {"auth_state": "signed_in", "remaining_percent": 42, "windows": []}}
        })
        .to_string(),
    );
    let stale = fixture.run(&["accounts", "--config", "fleet.yaml", "--json"]);
    assert_eq!(stale["profiles"][0]["auth_state"], "keychain_locked");

    // Symlink receipt is rejected (fail-closed).
    fixture.write(
        ".local/state/keel/accounts/real.json",
        &json!({
            "version": 1,
            "timestamp": now,
            "profiles": {"locked": {"auth_state": "signed_in", "remaining_percent": 42, "windows": []}}
        })
        .to_string(),
    );
    let latest = fixture.root.join(".local/state/keel/accounts/latest.json");
    fs::remove_file(&latest).unwrap();
    symlink(
        fixture.root.join(".local/state/keel/accounts/real.json"),
        &latest,
    )
    .unwrap();
    let linked = fixture.run(&["accounts", "--config", "fleet.yaml", "--json"]);
    assert_eq!(linked["profiles"][0]["auth_state"], "keychain_locked");
}

#[test]
fn coordinators_and_decisions_report_floor_sessions_jobs_holds_and_routes() {
    let fixture = Fixture::new();
    fixture.stub_quota();
    fixture.fleet(COORDINATOR, 2, "core");
    fixture.write("tools/coordinator/AGENTS.md", &"x".repeat(13_000));
    fixture.write(
        "tools/coordinator/config/dispatch.json",
        "{\"claude\":{\"floor\":{\"min_percent\":40}}}",
    );
    fixture.write(
        "tools/coordinator/data/backlog.md",
        "- [ ] Decision: approve token=fixture-secret for release\n- [x] Hold: done\n",
    );
    fixture.write(
        &format!(
            ".claude/projects/{}/session.jsonl",
            transcript_slug(&fixture.root.join("tools/coordinator"))
        ),
        &"x".repeat(2_100_000),
    );
    fixture.write(
        ".claude/projects/worker/session.jsonl",
        &"x".repeat(1_600_000),
    );
    let id = "abcdef0123456789";
    let log = fixture.root.join(format!(".keel/jobs/{id}/output.log"));
    fixture.write(&format!(".keel/jobs/{id}/job.json"), &json!({
        "job_id":id,"kind":"project_eval","status":"failed","pid":null,"pgid":null,
        "command_preview":"fixture","cwd":null,"worktree":null,"started_utc":null,"finished_utc":null,
        "exit_code":1,"session_id":null,"resume_command":null,"log_path":log
    }).to_string());
    let running_id = "abcdef0123456790";
    let running_record = format!(".keel/jobs/{running_id}/job.json");
    fixture.write(&running_record, &json!({
        "job_id":running_id,"kind":"project_eval","status":"running","pid":999999,"pgid":999999,
        "command_preview":"fixture","cwd":null,"worktree":null,"started_utc":null,"finished_utc":null,
        "exit_code":null,"session_id":null,"resume_command":null,
        "log_path":fixture.root.join(format!(".keel/jobs/{running_id}/output.log"))
    }).to_string());
    let coordinators = fixture.run(&["coordinators", "--config", "fleet.yaml", "--json"]);
    assert_eq!(coordinators["hosts"][0]["oversized_agents_md"], true);
    assert_eq!(
        coordinators["hosts"][0]["floor_min_percent"].as_f64(),
        Some(40.0)
    );
    assert_eq!(coordinators["hosts"][0]["floor_bypassed"], true);
    assert_eq!(
        coordinators["hosts"][0]["bloated_sessions"][0]["bloat_level"],
        "red"
    );
    let kinds = coordinators["recommendations"].as_array().unwrap();
    assert!(kinds.iter().any(|row| row["kind"] == "floor_bypassed"));
    assert!(
        kinds
            .iter()
            .any(|row| row["kind"] == "bloated_coordinator_session")
    );
    assert!(kinds.iter().any(|row| row["kind"] == "oversized_agents_md"));
    let decisions = fixture.run(&["decisions", "--config", "fleet.yaml", "--json"]);
    let items = decisions["items"].as_array().unwrap();
    assert_eq!(decisions["account_evidence"], "unavailable");
    for source in ["keel_job", "coordinator_hold"] {
        assert!(
            items.iter().any(|item| item["source"] == source),
            "missing {source}"
        );
    }
    assert!(!decisions.to_string().contains("fixture-secret"));
    let operator = fixture.run(&[
        "decisions",
        "--config",
        "fleet.yaml",
        "--operator-evidence",
        "--json",
    ]);
    assert_eq!(operator["account_evidence"], "available");
    assert_eq!(operator["coordinator_evidence"], "available");
    assert!(operator["items"].as_array().unwrap().iter().any(|row| {
        row["source"] == "keel_account"
            && row["title"].as_str().unwrap().contains("sign_in_required")
    }));
    assert!(
        operator["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["source"] == "keel_coordinator")
    );

    let after: Value =
        serde_json::from_slice(&fs::read(fixture.root.join(running_record)).unwrap()).unwrap();
    assert_eq!(after["status"], "running");
    let (mut ui, address) = fixture.ui_with_quota_cli();
    for path in ["/api/accounts", "/api/coordinators", "/api/decisions"] {
        let (code, value) = request(address, "GET", path);
        assert_eq!(code, 200, "{path}");
        assert!(value["generated_utc"].is_string());
        assert_eq!(value["cached"], false);
        assert_eq!(request(address, "GET", path).1["cached"], true);
        assert_eq!(request(address, "POST", path).0, 405);
    }
    let (code, _) = request(address, "GET", "/api/quota");
    assert_eq!(code, 200);
    let (code, advise) = request(address, "GET", "/api/advise");
    assert_eq!(code, 200);
    assert!(
        advise["prioritized_recommendations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["category"] == "provider_auth" })
    );
    let (code, refreshed) = request(address, "GET", "/api/decisions?refresh=1");
    assert_eq!(code, 200);
    assert_eq!(refreshed["cached"], false);
    for source in ["keel_account", "keel_coordinator"] {
        assert!(
            refreshed["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["source"] == source)
        );
    }
    drop(ui.stdin.take());
    let _ = ui.wait();
}

#[cfg(all(target_os = "linux", feature = "ui"))]
#[test]
fn decisions_and_advisor_use_bounded_provider_free_shared_diagnostics() {
    use std::io::Write;
    use std::time::{Duration, Instant};

    let fixture = Fixture::new();
    fixture.write(
        "fleet.yaml",
        r#"
schema_version: '2'
rung: 3
hosts:
  local: {profile: laptop, connection: {kind: local}}
  private-failed: {profile: station, connection: {kind: ssh, identity: fixture-failed}}
  private-slow: {profile: station, connection: {kind: ssh, identity: fixture-slow}}
"#,
    );
    for (tool, body) in [
        (
            "sh",
            "#!/bin/sh\nprintf 'local\n' >> calls\nprintf 'hostname\tfixture-private-host\nos\tLinux\narch\tx86_64\n'\n",
        ),
        (
            "ssh",
            r#"#!/bin/sh
printf 'remote
' >> calls
case "$*" in
  *active_workers*) ;;
  *) printf extra >> unexpected; exit 1 ;;
esac
printf 'hostname	fixture-private-peer
os	Linux
arch	x86_64
'
case "$*" in *fixture-failed*)
  printf '%s\n' 'fixture-raw-failure /fixture/private sk-fixture-failure' >&2
  exit 1;;
esac
exec /bin/sleep 30
"#,
        ),
        (
            "quota-axi",
            "#!/bin/sh\nprintf quota >> unexpected\nexit 99\n",
        ),
    ] {
        fixture.write(&format!("bin/{tool}"), body);
        fs::set_permissions(
            fixture.root.join("bin").join(tool),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    let started = Instant::now();
    let cli = fixture
        .command()
        .args(["decisions", "--config", "fleet.yaml", "--json"])
        .output()
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(cli.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&cli.stdout).unwrap();
    let statuses = |report: &Value| {
        report["pressure_coverage"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["status"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(statuses(&report), ["missing", "unavailable", "timed_out"]);
    assert_eq!(report["total"], 0);

    let mut mcp = fixture
        .command()
        .args(["mcp", "--config", "fleet.yaml"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = mcp.stdin.take().unwrap();
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"keel_decisions","arguments":{}}})
    )
    .unwrap();
    drop(input);
    let started = Instant::now();
    let mcp = mcp.wait_with_output().unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    let frame: Value = serde_json::from_slice(&mcp.stdout).unwrap();
    let text = frame["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(frame["result"]["isError"], true);
    for stream in [&mcp.stdout, &mcp.stderr] {
        let stream = String::from_utf8_lossy(stream);
        for marker in [
            "private-",
            "fixture-raw-failure",
            "/fixture/private",
            "sk-fixture-failure",
        ] {
            assert!(!stream.contains(marker), "failed probe disclosed {marker}");
        }
    }
    assert_eq!(
        statuses(&serde_json::from_str(text).unwrap()),
        ["missing", "unavailable", "timed_out"]
    );

    let before = fs::read_to_string(fixture.root.join("calls"))
        .unwrap()
        .lines()
        .count();
    let (mut ui, addr) = fixture.ui();
    let started = Instant::now();
    let (code, studio) = request(addr, "GET", "/api/decisions");
    assert_eq!(code, 200);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(statuses(&studio), ["missing", "unavailable", "timed_out"]);
    assert!(
        studio["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["title"] == "Pressure coverage: missing")
    );
    let (code, advise) = request(addr, "GET", "/api/advise");
    assert_eq!(code, 200);
    assert_eq!(advise["fleet_health"]["quota"]["status"], "unavailable");
    let calls = fs::read_to_string(fixture.root.join("calls")).unwrap();
    assert_eq!(calls.lines().count() - before, 3);
    assert!(!fixture.root.join("unexpected").exists());
    drop(ui.stdin.take());
    assert!(ui.wait().unwrap().success());
}

#[test]
fn coordinator_evidence_needs_a_configured_checkout() {
    let fixture = Fixture::new();
    fixture.fleet("", 2, "core");
    let hold = "- [ ] Decision: choose a release window\n";
    fixture.write("workspace/coordinator/data/backlog.md", hold);
    let coordinators = ["coordinators", "--config", "fleet.yaml", "--json"];
    let decisions = ["decisions", "--config", "fleet.yaml", "--json"];
    let has_hold = |report: &Value| {
        report["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["source"] == "coordinator_hold")
    };
    assert_eq!(fixture.run(&coordinators)["hosts"], json!([]));
    assert!(!has_hold(&fixture.run(&decisions)));

    let run = |args: &[&str], checkout: &str| -> Value {
        let output = fixture
            .command()
            .env("KEEL_COORDINATOR_CHECKOUT", checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let report = run(&coordinators, "~/workspace/coordinator");
    assert_eq!(report["hosts"][0]["host"], "local");
    assert_eq!(report["hosts"][0]["role"], "coordinator");
    assert_eq!(report["hosts"][0]["checkout_present"], true);
    assert!(has_hold(&run(&decisions, "~/workspace/coordinator")));
    for invalid in ["relative/path", "~/../escape", ""] {
        assert_eq!(run(&coordinators, invalid)["hosts"], json!([]), "{invalid}");
    }
}

#[test]
fn doctor_accepts_a_coordinator_checkout_from_fleet_or_environment() {
    let fixture = Fixture::new();
    let outcome = |env: Option<&str>| {
        let mut command = fixture.command();
        command.env_remove("KEEL_COORDINATOR_CHECKOUT");
        if let Some(checkout) = env {
            command.env("KEEL_COORDINATOR_CHECKOUT", checkout);
        }
        let output = command
            .args(["doctor", "--config", "fleet.yaml", "--json"])
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let checks = report["checks"].as_array().unwrap();
        let row = checks.iter().find(|row| row["id"] == "coordinator");
        row.unwrap()["outcome"].clone()
    };
    fixture.fleet("", 2, "coordinator");
    assert_eq!(outcome(None), "warn");
    assert_eq!(outcome(Some("~/tools/coordinator")), "pass");
    fixture.fleet(COORDINATOR, 2, "coordinator");
    assert_eq!(outcome(None), "pass");
}

#[test]
fn coordinator_descriptor_selects_files_and_cannot_escape_the_checkout() {
    let fixture = Fixture::new();
    fixture.fleet(COORDINATOR, 2, "core");
    let floor = |percent: u8| format!("{{\"claude\":{{\"floor\":{{\"min_percent\":{percent}}}}}}}");
    fixture.write("tools/coordinator/config/ignored.json", &floor(10));
    fixture.write("tools/coordinator/policy/floor.json", &floor(35));
    fixture.write("tools/coordinator/policy/logins/one", "");
    fixture.write("tools/coordinator/notes/open.md", "- [ ] Hold: selected\n");
    fixture.write("tools/coordinator/backlog.md", "- [ ] Hold: ignored\n");
    fixture.write("outside.json", &floor(5));
    fixture.write("outside.md", "- [ ] Hold: outside\n");
    let holds = || -> Vec<String> {
        fixture.run(&["decisions", "--config", "fleet.yaml", "--json"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["source"] == "coordinator_hold")
            .map(|item| item["title"].as_str().unwrap().to_owned())
            .collect()
    };
    let host =
        || fixture.run(&["coordinators", "--config", "fleet.yaml", "--json"])["hosts"][0].clone();
    let descriptor = "tools/coordinator/.keel/coordinator.json";
    fixture.write(
        descriptor,
        r#"{"quota_floor_file":"policy/floor.json","accounts_dir":"policy/logins","holds_file":"notes/open.md"}"#,
    );
    assert_eq!(host()["floor_min_percent"].as_f64(), Some(35.0));
    assert_eq!(host()["claude_accounts_count"], 1);
    assert_eq!(holds(), ["- [ ] Hold: selected"]);

    symlink(
        fixture.root.join("outside.json"),
        fixture.root.join("tools/coordinator/linked.json"),
    )
    .unwrap();
    for (floor_file, holds_file) in [
        ("../../outside.json", "../../outside.md"),
        ("linked.json", "/etc/hostname"),
    ] {
        fixture.write(
            descriptor,
            &json!({"quota_floor_file":floor_file,"holds_file":holds_file}).to_string(),
        );
        assert_eq!(host()["floor_min_percent"], Value::Null, "{floor_file}");
        assert!(holds().is_empty(), "{holds_file}");
    }
}

#[test]
fn quota_floor_requires_fresh_evidence_for_stale_and_locked_states() {
    let fixture = Fixture::new();
    fixture.fleet(COORDINATOR, 2, "core");
    fixture.write(
        "tools/coordinator/config/dispatch.json",
        "{\"claude\":{\"floor\":{\"min_percent\":40}}}",
    );
    fixture.write(".claude/CLAUDE.md", "local notes");
    fixture.write(".claude/settings.json", "{\"otlp\":true}");
    for (stale, error) in [("true", ""), ("false", "keychain_access_denied")] {
        fixture.write("bin/quota-axi", &format!("#!/bin/sh\nprintf '{{\"providers\":[{{\"provider\":\"claude\",\"state\":{{\"status\":\"fresh\",\"stale\":{stale},\"error\":\"{error}\"}}}}]}}\\n'\n"));
        fs::set_permissions(
            fixture.root.join("bin/quota-axi"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let report = fixture.run(&["coordinators", "--config", "fleet.yaml", "--json"]);
        assert_eq!(report["hosts"][0]["floor_bypassed"], true);
    }
}

#[test]
fn default_profiles_include_local_siblings_and_declared_profiles_reach_ssh_hosts() {
    let fixture = Fixture::new();
    fixture.stub_quota();
    fixture.write(".claude_alt/CLAUDE.md", "local notes");
    fixture.write(".claude_alt/settings.json", "{\"otlp\":true}");
    let day_zero = fixture.run(&["accounts", "--json"]);
    assert!(
        day_zero["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "claude-alt")
    );
    fixture.write(".claude-good/CLAUDE.md", "local notes");
    fixture.write(".claude-good/settings.json", "{\"otlp\":true}");
    fixture.write("fleet.yaml", "schema_version: '2'\nrung: 2\nhosts:\n  local: {profile: station, connection: {kind: local}}\n  remote: {profile: laptop, connection: {kind: ssh, identity: fixture}}\nagent_profiles:\n  - {id: good, harness: claude, label: Good, config_dir: '~/.claude-good'}\n");
    fixture.write(
        "bin/ssh",
        "#!/bin/sh\nfor arg in \"$@\"; do remote=$arg; done\nexec sh -c \"$remote\"\n",
    );
    fs::set_permissions(
        fixture.root.join("bin/ssh"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let report = fixture.run(&["accounts", "--config", "fleet.yaml", "--json"]);
    assert_eq!(report["summary"]["total_checks"], 2);
    let hosts = report["hosts"].as_array().unwrap();
    assert!(hosts.iter().all(|row| row["reachable"] == true));
    assert!(
        report["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["auth_state"] == "signed_in")
    );
    fixture.write("bin/ssh", "#!/bin/sh\nexit 1\n");
    let unavailable = fixture.run(&["accounts", "--config", "fleet.yaml", "--json"]);
    let remote = unavailable["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["host"] == "remote")
        .unwrap();
    assert_eq!(remote["auth_state"], "unavailable");
    assert_eq!(remote["needs_attention"], true);
}

#[test]
fn claude_fable_and_opus_quota_windows_keep_distinct_labels() {
    let fixture = Fixture::new();
    fixture.write(
        "bin/quota-axi",
        r#"#!/bin/sh
printf '%s\n' '{"providers":[{"provider":"claude","state":{"status":"fresh","stale":false},"windows":[{"id":"five_hour","percentRemaining":100},{"id":"seven_day","percentRemaining":20},{"id":"model:fable","percentRemaining":72},{"id":"seven_day_opus","percentRemaining":45}]}]}'
"#,
    );
    fs::set_permissions(
        fixture.root.join("bin/quota-axi"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    fixture.write(".claude-good/CLAUDE.md", "local notes");
    fixture.write(".claude-good/settings.json", "{\"otlp\": true}");
    fixture.fleet(
        "agent_profiles:\n  - {id: good, harness: claude, label: Good, config_dir: '~/.claude-good'}\n",
        1,
        "core",
    );
    let report = fixture.run(&["accounts", "--config", "fleet.yaml", "--json"]);
    let windows = report["profiles"][0]["windows"].as_array().unwrap();
    let pairs: Vec<(&str, u64)> = windows
        .iter()
        .map(|w| {
            (
                w["label"].as_str().unwrap(),
                w["remaining_percent"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        vec![("5h", 100), ("7d", 20), ("Fable", 72), ("Opus", 45)]
    );
}

#[test]
fn doctor_requires_tools_that_host_capabilities_declare() {
    let fixture = Fixture::new();
    fixture.write("bin/control-adapter", "#!/bin/sh\necho 1.0.0\n");
    fs::set_permissions(
        fixture.root.join("bin/control-adapter"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let ids = |capability: &str| {
        fixture.fleet(
            "topology:\n  control_plane: {host: local, adapter: control-adapter, exposure: localhost}\n",
            2,
            capability,
        );
        let output = fixture
            .command()
            .args(["doctor", "--config", "fleet.yaml", "--json"])
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|check| {
                Some((
                    check["id"].as_str()?.to_owned(),
                    check["outcome"].as_str()?.to_owned(),
                ))
            })
            .collect::<Vec<_>>()
    };
    assert!(ids("control-plane").contains(&("control_plane".into(), "pass".into())));
    assert!(ids("omnigent").contains(&("control_plane".into(), "pass".into())));
    assert!(!ids("core").iter().any(|(id, _)| id == "control_plane"));
}

#[test]
fn accounts_receipt_script_needs_a_configured_quota_command() {
    let fixture = Fixture::new();
    fixture.write(
        "bin/usage-probe",
        r##"#!/bin/sh
[ -z "${USAGE_PROBE_MAX_AGE:-}" ] || exit 2
printf '{"providers":[{"provider":"codex","state":{"status":"fresh"},"windows":[{"percentRemaining":42}]}]}\n'
"##,
    );
    fs::set_permissions(
        fixture.root.join("bin/usage-probe"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let output = fixture.root.join("receipt/latest.json");
    let run = |command: Option<&str>| {
        let mut script = Command::new("python3");
        script
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/scripts/accounts_receipt.py"
            ))
            .args(["--profile", "main:codex:", "--output"])
            .arg(&output)
            .env("HOME", &fixture.root)
            .env("USAGE_PROBE_MAX_AGE", "9999")
            .env_remove("KEEL_QUOTA_CMD");
        if let Some(command) = command {
            script.env("KEEL_QUOTA_CMD", fixture.root.join("bin").join(command));
        }
        script.output().unwrap()
    };
    let unset = run(None);
    assert_eq!(unset.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&unset.stderr).contains("KEEL_QUOTA_CMD"));
    assert!(!output.exists());
    let result = run(Some("usage-probe"));
    assert!(result.status.success(), "{result:?}");
    let receipt: Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
    assert_eq!(receipt["profiles"]["main"]["auth_state"], "signed_in");
    assert_eq!(receipt["profiles"]["main"]["remaining_percent"], 42);
}
