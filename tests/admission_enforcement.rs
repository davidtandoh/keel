include!("support/interactive.rs");

fn invoke(fixture: &Fixture, flags: &[&str]) -> (i32, Value) {
    let output = fixture
        .command()
        .args(["run", "--json", "-w", "check"])
        .args(flags)
        .args(["--", "test-child", "literal $(exit 1); *", "--flag"])
        .output()
        .unwrap();
    let receipt = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    (output.status.code().unwrap(), receipt)
}

fn child_fixture() -> Fixture {
    let fixture = Fixture::new();
    fixture.executable(
        "test-child",
        r#"#!/bin/sh
printf '%s\n' "$@" > "$HOME/started"
echo output
exit 37
"#,
    );
    fixture
}

#[test]
fn run_passes_literal_arguments_and_propagates_child_status() {
    let fixture = child_fixture();
    let (code, receipt) = invoke(&fixture, &[]);
    assert_eq!(code, 37, "{receipt}");
    assert_eq!(
        receipt,
        json!({"admitted":true,"state":"GREEN","name":"check","exit_code":37})
    );
    assert_eq!(
        fs::read_to_string(fixture.root.join("started")).unwrap(),
        "literal $(exit 1); *\n--flag\n"
    );
}

#[test]
fn run_rejects_assume_yes_as_a_pressure_override() {
    let fixture = child_fixture();
    fixture.probe(97);
    let output = fixture
        .command()
        .args(["run", "-y", "--", "test-child"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(!fixture.root.join("started").exists());
}

#[test]
fn launch_errors_have_shell_exit_codes_and_json_receipts() {
    let fixture = child_fixture();
    fs::write(fixture.root.join("not-executable"), "no execute permission").unwrap();
    for (program, code) in [("./not-executable", 126), ("./missing", 127)] {
        let output = fixture
            .command()
            .args(["run", "--json", "--", program])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(receipt["admitted"], true);
        assert_eq!(receipt["exit_code"], code);
        assert!(receipt["error"].is_string());
    }
}

#[test]
fn run_refuses_before_launch_and_only_permits_the_requested_override() {
    for (ram, state, allowed) in [
        (88, "YELLOW", "--allow-yellow"),
        (97, "RED", "--override-governor"),
    ] {
        let fixture = child_fixture();
        fixture.probe(ram);
        let (code, receipt) = invoke(&fixture, &[]);
        assert_eq!(code, 75, "{receipt}");
        assert_eq!(receipt["state"], state);
        assert_eq!(receipt["admitted"], false);
        let error = receipt["error"].as_str().unwrap();
        assert!(
            error.contains("RAM") && error.contains("keel cleanup"),
            "{error}"
        );
        if state == "RED" {
            assert_eq!(invoke(&fixture, &["--allow-yellow"]).0, 75);
        }
        assert!(!fixture.root.join("started").exists());
        assert_eq!(invoke(&fixture, &[allowed]).0, 37);
        assert!(fixture.root.join("started").exists());
    }
}

#[test]
fn both_stop_flags_take_precedence_over_pressure_and_overrides() {
    for (paused, block_new) in [(true, false), (false, true)] {
        let fixture = child_fixture();
        let state = fixture.root.join(".keel");
        fs::create_dir(&state).unwrap();
        fs::write(
            state.join("control.json"),
            json!({
                "paused":paused, "block_new":block_new, "revoke_l3":false
            })
            .to_string(),
        )
        .unwrap();
        for flags in [&[][..], &["--allow-yellow"], &["--override-governor"]] {
            let (code, receipt) = invoke(&fixture, flags);
            assert_eq!(code, 125, "{receipt}");
            assert!(
                receipt["error"]
                    .as_str()
                    .unwrap()
                    .contains("control_stop_active")
            );
        }
        assert!(!fixture.root.join("started").exists());
    }
}

const STRICT: &str = "schema_version: '2'\nrung: 1\nhosts:\n  local:\n    profile: laptop\n    connection: {kind: local}\n    resources: {max_ram_used_percent: 40, red_ram_used_percent: 45}\n";

#[test]
fn run_uses_discovered_policy_and_explicit_config_wins() {
    let fixture = child_fixture();
    let dir = fixture.root.join(".config/keel");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("fleet.yaml"), STRICT).unwrap();
    let (code, receipt) = invoke(&fixture, &[]);
    assert_eq!(code, 75, "{receipt}");
    assert_eq!(receipt["state"], "RED");
    fs::write(
        fixture.root.join("other.yaml"),
        STRICT.replace("45", "95").replace("40", "85"),
    )
    .unwrap();
    assert_eq!(invoke(&fixture, &["--config", "other.yaml"]).0, 37);
}

#[cfg(feature = "ui")]
fn dispatch_plan(fixture: &Fixture, args: &[&str]) -> (Child, SocketAddr, String, Value) {
    fixture.stub_codex();
    fs::write(fixture.root.join("workspace/demo/gate"), "").unwrap();
    let (ui, addr) = fixture.ui(args, None);
    let secret = token(addr);
    let plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({"action_id":"job.dispatch","params":{
            "agent":"codex", "cwd":fixture.root.join("workspace/demo"), "prompt":"offline test"
        }}),
    );
    assert_eq!(plan.code, 200, "{}", plan.body);
    (ui, addr, secret, json!({"plan_id":plan.body["plan_id"]}))
}

