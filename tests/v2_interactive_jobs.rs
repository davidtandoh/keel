#![cfg(feature = "ui")]

use std::os::unix::fs::symlink;
use std::time::Instant;

include!("support/interactive.rs");

#[test]
fn local_csrf_origin_cookie_and_read_only() {
    let fixture = Fixture::new();
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    assert_eq!(secret.len(), 64);
    let host = local(addr);
    let action = json!({"action_id":"component.check_pins"});
    let origin = format!("http://{host}");
    let cookie = format!("keel_token={secret}");
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            &host,
            &[("Origin", &origin), ("Cookie", &cookie)],
            Some(&action)
        )
        .code,
        403
    );
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            &host,
            &[
                ("Origin", "https://evil.example"),
                ("Cookie", &cookie),
                ("X-Keel-Token", &secret)
            ],
            Some(&action)
        )
        .code,
        403
    );
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            &host,
            &[("Origin", &origin), ("X-Keel-Token", &secret)],
            Some(&action)
        )
        .code,
        403
    );
    assert_eq!(
        request(addr, "POST", "/api/health", &host, &[], Some(&action)).code,
        405
    );
    let session = request(
        addr,
        "GET",
        "/api/auth/session",
        &host,
        &[("Cookie", &cookie)],
        None,
    );
    assert_eq!(session.body["interactive"], true);
    assert_eq!(session.body["csrf_token"], secret);
    let _ = ui.kill();
    let _ = ui.wait();

    let (mut ui, addr) = fixture.ui(&["--read-only"], None);
    let host = local(addr);
    assert_eq!(
        request(addr, "GET", "/api/auth/session", &host, &[], None).body["interactive"],
        false
    );
    assert_eq!(
        request(addr, "POST", "/api/actions/plan", &host, &[], Some(&action)).code,
        405
    );
    let _ = ui.kill();
    let _ = ui.wait();
}

#[test]
fn tailnet_requires_opt_in_and_a_long_matching_bearer() {
    let fixture = Fixture::new();
    let action = json!({"action_id":"component.check_pins"});
    let host = "host.tail1234.ts.net";
    let (mut ui, addr) = fixture.ui(&[], None);
    assert_eq!(
        request(addr, "POST", "/api/actions/plan", host, &[], Some(&action)).code,
        403
    );
    assert_eq!(
        request(addr, "GET", "/api/auth/session", host, &[], None).body["mode"],
        "tailnet_read_only"
    );
    let _ = ui.kill();
    let _ = ui.wait();

    let bearer = "synthetic-long-tailnet-token-12345";
    let (mut ui, addr) = fixture.ui(&["--allow-tailnet-actions"], Some(bearer));
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            host,
            &[("Authorization", "Bearer wrong")],
            Some(&action)
        )
        .code,
        403
    );
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            &local(addr),
            &[("X-Forwarded-For", "192.0.2.1")],
            Some(&action)
        )
        .code,
        403
    );
    let auth = format!("Bearer {bearer}");
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            host,
            &[("Authorization", &auth)],
            Some(&action)
        )
        .code,
        200
    );
    let _ = ui.kill();
    let _ = ui.wait();
}

#[test]
fn plan_confirm_is_single_use_and_writes_receipt() {
    let fixture = Fixture::new();
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    assert!(matches!(
        local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":"bad-id"})
        )
        .code,
        400 | 404
    ));
    let plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({"action_id":"component.check_pins"}),
    );
    assert_eq!(plan.code, 200);
    assert_eq!(plan.body["requires_confirm"], true);
    let id = plan.body["plan_id"].as_str().unwrap();
    let receipt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id":id}),
    );
    assert_eq!(receipt.code, 200);
    let receipt_id = receipt.body["receipt_id"].as_str().unwrap();
    let receipt_path = fixture
        .root
        .join(".keel/receipts")
        .join(format!("{receipt_id}.json"));
    let original = fs::read(&receipt_path).unwrap();
    assert!(matches!(
        local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":id})
        )
        .code,
        400 | 409
    ));
    assert_eq!(fs::read(receipt_path).unwrap(), original);
    let _ = ui.kill();
    let _ = ui.wait();
}

