#![allow(dead_code)] // The shared interactive fixture also supports unrelated actions.

include!("support/interactive.rs");

#[test]
fn retro_keeps_backpass_help_errors_and_reports_identical() {
    let f = Fixture::new();
    let run = |name: &str, args: &[&str]| f.command().arg(name).args(args).output().unwrap();
    let catalog = String::from_utf8(run("help-all", &[]).stdout).unwrap();
    for name in ["retro", "backpass"] {
        assert!(
            catalog
                .lines()
                .any(|line| line.split_whitespace().next() == Some(name))
        );
    }
    for (args, succeeds) in [
        (&["--help"][..], true),
        (&[][..], true),
        (&["--json"], true),
        (&["dataset", "--help"], true),
        (&["ratchet", "--json"], true),
        (&["eval", "--json"], true),
        (&["dataset", "--harness", "unknown"], false),
        (&["dataset", "--holdout", "1", "--json"], false),
    ] {
        let retro = run("retro", args);
        let legacy = run("backpass", args);
        assert_eq!(retro.status.success(), succeeds, "{retro:?}");
        assert_eq!(retro.status, legacy.status);
        assert_eq!(retro.stdout, legacy.stdout);
        assert_eq!(retro.stderr, legacy.stderr);
    }
}

#[test]
fn dataset_selects_one_harness_from_mixed_jsonl_and_reads_local_transcripts() {
    let f = Fixture::new();
    let harnesses = ["claude", "codex", "antigravity", "cursor", "kiro"];
    let rows = harnesses.map(|harness| {
        json!({
            "harness":harness, "sessionId":harness,
            "messages":[{"role":"user","content":"question"},{"role":"assistant","content":harness}]
        })
        .to_string()
    });
    fs::write(f.root.join("mixed.jsonl"), rows.join("\n")).unwrap();
    let run = |harness: &str, extra: &[&str]| {
        let output = f
            .command()
            .args([
                "retro",
                "dataset",
                "--harness",
                harness,
                "--json",
                "--holdout",
                "0",
            ])
            .args(extra)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["sessions_total"], 1, "{report}");
        assert_eq!(report["train_examples"], 1);
    };
    for harness in harnesses {
        run(
            harness,
            &["--input", "mixed.jsonl", "--out-dir", harness, "--apply"],
        );
        let example: Value =
            serde_json::from_slice(&fs::read(f.root.join(harness).join("train.jsonl")).unwrap())
                .unwrap();
        assert_eq!(example["session_id"], harness);
        assert_eq!(example["messages"][1]["text"], harness);
    }
    for (dir, transcript) in [
        (
            ".cursor/projects/demo/agent-transcripts",
            r#"{"role":"user","message":{"content":[{"type":"text","text":"question"}]}}
{"role":"assistant","message":{"content":[{"type":"text","text":"answer"}]}}"#,
        ),
        (
            ".kiro/sessions",
            r#"{"turns":[{"role":"user","text":"question"},{"role":"assistant","content":"answer"}]}"#,
        ),
    ] {
        let path = f.root.join(dir);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("session.jsonl"), transcript).unwrap();
    }
    for harness in ["cursor", "kiro"] {
        run(harness, &["--dry-run"]);
    }
    // The two native transcripts have the same filename but are unrelated.
    let all = f
        .command()
        .args(["retro", "dataset", "--json"])
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!(report["sessions_total"], 2);
}

