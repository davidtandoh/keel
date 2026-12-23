use std::cell::{Cell, RefCell};
use std::fs;
use std::process::Command;

use anyhow::{Result, bail};
use keel::benchmark_discovery::{
    self, AdvisorBudget, AdvisorHttpRequest, AdvisorHttpResponse, AdvisorProvider,
    AdvisorTransport, CoverageState, DiscoveryPolicy, HistorySnapshot, LiveAdvisorConfig,
    PlanStatus, SourceCoverage, WorkflowRecord,
    live_advisor::{
        build_curl_config, curl_config_escape, validate_endpoint_url, validate_model_pin,
    },
};
use serde_json::{Value, json};

struct MockTransport {
    calls: Cell<usize>,
    last_body: RefCell<Option<String>>,
    response: Result<AdvisorHttpResponse, String>,
}

impl MockTransport {
    fn ok(status: u16, body: impl Into<String>) -> Self {
        Self {
            calls: Cell::new(0),
            last_body: RefCell::new(None),
            response: Ok(AdvisorHttpResponse {
                status,
                body: body.into(),
            }),
        }
    }

    fn err(msg: impl Into<String>) -> Self {
        Self {
            calls: Cell::new(0),
            last_body: RefCell::new(None),
            response: Err(msg.into()),
        }
    }
}

impl AdvisorTransport for MockTransport {
    fn send(&self, request: &AdvisorHttpRequest) -> Result<AdvisorHttpResponse> {
        self.calls.set(self.calls.get() + 1);
        *self.last_body.borrow_mut() = Some(request.body_json.clone());
        match &self.response {
            Ok(resp) => Ok(resp.clone()),
            Err(msg) => bail!("{msg}"),
        }
    }
}

fn valid_snapshot() -> HistorySnapshot {
    let records = (0..10)
        .map(|i| WorkflowRecord {
            task_id: format!("task-item-{i}"),
            attempt_id: "a1".to_owned(),
            task_family: format!("family-unit-{i}"),
            project: "demo".to_owned(),
            pattern_key: "narrow_verify".to_owned(),
            model_version: "m1".to_owned(),
            difficulty: "medium".to_owned(),
            failed: true,
            reopened: false,
            is_scheduled_rerun: false,
            elapsed_seconds: 90,
            active_human_seconds: None,
            estimated_cost_microdollars: Some(100),
            opted_out: false,
            verifier_id: Some("cargo-workspace-test".to_owned()),
        })
        .collect();
    HistorySnapshot {
        version: 1,
        window_id: "win-live-1".to_owned(),
        source_revision: "rev-101".to_owned(),
        coverage: SourceCoverage {
            state: CoverageState::Complete,
            missing_sources: Vec::new(),
            skipped_count: 0,
            capped: false,
            freshness_seconds: 30,
        },
        records,
        dismissed_patterns: Vec::new(),
        allowed_verifiers: vec!["cargo-workspace-test".to_owned()],
        exposed_holdout_families: Vec::new(),
        split_seed: Some(7),
        holdout_pct: Some(25),
        budget_microdollars: Some(20_000),
    }
}

fn live_cfg(provider: AdvisorProvider, max_cost_usd: f64, max_tokens: u32) -> LiveAdvisorConfig {
    let endpoint_url = provider
        .default_endpoint()
        .unwrap_or("http://127.0.0.1:11434/v1/chat/completions")
        .to_owned();
    LiveAdvisorConfig {
        opt_in: true,
        dry_run: false,
        provider,
        model: provider.default_model().to_owned(),
        endpoint_url,
        api_key_env: None,
        budget: AdvisorBudget::from_usd(provider, max_cost_usd, max_tokens, 30).unwrap(),
    }
}

fn openai_body(proposal: &Value, prompt_tokens: u32, completion_tokens: u32) -> String {
    json!({
        "choices": [{
            "message": {
                "content": proposal.to_string()
            }
        }],
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens
        }
    })
    .to_string()
}

fn anthropic_body(proposal: &Value, input_tokens: u32, output_tokens: u32) -> String {
    json!({
        "content": [{
            "type": "text",
            "text": format!("```json\n{}\n```", proposal)
        }],
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens
        }
    })
    .to_string()
}

fn keel_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_keel"))
}

