use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "keel-slice4a-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        command
    }

    fn run(&self, args: &[&str], input: &[u8]) -> Output {
        let mut child = self
            .command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let write = child.stdin.take().unwrap().write_all(input);
        if let Err(error) = write {
            assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
        }
        child.wait_with_output().unwrap()
    }
}

fn value(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

fn shell(command: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"tool_name":"Bash","tool_input":{"command":command}})).unwrap()
}

#[test]
fn hook_allows_safe_events_and_blocks_invalid_or_dangerous_input() {
    let fixture = Fixture::new();
    let args = ["hook", "pre-tool"];
    let output = fixture.run(&args, &shell("git status"));
    assert!(output.status.success());
    assert_eq!(value(&output)["decision"], "allow");
    for input in [
        shell("git push --force"),
        shell("git push git --force"),
        shell("git -C . reset --hard"),
        shell("rm -rf /"),
        shell("rm -rf ~"),
        shell("sudo id"),
        shell("echo API_KEY=value >> .env"),
        shell("cat private.pem # BEGIN PRIVATE KEY"),
        b"{".to_vec(),
        b"[]".to_vec(),
        b"{\"tool_name\":\"Bash\",\"tool_input\":{}}".to_vec(),
        vec![b' '; 256 * 1024 + 1],
    ] {
        let output = fixture.run(&args, &input);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(value(&output)["decision"], "block");
        assert!(value(&output)["reason"].is_string());
    }
    for event in ["post-tool", "stop"] {
        let output = fixture.run(&["hook", event], b"{}");
        assert!(output.status.success());
        assert_eq!(value(&output)["decision"], "allow");
    }
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 0);
}