#[cfg(feature = "ui")]
#[test]
fn pin_requires_confirmation_deduplicates_and_keeps_private_input_out_of_state() {
    let f = Fixture::new();
    let (mut server, addr) = f.ui(&[], None);
    let secret = token(addr);
    let ledger = f.root.join(".keel/frozen-findings.jsonl");
    assert_eq!(
        request(addr, "POST", "/api/retro", &local(addr), &[], None).code,
        405
    );
    let catalog = request(addr, "GET", "/api/actions", &local(addr), &[], None);
    for id in [
        "retro.pin_trace",
        "backpass.run",
        "backpass.dataset",
        "retro.run",
        "retro.dataset",
    ] {
        assert!(
            catalog
                .body
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["action_id"] == id)
        );
    }
    let plan = |params| {
        local_post(
            addr,
            "/api/actions/plan",
            &secret,
            &json!({"action_id":"retro.pin_trace", "params":params}),
        )
    };
    for params in [
        json!({}),
        json!({"trace_id":"../bad"}),
        json!({"trace_id":"tr-1","apply":true}),
    ] {
        assert_eq!(plan(params).code, 400);
    }
    let overview = || request(addr, "GET", "/api/retro", &local(addr), &[], None);
    assert_eq!(overview().body["eval"]["total_cases"], 0);
    let params = json!({"trace_id":"tr-private-fixture","harness":"codex",
        "skill":"sk-private-fixture","project":"/private/fixture","reason":"Bearer private-fixture"});
    let check_redacted = |text: &str| {
        for bait in ["private-fixture", "/private/fixture"] {
            assert!(!text.contains(bait), "{text}");
        }
    };
    for duplicate in [false, true] {
        let p = plan(params.clone());
        assert_eq!(p.code, 200, "{}", p.body);
        assert_eq!(p.body["requires_confirm"], true);
        assert_eq!(p.body["preview"]["dry_run"], true);
        assert_eq!(p.body["preview"]["duplicate"], duplicate);
        assert_eq!(ledger.exists(), duplicate);
        check_redacted(&p.body.to_string());
        let id = p.body["plan_id"].as_str().unwrap();
        check_redacted(&fs::read_to_string(f.root.join(format!(".keel/plans/{id}.json"))).unwrap());
        let confirm = || {
            local_post(
                addr,
                "/api/actions/confirm",
                &secret,
                &json!({"plan_id":id}),
            )
        };
        let receipt = confirm();
        assert_eq!(receipt.code, 200);
        assert_eq!(receipt.body["status"], "succeeded", "{}", receipt.body);
        check_redacted(&receipt.body.to_string());
        let output: Value =
            serde_json::from_str(receipt.body["output_preview"].as_str().unwrap()).unwrap();
        assert_eq!(output["applied"], true);
        assert_eq!(output["added"], !duplicate);
        assert_eq!(output["duplicate"], duplicate);
        assert_eq!(confirm().code, 409);
        let bytes = fs::read_to_string(&ledger).unwrap();
        check_redacted(&bytes);
        let finding: Value = serde_json::from_str(&bytes).unwrap();
        assert_eq!(finding, p.body["preview"]["finding"]);
        assert_eq!(
            finding["id"],
            "ffff88e698a950f3cd424dbcf52527287d1cefdf9ed915767f093547522b3986"
        );
        assert_eq!(finding["harness"], "codex");
        assert_eq!(finding["suggested_remediation_tier"], "code_guard");
        assert_eq!(overview().body["eval"]["total_cases"], 1);
    }
    let pending = plan(json!({"trace_id":"tr-2"}));
    let target = f.root.join("target");
    fs::rename(&ledger, &target).unwrap();
    std::os::unix::fs::symlink(&target, &ledger).unwrap();
    assert_eq!(plan(json!({"trace_id":"tr-2"})).code, 400);
    let result = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id":pending.body["plan_id"]}),
    );
    assert_eq!(result.body["status"], "failed");
    assert_eq!(fs::read_to_string(target).unwrap().lines().count(), 1);
    fs::remove_file(&ledger).unwrap();
    fs::File::create(&ledger)
        .unwrap()
        .set_len(2 * 1024 * 1024 + 1)
        .unwrap();
    assert_eq!(plan(json!({"trace_id":"tr-3"})).code, 400);
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
}

