use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use keel::{schema, setup_hub};
use serde_json::{Value, json};

const FLEET: &str = "schema_version: '2'
rung: 2
hosts:
  local: {profile: laptop, connection: {kind: local}}
  station: {profile: station, connection: {kind: ssh, identity: station.example}}
";

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "keel-spec32-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn write(&self, name: &str, data: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_keel"));
        cmd.current_dir(&self.0)
            .env("KEEL_TEST_HOME", &self.0)
            .env("HOME", &self.0)
            .env_remove("XDG_CONFIG_HOME");
        cmd
    }

    fn json(&self, args: &[&str]) -> Value {
        let result = self.command().args(args).arg("--json").output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&result.stdout).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn local_stories_merge_otlp_and_sessions_without_disclosing_inputs() {
    let home = Home::new();
    let empty = home.json(&["traces", "list"]);
    assert_eq!(empty["source_backend"], "local");
    assert_eq!(empty["analytics"]["total_traces"], 0);
    assert_eq!(empty["analytics"]["loop_rate"], 0.0);
    let otlp = json!({"resourceSpans":[{
        "resource":{"attributes":[{"key":"service.name","value":{"stringValue":"runner"}}]},
        "scopeSpans":[{"spans":[
            {"traceId":"abc","spanId":"span-a","name":"tool","startTimeUnixNano":"1000000","endTimeUnixNano":"4000000",
             "attributes":[{"key":"gen_ai.tool.name","value":{"stringValue":"edit"}},{"key":"gen_ai.request.model","value":{"stringValue":"example-model"}}],
             "input":"token=private-marker","unknown":42},
            {"traceId":"abc","name":"answer","startTimeUnixNano":"4000000","endTimeUnixNano":"9000000"}
        ]}]
    }]});
    home.write(".keel/traces/spans.jsonl", &format!("broken\n{otlp}\n"));
    home.write(".claude/projects/example/session-one.jsonl", &format!("{}\n{}\n",
        json!({"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"content":"password=private-marker"}}),
        json!({"type":"assistant","timestamp":"2026-01-01T00:00:01Z","message":{"content":"private-marker"}})));
    home.write("outside", r#"{"trace_id":"outside","name":"answer"}"#);
    symlink(
        home.0.join("outside"),
        home.0.join(".keel/traces/link.jsonl"),
    )
    .unwrap();
    let list = home.json(&["traces", "list"]);
    assert_eq!(list["analytics"]["total_traces"], 2);
    assert!(!list.to_string().contains("private-marker"));
    let story = home.json(&["traces", "show", "abc"]);
    assert_eq!(story["steps"].as_array().unwrap().len(), 2);
    assert_eq!(story["duration_ms"], 8);
    assert_eq!(story["harness"], "runner");
    assert_eq!(story["model"], "example-model");
    assert!(!story.to_string().contains("private-marker"));
    let session = list["traces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["harness"] == "claude")
        .unwrap();
    let story = home.json(&["traces", "show", session["trace_id"].as_str().unwrap()]);
    assert_eq!(story["steps"].as_array().unwrap().len(), 2);
    assert_eq!(story["duration_ms"], 1000);
    assert!(!story.to_string().contains("private-marker"));
}

#[test]
fn loops_and_analytics_use_the_selected_traces_and_normalized_failures() {
    let home = Home::new();
    let mut records = String::new();
    for (i, tool) in ["edit", "cargo test", "edit", "cargo test"]
        .iter()
        .enumerate()
    {
        let row = json!({"trace_id":"cycle","project":"alpha","harness":"claude","model":"model-a",
            "name":tool,"tool":tool,"start_ms":i*300,"duration_ms":300,
            "status":if i%2==1 {"ERROR"} else {"OK"},
            "error":if i%2==1 {format!("failed at line {i}")} else {String::new()}});
        records.push_str(&format!("{row}\n"));
    }
    for (id, duration) in [("a", 100), ("b", 2100), ("c", 4800)] {
        records.push_str(&format!("{}\n",json!({"trace_id":id,"name":"answer","duration_ms":duration,"harness":"codex","model":"model-b","status":"OK"})));
    }
    home.write(".keel/traces/runs.jsonl", &records);
    let list = home.json(&["traces", "list"]);
    let analytics = &list["analytics"];
    assert_eq!(analytics["total_traces"], 4);
    assert_eq!(analytics["loop_rate"], 0.25);
    assert_eq!(analytics["error_count"], 1);
    assert_eq!(analytics["error_rate"], 0.25);
    assert_eq!(analytics["p50_duration_ms"], 1200);
    assert_eq!(analytics["p95_duration_ms"], 4800);
    assert_eq!(
        analytics["top_failing_tools"],
        json!([{"tool":"cargo test","count":2}])
    );
    assert!(
        analytics["by_harness"]
            .as_array()
            .unwrap()
            .contains(&json!({"harness":"claude","count":1,"loop_count":1}))
    );
    assert!(
        analytics["by_model"]
            .as_array()
            .unwrap()
            .contains(&json!({"model":"model-b","count":3}))
    );
    let filtered = home.json(&["traces", "list", "--project", "alpha"]);
    assert_eq!(filtered["analytics"]["loop_rate"], 1.0);
    let story = home.json(&["traces", "show", "cycle"]);
    for row in [&story, &filtered["traces"][0]] {
        assert_eq!(row["loop_fingerprint"]["kind"], "alternating_cycle");
        assert_eq!(
            row["loop_fingerprint"]["cycle_tools"],
            json!(["edit", "cargo test"])
        );
        assert_eq!(row["loop_fingerprint"]["repeated_count"], 2);
        assert_eq!(row["arize_loop_warning"], true);
    }
}

#[test]
fn catalog_and_bootstrap_preview_match_the_backed_up_manifest() {
    let home = Home::new();
    home.write("fleet.yaml", FLEET);
    let config = home.0.join("fleet.yaml");
    let catalog = home.json(&["tracing", "backends"]);
    let state = setup_hub::inspect_state(Some(&config), Some(&home.0)).unwrap();
    assert_eq!(
        serde_json::to_value(state).unwrap()["tracing"]["available_backends"],
        catalog
    );
    for (id, port) in [
        ("local", 7420),
        ("keel-hub", 4318),
        ("langfuse", 3000),
        ("phoenix", 6006),
        ("mlflow", 5000),
        ("otlp", 4318),
    ] {
        let recipe = catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap();
        assert_eq!(recipe["default_port"], port);
        assert!(recipe["prerequisites_met"].is_boolean());
        let checks = recipe["prerequisites"].as_array().unwrap();
        assert_eq!(checks.len(), recipe["requires"].as_array().unwrap().len());
        for check in checks {
            assert_eq!(
                check["present"],
                !recipe["missing_prerequisites"]
                    .as_array()
                    .unwrap()
                    .contains(&check["name"])
            );
        }
        let preview = home.json(&[
            "tracing",
            "bootstrap",
            "--backend",
            id,
            "--config",
            "fleet.yaml",
        ]);
        assert!(preview.get("rendered_yaml").is_none());
        let snippet: serde_yaml_ng::Value =
            serde_yaml_ng::from_str(preview["tracing_yaml"].as_str().unwrap()).unwrap();
        let tracing = &snippet["topology"]["tracing"];
        assert_eq!(tracing["port"].as_u64(), Some(port));
        assert_eq!(tracing["engine"], id);
        if id == "keel-hub" {
            assert_eq!(tracing["bind_mode"], "tailnet-only");
        }
    }
    let mut args = vec![
        "tracing",
        "bootstrap",
        "--backend",
        "langfuse",
        "--host",
        "station",
        "--config",
        "fleet.yaml",
        "--export-from",
        "local",
        "--dry-run",
    ];
    let preview = home.json(&args);
    assert_eq!(fs::read_to_string(&config).unwrap(), FLEET);
    assert!(preview.to_string().contains("docker compose"));
    args.pop();
    args.push("--apply");
    let result = home.json(&args);
    assert_eq!(result["applied"], true);
    assert_eq!(
        fs::read_to_string(result["receipt"]["backup_path"].as_str().unwrap()).unwrap(),
        FLEET
    );
    assert_eq!(
        keel::dispatch::sha256(&fs::read(&config).unwrap()),
        preview["config_sha256"]
    );
    let fleet = schema::load(&config).unwrap();
    let tracing = fleet.topology.tracing.unwrap();
    assert_eq!(tracing.primary_host, "station");
    assert!(tracing.export_from.contains("local"));
    assert_eq!(tracing.port, 3000);
}

#[test]
fn bootstrap_is_explicit_and_refuses_links_or_invalid_targets() {
    let home = Home::new();
    home.write("fleet.yaml", FLEET);
    symlink(home.0.join("fleet.yaml"), home.0.join("linked.yaml")).unwrap();
    for args in [
        vec!["--host", "../bad", "--config", "fleet.yaml"],
        vec!["--host", "missing", "--config", "fleet.yaml"],
        vec!["--config", "linked.yaml"],
        vec!["--config", "fleet.yaml", "--dry-run"],
        vec![
            "--config",
            "fleet.yaml",
            "--endpoint",
            "https://invalid@example.org",
        ],
        vec![],
    ] {
        let out = home
            .command()
            .args(["tracing", "bootstrap", "--backend", "phoenix", "--apply"])
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
    }
    assert_eq!(
        fs::read_to_string(home.0.join("fleet.yaml")).unwrap(),
        FLEET
    );
    let args = ["tracing", "bootstrap", "--backend", "future-store"];
    assert!(!home.command().args(args).output().unwrap().status.success());
    let result = home.json(
        &[
            args.as_slice(),
            &["--endpoint", "https://collector.example:4318"],
        ]
        .concat(),
    );
    assert_eq!(result["backend_id"], "future-store");
    assert!(
        result["tracing_yaml"]
            .as_str()
            .unwrap()
            .contains("engine: otlp")
    );
    assert!(!result.to_string().contains("collector.example"));
}

#[test]
fn loop_thresholds_and_changed_errors_are_distinct() {
    let home = Home::new();
    let mut rows = Vec::new();
    for (id, count) in [("four", 4), ("five", 5)] {
        rows.push(json!({"trace_id":id,"spans":vec![json!({"tool":"edit"});count]}));
    }
    for (id, pct) in [("forty", 40), ("over", 41)] {
        rows.push(
            json!({"trace_id":id,"duration_ms":100,"spans":[{"name":"retry","duration_ms":pct}]}),
        );
    }
    rows.push(json!({"trace_id":"change","spans":[
        {"tool":"edit"},{"tool":"check","error":"syntax error"},{"tool":"edit"},{"tool":"check","error":"file missing"}
    ]}));
    rows.push(json!({"trace_id":"reported","arize_loop_warning":true}));
    rows.push(json!({"trace_id":"redact","project":"token=private-marker","model":"Bearer private-marker",
        "spans":[{"tool":"password=private-marker","status":"ERROR","spanId":"sk-private-marker","error":"private-marker"}]}));
    home.write(".keel/traces/data.jsonl", &json!(rows).to_string());
    let list = home.json(&["traces", "list"]);
    assert!(!list.to_string().contains("private-marker"));
    let find = |id: &str| {
        list["traces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["trace_id"] == id)
            .unwrap()
    };
    for id in ["four", "forty", "change"] {
        assert_eq!(find(id)["loop_fingerprint"]["detected"], false, "{id}");
        assert_eq!(find(id)["arize_loop_warning"], false);
    }
    assert_eq!(find("five")["loop_fingerprint"]["kind"], "tool_thrash");
    assert_eq!(
        find("over")["loop_fingerprint"]["kind"],
        "consecutive_retry"
    );
    assert_eq!(find("reported")["arize_loop_warning"], true);
    assert!(
        !home
            .json(&["traces", "show", "redact"])
            .to_string()
            .contains("private-marker")
    );
}

#[test]
fn external_readers_tolerate_envelopes_and_keep_mlflow_credentials_isolated() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    let home = Home::new();
    for (engine, route, code, body, status) in [
        (
            "langfuse",
            "/api/public/traces?",
            200,
            json!({"data":[{"id":"external","observations":[{"type":"TOOL","name":"edit","level":"ERROR"}],"future":true}]}),
            "ok",
        ),
        (
            "phoenix",
            "/v1/projects/default/traces?",
            200,
            json!({"data":[{"trace_id":"external","spans":[{"name":"edit","span_kind":"TOOL","status_code":"ERROR"}]}]}),
            "ok",
        ),
        (
            "otlp",
            "/v1/traces?",
            200,
            json!({"traces":[{"trace_id":"external","tool":"edit","error":true}]}),
            "ok",
        ),
        (
            "langfuse",
            "/api/public/traces?",
            401,
            json!({"message":"private-marker"}),
            "auth_required",
        ),
        (
            "phoenix",
            "/v1/projects/default/traces?",
            403,
            json!({}),
            "auth_required",
        ),
        ("otlp", "/v1/traces?", 401, json!({}), "auth_required"),
        ("otlp", "/v1/traces?", 503, json!({}), "unavailable"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        home.write("fleet.yaml",&format!("{FLEET}topology:\n  tracing: {{primary_host: local, engine: {engine}, port: {port}}}\n"));
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let headers: Vec<_> = BufReader::new(&conn)
                .lines()
                .map_while(Result::ok)
                .take_while(|s| !s.is_empty())
                .collect();
            assert!(
                headers[0].starts_with(&format!("GET {route}")),
                "{}",
                headers[0]
            );
            assert!(
                !headers
                    .iter()
                    .any(|h| h.to_ascii_lowercase().starts_with("authorization:"))
            );
            let body = body.to_string();
            write!(
                conn,
                "HTTP/1.1 {code} Reply\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let output = home
            .command()
            .env("KEEL_MLFLOW_USERNAME", "reader")
            .env("KEEL_MLFLOW_PASSWORD", "private-marker")
            .args(["traces", "list", "--config", "fleet.yaml", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["source_backend"], engine);
        assert_eq!(report["status"], status, "{engine}");
        assert!(!report.to_string().contains("private-marker"));
        if status == "auth_required" {
            let hint = report["setup_hint"].as_str().unwrap().to_ascii_lowercase();
            assert!(hint.contains(engine));
            assert!(!hint.contains("mlflow") && !hint.contains("tracing auth init"));
        }
        if status == "ok" {
            assert_eq!(report["traces"][0]["trace_id"], "external");
            assert_eq!(report["analytics"]["error_count"], 1);
        }
        server.join().unwrap();
    }
}

#[test]
fn hub_has_an_explicit_loopback_only_json_receiver() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::process::Stdio;
    let home = Home::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    home.write(
        "fleet.yaml",
        &format!(
            "{FLEET}topology:\n  tracing: {{primary_host: local, engine: keel-hub, port: {}}}\n",
            address.port()
        ),
    );
    let args = ["tracing", "hub", "--config", "fleet.yaml"];
    assert_eq!(home.json(&args)["applied"], false);
    drop(listener);
    let mut child = home
        .command()
        .args(args)
        .args(["--apply", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let result = (|| -> std::io::Result<String> {
        let mut stream = TcpStream::connect(address)?;
        let body = json!({"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"received","name":"private-marker user prompt","tool":"cargo test","input":"private-marker","attributes":[{"key":"error.message","value":{"stringValue":"private-marker"}}]}]}]}]}).to_string();
        write!(
            stream,
            "POST /v1/traces HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        Ok(response)
    })();
    let online = home.json(&["tracing", "status", "--config", "fleet.yaml"]);
    let _ = child.kill();
    child.wait().unwrap();
    assert_eq!(online["healthy"], true);
    assert_eq!(online["collector"]["health"]["http_status"], 200);
    let offline = home.json(&["tracing", "status", "--config", "fleet.yaml"]);
    assert_eq!(offline["healthy"], false);
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["bind"],
        address.to_string()
    );
    assert!(result.unwrap().starts_with("HTTP/1.1 200"));
    let list = home.json(&["traces", "list", "--config", "fleet.yaml"]);
    assert_eq!(list["source_backend"], "keel-hub");
    assert_eq!(list["traces"][0]["trace_id"], "received");
    for entry in fs::read_dir(home.0.join(".keel/traces")).unwrap() {
        assert!(
            !fs::read_to_string(entry.unwrap().path())
                .unwrap()
                .contains("private-marker")
        );
    }
}

#[test]
fn bounded_scan_ignores_oversize_tail_and_symlinked_directories() {
    let home = Home::new();
    home.write("fleet.yaml", FLEET);
    let span = json!({"trace_id":"first","tool":"edit"});
    let records = format!(
        "{}\n{}\n{}",
        vec![span.to_string(); 257].join("\n"),
        " ".repeat(1024 * 1024),
        json!({"trace_id":"tail","tool":"ignored"})
    );
    home.write(".keel/traces/limit.jsonl", &records);
    let report = home.json(&["traces", "list", "--config", "fleet.yaml"]);
    assert_eq!(report["analytics"]["total_traces"], 1);
    assert_eq!(report["traces"][0]["span_count"], 256);
    let other = Home::new();
    symlink(home.0.join(".keel"), other.0.join(".keel")).unwrap();
    assert_eq!(
        other.json(&["traces", "list"])["analytics"]["total_traces"],
        0
    );
}

#[test]
fn bootstrap_preserves_unrelated_policy_and_rejects_a_stale_preview() {
    let home = Home::new();
    home.write("fleet.yaml",&format!("{FLEET}topology:\n  tracing: {{engine: mlflow, primary_host: station, port: 5001, ui_url: 'https://previous.example', export_from: [local], spool_max_mb: 15}}\n"));
    let path = home.0.join("fleet.yaml");
    let mut plan = keel::trace_backends::bootstrap_plan("phoenix", None, Some(&path)).unwrap();
    let preview = serde_json::to_value(&plan).unwrap();
    let snippet: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(preview["tracing_yaml"].as_str().unwrap()).unwrap();
    let result = &snippet["topology"]["tracing"];
    assert_eq!(result["port"], 6006);
    assert_eq!(result["spool_max_mb"], 15);
    assert_eq!(result["export_from"][0], "local");
    assert!(result["ui_url"].is_null());
    assert!(!preview.to_string().contains("5001"));
    home.write("fleet.yaml", FLEET);
    assert!(plan.apply().is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), FLEET);
}

const SPLIT: &str = "topology:
  tracing:
    primary_host: station
    engine: mlflow
    port: 5001
    ingest_url: https://ingest.example
    ui_url: https://view.example
    redactor_port: 5052
    experiment_id: old
    remote_state_dir: /srv/private-marker
    export_from: [local]
";

#[test]
fn setup_round_trips_split_routes_and_drops_stale_backend_settings() {
    let fleet = format!("{FLEET}{SPLIT}").replace(
        "profile: station,",
        "profile: station, tracing_endpoint: 'http://station.example:5001',",
    );
    let render = |engine: &str, endpoint: &str, exporters: Value| {
        let request = serde_json::from_value(
            json!({"engine":engine,"primary_host":"station","endpoint":endpoint,
            "experiment_id":"old","export_from":exporters}),
        )
        .unwrap();
        setup_hub::render_tracing_setup(Some(&fleet), &request)
            .and_then(|yaml| schema::parse(&yaml))
    };
    for endpoint in [
        "http://station.example:5001",
        "http://station.example:5002",
        "https://ingest.example",
    ] {
        let result = render("mlflow", endpoint, json!(["local"]))
            .unwrap()
            .topology
            .tracing
            .unwrap();
        assert_eq!(result.ingest_url.as_deref(), Some("https://ingest.example"));
        assert_eq!(result.ui_url.as_deref(), Some("https://view.example"));
    }
    for engine in ["local", "phoenix", "langfuse", "keel-hub", "otlp"] {
        let updated = render(engine, "http://station.example:5001", json!(["local"])).unwrap();
        let t = updated.topology.tracing.unwrap();
        assert!(
            t.ingest_url.is_none()
                && t.ui_url.is_none()
                && t.redactor_port.is_none()
                && t.experiment_id.is_none()
        );
        assert_eq!(t.port, t.backend.default_port());
        assert_ne!(
            updated.hosts[&t.primary_host].tracing_endpoint.as_deref(),
            Some("http://station.example:5001")
        );
        if engine == "local" {
            assert_eq!(t.primary_host, "local");
            assert!(t.export_from.is_empty());
            assert_eq!(t.bind_mode, schema::TracingBindMode::Loopback);
        }
    }
    assert!(render("phoenix", "https://new.example", json!(["station"])).is_err());
    assert!(render("local", "https://ingest.example", json!(["unknown"])).is_err());
    assert!(render("local", "https://ingest.example", json!(["station"])).is_err());
}

#[test]
fn bootstrap_discovers_the_same_config_and_only_previews_tracing() {
    let home = Home::new();
    let config = ".config/keel/fleet.yaml";
    home.write(config, &format!("{FLEET}{SPLIT}"));
    let args = ["tracing", "bootstrap", "--backend", "mlflow"];
    let preview = home.json(&[&args[..], &["--dry-run"]].concat());
    assert_eq!(preview["primary_host"], "station");
    let text = home.command().args(args).arg("--dry-run").output().unwrap();
    let human = String::from_utf8(text.stdout).unwrap();
    assert!(human.contains(preview["config_sha256"].as_str().unwrap()));
    let result = home.json(&[&args[..], &["--apply", "--config", config]].concat());
    assert_eq!(
        result["receipt"]["applied_yaml_sha256"],
        preview["config_sha256"]
    );
    assert_eq!(result["tracing_yaml"], preview["tracing_yaml"]);
    for output in [human, preview.to_string(), result.to_string()] {
        for private in [
            "station.example",
            "private-marker",
            "ingest.example",
            "view.example",
            "identity:",
            "hosts:",
        ] {
            assert!(!output.contains(private), "{output}");
        }
    }
    assert!(
        fs::read_to_string(home.0.join(config))
            .unwrap()
            .contains("private-marker")
    );
}

#[test]
fn remote_hub_never_substitutes_local_sessions_or_files() {
    let home = Home::new();
    home.write(
        "fleet.yaml",
        &format!("{FLEET}topology:\n  tracing: {{primary_host: station, engine: keel-hub}}\n"),
    );
    home.write(
        ".keel/traces/local.jsonl",
        r#"{"trace_id":"laptop","tool":"edit"}"#,
    );
    home.write(
        ".claude/projects/demo/chat.jsonl",
        r#"{"type":"user","message":{"content":"hello"}}"#,
    );
    assert_eq!(
        home.json(&["traces", "list"])["analytics"]["total_traces"],
        2
    );
    for args in [vec!["traces", "list"], vec!["traces", "show", "laptop"]] {
        let value = home.json(&[args.as_slice(), &["--config", "fleet.yaml"]].concat());
        assert_eq!(value["source_backend"], "keel-hub");
        assert_eq!(value["status"], "unavailable");
        assert!(!value.to_string().contains("laptop"));
    }
    let status = home.json(&["tracing", "status", "--config", "fleet.yaml"]);
    assert_eq!(status["healthy"], false);
    assert_eq!(status["reader_status"], "unavailable");
    assert!(status["collector"]["ready"].is_object() && status["collector"]["health"].is_object());
    assert!(!status["warnings"].as_array().unwrap().is_empty());
}

#[test]
fn reconciliation_respects_backend_services_and_wire_formats() {
    let home = Home::new();
    for engine in ["local", "keel-hub", "phoenix", "langfuse", "otlp", "mlflow"] {
        let placement = if engine == "local" {
            "primary_host: local, bind_mode: loopback"
        } else {
            "primary_host: station, export_from: [local], ingest_url: 'https://sink.example'"
        };
        home.write(
            "fleet.yaml",
            &format!("{FLEET}topology:\n  tracing: {{engine: {engine}, {placement}}}\n"),
        );
        let plan = home.json(&["plan", "--config", "fleet.yaml"]);
        let actions = plan["actions"].as_array().unwrap();
        let content = |name: &str| {
            actions
                .iter()
                .find(|a| a["path"].as_str().unwrap().ends_with(name))
                .and_then(|a| a["content"].as_str())
                .unwrap_or_default()
        };
        if engine == "local" {
            assert!(
                !actions
                    .iter()
                    .any(|a| a["path"].as_str().unwrap().contains("/tracing-"))
            );
            continue;
        }
        let exporter = content("tracing-exporter.env");
        assert!(exporter.contains("https://sink.example"));
        assert!(content("tracing-server.env").contains(&format!("KEEL_TRACING_ENGINE={engine}\n")));
        let unit = content("io.keel.tracing-server.plist");
        assert_eq!(unit.contains("otelcol"), engine == "otlp");
        assert_eq!(plan.to_string().contains("mlflow"), engine == "mlflow");
        if engine == "keel-hub" {
            assert!(
                unit.contains("keel</string>")
                    && unit.contains("hub</string>")
                    && unit.contains("--apply")
            );
            let hub = schema::parse(content("tracing-hub.yaml")).unwrap();
            assert_eq!(hub.topology.tracing.unwrap().port, 4318);
            assert!(exporter.contains("http/json"));
            assert!(!plan.to_string().contains("protobuf"));
            assert!(content("codex-otel-snippet.toml").is_empty());
        } else {
            assert!(exporter.contains("http/protobuf"));
            let route = if engine == "langfuse" {
                "/api/public/otel/v1/traces"
            } else {
                "/v1/traces"
            };
            assert!(
                content("codex-otel-snippet.toml")
                    .contains(&format!("https://sink.example{route}"))
            );
        }
    }
}

#[test]
fn session_list_and_story_share_structured_tool_names_and_ignore_outputs() {
    let home = Home::new();
    for (id, tools) in [
        (
            "different",
            vec!["bash", "edit", "cargo test", "read", "write"],
        ),
        ("cycle", vec!["edit", "cargo test", "edit", "cargo test"]),
    ] {
        let body=tools.iter().map(|tool|format!("{}\n{}\n",
            json!({"type":"response_item","payload":{"type":"function_call","name":tool,"arguments":"private-marker"}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","output":"private-marker"}}))).collect::<String>();
        home.write(&format!(".codex/sessions/{id}.jsonl"), &body);
    }
    let list = home.json(&["traces", "list"]);
    assert_eq!(list["analytics"]["total_traces"], 2);
    assert_eq!(list["analytics"]["loop_count"], 1);
    for row in list["traces"].as_array().unwrap() {
        let story = home.json(&["traces", "show", row["trace_id"].as_str().unwrap()]);
        assert_eq!(row["loop_fingerprint"], story["loop_fingerprint"]);
        assert_eq!(row["max_consecutive_tool_calls"], 1);
        assert_eq!(row["state"], "unknown");
        assert!(!story.to_string().contains("private-marker"));
        if row["tool_calls"] == 4 {
            assert_eq!(
                story["loop_fingerprint"]["cycle_tools"],
                json!(["edit", "cargo test"])
            );
        } else {
            assert_eq!(story["tool_calls"], 5);
            assert_eq!(story["steps"][0]["label"], "bash");
        }
    }
}

#[test]
fn otlp_preview_preserves_binary_hooks_without_mlflow_headers() {
    let home = Home::new();
    let request = serde_json::from_value(json!({"primary_host":"local","engine":"otlp",
        "enabled_agents":["claude","codex","antigravity","kiro"]}))
    .unwrap();
    let plan =
        setup_hub::plan_tracing_setup(Some(&home.0.join("fleet.yaml")), Some(&home.0), request)
            .unwrap();
    assert_eq!(plan.agent_previews.len(), 4);
    for item in &plan.agent_previews {
        assert!(!item.snippet.to_ascii_lowercase().contains("mlflow"));
        assert!(!item.snippet.contains("--experiment-id"));
    }
}

#[test]
fn hub_exporter_defaults_to_the_tailnet_proxy_not_the_senders_loopback() {
    let home = Home::new();
    home.write("fleet.yaml", FLEET);
    home.json(&[
        "tracing",
        "bootstrap",
        "--backend",
        "keel-hub",
        "--config",
        "fleet.yaml",
        "--host",
        "local",
        "--export-from",
        "station",
        "--apply",
    ]);
    let plan = home.json(&["plan", "--config", "fleet.yaml"]);
    let exporter = plan["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["path"]
                .as_str()
                .unwrap()
                .ends_with("tracing-exporter.env")
        })
        .unwrap();
    assert!(
        exporter["content"]
            .as_str()
            .unwrap()
            .contains("https://local:4318/v1/traces")
    );
    let bad = home
        .command()
        .args([
            "tracing",
            "bootstrap",
            "--backend",
            "keel-hub",
            "--config",
            "fleet.yaml",
            "--host",
            "local",
            "--export-from",
            "station",
            "--endpoint",
            "http://127.0.0.1:8000",
        ])
        .output()
        .unwrap();
    assert!(!bad.status.success());
}

#[test]
fn trace_metadata_drops_free_form_span_names_and_private_tool_arguments() {
    let home = Home::new();
    home.write(
        ".keel/traces/metadata.jsonl",
        &json!({
            "trace_id":"filtered","skill":"xoxb-private-marker","project":"/srv/private-marker",
            "spans":[
                {"name":"private-marker","status":"ERROR","input":"private-marker"},
                {"name":"other","tool":"cargo test --private-marker"},
                {"name":"secret private-marker","tool":"cargo test"},
                {"name":"tool","tool":"xoxb-private-marker"},
                {"name":"error budget check"}
            ]
        })
        .to_string(),
    );
    for args in [vec!["traces", "list"], vec!["traces", "show", "filtered"]] {
        let result = home.json(&args);
        assert!(!result.to_string().contains("private-marker"), "{result}");
        let trace = if result["traces"].is_array() {
            &result["traces"][0]
        } else {
            &result
        };
        assert_eq!(trace["tool_calls"], 1);
        assert_eq!(trace["failing_tools"], json!({}));
    }
}

#[test]
fn session_synthesis_keeps_its_inventory_and_step_limits() {
    let home = Home::new();
    let calls =
        vec![json!({"type":"tool_use","name":"edit","input":{"text":"private-marker"}}); 257];
    let body = json!({"type":"assistant","message":{"content":calls}}).to_string();
    for i in 0..51 {
        home.write(&format!(".claude/projects/demo/run-{i}.jsonl"), &body);
    }
    let list = home.json(&["traces", "list", "--limit", "100"]);
    assert_eq!(list["analytics"]["total_traces"], 50);
    assert_eq!(list["analytics"]["loop_count"], 50);
    let row = &list["traces"][0];
    assert_eq!(row["tool_calls"], 256);
    let story = home.json(&["traces", "show", row["trace_id"].as_str().unwrap()]);
    assert_eq!(story["steps"].as_array().unwrap().len(), 256);
    assert!(!story.to_string().contains("private-marker"));
}