#[test]
fn ring_redacts_values_and_replay_compares_without_writes() {
    let fixture = Fixture::new();
    let ring = fixture.0.join("ring.jsonl");
    let args = ["hook", "pre-tool", "--ring-buffer", "ring.jsonl"];
    let output = fixture.run(
        &args,
        &shell(concat!(
            "echo 'sk-synthetic gh",
            "p_synthetic AK",
            "IASYNTHETIC Bearer synthetic-token'"
        )),
    );
    assert!(output.status.success());
    let output = fixture.run(&args, &shell("git push --force"));
    assert_eq!(output.status.code(), Some(2));
    let original = fs::read_to_string(&ring).unwrap();
    for secret in [
        "sk-synthetic",
        concat!("gh", "p_synthetic"),
        concat!("AK", "IASYNTHETIC"),
        "synthetic-token",
    ] {
        assert!(!original.contains(secret));
    }
    assert_eq!(
        fs::metadata(&ring).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let events: Vec<_> = original
        .lines()
        .zip(["block", "allow"])
        .map(|(line, prior)| {
            let mut event: Value = serde_json::from_str(line).unwrap();
            event["prior_decision"] = prior.into();
            event.to_string()
        })
        .collect();
    let input = events.join("\n");
    fs::write(&ring, &input).unwrap();
    let output = fixture.run(
        &["replay", "hooks", "--fixture", "ring.jsonl", "--json"],
        b"",
    );
    assert!(output.status.success());
    let report = value(&output);
    for (field, expected) in [
        ("total_events", 2),
        ("allowed", 1),
        ("blocked", 1),
        ("newly_blocked", 1),
        ("newly_allowed", 1),
        ("unchanged", 0),
    ] {
        assert_eq!(report[field], expected);
    }
    assert_eq!(report["diffs"][0]["change"], "newly_allowed");
    assert_eq!(report["diffs"][1]["change"], "newly_blocked");
    assert_eq!(fs::read_to_string(ring).unwrap(), input);
}

#[test]
fn init_generates_valid_profiles_and_requires_explicit_write_and_overwrite() {
    let fixture = Fixture::new();
    let path = fixture.0.join("fleet.yaml");
    for (profile, rung, host_profile) in [
        ("laptop", 1, "laptop"),
        ("station", 2, "station"),
        ("worker", 3, "linux-worker"),
    ] {
        let output = fixture.run(
            &["init", "--profile", profile, "--output", "fleet.yaml"],
            b"",
        );
        assert!(output.status.success(), "{:?}", output);
        assert!(!path.exists());
        let yaml: serde_yaml_ng::Value = serde_yaml_ng::from_slice(&output.stdout).unwrap();
        assert_eq!(yaml["schema_version"].as_str(), Some("2"));
        assert_eq!(yaml["rung"].as_u64(), Some(rung));
        assert_eq!(
            yaml["hosts"]["local"]["profile"].as_str(),
            Some(host_profile)
        );
    }
    let args = [
        "init",
        "--profile",
        "laptop",
        "--apply",
        "--output",
        "fleet.yaml",
    ];
    assert!(fixture.run(&args, b"").status.success());
    let initial = fs::read(&path).unwrap();
    assert!(!fixture.run(&args, b"").status.success());
    assert_eq!(fs::read(&path).unwrap(), initial);
    let output = fixture.run(
        &[
            "init",
            "--profile",
            "station",
            "--apply",
            "--output",
            "fleet.yaml",
            "--force",
            "--json",
        ],
        b"",
    );
    assert!(output.status.success());
    assert_eq!(value(&output)["applied"], true);
    assert_ne!(fs::read(&path).unwrap(), initial);
    symlink(&path, fixture.0.join("alias.yaml")).unwrap();
    assert!(
        !fixture
            .run(
                &[
                    "init",
                    "--profile",
                    "worker",
                    "--apply",
                    "--output",
                    "alias.yaml",
                    "--force"
                ],
                b""
            )
            .status
            .success()
    );
}

#[test]
fn mcp_exchanges_messages_through_a_live_pipe() {
    let fixture = Fixture::new();
    let config = r#"
schema_version: "2"
rung: 3
hosts:
  local:
    profile: laptop
    capabilities: [core, tailnet-serve]
    connection: {kind: local}
    resources:
      worker_idle_timeout_s: 17
"#;
    let config_path = fixture.0.join("fixture.yaml");
    fs::write(&config_path, config).unwrap();
    let bin = fixture.0.join("bin");
    fs::create_dir(&bin).unwrap();
    let probe = bin.join("sh");
    fs::write(&probe, r#"#!/bin/sh
case "$2" in
  *active_workers*)
    printf 'os\tLinux\narch\tx86_64\nhostname\tfixture-private-host\ntailscale_status\tfixture-private-backend /fixture/private\nswap_used_bytes\t0\npsi_some_avg10\t24\nswap_proc\t7654321\t1048576\tfixture-private-process\n'
    ;;
  *"df -PkT /tmp"*) printf 'not_applicable\n' ;;
esac
"#).unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o700)).unwrap();
    let quota = bin.join("quota-axi");
    fs::write(
        &quota,
        "#!/bin/sh\nprintf called > unexpected-quota\nexit 99\n",
    )
    .unwrap();
    fs::set_permissions(&quota, fs::Permissions::from_mode(0o700)).unwrap();
    let mut child = fixture
        .command()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .args(["mcp", "--config", "fixture.yaml"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": "init",
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "fixture", "version": "1"},
        },
    });
    writeln!(input, "{initialize}").unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let initialized: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(initialized["id"], "init");
    assert_eq!(initialized["result"]["serverInfo"]["name"], "keel");
    assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(initialized["result"]["capabilities"]["tools"], json!({}));
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})
    )
    .unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let list: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(list["id"], 2);
    let tools: Vec<_> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tools,
        [
            "keel_swap_workloads",
            "keel_status",
            "keel_doctor",
            "keel_inspect",
            "keel_governor_status",
            "keel_advise",
            "keel_decisions",
            "keel_housekeep",
            "keel_workers",
            "keel_proposals",
            "keel_patch_loops",
            "keel_sessions_list",
            "keel_sessions_search",
            "keel_sessions_read",
            "keel_fleet_sync_plan",
            "keel_projects",
            "keel_skills",
            "keel_traces_list",
            "keel_traces_show",
            "keel_health_summary",
            "keel_propose_decision",
            "keel_propose_method_update",
            "keel_action_catalog",
            "keel_action_plan",
            "keel_action_apply"
        ]
    );
    let advisor = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "keel_advise")
        .unwrap();
    assert_eq!(advisor["annotations"]["readOnlyHint"], true);
    for tool in list["result"]["tools"].as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        let expected_annotations = match name {
            "keel_propose_decision" | "keel_propose_method_update" | "keel_action_plan" => json!({
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false
            }),
            "keel_action_apply" => json!({
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": false
            }),
            "keel_action_catalog" => json!({
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true
            }),
            _ => json!({
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }),
        };
        assert_eq!(tool["annotations"], expected_annotations, "{name}");
    }
    assert_eq!(
        advisor["inputSchema"]["properties"]["local_only"]["type"],
        "boolean"
    );
    assert_eq!(advisor["inputSchema"]["additionalProperties"], false);

    let output_lines = output.lines();
    for (id, name, arguments) in [
        (3, "keel_governor_status", json!({})),
        (4, "keel_apply", json!({})),
        (5, "keel_inspect", json!({"clean":true})),
        (6, "keel_advise", json!({"local_only":true})),
        (7, "keel_advise", json!({"local_only":"true"})),
        (8, "keel_advise", json!({"apply":true})),
        (9, "keel_advise", json!({})),
        (10, "keel_advise", json!({"local_only":null})),
        (11, "keel_decisions", json!({})),
        (12, "keel_decisions", json!({"extra":true})),
        (13, "keel_status", json!({})),
        (14, "keel_doctor", json!({})),
        (15, "keel_inspect", json!({})),
        (16, "keel_housekeep", json!({})),
        (17, "keel_workers", json!({"limit": 10})),
        (18, "keel_workers", json!({"apply": true})),
        (19, "keel_proposals", json!({})),
        (20, "keel_proposals", json!({"apply": true})),
    ] {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}})).unwrap();
    }
    drop(input);
    let responses: Vec<Value> = output_lines
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert_eq!(responses.len(), 18);
    for index in [0, 3, 6, 8, 10, 11, 12, 13, 14, 16] {
        let result = &responses[index]["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(!text.contains("fixture-private-"));
        assert!(!text.contains("7654321"));
        assert!(serde_json::from_str::<Value>(text).is_ok());
    }
    assert!(!fixture.0.join("unexpected-quota").exists());
    let governor: Value = serde_json::from_str(
        responses[0]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(governor["state"].is_string());
    assert_eq!(governor["recommended_worker_idle_timeout_s"], 17);
    assert_eq!(responses[1]["error"]["code"], -32601);
    assert_eq!(responses[2]["error"]["code"], -32602);
    assert_eq!(responses[3]["result"]["isError"], false);
    let packet: Value = serde_json::from_str(
        responses[3]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(packet["fleet_health"]["governor"]["state"].is_string());
    assert_eq!(packet["drift"]["tools"]["status"], "skipped");
    assert!(packet["prioritized_recommendations"].is_array());
    assert_eq!(responses[4]["error"]["code"], -32602);
    assert_eq!(responses[5]["error"]["code"], -32602);
    assert_eq!(responses[6]["result"]["isError"], false);
    let packet: Value = serde_json::from_str(
        responses[6]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(packet["drift"]["tools"]["status"], "insufficient_hosts");
    assert_eq!(responses[7]["error"]["code"], -32602);
    assert_eq!(responses[8]["result"]["isError"], false);
    let decisions: Value = serde_json::from_str(
        responses[8]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(decisions["items"].is_array());
    assert!(decisions["attention_budget"]["total_interruptions"].is_number());
    let doctor: Value = serde_json::from_str(
        responses[11]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(doctor["outcome"], "fail");
    assert!(doctor["checks"].as_array().unwrap().contains(&json!({
        "id": "tailscale", "outcome": "fail"
    })));
    assert_eq!(responses[9]["error"]["code"], -32602);
    let workers: Value = serde_json::from_str(
        responses[14]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(workers["total_workers"].is_number());
    assert!(workers["lifecycle_counts"].is_object());
    assert!(workers["workers"].is_array());
    assert_eq!(responses[15]["error"]["code"], -32602);
    let proposals: Value = serde_json::from_str(
        responses[16]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(responses[16]["result"]["isError"], false);
    assert!(proposals["proposal_count"].is_number());
    assert!(proposals["by_status"].is_object());
    assert_eq!(responses[17]["error"]["code"], -32602);
    assert!(child.wait().unwrap().success());
    assert_eq!(fs::read_to_string(config_path).unwrap(), config);

    let ssh = bin.join("ssh");
    fs::write(
        &ssh,
        "#!/bin/sh\nprintf 'os\tLinux\narch\tx86_64\nhostname\tfixture-private-peer\n'\n",
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        fixture.0.join("fleet.yaml"),
        format!(
            "{config}  peer: {{profile: station, connection: {{kind: ssh, identity: fixture-peer}}}}\n"
        ),
    )
    .unwrap();
    let mut child = fixture
        .command()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .args(["mcp", "--config", "fleet.yaml"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        json!({"jsonrpc":"2.0", "id":1, "method":"tools/call",
            "params":{"name":"keel_advise", "arguments":{}}})
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    let packet = response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!packet.contains("fixture-private-"));
    let packet: Value = serde_json::from_str(packet).unwrap();
    assert_eq!(packet["drift"]["tools"]["status"], "compared");
    assert!(!fixture.0.join("unexpected-quota").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn status_inspect_and_cli_doctor_share_the_two_slot_fleet_budget() {
    use std::time::{Duration, Instant};
    let fixture = Fixture::new();
    let bin = fixture.0.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::write(
        fixture.0.join("fleet.yaml"),
        r#"
schema_version: '2'
rung: 3
hosts:
  local: {profile: laptop, connection: {kind: local}}
  one: {profile: station, connection: {kind: ssh, identity: fixture-one}}
  two: {profile: station, connection: {kind: ssh, identity: fixture-two}}
  three: {profile: station, connection: {kind: ssh, identity: fixture-three}}
"#,
    )
    .unwrap();
    for (name, script) in [
        (
            "sh",
            r#"#!/bin/sh
case "$2" in
  *active_workers*)
    if [ "${SLOW_DOCTOR_STATUS:-}" = 1 ]; then exec /bin/sleep 30; fi
    printf 'hostname\tfixture-private\nos\tLinux\narch\tx86_64\npsi_some_avg10\t24\nswap_proc\t7654321\t1048576\tfixture-private-command\n'
    if [ "${FIXTURE_DOCTOR_SWAP:-}" = 1 ]; then printf 'swap_used_bytes\t8589934592\n'; fi
    ;;
  *dedicated_unprivileged*)
    printf called >> "$HOME/local-isolation"
    printf 'dedicated_unprivileged\n' ;;
  'exec "$@"') exit 0 ;;
  *'df -PkT /tmp'*) printf 'not_applicable\n' ;;
esac
"#,
        ),
        (
            "ssh",
            r#"#!/bin/sh
printf '%s\n' called >> "$HOME/remote-isolation"
printf '%s\n' 'fixture-raw-timeout /fixture/timeout sk-fixture-timeout' >&2
exec 9>>"$HOME/slot-one"
if ! /usr/bin/flock -n 9; then
    exec 8>>"$HOME/slot-two"
    if ! /usr/bin/flock -n 8; then printf exceeded >> "$HOME/overlap"; exit 1; fi
    printf two >> "$HOME/two-slots"
fi
exec /bin/sleep 30
"#,
        ),
        (
            "quota-axi",
            "#!/bin/sh\nprintf unexpected >> provider-called\nexit 99\n",
        ),
    ] {
        let path = bin.join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let two_slots = fixture.0.join("two-slots");
    let remote_isolation = fixture.0.join("remote-isolation");
    for tool in ["keel_status", "keel_inspect"] {
        if two_slots.exists() {
            fs::remove_file(&two_slots).unwrap();
            fs::remove_file(&remote_isolation).unwrap();
        }
        let started = Instant::now();
        let mut child = fixture
            .command()
            .args(["mcp", "--config", "fleet.yaml"])
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            json!({
                "jsonrpc":"2.0", "id":1, "method":"tools/call",
                "params":{"name":tool, "arguments":{}}
            })
        )
        .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5), "{tool}");
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        for stream in [&output.stdout, &output.stderr] {
            let stream = String::from_utf8_lossy(stream);
            for marker in [
                "fixture-private",
                "7654321",
                "fixture-raw-timeout",
                "/fixture/timeout",
                "sk-fixture-timeout",
            ] {
                assert!(!stream.contains(marker), "{tool} disclosed {marker}");
            }
        }
        let report: Value = serde_json::from_str(text).unwrap();
        let rows = report["hosts"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows[0]["status"],
            if tool == "keel_status" {
                "partial"
            } else {
                "measured"
            }
        );
        if tool == "keel_status" {
            assert!(rows[0]["metrics"]["swap_used_bytes"].is_null());
            assert_eq!(
                rows[0]["metrics"]["swap_attribution"]["psi_some_avg10"],
                24.0
            );
        }
        assert_eq!(
            fs::read_to_string(&remote_isolation)
                .unwrap()
                .lines()
                .count(),
            2
        );
        assert!(rows[1..].iter().all(|row| row["status"] == "timed_out"));
        assert!(two_slots.is_file(), "expected both slots in use for {tool}");
        assert!(!fixture.0.join("overlap").exists());
        assert!(!fixture.0.join("provider-called").exists());
    }
    fs::remove_file(&two_slots).unwrap();
    fs::remove_file(&remote_isolation).unwrap();
    let started = Instant::now();
    let output = fixture
        .command()
        .args(["doctor", "--config", "fleet.yaml", "--json"])
        .env("FIXTURE_DOCTOR_SWAP", "1")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output()
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5), "CLI Doctor");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let swap = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["id"] == "swap")
        .unwrap();
    let hint = swap["fix_hint"].as_str().unwrap();
    assert!(hint.contains("sampled holder `fixture-private-command`"));
    assert!(!hint.contains("top"));
    let rows = report["host_checks"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    for row in rows {
        if row["host"] == "local" {
            assert_eq!(row["isolation_posture"], "dedicated_unprivileged");
        } else {
            assert_eq!(row["status"], "timed_out");
        }
    }
    assert!(
        two_slots.is_file(),
        "Doctor must independently use both slots"
    );
    assert!(!fixture.0.join("overlap").exists());
    assert!(!fixture.0.join("provider-called").exists());

    let local_isolation = fixture.0.join("local-isolation");
    assert_eq!(
        fs::read_to_string(&remote_isolation)
            .unwrap()
            .lines()
            .count(),
        2
    );
    fs::remove_file(&local_isolation).unwrap();
    fs::remove_file(&remote_isolation).unwrap();
    let started = Instant::now();
    let output = fixture
        .command()
        .args(["doctor", "--config", "fleet.yaml", "--json"])
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("SLOW_DOCTOR_STATUS", "1")
        .output()
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "Doctor deadline"
    );
    let report = value(&output);
    let rows = report["host_checks"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|row| row["status"] == "timed_out"));
    assert!(!local_isolation.exists());
    assert!(!remote_isolation.exists());
    assert!(!fixture.0.join("provider-called").exists());
}