#[cfg(feature = "ui")]
#[test]
fn read_only_retro_combines_both_ledgers_and_attributes_only_safe_evidence() {
    let f = Fixture::new();
    let dir = f.root.join(".agents/skills/example");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), "---\nname: example\n---\n").unwrap();
    fs::create_dir_all(f.root.join(".keel/evals")).unwrap();
    let old = (0..21)
        .map(|i| format!("{}\n", json!({"id":format!("old-{i}"),"verified":true})))
        .collect::<String>();
    fs::write(f.root.join(".keel/evals/frozen-findings.jsonl"), old).unwrap();
    let row = json!({"id":"case-1","trace_id":"tr-123","skill":"example","reason":"trace_loop",
        "loop_fingerprint":{"detected":true,"cycle_tools":["bash","edit","sk-bait"],"detail":"private bait"},
        "repo":"/private/bait","summary":"private transcript bait"});
    fs::write(
        f.root.join(".keel/frozen-findings.jsonl"),
        format!("{row}\n"),
    )
    .unwrap();
    let (mut server, addr) = f.ui(&["--read-only"], None);
    for (path, cached) in [
        ("/api/retro", false),
        ("/api/retro", true),
        ("/api/retro?refresh=1", false),
    ] {
        let response = request(addr, "GET", path, &local(addr), &[], None);
        assert_eq!(response.code, 200);
        let body = response.body;
        assert_eq!(body["status"], "ok");
        assert_eq!(body["cached"], cached);
        assert_eq!(body["eval"]["total_cases"], 22);
        assert_eq!(body["ratchet"]["proposals"].as_array().unwrap().len(), 22);
        assert_eq!(body["findings_recent"].as_array().unwrap().len(), 20);
        assert_eq!(body["findings_recent"][0]["id"], "case-1");
        assert_eq!(body["findings_recent"][1]["id"], "old-20");
        let skill = &body["skill_attributions"][0];
        assert_eq!(skill["skill"], "example");
        assert!(skill["health_status"].is_string());
        assert_eq!(skill["friction_ratio"], 0.0);
        assert_eq!(skill["top_loop_tools"], json!(["bash", "edit"]));
        assert_eq!(skill["attributed_trace_ids"], json!(["tr-123"]));
        assert!(skill["recommended_action"].is_string());
        assert!(!body.to_string().contains("bait"));
    }
    for path in ["/api/retro", "/api/actions/plan", "/api/actions/confirm"] {
        assert_eq!(
            request(
                addr,
                "POST",
                path,
                &local(addr),
                &[],
                Some(&json!({"action_id":"retro.pin_trace","params":{"trace_id":"tr-1"}}))
            )
            .code,
            405
        );
    }
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
}

