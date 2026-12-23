//! Integration tests for Spec 55: Personal Model Benchmarks v1.
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use keel::benchmark::curate::{
    CandidateSource, CandidateTask, FilterOutcome, TestKind, check_gha_expressions,
    check_under_specified, deprioritize_rust_after_two_slow, detect_verifier, fits_size_limits,
    has_file_overlap, select_diverse,
};
use keel::benchmark::harness::{
    HarnessKind, ParsedStream, build_argv, choose_harness, current_setup_env,
    is_local_check_allowed, parse_stream, safe_cargo_cache_dir,
};
use keel::benchmark::runner::{
    PrepareConfig, ProgressSnapshot, RunConfig, prepare_suite, run_suite, write_job_active_groups,
    write_job_progress,
};
use keel::benchmark::verdict::{
    Profile, RULES_VERSION, VerdictInput, VerdictKind, VerdictReason, clearly_cheaper_to_run,
    evaluate,
};
use keel::benchmark::{demo_try_payload, profile_allows_proposal};
use serde_json::{Value, json};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_keel")
}

#[test]
fn verdict_table_covers_every_quick_and_thorough_row_and_quick_never_upgrades() {
    // Quick row 1: setup changed / identity mismatch / stopped early -> CouldNotCompare
    for (setup_changed, identity_mismatch, stopped) in [
        (true, false, None),
        (false, true, None),
        (false, false, Some("quota_exhausted".to_owned())),
    ] {
        let v = evaluate(&VerdictInput {
            profile: Some(Profile::Quick),
            setup_changed,
            identity_mismatch,
            stopped_reason: stopped,
            valid_pairs: 3,
            informative_tasks: 3,
            tasks_won: 3,
            ..Default::default()
        });
        assert_eq!(v.rules_version, RULES_VERSION);
        assert_eq!(v.verdict, VerdictKind::Inconclusive);
        assert_eq!(v.reason, VerdictReason::CouldNotCompare);
        assert!(!v.can_propose);
    }

    // Quick row 2: < 3 valid pairs or < 2 informative tasks -> NotEnoughEvidence
    let v = evaluate(&VerdictInput {
        profile: Some(Profile::Quick),
        valid_pairs: 2,
        informative_tasks: 2,
        tasks_won: 2,
        ..Default::default()
    });
    assert_eq!(v.verdict, VerdictKind::Inconclusive);
    assert_eq!(v.reason, VerdictReason::NotEnoughEvidence);

    // Quick row 3: more lost than won -> Hold
    let v = evaluate(&VerdictInput {
        profile: Some(Profile::Quick),
        valid_pairs: 3,
        informative_tasks: 3,
        tasks_won: 0,
        tasks_lost: 1,
        ..Default::default()
    });
    assert_eq!(v.verdict, VerdictKind::Hold);
    assert_eq!(v.reason, VerdictReason::MoreLostThanWon);
    assert_eq!(v.headline, "Hold your current model");

    // Quick row 4: >= 1 won and 0 lost -> Inconclusive (promising), NEVER upgrade
    let v = evaluate(&VerdictInput {
        profile: Some(Profile::Quick),
        valid_pairs: 3,
        informative_tasks: 3,
        tasks_won: 3,
        tasks_lost: 0,
        ..Default::default()
    });
    assert_eq!(v.verdict, VerdictKind::Inconclusive);
    assert_eq!(v.reason, VerdictReason::Promising);

    // Quick row 5: 0 won, 0 lost, clearly cheaper -> Inconclusive (same_results_less_effort)
    let v = evaluate(&VerdictInput {
        profile: Some(Profile::Quick),
        valid_pairs: 3,
        informative_tasks: 3,
        median_time_both_passed: Some((1000.0, 750.0)),
        median_tokens_both_passed: Some((1000.0, 1050.0)),
        ..Default::default()
    });
    assert_eq!(v.verdict, VerdictKind::Inconclusive);
    assert_eq!(v.reason, VerdictReason::SameResultsLessEffort);

    // Quick row 6: anything else -> NoClearDifference
    let v = evaluate(&VerdictInput {
        profile: Some(Profile::Quick),
        valid_pairs: 3,
        informative_tasks: 3,
        tasks_won: 1,
        tasks_lost: 1,
        ..Default::default()
    });
    assert_eq!(v.verdict, VerdictKind::Inconclusive);
    assert_eq!(v.reason, VerdictReason::NoClearDifference);

    // AC-9 exhaustive guard: Quick never returns Upgrade for any combination.
    for won in 0..=3 {
        for lost in 0..=3 {
            let v = evaluate(&VerdictInput {
                profile: Some(Profile::Quick),
                valid_pairs: 3,
                informative_tasks: 3,
                tasks_won: won,
                tasks_lost: lost,
                median_time_both_passed: Some((100.0, 10.0)),
                median_tokens_both_passed: Some((100.0, 10.0)),
                ..Default::default()
            });
            assert_ne!(v.verdict, VerdictKind::Upgrade);
        }
    }

    // Thorough row 1..7
    assert_eq!(
        evaluate(&VerdictInput {
            profile: Some(Profile::Thorough),
            all_pairs_valid: false,
            informative_tasks: 5,
            ..Default::default()
        })
        .reason,
        VerdictReason::CouldNotCompare
    );
    assert_eq!(
        evaluate(&VerdictInput {
            profile: Some(Profile::Thorough),
            all_pairs_valid: true,
            informative_tasks: 2,
            ..Default::default()
        })
        .reason,
        VerdictReason::NotEnoughEvidence
    );
    assert_eq!(
        evaluate(&VerdictInput {
            profile: Some(Profile::Thorough),
            all_pairs_valid: true,
            informative_tasks: 4,
            critical_failures_challenger: 1,
            pairs_won: 5,
            ..Default::default()
        })
        .reason,
        VerdictReason::CriticalFailure
    );
    assert_eq!(
        evaluate(&VerdictInput {
            profile: Some(Profile::Thorough),
            all_pairs_valid: true,
            informative_tasks: 4,
            pairs_won: 1,
            pairs_lost: 2,
            ..Default::default()
        })
        .verdict,
        VerdictKind::Hold
    );
    assert_eq!(
        evaluate(&VerdictInput {
            profile: Some(Profile::Thorough),
            all_pairs_valid: true,
            informative_tasks: 4,
            tasks_regressed: 0,
            tasks_improved: 2,
            ..Default::default()
        })
        .verdict,
        VerdictKind::Upgrade
    );
    assert_eq!(
        evaluate(&VerdictInput {
            profile: Some(Profile::Thorough),
            all_pairs_valid: true,
            informative_tasks: 4,
            tasks_regressed: 0,
            tasks_improved: 0,
            median_tokens_both_passed: Some((1000.0, 700.0)),
            ..Default::default()
        })
        .reason,
        VerdictReason::SameResultsLessEffort
    );
    assert_eq!(
        evaluate(&VerdictInput {
            profile: Some(Profile::Thorough),
            all_pairs_valid: true,
            informative_tasks: 4,
            tasks_regressed: 0,
            tasks_improved: 0,
            ..Default::default()
        })
        .reason,
        VerdictReason::NoReasonToSwitch
    );
    assert_eq!(
        evaluate(&VerdictInput {
            profile: Some(Profile::Thorough),
            all_pairs_valid: true,
            informative_tasks: 4,
            tasks_regressed: 1,
            tasks_improved: 1,
            ..Default::default()
        })
        .reason,
        VerdictReason::MixedResults
    );

    // Clearly cheaper rejects trade-off where one known metric is > 20% worse.
    assert!(!clearly_cheaper_to_run(
        Some((100.0, 70.0)),
        Some((100.0, 125.0))
    ));
}