#[test]
fn default_mode_stays_deterministic_no_ai_and_missing_opt_in_fails_closed() {
    let snap = valid_snapshot();
    let policy = DiscoveryPolicy::default();
    let report = benchmark_discovery::analyze_snapshot(&snap, &policy, None).unwrap();
    assert_eq!(report.advisor_mode, "deterministic_no_ai");
    assert!(report.advisor_budget.is_none());
    assert!(report.advisor_dry_run_preview.is_none());

    let mut cfg = live_cfg(AdvisorProvider::Openai, 0.05, 2048);
    cfg.opt_in = false;
    let transport = MockTransport::ok(200, "{}");
    let err = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&cfg),
        Some(&transport),
    )
    .unwrap_err();
    assert!(err.to_string().contains("opt-in"), "unexpected: {err}");
    assert_eq!(transport.calls.get(), 0);
}

#[test]
fn live_advisor_happy_path_openai_and_anthropic_with_sealed_holdout_barrier() {
    let snap = valid_snapshot();
    let policy = DiscoveryPolicy::default();
    let base = benchmark_discovery::analyze_snapshot(&snap, &policy, None).unwrap();
    let top = &base.candidates[0];
    assert!(!base.split_manifest.sealed_holdout_ids.is_empty());
    assert!(!base.split_manifest.sealed_holdout_families.is_empty());

    let proposal = json!({
        "pattern_key": "narrow_verify",
        "hypothesis": "Single-crate verification missed dependent crate breakage",
        "alternative_explanation": "Cross-crate tasks touched more files",
        "cited_task_ids": [top.task_ids[0]],
        "claimed_affected_count": top.distinct_affected_tasks,
        "verifier_id": "cargo-workspace-test",
        "requested_command": null,
        "request_execution": false,
        "request_grant": false
    });

    // OpenAI happy path
    let oai_transport = MockTransport::ok(200, openai_body(&proposal, 220, 140));
    let oai_cfg = live_cfg(AdvisorProvider::Openai, 0.05, 2048);
    let oai_rep = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&oai_cfg),
        Some(&oai_transport),
    )
    .unwrap();
    assert_eq!(oai_transport.calls.get(), 1);
    assert_eq!(oai_rep.advisor_mode, "live_advisor_validated");
    assert!(oai_rep.advisor_validation.as_ref().unwrap().accepted);
    let budget = oai_rep.advisor_budget.as_ref().unwrap();
    assert!(budget.budget_enforced);
    assert_eq!(budget.observed_input_tokens, Some(220));
    assert_eq!(budget.observed_output_tokens, Some(140));
    assert!(budget.observed_cost_microdollars.unwrap() > 0);
    let plan = oai_rep.proposed_comparison.as_ref().unwrap();
    assert_eq!(plan.status, PlanStatus::AdvisoryReady);
    assert!(!plan.execution_authorized);
    assert!(!plan.auto_schedule);
    assert_eq!(plan.jobs_started, 0);

    // Sealed holdout barrier: ZERO sealed IDs or families sent in outbound request body.
    let sent_body = oai_transport.last_body.borrow().clone().unwrap();
    for sealed_id in &base.split_manifest.sealed_holdout_ids {
        assert!(
            !sent_body.contains(sealed_id),
            "sealed task id {sealed_id} leaked into advisor prompt"
        );
    }
    for sealed_fam in &base.split_manifest.sealed_holdout_families {
        assert!(
            !sent_body.contains(sealed_fam),
            "sealed family {sealed_fam} leaked into advisor prompt"
        );
    }

    // Anthropic happy path (with markdown code fence stripped cleanly).
    let ant_transport = MockTransport::ok(200, anthropic_body(&proposal, 200, 120));
    let ant_cfg = live_cfg(AdvisorProvider::Anthropic, 0.05, 2048);
    let ant_rep = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&ant_cfg),
        Some(&ant_transport),
    )
    .unwrap();
    assert_eq!(ant_rep.advisor_mode, "live_advisor_validated");
    assert!(ant_rep.advisor_validation.as_ref().unwrap().accepted);
    assert_eq!(
        ant_rep.advisor_budget.unwrap().observed_cost_microdollars,
        Some(4_000) // 200 * 5 + 120 * 25 = 1000 + 3000 microdollars
    );
}