#[test]
fn diagnostic_tool_errors_do_not_return_private_configuration_paths() {
    let fixture = Fixture::new();
    let private_path = "fixture-private-missing-sk-fixture-config.yaml";
    let mut calls = String::new();
    for (id, name) in [
        "keel_status",
        "keel_doctor",
        "keel_inspect",
        "keel_governor_status",
        "keel_advise",
        "keel_decisions",
        "keel_housekeep",
    ]
    .iter()
    .enumerate()
    {
        use std::fmt::Write as _;
        writeln!(
            calls,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":name,"arguments":{}}})
        )
        .unwrap();
        writeln!(
            calls,
            "{}",
            json!({"jsonrpc":"2.0","id":id + 7,"method":"tools/call",
            "params":{"name":name,"arguments":{"fixture-private-command": "sk-fixture-args"}}})
        )
        .unwrap();
    }
    let reply = fixture.run(&["mcp", "--config", private_path], calls.as_bytes());
    assert!(reply.status.success());
    let text = String::from_utf8(reply.stdout).unwrap();
    for stream in [
        text.as_str(),
        String::from_utf8_lossy(&reply.stderr).as_ref(),
    ] {
        for marker in [
            private_path,
            "fixture-private-command",
            "sk-fixture-args",
            "No such file",
        ] {
            assert!(
                !stream.contains(marker),
                "diagnostic error disclosed {marker}"
            );
        }
    }
    let responses: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses.len(), 14);
    for (id, [tool_reply, protocol_reply]) in responses.as_chunks::<2>().0.iter().enumerate() {
        let diagnostic = if id == 1 {
            json!({"outcome": "fail", "checks": [{"id": "fleet_config", "outcome": "fail"}]})
        } else {
            json!({"error": "Diagnostic unavailable"})
        };
        assert_eq!(
            *tool_reply,
            json!({"jsonrpc":"2.0", "id":id, "result":{
                "isError":true, "content":[{"type":"text", "text":diagnostic.to_string()}]
            }})
        );
        assert_eq!(
            *protocol_reply,
            json!({"jsonrpc":"2.0", "id":id + 7,
                "error":{"code":-32602, "message":"Invalid params"}
            })
        );
    }
}