#[test]
fn harness_precedence_and_argv_never_uses_full_auto_for_codex() {
    assert_eq!(
        choose_harness(
            "gpt-5",
            Some(HarnessKind::Claude),
            Some(HarnessKind::Codex),
            HarnessKind::Codex
        ),
        HarnessKind::Claude
    );
    assert_eq!(
        choose_harness(
            "custom-model",
            None,
            Some(HarnessKind::Codex),
            HarnessKind::Claude
        ),
        HarnessKind::Codex
    );
    assert_eq!(
        choose_harness("gpt-5-mini", None, None, HarnessKind::Claude),
        HarnessKind::Codex
    );
    assert_eq!(
        choose_harness("unknown-x", None, None, HarnessKind::Claude),
        HarnessKind::Claude
    );

    let codex_argv = build_argv(HarnessKind::Codex, "gpt-5", "Fix bug", 1_250_000);
    assert!(codex_argv.contains(&"--ephemeral".to_owned()));
    assert!(!codex_argv.contains(&"--full-auto".to_owned()));
    assert!(!HarnessKind::Codex.capabilities().enforces_cost_cap);

    let claude_argv = build_argv(HarnessKind::Claude, "claude-opus-5-5", "Fix bug", 1_250_000);
    assert!(claude_argv.contains(&"--no-session-persistence".to_owned()));
    assert!(claude_argv.contains(&"--strict-mcp-config".to_owned()));
    assert!(claude_argv.contains(&"--max-budget-usd".to_owned()));
    assert!(HarnessKind::Claude.capabilities().enforces_cost_cap);
}