#[cfg(feature = "ui")]
#[test]
fn pins_join_explicit_evidence_and_never_infer_skill_from_harness() {
    let f = Fixture::new();
    for name in ["audit", "build"] {
        let dir = f.root.join(".agents/skills").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
    }
    fs::write(f.root.join("fleet.yaml"), "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\nmethod: {path: kit, traces_path: receipts.jsonl}\n").unwrap();
    let history = [
        json!({"timestamp":"2020-01-01T00:00:00Z","skill":"audit","tool_retries":4,"harness":"codex"}),
        json!({"timestamp":"2020-01-01T01:00:00Z","skills_loaded":["audit","build"],"harness":"claude"}),
    ];
    fs::write(
        f.root.join("receipts.jsonl"),
        format!("{}\n{}\n", history[0], history[1]),
    )
    .unwrap();
    fs::create_dir_all(f.root.join(".keel")).unwrap();
    fs::write(
        f.root.join(".keel/frozen-findings.jsonl"),
        concat!(
            "{\"trace_id\":\"tr-shared\",\"harness\":\"claude\"}\n",
            "{\"trace_id\":\"tr-codex\",\"harness\":\"codex\",\"loop_tool\":\"read\"}\n",
        ),
    )
    .unwrap();
    fs::create_dir_all(f.root.join(".keel/traces")).unwrap();
    fs::write(
        f.root.join(".keel/traces/pins.jsonl"),
        json!({"trace_id":"tr-pinned","skill":"audit","harness":"claude",
        "spans":[{"tool":"edit"},{"tool":"cargo test"},{"tool":"edit"},{"tool":"cargo test"}]})
        .to_string(),
    )
    .unwrap();
    let (mut server, addr) = f.ui(&["--config", "fleet.yaml"], None);
    let secret = token(addr);
    let plan = || {
        local_post(
            addr,
            "/api/actions/plan",
            &secret,
            &json!({"action_id":"retro.pin_trace","params":{"trace_id":"tr-pinned","harness":"claude","skill":"audit","source_backend":"local","loop_tools":["edit","cargo test"]}}),
        )
    };
    let first = plan();
    let second = plan();
    let pin = &first.body["preview"]["finding"];
    assert_eq!(pin["reason"], "trace_loop");
    assert_eq!(pin["source_backend"], "local");
    assert_eq!(pin["loop_tools"], json!(["edit", "cargo test"]));
    assert_eq!(pin["suggested_remediation_tier"], "skill_edit");
    // Both previews predate the write. Confirmation must recheck under the ledger lock.
    for (index, p) in [&first, &second].into_iter().enumerate() {
        assert_eq!(p.body["preview"]["duplicate"], false);
        let receipt = local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":p.body["plan_id"]}),
        );
        let report: Value =
            serde_json::from_str(receipt.body["output_preview"].as_str().unwrap()).unwrap();
        assert_eq!(report["duplicate"], index == 1);
    }
    let digest = pin["id"].as_str().unwrap();
    let story = request(
        addr,
        "GET",
        &format!("/api/traces/{digest}"),
        &local(addr),
        &[],
        None,
    );
    assert_eq!(story.body["trace_id"], "tr-pinned");
    assert_eq!(story.body["status"], "ok");
    assert!(
        !fs::read_to_string(f.root.join(".keel/frozen-findings.jsonl"))
            .unwrap()
            .contains("tr-pinned")
    );
    let response = request(addr, "GET", "/api/retro", &local(addr), &[], None);
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
    assert_eq!(response.code, 200, "{}", response.body);
    assert!(response.body["generated_utc"].is_string());
    assert!(response.body["resolvable_trace_ids"].is_array());
    let ratchet = &response.body["ratchet"];
    assert_eq!(ratchet["total_findings"], 3);
    assert_eq!(ratchet["code_guard_count"], 2);
    assert_eq!(ratchet["skill_edit_count"], 1);
    assert_eq!(ratchet["tiers"]["skill_edit"], 1);
    assert!((ratchet["code_guard_pct"].as_f64().unwrap() - 200.0 / 3.0).abs() < 0.01);
    assert_eq!(response.body["eval"]["by_category"]["skill_edit"], 1);
    assert_eq!(response.body["eval"]["pass_rate_pct"], 0.0);
    let skills = response.body["skill_attributions"].as_array().unwrap();
    let audit = skills
        .iter()
        .find(|skill| skill["skill"] == "audit")
        .unwrap();
    assert_eq!(audit["health_status"], "review_needed");
    assert_eq!(audit["friction_count"], 4);
    assert_eq!(audit["invocations_30d"], 0);
    assert_eq!(audit["friction_ratio"], 1.5);
    assert!(audit["last_used_at"].is_string());
    assert_eq!(audit["remediation_tier"], "skill_edit");
    assert_eq!(audit["attributed_trace_ids"], json!([pin["id"]]));
    assert_eq!(audit["top_loop_tools"], json!(["cargo test", "edit"]));
    assert!(!response.body.to_string().contains("tr-pinned"));
    let build = skills
        .iter()
        .find(|skill| skill["skill"] == "build")
        .unwrap();
    assert_eq!(build["attributed_trace_ids"], json!([]));
}