#[test]
fn ring_rotates_and_preserves_private_key_policy_signal() {
    let fixture = Fixture::new();
    let ring = fixture.0.join("ring.jsonl");
    let mut old = String::new();
    for index in 0..200 {
        use std::fmt::Write as _;
        writeln!(
            old,
            "{}",
            json!({
                "event": "stop",
                "payload": {"index": index},
                "prior_decision": "allow",
            })
        )
        .unwrap();
    }
    fs::write(&ring, old).unwrap();
    let output = fixture.run(
        &["hook", "pre-tool", "--ring-buffer", "ring.jsonl"],
        &shell(
            "echo '-----BEGIN PRIVATE KEY-----\nfixture-sensitive-body\n-----END PRIVATE KEY-----'",
        ),
    );
    assert_eq!(output.status.code(), Some(2));
    let recorded = fs::read_to_string(&ring).unwrap();
    assert!(!recorded.contains("fixture-sensitive-body"));
    assert_eq!(recorded.lines().count(), 200);
    let first: Value = serde_json::from_str(recorded.lines().next().unwrap()).unwrap();
    assert_eq!(first["payload"]["index"], 1);
    let output = fixture.run(
        &["replay", "hooks", "--fixture", "ring.jsonl", "--json"],
        b"",
    );
    assert!(output.status.success());
    let report = value(&output);
    assert_eq!(report["unchanged"], 200);
    assert_eq!(report["blocked"], 1);

    let payload = json!({"command": ["printf", "-----BEGIN PRIVATE KEY-----", "fixture-array-body", "-----END PRIVATE KEY-----"]});
    let output = fixture.run(
        &["hook", "pre-tool", "--ring-buffer", "ring.jsonl"],
        payload.to_string().as_bytes(),
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(
        !fs::read_to_string(&ring)
            .unwrap()
            .contains("fixture-array-body")
    );

    fs::write(
        &ring,
        "unrelated content
",
    )
    .unwrap();
    let output = fixture.run(
        &["hook", "pre-tool", "--ring-buffer", "ring.jsonl"],
        &shell("git status"),
    );
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        fs::read_to_string(ring).unwrap(),
        "unrelated content
"
    );
}