#[test]
fn rate_limit_event_parsed_structurally_without_overage_false_positive() {
    let mut parsed = ParsedStream::default();
    // Allowed event carrying "overageStatus": "rejected" must NOT trigger quota stop.
    parsed.apply_event(
        HarnessKind::Claude,
        &json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "allowed",
                "overageStatus": "rejected",
                "rateLimitType": "five_hour"
            }
        }),
    );
    assert!(!parsed.quota_exhausted);

    // Rejected rate_limit_info.status MUST trigger quota exhaustion.
    parsed.apply_event(
        HarnessKind::Claude,
        &json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "rejected",
                "resetsAt": "2026-12-23T02:50:00Z",
                "rateLimitType": "five_hour"
            }
        }),
    );
    assert!(parsed.quota_exhausted);
    assert_eq!(
        parsed.quota_reset_at.as_deref(),
        Some("2026-12-23T02:50:00Z")
    );
    assert_eq!(parsed.rate_limit_type.as_deref(), Some("five_hour"));

    // Explicit budget subtype triggers cost_cap_stopped; high cost alone does not.
    let stream_ok = parse_stream(
        HarnessKind::Claude,
        b"{\"type\":\"result\",\"subtype\":\"success\",\"total_cost_usd\":1.40,\"modelUsage\":{\"claude-opus-5-5\":{}}}\n",
    );
    assert!(!stream_ok.cost_cap_stopped);
    assert_eq!(stream_ok.observed_model.as_deref(), Some("claude-opus-5-5"));

    let stream_cap = parse_stream(
        HarnessKind::Claude,
        b"{\"type\":\"result\",\"subtype\":\"error_max_budget_usd\",\"total_cost_usd\":1.26}\n",
    );
    assert!(stream_cap.cost_cap_stopped);
}

#[test]
fn local_checks_policy_accepts_allowed_forms_and_rejects_mixed_or_installs() {
    let checkout = Path::new("/tmp/attempt-worktree");
    let allowed = [
        "pytest -q tests/test_a.py",
        "python -m pytest -q",
        "python -m unittest tests.test_a",
        "python3 -B -m pytest tests/",
        "python3 -B -m unittest tests.test_a",
        "vitest run",
        "jest src/a.test.ts",
        "tsc --noEmit",
        "npm test",
        "npm run test:unit",
        "npx --no-install vitest run",
        "./node_modules/.bin/tsc --noEmit",
        "cargo test --offline --test api",
        "cargo check",
        "go test ./...",
        "cd sub && pytest -q | tail -5",
        "cd /tmp/attempt-worktree/pkg && cargo test --offline 2>&1 | head -20",
    ];
    for cmd in allowed {
        assert!(
            is_local_check_allowed(cmd, Some(checkout)),
            "should allow: {cmd}"
        );
    }

    let denied = [
        "npm install lodash",
        "pytest -q && git push origin main",
        "cd ../outside && pytest -q",
        "python3 -m unittest tests.a; pip install foo",
        "cargo test $(whoami)",
        "cargo test > /tmp/out.txt",
        "echo hi | head -1",
    ];
    for cmd in denied {
        assert!(
            !is_local_check_allowed(cmd, Some(checkout)),
            "should deny: {cmd}"
        );
    }
}

