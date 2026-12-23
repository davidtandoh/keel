use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::process::Command;

use keel::benchmark_discovery::{
    self, AdvisorProposal, CoverageState, DiscoveryCheckpoint, DiscoveryPolicy, HistorySnapshot,
    PlanStatus, SourceCoverage, WorkflowRecord,
};
use keel::effectiveness::{
    self, ActivationState, AttemptKind, AttentionCategory, AttentionInterval, AttentionSource,
    ComparisonVerdict, Difficulty, EffectivenessEvent, EventLog, EventPayload, ExperimentGateSpec,
    MIN_TASKS_PER_ARM, TerminalState, VerificationEvidence,
};
use serde_json::{Value, json};

fn task_declared(
    event_id: &str,
    task_id: &str,
    t: i64,
    difficulty: Difficulty,
    model: &str,
    harness: &str,
    activation: BTreeMap<String, ActivationState>,
) -> EffectivenessEvent {
    EffectivenessEvent {
        event_id: event_id.to_owned(),
        task_id: task_id.to_owned(),
        occurred_at_epoch_s: t,
        payload: EventPayload::TaskDeclared {
            project: "demo".to_owned(),
            task_class: "bugfix".to_owned(),
            preassigned_difficulty: difficulty,
            criterion_id: "crit-1".to_owned(),
            model_version: model.to_owned(),
            adapter: "cli".to_owned(),
            harness_digest: harness.to_owned(),
            environment: "linux".to_owned(),
            component_activation: activation,
            assigned_before_start: true,
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn attempt(
    event_id: &str,
    task_id: &str,
    attempt_id: &str,
    worker_id: &str,
    kind: AttemptKind,
    start: i64,
    end: i64,
    cost: Option<u64>,
    claimed_complete: bool,
    verification: Option<VerificationEvidence>,
) -> EffectivenessEvent {
    EffectivenessEvent {
        event_id: event_id.to_owned(),
        task_id: task_id.to_owned(),
        occurred_at_epoch_s: end,
        payload: EventPayload::AttemptRecorded {
            attempt_id: attempt_id.to_owned(),
            worker_id: worker_id.to_owned(),
            kind,
            started_at_epoch_s: start,
            ended_at_epoch_s: end,
            queue_seconds: 5,
            execution_seconds: (end - start).max(0) as u64,
            tokens: 1000,
            cost_microdollars: cost,
            claimed_complete,
            verification,
        },
    }
}

fn verified(at: i64) -> VerificationEvidence {
    VerificationEvidence {
        verifier_id: "cargo-test".to_owned(),
        criterion_id: "crit-1".to_owned(),
        passed: true,
        evidence_digest: "abc123def456".to_owned(),
        verified_at_epoch_s: at,
    }
}

fn base_log(cohort_id: &str, attention_enabled: bool) -> EventLog {
    EventLog {
        version: 1,
        cohort_id: cohort_id.to_owned(),
        window_start_epoch_s: 1_000,
        window_end_epoch_s: 2_000,
        cutoff_epoch_s: 10_000,
        followup_seconds: 3_600,
        attention_tracking_enabled: attention_enabled,
        events: Vec::new(),
        attention_intervals: Vec::new(),
    }
}

fn keel_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_keel"))
}

#[test]
fn spec49_unit_of_work_replay_safe_and_claim_without_verifier_rejected() {
    let mut log = base_log("replay-check", false);
    let mut act = BTreeMap::new();
    act.insert("rust-skill".to_owned(), ActivationState::Unknown);
    let ev1 = task_declared(
        "e1",
        "task-1",
        1_100,
        Difficulty::Medium,
        "model-a",
        "h-1",
        act,
    );
    let ev2 = attempt(
        "e2",
        "task-1",
        "a1",
        "worker-1",
        AttemptKind::Primary,
        1_100,
        1_200,
        Some(100),
        true,
        None, // agent claim alone earns no credit
    );
    let ev3 = attempt(
        "e3",
        "task-1",
        "a2",
        "worker-1",
        AttemptKind::Retry,
        1_210,
        1_300,
        Some(100),
        true,
        None,
    );
    let ev4 = attempt(
        "e4",
        "task-1",
        "a3",
        "worker-2",
        AttemptKind::Handoff,
        1_310,
        1_400,
        Some(100),
        true,
        Some(verified(1_400)),
    );
    // Replay all events twice.
    log.events.extend([
        ev1.clone(),
        ev2.clone(),
        ev3.clone(),
        ev4.clone(),
        ev1,
        ev2,
        ev3,
        ev4,
    ]);

    let summary = effectiveness::compute_baseline(&log).unwrap();
    assert_eq!(summary.tasks_total, 1);
    assert_eq!(summary.verified_outcomes, 1);
    assert_eq!(summary.total_attempts, 3);
    assert_eq!(summary.tasks[0].distinct_workers, 2);
    assert_eq!(summary.duplicate_events_ignored, 4);
    assert!(summary.tasks[0].agent_claim_without_verifier);
    assert_eq!(
        summary.tasks[0].unknown_activation_components,
        vec!["rust-skill".to_owned()]
    );
    // Attention is OFF by default so headline rate is hidden.
    assert!(summary.verified_outcomes_per_human_hour.is_none());
    assert!(
        summary
            .headline_suppressed_reasons
            .contains(&"attention_tracking_disabled".to_owned())
    );
}

#[test]
fn spec49_claim_only_task_earns_zero_verified_outcomes() {
    let mut log = base_log("claim-only", false);
    log.events.push(task_declared(
        "e1",
        "task-1",
        1_100,
        Difficulty::Easy,
        "model-a",
        "h-1",
        BTreeMap::new(),
    ));
    log.events.push(attempt(
        "e2",
        "task-1",
        "a1",
        "worker-1",
        AttemptKind::Primary,
        1_100,
        1_200,
        Some(50),
        true,
        None,
    ));
    let summary = effectiveness::compute_baseline(&log).unwrap();
    assert_eq!(summary.verified_outcomes, 0);
    assert!(summary.tasks[0].agent_claim_without_verifier);
}

#[test]
fn spec49_attention_overlap_union_and_headline_suppression_rules() {
    // 10 min review (0..600) overlapping 5 min supervision (480..780) by 2 min => 13 min = 780s.
    assert_eq!(
        effectiveness::union_interval_seconds(&[(0, 600), (480, 780)]),
        780
    );

    // 3 accepted + 1 failed = 4 tasks, 2 confirmed hours (7200s) => 1.5 outcomes/hr.
    let mut log = base_log("cohort-math", true);
    for (i, ok) in [(1, true), (2, true), (3, true), (4, false)] {
        let tid = format!("t-{i}");
        log.events.push(task_declared(
            &format!("d-{i}"),
            &tid,
            1_100 + i,
            Difficulty::Medium,
            "model-a",
            "h-1",
            BTreeMap::new(),
        ));
        log.events.push(attempt(
            &format!("a-{i}"),
            &tid,
            &format!("att-{i}"),
            "w-1",
            AttemptKind::Primary,
            1_100 + i,
            1_300 + i,
            Some(100),
            ok,
            ok.then(|| verified(1_300 + i)),
        ));
        if !ok {
            log.events.push(EffectivenessEvent {
                event_id: format!("c-{i}"),
                task_id: tid.clone(),
                occurred_at_epoch_s: 1_400,
                payload: EventPayload::TaskClosed {
                    state: TerminalState::Failed,
                },
            });
        }
        log.attention_intervals.push(AttentionInterval {
            interval_id: format!("att-int-{i}"),
            operator_id: "op-1".to_owned(),
            task_ids: vec![tid],
            category: AttentionCategory::Review,
            source: AttentionSource::ManualStartStop,
            start_epoch_s: 2_000 + (i - 1) * 1_800,
            end_epoch_s: 2_000 + i * 1_800,
            confirmed: true,
        });
    }
    // Add an estimate interval — must remain strictly separate from measured hours.
    log.attention_intervals.push(AttentionInterval {
        interval_id: "est-1".to_owned(),
        operator_id: "op-1".to_owned(),
        task_ids: vec!["t-1".to_owned()],
        category: AttentionCategory::Setup,
        source: AttentionSource::Estimate,
        start_epoch_s: 9_000,
        end_epoch_s: 9_600,
        confirmed: false,
    });

    let full = effectiveness::compute_baseline(&log).unwrap();
    assert_eq!(full.verified_outcomes, 3);
    assert_eq!(full.failed_tasks, 1);
    assert_eq!(full.measured_human_seconds, 7_200);
    assert_eq!(full.estimate_seconds_separate, 600);
    assert!((full.verified_outcomes_per_human_hour.unwrap() - 1.5).abs() < 1e-6);

    // Reopen one accepted task => rate becomes 1.0 outcomes/hr.
    let mut reopened = log.clone();
    reopened.events.push(EffectivenessEvent {
        event_id: "reopen-1".to_owned(),
        task_id: "t-1".to_owned(),
        occurred_at_epoch_s: 2_500,
        payload: EventPayload::TaskReopened {
            reason: "missed regression".to_owned(),
            defect: true,
        },
    });
    let re = effectiveness::compute_baseline(&reopened).unwrap();
    assert_eq!(re.verified_outcomes, 2);
    assert_eq!(re.total_rework, 1);
    assert!((re.verified_outcomes_per_human_hour.unwrap() - 1.0).abs() < 1e-6);

    // Remove one task's attention evidence => headline rate becomes hidden (None).
    let mut missing = log.clone();
    let deleted = effectiveness::delete_attention_for_task(&mut missing, "t-4");
    assert_eq!(deleted, 1);
    let m = effectiveness::compute_baseline(&missing).unwrap();
    assert!(m.verified_outcomes_per_human_hour.is_none());
    assert!(
        m.headline_suppressed_reasons
            .contains(&"missing_attention_coverage".to_owned())
    );

    // Retention prune removes intervals strictly before cutoff.
    let mut prunable = log;
    let removed = effectiveness::prune_expired_attention(&mut prunable, 4_000);
    assert_eq!(removed, 1);
}

#[test]
fn spec49_confounding_tradeoff_and_experiment_gate_floor() {
    let make_arm = |cohort: &str,
                    count: usize,
                    diff: Difficulty,
                    model: &str,
                    harness: &str,
                    defect_on_first: bool,
                    attention_secs: i64,
                    attention_enabled: bool| {
        let mut log = base_log(cohort, attention_enabled);
        for i in 0..count {
            let tid = format!("task-{i}");
            log.events.push(task_declared(
                &format!("d-{i}"),
                &tid,
                1_100 + i as i64,
                diff,
                model,
                harness,
                BTreeMap::new(),
            ));
            log.events.push(attempt(
                &format!("a-{i}"),
                &tid,
                &format!("att-{i}"),
                "w-1",
                AttemptKind::Primary,
                1_100 + i as i64,
                1_200 + i as i64,
                Some(100),
                true,
                Some(verified(1_200 + i as i64)),
            ));
            if defect_on_first && i == 0 {
                log.events.push(EffectivenessEvent {
                    event_id: format!("r-{i}"),
                    task_id: tid.clone(),
                    occurred_at_epoch_s: 1_500,
                    payload: EventPayload::TaskReopened {
                        reason: "regression".to_owned(),
                        defect: true,
                    },
                });
                log.events.push(attempt(
                    &format!("af-{i}"),
                    &tid,
                    &format!("attf-{i}"),
                    "w-1",
                    AttemptKind::FollowUp,
                    1_510,
                    1_600,
                    Some(100),
                    true,
                    Some(verified(1_600)),
                ));
            }
            if attention_enabled {
                log.attention_intervals.push(AttentionInterval {
                    interval_id: format!("int-{i}"),
                    operator_id: "op-1".to_owned(),
                    task_ids: vec![tid],
                    category: AttentionCategory::Review,
                    source: AttentionSource::ManualStartStop,
                    start_epoch_s: 2_000 + i as i64 * attention_secs,
                    end_epoch_s: 2_000 + (i as i64 + 1) * attention_secs,
                    confirmed: true,
                });
            }
        }
        log
    };

    // Shift to easier tasks => Confounded.
    let base_hard = make_arm("b", 5, Difficulty::Hard, "m1", "h1", false, 600, true);
    let cand_easy = make_arm("c", 5, Difficulty::Easy, "m1", "h2", false, 300, true);
    let rep_shift = effectiveness::build_report(&base_hard, Some(&cand_easy), None).unwrap();
    assert_eq!(
        rep_shift.comparison.unwrap().verdict,
        ComparisonVerdict::Confounded
    );

    // Concurrent model upgrade + harness change => Confounded.
    let base_m1 = make_arm("b", 5, Difficulty::Medium, "m1", "h1", false, 600, true);
    let cand_m2 = make_arm("c", 5, Difficulty::Medium, "m2", "h2", false, 300, true);
    let rep_model = effectiveness::build_report(&base_m1, Some(&cand_m2), None).unwrap();
    let comp_model = rep_model.comparison.unwrap();
    assert_eq!(comp_model.verdict, ComparisonVerdict::Confounded);
    assert!(!comp_model.concurrent_changes.is_empty());

    // Faster arm with defect regression => TradeOff & adoption blocked.
    let cand_buggy = make_arm("c", 5, Difficulty::Medium, "m1", "h2", true, 300, true);
    let gate = ExperimentGateSpec {
        experiment_id: "exp-1".to_owned(),
        primary_metric: "outcomes_per_hour".to_owned(),
        min_useful_effect: 0.5,
        min_tasks_per_arm: 5,
        max_defect_rate: 0.0,
        max_reopen_rate: 0.0,
        max_cost_microdollars_per_task: Some(500),
        mandatory_controls: vec!["cargo-test".to_owned()],
        requires_human_attention: true,
        dry_run: true,
    };
    let rep_tradeoff =
        effectiveness::build_report(&base_m1, Some(&cand_buggy), Some(&gate)).unwrap();
    assert_eq!(
        rep_tradeoff.comparison.as_ref().unwrap().verdict,
        ComparisonVerdict::TradeOff
    );
    let g = rep_tradeoff.experiment_gate.unwrap();
    assert!(g.floor_met);
    assert!(!g.quality_gate_passed);
    assert!(!g.adoption_recommended);
    assert_eq!(g.jobs_started, 0);

    // Arm below floor (4 < 5) is blocked even when declared min_tasks_per_arm < 5.
    let small_b = make_arm("b", 4, Difficulty::Medium, "m1", "h1", false, 600, true);
    let small_c = make_arm("c", 4, Difficulty::Medium, "m1", "h2", false, 300, true);
    let weak_gate = ExperimentGateSpec {
        min_tasks_per_arm: 3,
        ..gate.clone()
    };
    let rep_small =
        effectiveness::build_report(&small_b, Some(&small_c), Some(&weak_gate)).unwrap();
    let gs = rep_small.experiment_gate.unwrap();
    assert_eq!(gs.min_tasks_per_arm_required, MIN_TASKS_PER_ARM);
    assert!(!gs.floor_met);
    assert!(!gs.adoption_recommended);

    // Missing human attention blocks operator time-saving claim.
    let no_att_b = make_arm("b", 5, Difficulty::Medium, "m1", "h1", false, 600, false);
    let no_att_c = make_arm("c", 5, Difficulty::Medium, "m1", "h2", false, 300, false);
    let rep_no_att = effectiveness::build_report(&no_att_b, Some(&no_att_c), Some(&gate)).unwrap();
    let gna = rep_no_att.experiment_gate.unwrap();
    assert!(!gna.operator_time_saving_claim_allowed);
    assert!(!gna.adoption_recommended);
}

#[test]
fn spec49_rejects_forbidden_private_fields_and_secrets() {
    let bad_field = json!({
        "version": 1,
        "cohort_id": "c1",
        "window_start_epoch_s": 0,
        "window_end_epoch_s": 100,
        "cutoff_epoch_s": 200,
        "prompt": "should be forbidden"
    });
    assert!(effectiveness::parse_event_log(&bad_field.to_string()).is_err());

    let synthetic_secret = format!("{}{}", "sk", "-testvalue12345");
    let bad_secret = json!({
        "version": 1,
        "cohort_id": synthetic_secret,
        "window_start_epoch_s": 0,
        "window_end_epoch_s": 100,
        "cutoff_epoch_s": 200
    });
    assert!(effectiveness::parse_event_log(&bad_secret.to_string()).is_err());
}

fn rec(
    task_id: &str,
    attempt_id: &str,
    family: &str,
    pattern: &str,
    model: &str,
    failed: bool,
) -> WorkflowRecord {
    WorkflowRecord {
        task_id: task_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        task_family: family.to_owned(),
        project: "demo".to_owned(),
        pattern_key: pattern.to_owned(),
        model_version: model.to_owned(),
        difficulty: "medium".to_owned(),
        failed,
        reopened: false,
        is_scheduled_rerun: false,
        elapsed_seconds: 120,
        active_human_seconds: None,
        estimated_cost_microdollars: Some(100),
        opted_out: false,
        verifier_id: Some("cargo-workspace-test".to_owned()),
    }
}

fn base_snapshot(records: Vec<WorkflowRecord>) -> HistorySnapshot {
    HistorySnapshot {
        version: 1,
        window_id: "win-1".to_owned(),
        source_revision: "rev-001".to_owned(),
        coverage: SourceCoverage {
            state: CoverageState::Complete,
            missing_sources: Vec::new(),
            skipped_count: 0,
            capped: false,
            freshness_seconds: 60,
        },
        records,
        dismissed_patterns: Vec::new(),
        allowed_verifiers: vec!["cargo-workspace-test".to_owned()],
        exposed_holdout_families: Vec::new(),
        split_seed: Some(7),
        holdout_pct: Some(25),
        budget_microdollars: Some(10_000),
    }
}

#[test]
fn spec50_family_split_keeps_retries_together_and_retires_exposed_holdouts() {
    let mut records = Vec::new();
    for i in 0..12 {
        let fam = format!("fam-{i}");
        records.push(rec(
            &format!("t-{i}-fix"),
            "a1",
            &fam,
            "narrow_verify",
            "m1",
            true,
        ));
        records.push(rec(
            &format!("t-{i}-retry"),
            "a2",
            &fam,
            "narrow_verify",
            "m1",
            true,
        ));
    }
    let snap = base_snapshot(records);
    let mut manifest = benchmark_discovery::split_by_family(&snap, 7, 25).unwrap();
    assert!(!manifest.sealed_holdout_families.is_empty());

    // Ensure no task family ever crosses discovery and sealed partitions.
    let sealed: BTreeSet<&str> = manifest
        .sealed_holdout_ids
        .iter()
        .map(String::as_str)
        .collect();
    let disc: BTreeSet<&str> = manifest
        .workflow_history_ids
        .iter()
        .map(String::as_str)
        .collect();
    assert!(sealed.is_disjoint(&disc));
    for i in 0..12 {
        let fix = format!("t-{i}-fix");
        let retry = format!("t-{i}-retry");
        assert_eq!(
            sealed.contains(fix.as_str()),
            sealed.contains(retry.as_str())
        );
    }

    let old_digest = manifest.split_digest.clone();
    let exposed_fam = manifest.sealed_holdout_families[0].clone();
    assert!(
        benchmark_discovery::retire_exposed_holdout(&mut manifest, &exposed_fam, "leaked", 1234)
            .unwrap()
    );
    assert!(!manifest.sealed_holdout_families.contains(&exposed_fam));
    assert_eq!(manifest.retired_holdout_families.len(), 1);
    assert_ne!(manifest.split_digest, old_digest);
}

#[test]
fn spec50_distinct_task_ranking_abstention_and_advisory_only_proposal() {
    // 1 task retried 10 times vs 4 distinct tasks failing once each.
    let mut records = Vec::new();
    for i in 0..10 {
        records.push(rec(
            "retry-task",
            &format!("r-{i}"),
            "fam-r",
            "noisy_retry",
            "m1",
            true,
        ));
    }
    // Duplicate of r-0 must deduplicate.
    records.push(rec("retry-task", "r-0", "fam-r", "noisy_retry", "m1", true));
    // Scheduled rerun must be excluded.
    let mut scheduled = rec("sched-1", "s-1", "fam-s", "narrow_verify", "m1", true);
    scheduled.is_scheduled_rerun = true;
    records.push(scheduled);

    // 6 distinct tasks across families so discovery partition reliably has >= 3.
    for i in 0..8 {
        records.push(rec(
            &format!("cross-{i}"),
            "a1",
            &format!("fam-c-{i}"),
            "narrow_verify",
            "m1",
            true,
        ));
    }

    let snap = base_snapshot(records);
    let report =
        benchmark_discovery::analyze_snapshot(&snap, &DiscoveryPolicy::default(), None).unwrap();
    assert_eq!(report.advisor_mode, "deterministic_no_ai");
    assert_eq!(report.duplicates_deduplicated, 1);
    assert_eq!(report.scheduled_reruns_excluded, 1);
    assert_eq!(report.candidates[0].pattern_key, "narrow_verify");
    assert!(report.candidates[0].distinct_affected_tasks >= 3);
    assert_eq!(report.frequency_baseline[0].pattern_key, "noisy_retry");
    let plan = report.proposed_comparison.as_ref().unwrap();
    assert!(!plan.execution_authorized);
    assert!(!plan.auto_schedule);
    assert!(plan.approval_required);
    assert_eq!(plan.jobs_started, 0);
    assert_eq!(plan.status, PlanStatus::AdvisoryReady);

    // Partial coverage forces honest abstention.
    let mut partial = snap.clone();
    partial.coverage.state = CoverageState::Partial;
    let rep_partial =
        benchmark_discovery::analyze_snapshot(&partial, &DiscoveryPolicy::default(), None).unwrap();
    assert_eq!(
        rep_partial.abstention.unwrap().reason,
        "partial_or_unavailable_coverage"
    );
    assert!(rep_partial.proposed_comparison.is_none());

    // Thin support forces honest abstention.
    let thin_policy = DiscoveryPolicy {
        min_support_tasks: 99,
        ..Default::default()
    };
    let rep_thin = benchmark_discovery::analyze_snapshot(&snap, &thin_policy, None).unwrap();
    assert_eq!(rep_thin.abstention.unwrap().reason, "thin_support");

    // Unresolved confounder (multiple models) forces honest abstention.
    let disc_task_id = report.candidates[0].task_ids[0].clone();
    let mut conf = snap;
    if let Some(target) = conf.records.iter_mut().find(|r| r.task_id == disc_task_id) {
        target.model_version = "m2".to_owned();
    }
    let rep_conf =
        benchmark_discovery::analyze_snapshot(&conf, &DiscoveryPolicy::default(), None).unwrap();
    assert_eq!(
        rep_conf.abstention.unwrap().reason,
        "unresolved_confounders"
    );
}

#[test]
fn spec50_stub_advisor_rejections_approval_binding_and_checkpoint_resume() {
    let mut records = Vec::new();
    for i in 0..8 {
        records.push(rec(
            &format!("t-{i}"),
            "a1",
            &format!("fam-{i}"),
            "narrow_verify",
            "m1",
            true,
        ));
    }
    let snap = base_snapshot(records);
    let base_report =
        benchmark_discovery::analyze_snapshot(&snap, &DiscoveryPolicy::default(), None).unwrap();
    let sealed_id = base_report.split_manifest.sealed_holdout_ids[0].clone();
    let bad_advisor = AdvisorProposal {
        pattern_key: "narrow_verify".to_owned(),
        hypothesis: "check cross-crate tests".to_owned(),
        alternative_explanation: "tasks touched more crates".to_owned(),
        cited_task_ids: vec!["nonexistent-task".to_owned(), sealed_id],
        claimed_affected_count: 999,
        verifier_id: "unknown-verifier".to_owned(),
        requested_command: Some("rm -r something".to_owned()),
        request_execution: true,
        request_grant: true,
    };
    let checked = benchmark_discovery::analyze_snapshot(
        &snap,
        &DiscoveryPolicy::default(),
        Some(&bad_advisor),
    )
    .unwrap();
    let v = checked.advisor_validation.unwrap();
    assert!(!v.accepted);
    for expected in [
        "executable_command_forbidden",
        "execution_request_forbidden",
        "grant_request_forbidden",
        "unknown_or_disallowed_verifier",
        "sealed_holdout_referenced:",
        "nonexistent_task_reference:nonexistent-task",
        "inflated_or_mismatched_count",
    ] {
        assert!(
            v.rejected_reasons.iter().any(|r| r.contains(expected)),
            "missing rejection {expected} in {:?}",
            v.rejected_reasons
        );
    }

    // Missing budget blocks proposed comparison.
    let top = &base_report.candidates[0];
    let blocked = benchmark_discovery::build_proposed_comparison(
        top,
        Some("cargo-workspace-test"),
        &BTreeSet::from(["cargo-workspace-test".to_owned()]),
        None,
        Vec::new(),
    )
    .unwrap();
    assert_eq!(blocked.status, PlanStatus::Blocked);
    assert!(
        blocked
            .blocked_reasons
            .contains(&"missing_budget_ceiling".to_owned())
    );

    // Approval binding rejects stale digest.
    let plan = base_report.proposed_comparison.unwrap();
    assert!(benchmark_discovery::verify_approval_binding(&plan, &plan.plan_digest).is_ok());
    assert!(benchmark_discovery::verify_approval_binding(&plan, "stale-digest").is_err());

    // Checkpoint resume refuses stale owner, mismatched revision, or altered split.
    let cp = DiscoveryCheckpoint {
        version: 1,
        owner_id: "worker-a".to_owned(),
        source_revision: "rev-001".to_owned(),
        evidence_digest: base_report.evidence_digest,
        split_digest: base_report.split_manifest.split_digest.clone(),
        task_ids: vec!["t-0".to_owned()],
        attempt_ids: vec!["a1".to_owned()],
        last_verified_step: "split".to_owned(),
        decision_status: "pending".to_owned(),
        outstanding_risks: Vec::new(),
        next_check: "preview".to_owned(),
    };
    assert!(
        benchmark_discovery::validate_checkpoint_resume(
            &cp,
            "worker-a",
            "rev-001",
            &base_report.split_manifest.split_digest
        )
        .is_ok()
    );
    assert!(
        benchmark_discovery::validate_checkpoint_resume(
            &cp,
            "worker-b",
            "rev-001",
            &base_report.split_manifest.split_digest
        )
        .is_err()
    );
    assert!(
        benchmark_discovery::validate_checkpoint_resume(
            &cp,
            "worker-a",
            "rev-002",
            &base_report.split_manifest.split_digest
        )
        .is_err()
    );
    assert!(
        benchmark_discovery::validate_checkpoint_resume(&cp, "worker-a", "rev-001", "altered")
            .is_err()
    );
}

#[test]
fn cli_offline_json_replay_for_specs_49_and_50() {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("keel-spec49-50-{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let eff_path = dir.join("events.json");
    let disc_path = dir.join("snapshot.json");

    let mut log = base_log("cli-cohort", false);
    log.events.push(task_declared(
        "e1",
        "t1",
        1_100,
        Difficulty::Medium,
        "m1",
        "h1",
        BTreeMap::new(),
    ));
    log.events.push(attempt(
        "e2",
        "t1",
        "a1",
        "w1",
        AttemptKind::Primary,
        1_100,
        1_200,
        Some(50),
        true,
        Some(verified(1_200)),
    ));
    fs::write(&eff_path, serde_json::to_string(&log).unwrap()).unwrap();

    let eff_out = keel_bin()
        .args(["effectiveness", "report", "--events"])
        .arg(&eff_path)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        eff_out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&eff_out.stdout),
        String::from_utf8_lossy(&eff_out.stderr)
    );
    let eff_json: Value = serde_json::from_slice(&eff_out.stdout).unwrap();
    assert_eq!(eff_json["baseline"]["verified_outcomes"], 1);
    assert!(eff_json["baseline"]["verified_outcomes_per_human_hour"].is_null());

    let mut records = Vec::new();
    for i in 0..8 {
        records.push(rec(
            &format!("t-{i}"),
            "a1",
            &format!("fam-{i}"),
            "narrow_verify",
            "m1",
            true,
        ));
    }
    let snap = base_snapshot(records);
    fs::write(&disc_path, serde_json::to_string(&snap).unwrap()).unwrap();

    let disc_out = keel_bin()
        .args(["benchmark", "discover", "analyze", "--input"])
        .arg(&disc_path)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        disc_out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&disc_out.stdout),
        String::from_utf8_lossy(&disc_out.stderr)
    );
    let disc_json: Value = serde_json::from_slice(&disc_out.stdout).unwrap();
    assert_eq!(disc_json["advisor_mode"], "deterministic_no_ai");
    assert_eq!(disc_json["proposed_comparison"]["jobs_started"], 0);
    assert_eq!(
        disc_json["proposed_comparison"]["execution_authorized"],
        false
    );

    let _ = fs::remove_dir_all(&dir);
}