#[test]
fn replay_handles_missing_baselines_and_rejects_oversized_fixtures() {
    let fixture = Fixture::new();
    let ring = fixture.0.join("ring.jsonl");
    fs::write(&ring, "{\"event\":\"stop\",\"payload\":{}}\n").unwrap();
    let args = ["replay", "hooks", "--fixture", "ring.jsonl", "--json"];
    let output = fixture.run(&args, b"");
    assert!(output.status.success());
    let report = value(&output);
    assert_eq!(report["no_prior_decision"], 1);
    assert_eq!(report["diffs"][0]["prior_decision"], Value::Null);
    fs::OpenOptions::new()
        .write(true)
        .open(ring)
        .unwrap()
        .set_len(4 * 1024 * 1024 + 1)
        .unwrap();
    let output = fixture.run(&args, b"");
    assert!(!output.status.success());
    assert_eq!(value(&output)["error"], "hook fixture exceeds 4 MiB");
}

#[test]
fn mcp_rejects_an_oversized_line_and_resumes_at_the_next_message() {
    let fixture = Fixture::new();
    let mut input = vec![b' '; 256 * 1024 + 4096];
    input.extend_from_slice(b"\n{\n");
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":7,"method":"ping"})).unwrap();
    let output = fixture.run(&["mcp"], &input);
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let lines: Vec<Value> = BufReader::new(output.stdout.as_slice())
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["error"]["code"], -32700);
    assert_eq!(lines[1]["error"]["code"], -32700);
    assert_eq!(lines[2]["id"], 7);
    assert_eq!(lines[2]["result"], json!({}));
}