#[test]
fn budget_caps_enforced_before_send_and_on_response_usage() {
    let snap = valid_snapshot();
    let policy = DiscoveryPolicy::default();
    let base = benchmark_discovery::analyze_snapshot(&snap, &policy, None).unwrap();
    let top = &base.candidates[0];

    // Preflight token cap too small -> fails closed before sending.
    let tiny_tok_cfg = live_cfg(AdvisorProvider::Openai, 1.0, 50);
    let transport = MockTransport::ok(200, "{}");
    let err = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&tiny_tok_cfg),
        Some(&transport),
    )
    .unwrap_err();
    assert!(err.to_string().contains("max_tokens"), "unexpected: {err}");
    assert_eq!(transport.calls.get(), 0);

    // Preflight cost cap too small -> fails closed before sending.
    let tiny_cost_cfg = live_cfg(AdvisorProvider::Openai, 0.0001, 2048);
    let err = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&tiny_cost_cfg),
        Some(&transport),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("exceeds operator cap"),
        "unexpected: {err}"
    );
    assert_eq!(transport.calls.get(), 0);

    // Post-response usage exceeds max_tokens -> fails closed.
    let proposal = json!({
        "pattern_key": "narrow_verify",
        "hypothesis": "h",
        "alternative_explanation": "a",
        "cited_task_ids": [top.task_ids[0]],
        "claimed_affected_count": top.distinct_affected_tasks,
        "verifier_id": "cargo-workspace-test"
    });
    let over_tok = MockTransport::ok(200, openai_body(&proposal, 1500, 1000));
    let cfg = live_cfg(AdvisorProvider::Openai, 0.05, 2048);
    let err = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&cfg),
        Some(&over_tok),
    )
    .unwrap_err();
    assert!(err.to_string().contains("max_tokens"), "unexpected: {err}");

    // Post-response cost exceeds max_cost_usd while total tokens remain within max_tokens.
    let tight_cfg = live_cfg(AdvisorProvider::Openai, 0.012, 1000);
    let over_cost = MockTransport::ok(200, openai_body(&proposal, 200, 800)); // 1000+12000=13000 > 12000
    let err = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&tight_cfg),
        Some(&over_cost),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("exceeded operator cap"),
        "unexpected: {err}"
    );

    // Missing usage accounting -> fails closed.
    let no_usage = MockTransport::ok(
        200,
        json!({"choices":[{"message":{"content":proposal.to_string()}}]}).to_string(),
    );
    let err = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&cfg),
        Some(&no_usage),
    )
    .unwrap_err();
    assert!(err.to_string().contains("usage"), "unexpected: {err}");
}

#[test]
fn live_advisor_refuses_fabricated_counts_unknown_ids_sealed_ids_and_commands() {
    let snap = valid_snapshot();
    let policy = DiscoveryPolicy::default();
    let base = benchmark_discovery::analyze_snapshot(&snap, &policy, None).unwrap();
    let sealed_id = base.split_manifest.sealed_holdout_ids[0].clone();

    let bad_proposal = json!({
        "pattern_key": "narrow_verify",
        "hypothesis": "try full tests",
        "alternative_explanation": "more crates touched",
        "cited_task_ids": ["ghost-task-999", sealed_id],
        "claimed_affected_count": 99,
        "verifier_id": "evil-verifier",
        "requested_command": "echo nope",
        "request_execution": true,
        "request_grant": true
    });
    let transport = MockTransport::ok(200, openai_body(&bad_proposal, 180, 90));
    let cfg = live_cfg(AdvisorProvider::Openai, 0.05, 2048);
    let rep = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&cfg),
        Some(&transport),
    )
    .unwrap();
    assert_eq!(rep.advisor_mode, "live_advisor_rejected");
    let v = rep.advisor_validation.unwrap();
    assert!(!v.accepted);
    for expected in [
        "executable_command_forbidden",
        "execution_request_forbidden",
        "grant_request_forbidden",
        "unknown_or_disallowed_verifier",
        "sealed_holdout_referenced:",
        "nonexistent_task_reference:ghost-task-999",
        "inflated_or_mismatched_count",
    ] {
        assert!(
            v.rejected_reasons.iter().any(|r| r.contains(expected)),
            "missing {expected} in {:?}",
            v.rejected_reasons
        );
    }
    // Rejected advisor's verifier must NOT enter the proposed comparison.
    let plan = rep.proposed_comparison.unwrap();
    assert_eq!(plan.verifier_id.as_deref(), Some("cargo-workspace-test"));
    assert_eq!(plan.jobs_started, 0);
    assert!(!plan.execution_authorized);
}