#[cfg(feature = "ui")]
fn dispatch(fixture: &Fixture, args: &[&str]) -> Response {
    let (mut ui, addr, secret, plan) = dispatch_plan(fixture, args);
    let response = local_post(addr, "/api/actions/confirm", &secret, &plan);
    drop(ui.stdin.take());
    ui.wait().unwrap();
    response
}

#[cfg(feature = "ui")]
#[test]
fn worker_dispatch_preserves_a_refused_plan_and_consumes_it_once_on_admission() {
    for (ram, state) in [(88, "YELLOW"), (97, "RED"), (50, "GREEN")] {
        let fixture = Fixture::new();
        fixture.probe(ram);
        let (mut ui, addr, secret, plan) = dispatch_plan(&fixture, &[]);
        let confirm = || local_post(addr, "/api/actions/confirm", &secret, &plan);
        let jobs = fixture.root.join(".keel/jobs");
        if state != "GREEN" {
            let refused = confirm();
            assert_eq!(refused.code, 200, "{}", refused.body);
            assert_eq!(refused.body["status"], "failed", "{}", refused.body);
            let reason = refused.body["output_preview"].as_str().unwrap();
            assert!(reason.contains(state) && reason.contains("RAM"), "{reason}");
            assert!(!jobs.exists());
            fixture.probe(50);
        }
        let confirmed = confirm();
        assert_eq!(confirmed.code, 200, "{}", confirmed.body);
        assert_eq!(confirmed.body["status"], "running", "{}", confirmed.body);
        assert_eq!(confirm().code, 409);
        drop(ui.stdin.take());
        ui.wait().unwrap();
        let id = confirmed.body["job_id"].as_str().unwrap();
        let path = jobs.join(id).join("job.json");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let job: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            if job["exit_code"] == 0 {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{job}");
            std::thread::yield_now();
        }
    }
}