#[test]
fn detached_job_survives_launcher_redacts_logs_and_cancels_group() {
    let fixture = Fixture::new();
    fixture.stub_codex();
    let gate = fixture.root.join("workspace/demo/gate");
    assert!(
        Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    let plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({"action_id":"job.dispatch","params":{
            "agent":"codex",
            "cwd":fixture.root.join("workspace/demo"),
            "prompt":"Synthetic offline task",
        }}),
    );
    assert_eq!(plan.code, 200, "{}", plan.body);
    let confirmed = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id":plan.body["plan_id"]}),
    );
    assert_eq!(confirmed.code, 200, "{}", confirmed.body);
    let id = confirmed.body["job_id"].as_str().unwrap();
    let dir = fixture.root.join(".keel/jobs").join(id);
    assert!(dir.join("job.json").is_file());
    assert!(dir.join("output.log").is_file());
    let _ = ui.kill();
    let _ = ui.wait();
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let log = request(
            addr,
            "GET",
            &format!("/api/jobs/{id}/logs"),
            &local(addr),
            &[],
            None,
        );
        assert_eq!(log.code, 200);
        if log.body["log"]
            .as_str()
            .unwrap_or("")
            .contains("[REDACTED]")
        {
            assert!(!log.body.to_string().contains("synthetic-secret"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "detached job did not write its log"
        );
        std::thread::yield_now();
    }
    let running = request(
        addr,
        "GET",
        &format!("/api/jobs/{id}"),
        &local(addr),
        &[],
        None,
    );
    assert_eq!(running.body["job"]["status"], "running");
    assert!(running.body["job"]["pgid"].is_u64());
    assert_ne!(running.body["job"]["pid"], running.body["job"]["pgid"]);
    let cancelled = local_post(addr, &format!("/api/jobs/{id}/cancel"), &secret, &json!({}));
    assert_eq!(cancelled.code, 200);
    assert_eq!(cancelled.body["status"], "cancelled");
    let receipt: Value =
        serde_json::from_slice(&fs::read(dir.join("receipt.json")).unwrap()).unwrap();
    assert_eq!(receipt["status"], "cancelled");
    let _ = ui.kill();
    let _ = ui.wait();
}