#[test]
fn secrets_timeout_http_error_and_malformed_json_fail_closed() {
    let snap = valid_snapshot();
    let policy = DiscoveryPolicy::default();
    let cfg = live_cfg(AdvisorProvider::Openai, 0.05, 2048);
    let synth_key = format!("{}-{}", "sk", "synthetic123456789");

    // Secret in outbound prompt (via window_id) fails closed before transport call.
    let mut secret_snap = snap.clone();
    secret_snap.window_id = synth_key.clone();
    let transport = MockTransport::ok(200, "{}");
    let err = benchmark_discovery::analyze_snapshot_with_advisor(
        &secret_snap,
        &policy,
        None,
        Some(&cfg),
        Some(&transport),
    )
    .unwrap_err();
    assert!(err.to_string().contains("secret"), "unexpected: {err}");
    assert_eq!(transport.calls.get(), 0);

    // Secret in returned advisor text fails closed before saving/displaying.
    let secret_prop = json!({
        "pattern_key": "narrow_verify",
        "hypothesis": format!("leaked {}", synth_key),
        "alternative_explanation": "none",
        "cited_task_ids": [],
        "claimed_affected_count": 1,
        "verifier_id": "cargo-workspace-test"
    });
    let secret_resp = MockTransport::ok(200, openai_body(&secret_prop, 100, 50));
    let err = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&cfg),
        Some(&secret_resp),
    )
    .unwrap_err();
    assert!(err.to_string().contains("secret"), "unexpected: {err}");

    // Transport timeout / error fails closed.
    let timeout = MockTransport::err("live advisor transport failed or timed out");
    assert!(
        benchmark_discovery::analyze_snapshot_with_advisor(
            &snap,
            &policy,
            None,
            Some(&cfg),
            Some(&timeout),
        )
        .is_err()
    );

    // Non-2xx HTTP status fails closed.
    let rate_limit = MockTransport::ok(429, r#"{"error":"rate_limited"}"#);
    let err = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&cfg),
        Some(&rate_limit),
    )
    .unwrap_err();
    assert!(err.to_string().contains("429"), "unexpected: {err}");

    // Malformed outer JSON fails closed.
    let bad_json = MockTransport::ok(200, "not-json-at-all");
    assert!(
        benchmark_discovery::analyze_snapshot_with_advisor(
            &snap,
            &policy,
            None,
            Some(&cfg),
            Some(&bad_json),
        )
        .is_err()
    );

    // Malformed inner proposal JSON fails closed.
    let bad_inner = MockTransport::ok(
        200,
        json!({
            "choices": [{"message": {"content": "{broken"}}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 20}
        })
        .to_string(),
    );
    assert!(
        benchmark_discovery::analyze_snapshot_with_advisor(
            &snap,
            &policy,
            None,
            Some(&cfg),
            Some(&bad_inner),
        )
        .is_err()
    );
}

#[test]
fn abstained_window_skips_paid_live_call_and_dry_run_never_touches_network() {
    let mut partial = valid_snapshot();
    partial.coverage.state = CoverageState::Partial;
    let policy = DiscoveryPolicy::default();
    let cfg = live_cfg(AdvisorProvider::Openai, 0.05, 2048);
    let transport = MockTransport::ok(200, "{}");

    let rep = benchmark_discovery::analyze_snapshot_with_advisor(
        &partial,
        &policy,
        None,
        Some(&cfg),
        Some(&transport),
    )
    .unwrap();
    assert_eq!(transport.calls.get(), 0);
    assert_eq!(rep.advisor_mode, "deterministic_no_ai");
    assert!(rep.abstention.is_some());

    // Dry-run builds redacted payload + estimate without transport.
    let snap = valid_snapshot();
    let base = benchmark_discovery::analyze_snapshot(&snap, &policy, None).unwrap();
    let mut dry_cfg = cfg;
    dry_cfg.opt_in = false;
    dry_cfg.dry_run = true;
    let dry = benchmark_discovery::analyze_snapshot_with_advisor(
        &snap,
        &policy,
        None,
        Some(&dry_cfg),
        None,
    )
    .unwrap();
    assert_eq!(dry.advisor_mode, "live_advisor_dry_run");
    let preview = dry.advisor_dry_run_preview.unwrap();
    assert!(!preview.network_called);
    assert_eq!(
        preview.sealed_holdouts_excluded,
        base.split_manifest.sealed_holdout_ids.len()
    );
    let payload_str = preview.redacted_payload.to_string();
    for sealed_id in &base.split_manifest.sealed_holdout_ids {
        assert!(!payload_str.contains(sealed_id));
    }
}