#[cfg(feature = "ui")]
#[test]
fn worker_dispatch_respects_explicit_studio_policy_and_emergency_stops() {
    let fixture = Fixture::new();
    fs::write(fixture.root.join("strict.yaml"), STRICT).unwrap();
    let response = dispatch(&fixture, &["--config", "strict.yaml"]);
    assert_eq!(response.body["status"], "failed", "{}", response.body);
    assert!(
        response.body["output_preview"]
            .as_str()
            .unwrap()
            .contains("RED")
    );
    for stop in ["--block-new", "--pause"] {
        let fixture = Fixture::new();
        fixture.stub_codex();
        fs::write(fixture.root.join("workspace/demo/gate"), "").unwrap();
        assert!(
            fixture
                .command()
                .args(["stop", stop])
                .output()
                .unwrap()
                .status
                .success()
        );
        let (mut ui, addr) = fixture.ui(&[], None);
        let secret = token(addr);
        let blocked_plan = local_post(
            addr,
            "/api/actions/plan",
            &secret,
            &json!({"action_id":"job.dispatch","params":{
                "agent":"codex", "cwd":fixture.root.join("workspace/demo"), "prompt":"offline test"
            }}),
        );
        assert!(
            matches!(blocked_plan.code, 400 | 403 | 409),
            "{}",
            blocked_plan.body
        );
        assert!(
            blocked_plan
                .body
                .to_string()
                .contains("control_stop_active"),
            "{}",
            blocked_plan.body
        );
        assert!(!fixture.root.join(".keel/jobs").exists());
        drop(ui.stdin.take());
        ui.wait().unwrap();
    }

    // A plan created BEFORE an emergency stop must still be refused on confirm.
    let fixture = Fixture::new();
    let (mut ui, addr, secret, plan) = dispatch_plan(&fixture, &[]);
    assert!(
        fixture
            .command()
            .args(["stop", "--pause"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let response = local_post(addr, "/api/actions/confirm", &secret, &plan);
    assert!(
        matches!(response.code, 400 | 403 | 409),
        "{}",
        response.body
    );
    assert!(!fixture.root.join(".keel/jobs").exists());
    drop(ui.stdin.take());
    ui.wait().unwrap();
}

#[test]
fn admission_skips_ps_only_when_yellow_has_no_slots() {
    let fixture = child_fixture();
    fixture.executable(
        "ps",
        "#!/bin/sh\necho ps >> \"$HOME/census\"\necho 1 claude\n",
    );
    let census = fixture.root.join("census");
    fs::write(
        fixture.root.join("slots.yaml"),
        STRICT.replace(
            "max_ram_used_percent: 40, red_ram_used_percent: 45",
            "yellow_max_background_workers: 1",
        ),
    )
    .unwrap();
    for (ram, state, code) in [(50, "GREEN", 37), (88, "YELLOW", 75), (97, "RED", 75)] {
        fixture.probe(ram);
        let (actual, receipt) = invoke(&fixture, &[]);
        assert_eq!((actual, receipt["state"].as_str()), (code, Some(state)));
        assert!(!census.exists());
        let (counted, other) = invoke(&fixture, &["--config", "slots.yaml"]);
        assert_eq!(counted, code);
        assert_eq!(other, receipt);
        assert_eq!(fs::read_to_string(&census).unwrap(), "ps\n");
        fs::remove_file(&census).unwrap();
    }
    assert!(fixture.command().output().unwrap().status.success());
    let governor = fixture
        .command()
        .args(["governor", "status", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&governor.stdout).unwrap()["metrics"]["active_workers"],
        1
    );
    assert_eq!(fs::read_to_string(census).unwrap(), "ps\nps\n");
}

#[test]
#[cfg(feature = "ui")]
fn studio_reuses_status_for_decisions_until_refresh_or_manifest_change() {
    let fixture = child_fixture();
    fixture.executable(
        "sh",
        r#"#!/bin/sh
echo probe >> "$HOME/census"
printf 'hostname\tfixture\nos\tLinux\narch\tx86_64\nswap_used_bytes\t0\npsi_some_avg10\t0\n'
"#,
    );
    fs::write(fixture.root.join("fleet.yaml"), STRICT).unwrap();
    let (mut ui, addr) = fixture.ui(&["--config", "fleet.yaml"], None);
    let get = |path: &str| request(addr, "GET", path, &addr.to_string(), &[], None).body;
    let count = || {
        fs::read_to_string(fixture.root.join("census"))
            .unwrap()
            .lines()
            .count()
    };
    let status = get("/api/status");
    let report = get("/api/decisions");
    assert_eq!(report["pressure_coverage"][0]["status"], "measured");
    assert_eq!(
        report["pressure_coverage"][0]["status"],
        status["status"]["hosts"][0]["diagnostic_status"]
    );
    assert_eq!(count(), 1);
    assert_eq!(get("/api/decisions?refresh=1")["cached"], false);
    assert_eq!(count(), 2);
    fs::write(
        fixture.root.join("fleet.yaml"),
        STRICT.replace("local:", "changed:"),
    )
    .unwrap();
    assert_eq!(
        get("/api/decisions")["pressure_coverage"][0]["host"],
        "changed"
    );
    assert_eq!(count(), 3);
    drop(ui.stdin.take());
    assert!(ui.wait().unwrap().success());
}