#[test]
fn project_evaluation_caches_redacted_report_and_resume_id() {
    let fixture = Fixture::new();
    fixture.stub_codex();
    fs::write(fixture.root.join("workspace/demo/gate"), "").unwrap();
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    let plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({"action_id":"project.evaluate","params":{"project":"demo","agent":"codex"}}),
    );
    assert_eq!(plan.code, 200);
    let confirmed = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id":plan.body["plan_id"]}),
    );
    assert_eq!(confirmed.code, 200);
    let id = confirmed.body["job_id"].as_str().unwrap();
    let receipt = fixture
        .root
        .join(".keel/jobs")
        .join(id)
        .join("receipt.json");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !receipt.is_file() {
        assert!(
            Instant::now() < deadline,
            "project evaluation did not finish"
        );
        std::thread::yield_now();
    }
    let job: Value = serde_json::from_slice(&fs::read(receipt).unwrap()).unwrap();
    assert_eq!(job["status"], "succeeded");
    assert_eq!(job["session_id"], "abc12345-1234");
    assert_eq!(job["resume_command"], "codex resume abc12345-1234");
    let eval: Value = serde_json::from_slice(
        &fs::read(fixture.root.join(".keel/projects/demo/eval.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(eval["status"], "succeeded");
    assert!(!eval.to_string().contains("synthetic-secret"));
    let _ = ui.kill();
    let _ = ui.wait();
}

#[test]
fn configured_workspace_roots_bound_project_jobs() {
    let fixture = Fixture::new();
    fixture.stub_codex();
    let project = fixture.root.join("checkouts/sample");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("gate"), "").unwrap();
    let mut command = fixture.command();
    command.env("KEEL_WORKSPACE_ROOTS", "~/checkouts");
    let (mut child, addr) = Fixture::start_ui(command, &[]);
    let secret = token(addr);
    let submit = |project: &str| {
        let plan = local_post(
            addr,
            "/api/actions/plan",
            &secret,
            &json!({"action_id":"project.evaluate","params":{"project":project,"agent":"codex"}}),
        );
        if plan.code != 200 {
            return plan;
        }
        local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":plan.body["plan_id"]}),
        )
    };
    let accepted = submit("sample");
    assert_eq!(accepted.code, 200, "{}", accepted.body);
    // The default folder is no longer a root once the roots are configured.
    assert_ne!(submit("demo").code, 200);
    let id = accepted.body["job_id"].as_str().unwrap();
    let receipt = fixture
        .root
        .join(".keel/jobs")
        .join(id)
        .join("receipt.json");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !receipt.is_file() {
        assert!(Instant::now() < deadline, "project job did not finish");
        std::thread::yield_now();
    }
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

#[test]
fn stale_running_job_is_reconciled_to_failed() {
    let fixture = Fixture::new();
    let id = "abcdef0123456789";
    let dir = fixture.root.join(".keel/jobs").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("output.log"), "").unwrap();
    fs::write(
        dir.join("job.json"),
        serde_json::to_vec(&json!({
            "job_id":id,"kind":"worker_dispatch","status":"running",
            "pid":99999999,"pgid":99999999,"command_preview":"synthetic",
            "cwd":null,"worktree":null,"started_utc":"2026-01-01T00:00:00Z",
            "finished_utc":null,"exit_code":null,"session_id":null,
            "resume_command":null,"log_path":dir.join("output.log")
        }))
        .unwrap(),
    )
    .unwrap();
    let output = fixture
        .command()
        .args(["jobs", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let listed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(listed["jobs"][0]["job"]["status"], "failed");
    assert_eq!(listed["coverage"], "complete");
    assert_eq!(listed["complete"], true);
    assert_eq!(listed["truncated"], false);
    assert_eq!(listed["scanned"], 1);
    assert_eq!(listed["scan_limit"], 1024);
    let receipt: Value =
        serde_json::from_slice(&fs::read(dir.join("receipt.json")).unwrap()).unwrap();
    assert_eq!(receipt["status"], "failed");
}

#[test]
fn jobs_list_cli_text_and_api_expose_coverage_and_unknown_status() {
    let fixture = Fixture::new();
    let id = "deadbeef01234567";
    let dir = fixture.root.join(".keel/jobs").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("output.log"), "").unwrap();
    fs::write(
        dir.join("job.json"),
        serde_json::to_vec(&json!({
            "job_id": id,
            "kind": "worker_dispatch",
            "status": "unknown_future_status",
            "pid": 99999999,
            "pgid": 99999999,
            "command_preview": "synthetic",
            "cwd": null,
            "worktree": null,
            "started_utc": "2026-01-01T00:00:00Z",
            "finished_utc": null,
            "exit_code": null,
            "session_id": null,
            "resume_command": null,
            "log_path": dir.join("output.log")
        }))
        .unwrap(),
    )
    .unwrap();

    let json_out = fixture
        .command()
        .args(["jobs", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        json_out.status.success(),
        "{}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let listed: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(listed["coverage"], "complete");
    assert_eq!(listed["complete"], true);
    assert_eq!(listed["truncated"], false);
    assert_eq!(listed["scanned"], 1);
    assert_eq!(listed["scan_limit"], 1024);
    assert_eq!(listed["jobs"][0]["job"]["status"], "unknown_future_status");
    assert!(listed["jobs"][0]["receipt"].is_null());
    assert!(!dir.join("receipt.json").exists());

    let text_out = fixture.command().args(["jobs", "list"]).output().unwrap();
    assert!(
        text_out.status.success(),
        "{}",
        String::from_utf8_lossy(&text_out.stderr)
    );
    let text = String::from_utf8(text_out.stdout).unwrap();
    assert!(text.starts_with("jobs: complete (showing 1 of 1 observed, 1 scanned)"));
    assert!(text.contains(id));
    assert!(text.contains("unknown_future_status"));

    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    let api_list = request(addr, "GET", "/api/jobs", &local(addr), &[], None);
    assert_eq!(api_list.code, 200);
    assert_eq!(api_list.body["coverage"], "complete");
    assert_eq!(api_list.body["complete"], true);
    assert_eq!(api_list.body["truncated"], false);
    assert_eq!(api_list.body["scanned"], 1);
    assert_eq!(api_list.body["scan_limit"], 1024);
    assert_eq!(
        api_list.body["jobs"][0]["job"]["status"],
        "unknown_future_status"
    );

    let cancel_reply = local_post(addr, &format!("/api/jobs/{id}/cancel"), &secret, &json!({}));
    assert_eq!(cancel_reply.code, 400);
    assert!(!dir.join("receipt.json").exists());
    let _ = ui.kill();
    let _ = ui.wait();
}

#[test]
fn traversal_and_linked_state_are_refused() {
    let fixture = Fixture::new();
    let (mut ui, addr) = fixture.ui(&[], None);
    let secret = token(addr);
    assert_eq!(
        request(addr, "GET", "/api/jobs/../etc", &local(addr), &[], None).code,
        400
    );
    assert_eq!(
        local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":"../etc/xx"})
        )
        .code,
        400
    );
    let _ = ui.kill();
    let _ = ui.wait();
    fs::create_dir(fixture.root.join(".keel")).unwrap();
    symlink(
        fixture.root.join("workspace"),
        fixture.root.join(".keel/jobs"),
    )
    .unwrap();
    let output = fixture
        .command()
        .args(["jobs", "list", "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
}