const LOCAL: &str = "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\ntopology:\n  tracing: {engine: local, primary_host: local, bind_mode: loopback}\n";

fn local_traces(f: &Fixture, rows: Value) {
    fs::create_dir_all(f.root.join(".keel/traces")).unwrap();
    fs::write(f.root.join(".keel/traces/batch.jsonl"), rows.to_string()).unwrap();
}

#[cfg(feature = "ui")]
#[test]
fn both_run_actions_bind_config_and_reviewed_batch_and_propagate_errors() {
    let f = Fixture::new();
    let config = f.root.join("fleet.yaml");
    fs::write(&config, LOCAL).unwrap();
    let ledger = f.root.join(".keel/frozen-findings.jsonl");
    let original = json!([{"trace_id":"reviewed","state":"ERROR","project":"demo"}]);
    local_traces(&f, original.clone());
    let (mut server, addr) = f.ui(&["--config", "fleet.yaml"], None);
    let secret = token(addr);
    let plan = |action| {
        let p = local_post(
            addr,
            "/api/actions/plan",
            &secret,
            &json!({"action_id":action,"params":{}}),
        );
        assert_eq!(p.code, 200, "{}", p.body);
        assert_eq!(
            p.body["preview"]["trace_ingest"]["findings"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        p.body
    };
    let confirm = |p: &Value| {
        let r = local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":p["plan_id"]}),
        );
        assert_eq!(r.code, 200, "{}", r.body);
        r.body
    };
    for action in ["retro.run", "backpass.run"] {
        let p = plan(action);
        local_traces(
            &f,
            json!([{"trace_id":"reviewed","state":"ERROR"},{"trace_id":"unreviewed","state":"ERROR"}]),
        );
        let receipt = confirm(&p);
        assert_eq!(receipt["status"], "failed", "{receipt}");
        assert!(
            receipt["output_preview"]
                .as_str()
                .unwrap()
                .contains("replan")
        );
        assert!(!ledger.exists());
        local_traces(&f, original.clone());
        let p = plan(action);
        fs::write(&config, format!("{LOCAL}# changed\n")).unwrap();
        assert_eq!(confirm(&p)["status"], "failed");
        assert!(!ledger.exists());
        fs::write(&config, LOCAL).unwrap();
    }

    let p = plan("retro.run");
    // A full but valid ledger passes the read phase, then fails on append.
    let full = format!("{{\"padding\":\"{}\"}}\n", "x".repeat(2 * 1024 * 1024 - 15));
    assert_eq!(full.len(), 2 * 1024 * 1024);
    fs::write(&ledger, &full).unwrap();
    let receipt = confirm(&p);
    assert_eq!(receipt["status"], "failed", "{receipt}");
    assert!(
        receipt["output_preview"]
            .as_str()
            .unwrap()
            .contains("exceed limit")
    );
    assert_eq!(fs::read_to_string(&ledger).unwrap(), full);
    fs::write(&ledger, "").unwrap();
    let p = plan("retro.run");
    assert_eq!(confirm(&p)["status"], "succeeded");
    let stored: Value = serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();
    assert_eq!(stored, p["preview"]["trace_ingest"]["findings"][0]);
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
}

#[test]
fn ingestion_requires_positive_signals_and_preserves_source_and_safe_tools() {
    let f = Fixture::new();
    fs::write(f.root.join("fleet.yaml"), LOCAL).unwrap();
    fs::create_dir_all(f.root.join(".claude/projects/demo")).unwrap();
    fs::write(
        f.root.join(".claude/projects/demo/session.jsonl"),
        r#"{"type":"user","message":{"content":"hello"}}"#,
    )
    .unwrap();
    local_traces(
        &f,
        json!([
            {"trace_id":"no-state"},{"trace_id":"ok","state":"OK"},
            {"trace_id":"pending","status":"RUNNING"},{"trace_id":"unset","state":"UNSET"},
            {"trace_id":"failed","state":"FAILED","project":"xoxb-private-marker"},
            {"trace_id":"retried","retry_count":2},
            {"trace_id":"loop","skill":"compile","spans":[{"tool":"edit"},{"tool":"cargo test"},{"tool":"edit"},{"tool":"cargo test"}]}
        ]),
    );
    let out = f
        .command()
        .args([
            "retro",
            "ingest-traces",
            "--config",
            "fleet.yaml",
            "--json",
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["appended"], 3, "{result}");
    let findings = result["findings"].as_array().unwrap();
    for reason in ["trace_failed", "trace_loop", "trace_retried"] {
        let row = findings.iter().find(|row| row["reason"] == reason).unwrap();
        assert_eq!(row["source_backend"], "local");
        assert_ne!(row["source"], "mlflow_trace");
        if reason == "trace_loop" {
            assert_eq!(row["loop_tools"], json!(["edit", "cargo test"]));
            assert_eq!(row["skill"], "compile");
        }
    }
    assert!(!result.to_string().contains("private-marker"));
}

#[cfg(feature = "ui")]
#[test]
fn pin_uses_trace_evidence_over_stale_ui_reasons_and_rejects_unbounded_input() {
    let f = Fixture::new();
    local_traces(
        &f,
        json!([
            {"trace_id":"clean","state":"OK"},{"trace_id":"unknown"},
            {"trace_id":"retry","retry_count":1,"skill":"audit"},
            {"trace_id":"plain","spans":[{"name":"retry policy documentation","status":"OK"}]},
            {"trace_id":"bad","state":"ERROR"}
        ]),
    );
    let (mut server, addr) = f.ui(&[], None);
    let secret = token(addr);
    let pin = |params: Value| {
        local_post(
            addr,
            "/api/actions/plan",
            &secret,
            &json!({"action_id":"retro.pin_trace","params":params}),
        )
    };
    for (id, reason) in [
        ("clean", "operator_pinned"),
        ("unknown", "operator_pinned"),
        ("plain", "operator_pinned"),
        ("retry", "trace_retried"),
        ("bad", "trace_failed"),
    ] {
        let p = pin(
            json!({"trace_id":id,"reason":"trace_failed","skill":"made-up","project":"xoxb-private-marker"}),
        );
        assert_eq!(p.code, 200, "{}", p.body);
        let finding = &p.body["preview"]["finding"];
        assert_eq!(finding["reason"], reason);
        assert_eq!(finding["source_backend"], "local");
        assert!(!p.body.to_string().contains("private-marker"));
        assert!(!p.body.to_string().contains("made-up"));
        if id == "retry" {
            assert_eq!(finding["skill"], "audit");
        }
    }
    assert_eq!(
        pin(json!({"trace_id":"clean","source_backend":"mlflow"})).code,
        400
    );
    assert_eq!(
        pin(json!({"trace_id":"clean","loop_tools":vec!["bash";9]})).code,
        400
    );
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
}

#[cfg(feature = "ui")]
#[test]
fn studio_eval_export_uses_only_frozen_findings_and_never_transcripts() {
    let f = Fixture::new();
    fs::create_dir_all(f.root.join(".claude/projects/demo")).unwrap();
    fs::write(
        f.root.join(".claude/projects/demo/thread.jsonl"),
        concat!(
            "{\"type\":\"user\",\"message\":{\"content\":\"private-marker\"}}\n",
            "{\"type\":\"assistant\",\"message\":{\"content\":\"unrelated history\"}}\n"
        ),
    )
    .unwrap();
    let (mut server, addr) = f.ui(&[], None);
    let secret = token(addr);
    for (id, count) in [("backpass.dataset", 0), ("retro.dataset", 1)] {
        if count > 0 {
            fs::write(f.root.join(".keel/frozen-findings.jsonl"),"{\"id\":\"case-1\",\"reason\":\"operator_pinned\",\"summary\":\"private-marker\"}\n").unwrap();
        }
        let p = local_post(
            addr,
            "/api/actions/plan",
            &secret,
            &json!({"action_id":id,"params":{}}),
        );
        assert_eq!(p.code, 200, "{}", p.body);
        assert_eq!(p.body["preview"]["total_cases"], count);
        assert!(
            p.body["command_preview"]
                .as_str()
                .unwrap()
                .contains("--frozen-findings")
        );
        let dir = PathBuf::from(p.body["affected_paths"][0].as_str().unwrap());
        let receipt = local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":p.body["plan_id"]}),
        );
        let job = receipt.body["job_id"].as_str().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let state = request(
                addr,
                "GET",
                &format!("/api/jobs/{job}"),
                &local(addr),
                &[],
                None,
            );
            assert_eq!(state.code, 200);
            if !state.body["receipt"].is_null() {
                assert_eq!(
                    state.body["receipt"]["status"], "succeeded",
                    "{}",
                    state.body
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "eval export did not finish"
            );
            std::thread::yield_now();
        }
        let cases = fs::read_to_string(dir.join("eval.jsonl")).unwrap();
        assert_eq!(cases.lines().count(), count);
        assert!(!cases.contains("private-marker"));
        assert!(!dir.join("train.jsonl").exists() && !dir.join("holdout.jsonl").exists());
    }
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
}

#[cfg(feature = "ui")]
#[test]
fn pins_and_digest_lookups_follow_the_configured_backend() {
    for engine in ["local", "keel-hub", "phoenix", "langfuse", "mlflow", "otlp"] {
        let f = Fixture::new();
        let row =
            json!({"trace_id":"run-42","state":"ERROR","skill":"review","arize_loop_warning":true});
        local_traces(&f, row.clone());
        let response = json!({"traces":[row],"trace":row});
        f.executable(
            "curl",
            &format!("#!/bin/sh\ncat >/dev/null\nprintf '%s\\n200' '{response}'\n"),
        );
        fs::write(f.root.join("fleet.yaml"),format!("schema_version: '2'\nrung: 3\nhosts:\n  here: {{profile: laptop, connection: {{kind: local}}}}\ntopology:\n  tracing: {{primary_host: here, engine: {engine}}}\n")).unwrap();
        let (mut server, addr) = f.ui(&["--config", "fleet.yaml"], None);
        let secret = token(addr);
        let p = local_post(
            addr,
            "/api/actions/plan",
            &secret,
            &json!({"action_id":"retro.pin_trace","params":{
                "trace_id":"run-42","source_backend":engine,"loop_tools":["cargo test","xoxb-private-marker","edit","tool --flag"]
            }}),
        );
        assert_eq!(p.code, 200, "{engine} {}", p.body);
        let finding = &p.body["preview"]["finding"];
        assert_eq!(finding["source_backend"], engine);
        assert_eq!(
            finding["loop_tools"],
            json!(["cargo test", "edit"]),
            "{engine} {finding}"
        );
        assert!(!p.body.to_string().contains("private-marker"));
        let reply = local_post(
            addr,
            "/api/actions/confirm",
            &secret,
            &json!({"plan_id":p.body["plan_id"]}),
        );
        assert_eq!(reply.body["status"], "succeeded");
        let stored = fs::read_to_string(f.root.join(".keel/frozen-findings.jsonl")).unwrap();
        assert!(!stored.contains("run-42"));
        assert_eq!(serde_json::from_str::<Value>(&stored).unwrap(), *finding);
        let digest = finding["id"].as_str().unwrap();
        let detail = request(
            addr,
            "GET",
            &format!("/api/traces/{digest}"),
            &local(addr),
            &[],
            None,
        );
        assert_eq!(
            detail.body["trace_id"], "run-42",
            "{engine} {}",
            detail.body
        );
        assert_eq!(detail.body["source_backend"], engine);
        drop(server.stdin.take());
        assert!(server.wait().unwrap().success());
    }
}