#[test]
fn curation_filter_overlap_size_limits_and_rust_deprioritization() {
    assert!(has_file_overlap(
        &["src/a.rs".into(), "tests/a.rs".into()],
        &["src/a.rs".into()]
    ));
    assert!(!has_file_overlap(
        &["src/a.rs".into()],
        &["src/b.rs".into()]
    ));

    assert!(fits_size_limits(Profile::Quick, 4, 120));
    assert!(!fits_size_limits(Profile::Quick, 5, 80));
    assert!(!fits_size_limits(Profile::Quick, 3, 204));
    assert!(fits_size_limits(Profile::Thorough, 8, 300));

    assert_eq!(
        detect_verifier(&["src/lib.rs".into()]),
        None,
        "Rust unit tests inside src/ cannot be hidden"
    );
    assert_eq!(
        detect_verifier(&["tests/api_test.rs".into()]).map(|(k, _)| k),
        Some(TestKind::RustIntegration)
    );
    assert_eq!(
        detect_verifier(&["pkg/handler_test.go".into()]).map(|(k, _)| k),
        Some(TestKind::GoTest)
    );

    // Under-specified checks: missing literal, CLI flag, route, Rust format literal, unseen helper.
    assert!(matches!(
        check_under_specified(
            "Fix timeout",
            "fn run() {}",
            "assert_eq!(msg, \"exact new text\");",
            ""
        ),
        FilterOutcome::UnderSpecified {
            reason: "missing_literal",
            ..
        }
    ));
    assert!(matches!(
        check_under_specified("Add logging", "fn run() {}", "cmd.arg(\"--log-file\")", ""),
        FilterOutcome::UnderSpecified {
            reason: "missing_literal",
            ..
        }
    ));
    assert!(matches!(
        check_under_specified(
            "Add route",
            "fn run() {}",
            "client.get(\"/v1/items/{id}/status\")",
            ""
        ),
        FilterOutcome::UnderSpecified {
            reason: "missing_literal",
            ..
        }
    ));
    assert!(matches!(
        check_under_specified(
            "Refactor parser",
            "fn parse() {}",
            "assert!(_hidden_helper() == 1);",
            "def _hidden_helper(): pass"
        ),
        FilterOutcome::UnderSpecified {
            reason: "unseen_symbol",
            ..
        }
    ));
    assert_eq!(
        check_under_specified(
            "Return 'ok' for healthy checks",
            "fn health() {}",
            "assert_eq!(health(), \"ok\");",
            ""
        ),
        FilterOutcome::Pass
    );

    let make = |id: &str, repo: &str, kind: TestKind, pinned: bool, recency: i64| CandidateTask {
        task_id: id.into(),
        repo_name: repo.into(),
        repo_path: PathBuf::from("/tmp/repo"),
        orig_commit: format!("{id}-sha"),
        parent_commit: format!("{id}-parent"),
        title: id.into(),
        prompt: "p".into(),
        source: CandidateSource::Session,
        test_kind: kind,
        test_paths: vec![],
        verifier: vec![],
        files_changed: 2,
        non_test_lines: 20,
        pinned,
        ui_or_snapshot_test: false,
        retries_and_loops: 1,
        recency_unix: recency,
    };

    let selected = select_diverse(
        vec![
            make("r1", "alpha", TestKind::Pytest, false, 100),
            make("r2", "alpha", TestKind::Pytest, false, 99),
            make("r3", "alpha", TestKind::Pytest, false, 98),
            make("r4", "beta", TestKind::Pytest, false, 50),
        ],
        3,
    );
    assert_eq!(selected[0].task_id, "r1");
    assert_eq!(selected[1].task_id, "r2");
    assert_eq!(selected[2].task_id, "r4");

    let mut queue = vec![
        make("rust1", "alpha", TestKind::RustIntegration, true, 100),
        make("py1", "beta", TestKind::Pytest, false, 50),
        make("rust2", "gamma", TestKind::RustIntegration, false, 40),
    ];
    deprioritize_rust_after_two_slow(&mut queue, 2);
    assert_eq!(queue[0].task_id, "py1");
    assert_eq!(queue[1].task_id, "rust1");
    assert_eq!(queue[2].task_id, "rust2");
}