#[test]
fn cli_dry_run_missing_caps_and_load_summary_guard() {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("keel-spec50-live-{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let snap_path = dir.join("snapshot.json");
    let snap = valid_snapshot();
    fs::write(&snap_path, serde_json::to_string_pretty(&snap).unwrap()).unwrap();

    // --advisor-live without --max-cost-usd / --max-tokens must fail closed.
    let out = keel_bin()
        .args([
            "benchmark",
            "discover",
            "analyze",
            "--input",
            snap_path.to_str().unwrap(),
            "--advisor-live",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());

    // --advisor-dry-run succeeds offline with zero credentials.
    let out = keel_bin()
        .args([
            "benchmark",
            "discover",
            "analyze",
            "--input",
            snap_path.to_str().unwrap(),
            "--advisor-dry-run",
            "--max-cost-usd",
            "0.05",
            "--max-tokens",
            "2048",
            "--json",
        ])
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["advisor_mode"], "live_advisor_dry_run");
    assert_eq!(val["advisor_dry_run_preview"]["network_called"], false);
    assert_eq!(val["advisor_budget"]["budget_enforced"], true);

    // load_summary surfaces saved advisory-only report and rejects tampered execution_authorized=true.
    let ev_dir = dir.join("evidence");
    let disc_dir = ev_dir.join("benchmark-discovery");
    fs::create_dir_all(&disc_dir).unwrap();
    let ok_report = json!({
        "version": 1,
        "window_id": "saved-ok",
        "source_revision": "rev-1",
        "advisor_mode": "live_advisor_validated",
        "advisor_budget": {"budget_enforced": true},
        "proposed_comparison": {
            "execution_authorized": false,
            "auto_schedule": false,
            "jobs_started": 0
        }
    });
    let tampered = json!({
        "version": 1,
        "window_id": "saved-bad",
        "source_revision": "rev-1",
        "advisor_mode": "live_advisor_validated",
        "proposed_comparison": {
            "execution_authorized": true,
            "auto_schedule": false,
            "jobs_started": 1
        }
    });
    fs::write(disc_dir.join("01-ok.json"), ok_report.to_string()).unwrap();
    fs::write(disc_dir.join("02-bad.json"), tampered.to_string()).unwrap();
    let summary = benchmark_discovery::load_summary(Some(&ev_dir));
    assert_eq!(summary["advisor_mode"], "live_advisor_validated");
    assert_eq!(summary["advisor_budget_enforced"], true);
    let reports = summary["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["window_id"], "saved-ok");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn endpoint_model_and_curl_config_validation() {
    assert!(validate_endpoint_url("https://api.openai.com/v1/chat/completions", false).is_ok());
    assert!(validate_endpoint_url("http://127.0.0.1:8080/v1/chat/completions", true).is_ok());
    assert!(validate_endpoint_url("http://api.openai.com/v1/chat/completions", true).is_err());
    assert!(validate_endpoint_url("https://user:pass@api.openai.com/v1", false).is_err());
    assert!(validate_endpoint_url("https://api.openai.com/../secret", false).is_err());
    assert!(validate_model_pin("gpt-4.1-mini").is_ok());
    assert!(validate_model_pin("claude-haiku-4-5-20251001").is_ok());
    assert!(validate_model_pin("auto").is_err());
    assert!(validate_model_pin("gpt-4o-latest").is_err());

    assert_eq!(curl_config_escape(r#"a"b\c	d"#).unwrap(), r#"a\"b\\c\td"#);
    assert!(curl_config_escape("bad\nline").is_err());

    let req = AdvisorHttpRequest {
        provider: AdvisorProvider::Anthropic,
        model: "claude-haiku-4-5-20251001".to_owned(),
        endpoint_url: "https://api.anthropic.com/v1/messages".to_owned(),
        body_json: r#"{"ok":true}"#.to_owned(),
        timeout_seconds: 30,
        max_response_bytes: 64 * 1024,
        api_key_env: None,
    };
    let cfg = build_curl_config(&req, Some("test-placeholder-key")).unwrap();
    assert!(cfg.contains("anthropic-version: 2023-06-01"));
    assert!(cfg.contains("x-api-key: test-placeholder-key"));
    assert!(cfg.contains(r#"data-raw = "{\"ok\":true}""#));
}