#[test]
fn demo_try_cli_is_deterministic_and_env_allowlist_and_cargo_cache_guard() {
    let first = Command::new(bin())
        .args(["benchmark", "try", "model-next", "--demo", "--json"])
        .output()
        .expect("run keel benchmark try --demo");
    assert!(first.status.success());
    let second = Command::new(bin())
        .args(["benchmark", "try", "model-next", "--demo", "--json"])
        .output()
        .expect("run keel benchmark try --demo again");
    assert!(second.status.success());
    assert_eq!(first.stdout, second.stdout);

    let payload: Value = serde_json::from_slice(&first.stdout).expect("valid json");
    assert_eq!(payload["provenance"], "demo_simulated");
    assert_eq!(payload["execution_authorized"], false);
    assert_eq!(payload["verdict"]["can_propose"], false);
    assert_eq!(payload, demo_try_payload("model-next", None, None, false));

    // Env allowlist excludes unrelated secrets.
    let mut source = BTreeMap::new();
    source.insert("PATH".into(), "/usr/bin".into());
    source.insert("UNRELATED_SECRET".into(), "must-not-leak".into());
    let filtered = current_setup_env(HarnessKind::Claude, &source);
    assert_eq!(filtered.get("PATH").map(String::as_str), Some("/usr/bin"));
    assert!(!filtered.contains_key("UNRELATED_SECRET"));

    // Cargo cache helper refuses directories containing credentials.toml.
    let tmp = std::env::temp_dir().join(format!("keel-spec55-cargo-{}", std::process::id()));
    let _ = std::fs::create_dir_all(tmp.join("registry"));
    assert_eq!(safe_cargo_cache_dir(&tmp), Some(tmp.join("registry")));
    std::fs::write(tmp.join("credentials.toml"), "placeholder").expect("write marker");
    assert_eq!(safe_cargo_cache_dir(&tmp), None);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn quick_profile_rejects_proposals_and_legacy_suites_reject_one_pair() {
    let quick_suite = json!({
        "version": 1,
        "synthetic": false,
        "seed": 7,
        "pairs": 1,
        "profile": "quick",
        "max_microdollars_per_attempt": 1_250_000,
        "baseline": {
            "provider": "anthropic",
            "model_revision": "model-current",
            "harness_build": "claude-2",
            "effort_policy_sha256": "a".repeat(64)
        },
        "challenger": {
            "provider": "anthropic",
            "model_revision": "model-next",
            "harness_build": "claude-2",
            "effort_policy_sha256": "a".repeat(64)
        },
        "cases": [{"id": "case-one", "sha256": "b".repeat(64)}]
    });
    assert!(!profile_allows_proposal(&quick_suite.to_string()).expect("quick suite parses"));

    let mut legacy_one_pair = quick_suite;
    legacy_one_pair
        .as_object_mut()
        .expect("obj")
        .remove("profile");
    assert!(
        profile_allows_proposal(&legacy_one_pair.to_string()).is_err(),
        "legacy suite without profile must still reject pairs: 1"
    );
}

fn git_ok(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .status()
        .expect("run git");
    assert!(status.success(), "git {:?} failed", args);
}

fn write_exec(path: &Path, content: &str) {
    std::fs::write(path, content).expect("write script");
    let mut perms = std::fs::metadata(path).expect("meta").permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(path, perms).expect("chmod");
}

#[test]
fn gha_expression_guard_rejects_hidden_steps_outputs_and_expressions() {
    assert!(matches!(
        check_gha_expressions(
            "Update CI workflow",
            "name: ci\non: push\n",
            "run: echo ${{ steps.meta.outputs.tag }}"
        ),
        FilterOutcome::UnderSpecified {
            reason: "missing_gha_expression",
            ..
        }
    ));
    assert!(matches!(
        check_gha_expressions(
            "Check workflow output",
            "name: ci\n",
            "assert 'steps.build.outputs.version' in data"
        ),
        FilterOutcome::UnderSpecified {
            reason: "missing_gha_expression",
            ..
        }
    ));
    assert_eq!(
        check_gha_expressions(
            "Use steps.build.outputs.version in output",
            "name: ci\n",
            "assert 'steps.build.outputs.version' in data"
        ),
        FilterOutcome::Pass
    );
}

#[test]
fn stage1_and_stage2_full_offline_lifecycle_with_mock_harness_and_0o600_files() {
    let root = std::env::temp_dir().join(format!("keel-spec55-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let state = root.join("state");
    let home = root.join("home");
    let repo = root.join("sample_repo");
    std::fs::create_dir_all(state.join("jobs/job-e2e-0001")).expect("create job dir");
    std::fs::create_dir_all(&home).expect("create home");
    std::fs::create_dir_all(repo.join("tests")).expect("create repo tests");
    std::fs::create_dir_all(repo.join(".github/workflows")).expect("create workflow dir");

    git_ok(&repo, &["init", "-q"]);
    std::fs::write(
        repo.join("calc.py"),
        "def add(a, b):\n    return 0\n\ndef sub(a, b):\n    return 0\n\ndef mul(a, b):\n    return 0\n",
    )
    .expect("write calc.py");
    std::fs::write(
        repo.join("tests/test_calc.py"),
        "import unittest\n\nclass BaseTest(unittest.TestCase):\n    def test_base(self):\n        self.assertTrue(True)\n",
    )
    .expect("write base test");
    std::fs::write(
        repo.join(".github/workflows/ci.yml"),
        "name: ci\non: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n",
    )
    .expect("write ci.yml");
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "initial commit"]);

    // Commit 1: clean bugfix for add (passes Stage 1, >= 5 non-test lines changed)
    std::fs::write(
        repo.join("calc.py"),
        "def add(a, b):\n    # Validate inputs and return sum\n    left = a\n    right = b\n    total = left + right\n    return total\n\n\ndef sub(a, b):\n    return 0\n\n\ndef mul(a, b):\n    return 0\n",
    )
    .expect("update add");
    std::fs::write(
        repo.join("tests/test_add.py"),
        "import unittest\nfrom calc import add\n\nclass AddTest(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n",
    )
    .expect("write test_add");
    git_ok(&repo, &["add", "."]);
    git_ok(
        &repo,
        &["commit", "-q", "-m", "Fix add in calc.py to return a + b"],
    );

    // Commit 2: hidden GHA expression in workflow YAML (MUST be rejected in Stage 1, >= 5 non-test lines)
    std::fs::write(
        repo.join(".github/workflows/ci.yml"),
        "name: ci\non: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - name: checkout\n        uses: actions/checkout@v4\n      - name: report\n        run: |\n          echo \"${{ steps.secret_step.outputs.val }}\"\n",
    )
    .expect("update ci.yml");
    std::fs::write(
        repo.join("tests/test_ci.py"),
        "import unittest\n\nclass CiTest(unittest.TestCase):\n    def test_ci(self):\n        self.assertTrue(True)\n",
    )
    .expect("write test_ci");
    git_ok(&repo, &["add", "."]);
    git_ok(
        &repo,
        &["commit", "-q", "-m", "Update workflow output step"],
    );

    // Commit 3: clean bugfix for sub (passes Stage 1, >= 5 non-test lines)
    std::fs::write(
        repo.join("calc.py"),
        "def add(a, b):\n    # Validate inputs and return sum\n    left = a\n    right = b\n    total = left + right\n    return total\n\n\ndef sub(a, b):\n    # Validate inputs and return difference\n    left = a\n    right = b\n    diff = left - right\n    return diff\n\n\ndef mul(a, b):\n    return 0\n",
    )
    .expect("update sub");
    std::fs::write(
        repo.join("tests/test_sub.py"),
        "import unittest\nfrom calc import sub\n\nclass SubTest(unittest.TestCase):\n    def test_sub(self):\n        self.assertEqual(sub(7, 2), 5)\n",
    )
    .expect("write test_sub");
    git_ok(&repo, &["add", "."]);
    git_ok(
        &repo,
        &["commit", "-q", "-m", "Fix sub in calc.py to return a - b"],
    );

    // Commit 4: clean bugfix for mul (passes Stage 1, >= 5 non-test lines)
    std::fs::write(
        repo.join("calc.py"),
        "def add(a, b):\n    # Validate inputs and return sum\n    left = a\n    right = b\n    total = left + right\n    return total\n\n\ndef sub(a, b):\n    # Validate inputs and return difference\n    left = a\n    right = b\n    diff = left - right\n    return diff\n\n\ndef mul(a, b):\n    # Validate inputs and return product\n    left = a\n    right = b\n    prod = left * right\n    return prod\n",
    )
    .expect("update mul");
    std::fs::write(
        repo.join("tests/test_mul.py"),
        "import unittest\nfrom calc import mul\n\nclass MulTest(unittest.TestCase):\n    def test_mul(self):\n        self.assertEqual(mul(3, 4), 12)\n",
    )
    .expect("write test_mul");
    git_ok(&repo, &["add", "."]);
    git_ok(
        &repo,
        &["commit", "-q", "-m", "Fix mul in calc.py to return a * b"],
    );

    let mut prep_cfg = PrepareConfig::for_model(
        state.clone(),
        home.clone(),
        vec![root.clone()],
        "claude-opus-next".into(),
        "claude-opus-curr".into(),
        HarnessKind::Claude,
        Profile::Quick,
    );
    prep_cfg.explicit_repos = vec![repo];
    let suite = prepare_suite(&prep_cfg, None).expect("Stage 1 prepare_suite");
    assert!(
        suite.tasks.len() >= 3,
        "expected >= 3 checked tasks, got {} (rejected: {:?})",
        suite.tasks.len(),
        suite.rejected
    );
    assert!(
        suite
            .rejected
            .iter()
            .any(|r| r.reason == "missing_gha_expression"),
        "hidden GHA expression commit must be rejected: {:?}",
        suite.rejected
    );

    // Verify the mock also catches sealed checkout even when parent commits exist.
    // Also double-check run_suite with 3 tasks from a quick suite.
    let suite_path = state
        .join("benchmark-suites")
        .join(format!("{}.json", suite.suite_id));
    let suite_mode = std::fs::metadata(&suite_path)
        .expect("suite metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(suite_mode, 0o600, "suite file must be 0o600");

    // Mock executable harness that checks sealed checkout + env allowlist,
    // emits allowed rate_limit_event with overageStatus: rejected, and fixes code
    // for challenger (3/3) while leaving baseline failing 1 task (2/3) -> promising.
    let mock = root.join("mock_claude.py");
    write_exec(
        &mock,
        r#"#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys

assert "UNRELATED_SECRET" not in os.environ, "secret leaked into harness env"
assert not pathlib.Path(".git/FETCH_HEAD").exists(), "FETCH_HEAD must be deleted"
remotes = subprocess.check_output(["git", "remote"], text=True).strip()
assert remotes == "", "no git remote allowed"
log_lines = subprocess.check_output(["git", "log", "--all", "--format=%H"], text=True).strip().splitlines()
assert len(log_lines) == 1, f"expected 1 commit in sealed checkout, got {len(log_lines)}"

args = sys.argv[1:]
model = args[args.index("--model") + 1]
prompt = args[-1]

calc = pathlib.Path("calc.py")
text = calc.read_text()
if model == "claude-opus-next":
    if "Fix add" in prompt:
        text = text.replace("def add(a, b):\n    return 0", "def add(a, b):\n    return a + b")
    elif "Fix sub" in prompt:
        text = text.replace("def sub(a, b):\n    return 0", "def sub(a, b):\n    return a - b")
    elif "Fix mul" in prompt:
        text = text.replace("def mul(a, b):\n    return 0", "def mul(a, b):\n    return a * b")
    calc.write_text(text)
else:
    # Baseline passes add and sub, leaves mul broken.
    if "Fix add" in prompt:
        text = text.replace("def add(a, b):\n    return 0", "def add(a, b):\n    return a + b")
    elif "Fix sub" in prompt:
        text = text.replace("def sub(a, b):\n    return 0", "def sub(a, b):\n    return a - b")
    calc.write_text(text)

print(json.dumps({
    "type": "rate_limit_event",
    "rate_limit_info": {"status": "allowed", "overageStatus": "rejected", "rateLimitType": "five_hour"}
}))
print(json.dumps({
    "type": "result",
    "subtype": "success",
    "total_cost_usd": 0.12,
    "usage": {"input_tokens": 1000, "output_tokens": 250},
    "modelUsage": {model: {}}
}))
"#,
    );

    let progress_events: Mutex<Vec<ProgressSnapshot>> = Mutex::new(Vec::new());
    let state_for_prog = state.clone();
    let on_progress = |snap: &ProgressSnapshot| {
        let _ = write_job_progress(&state_for_prog, "job-e2e-0001", snap);
        if let Ok(mut g) = progress_events.lock() {
            g.push(snap.clone());
        }
    };
    let state_for_grp = state.clone();
    let on_groups = |pgids: &[u32]| {
        let _ = write_job_active_groups(&state_for_grp, "job-e2e-0001", pgids);
    };

    let mut source_env = BTreeMap::new();
    source_env.insert(
        "PATH".into(),
        std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()),
    );
    source_env.insert("HOME".into(), home.to_string_lossy().into_owned());
    source_env.insert("UNRELATED_SECRET".into(), "must-not-leak".into());

    let completed = run_suite(&RunConfig {
        state_dir: state.clone(),
        suite,
        run_id: Some("run-e2e-0001".into()),
        harness_bin: Some(mock),
        baseline_harness_bin: None,
        challenger_harness_bin: None,
        source_env,
        cargo_home: None,
        cancel: None,
        on_progress: Some(&on_progress),
        on_active_groups: Some(&on_groups),
        readiness_check: None,
    })
    .expect("Stage 2 run_suite");

    assert_eq!(completed.stopped_reason, None);
    assert_eq!(completed.summary.valid_pairs, 3);
    assert_eq!(completed.summary.informative_tasks, 3);
    assert_eq!(completed.summary.challenger_passed, 3);
    assert_eq!(completed.summary.baseline_passed, 2);
    assert_eq!(completed.verdict.verdict, VerdictKind::Inconclusive);
    assert_eq!(completed.verdict.reason, VerdictReason::Promising);
    assert!(completed.attempts.iter().all(|a| a.sealed_ok));

    // Verify progress.json streamed and persisted.
    let events = progress_events.lock().expect("lock").clone();
    assert!(events.len() >= 4, "expected streamed progress updates");
    assert_eq!(events.last().expect("last").status, "completed");
    assert!(state.join("jobs/job-e2e-0001/progress.json").is_file());

    // Verify completed run file exists with 0o600 permissions.
    let run_path = state.join("benchmark-runs/run-e2e-0001.json");
    assert!(run_path.is_file());
    let run_mode = std::fs::metadata(&run_path)
        .expect("run metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(run_mode, 0o600, "run file must be 0o600");

    // Verify scratch directories were cleaned up.
    let tmp_entries: Vec<_> = std::fs::read_dir(state.join("benchmark-tmp"))
        .map(|rd| rd.filter_map(Result::ok).collect())
        .unwrap_or_default();
    assert!(
        tmp_entries.is_empty(),
        "expected empty benchmark-tmp after run, found {:?}",
        tmp_entries
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cancel_kills_harness_and_grandchild_process_group_without_orphans() {
    let root = std::env::temp_dir().join(format!("keel-spec55-cancel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let state = root.join("state");
    let home = root.join("home");
    let repo = root.join("cancel_repo");
    let pid_file = root.join("grandchild.pid");
    std::fs::create_dir_all(&state).expect("state");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(repo.join("tests")).expect("tests");

    git_ok(&repo, &["init", "-q"]);
    std::fs::write(repo.join("app.py"), "def val():\n    return 0\n").expect("app");
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    std::fs::write(
        repo.join("app.py"),
        "def val():\n    # return one\n    v = 1\n    return v\n\n\n",
    )
    .expect("app fix");
    std::fs::write(
        repo.join("tests/test_app.py"),
        "import unittest\nfrom app import val\n\nclass T(unittest.TestCase):\n    def test_v(self):\n        self.assertEqual(val(), 1)\n",
    )
    .expect("test");
    git_ok(&repo, &["add", "."]);
    git_ok(
        &repo,
        &["commit", "-q", "-m", "Fix val in app.py to return 1"],
    );

    let mut prep_cfg = PrepareConfig::for_model(
        state.clone(),
        home.clone(),
        vec![root.clone()],
        "claude-opus-next".into(),
        "claude-opus-curr".into(),
        HarnessKind::Claude,
        Profile::Quick,
    );
    prep_cfg.explicit_repos = vec![repo];
    let suite = prepare_suite(&prep_cfg, None).expect("prepare_suite");
    assert_eq!(suite.tasks.len(), 1);

    let mock = root.join("mock_sleeper.sh");
    write_exec(
        &mock,
        &format!(
            "#!/bin/sh\nsleep 60 &\nGC=$!\necho \"$GC\" > \"{}.tmp\"\nmv \"{}.tmp\" \"{}\"\nwait\n",
            pid_file.display(),
            pid_file.display(),
            pid_file.display()
        ),
    );

    let cancel = Arc::new(AtomicBool::new(false));
    let seen_pgids: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
    let pgids_cb = Arc::clone(&seen_pgids);
    let on_groups = move |pgids: &[u32]| {
        if !pgids.is_empty()
            && let Ok(mut g) = pgids_cb.lock()
        {
            g.extend_from_slice(pgids);
        }
    };

    let cancel_worker = Arc::clone(&cancel);
    let state_worker = state.clone();
    let home_worker = home;
    let handle = std::thread::spawn(move || {
        let mut source_env = BTreeMap::new();
        source_env.insert(
            "PATH".into(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()),
        );
        source_env.insert("HOME".into(), home_worker.to_string_lossy().into_owned());
        run_suite(&RunConfig {
            state_dir: state_worker,
            suite,
            run_id: Some("run-cancel-0001".into()),
            harness_bin: Some(mock),
            baseline_harness_bin: None,
            challenger_harness_bin: None,
            source_env,
            cargo_home: None,
            cancel: Some(&cancel_worker),
            on_progress: None,
            on_active_groups: Some(&on_groups),
            readiness_check: None,
        })
    });

    // Wait up to 10s for grandchild pid file + registered pgid (bounded poll, no blind sleep).
    let wait_until = Instant::now() + Duration::from_secs(10);
    let gc_pid: u32 = loop {
        if pid_file.is_file()
            && let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = raw.trim().parse::<u32>()
            && !seen_pgids.lock().expect("pgids").is_empty()
        {
            break pid;
        }
        assert!(
            Instant::now() < wait_until,
            "mock harness did not start grandchild"
        );
        std::thread::yield_now();
    };

    cancel.store(true, Ordering::Release);
    let completed = handle
        .join()
        .expect("runner thread joined")
        .expect("run_suite result");
    assert_eq!(completed.stopped_reason.as_deref(), Some("cancelled"));

    // Verify grandchild and every registered process group are dead (zero orphans).
    let alive = Command::new("/bin/kill")
        .args(["-0", &gc_pid.to_string()])
        .status()
        .expect("kill -0")
        .success();
    assert!(!alive, "sleeper grandchild {gc_pid} survived cancellation");
    for pgid in seen_pgids.lock().expect("pgids").iter() {
        let group_alive = keel::job_wait::signal_group(*pgid, "-0")
            .expect("signal_group")
            .success();
        assert!(!group_alive, "process group {pgid} survived cancellation");
    }

    let tmp_entries: Vec<_> = std::fs::read_dir(state.join("benchmark-tmp"))
        .map(|rd| rd.filter_map(Result::ok).collect())
        .unwrap_or_default();
    assert!(tmp_entries.is_empty(), "scratch dirs survived cancel");

    let _ = std::fs::remove_dir_all(&root);
}
