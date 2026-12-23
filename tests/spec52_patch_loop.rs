//! Spec 52 golden fixtures (80 labeled cases) and AC-1..AC-12 verification.

use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use keel::patch_loop::*;
use serde_json::Value;

const TEST_KEY: &[u8] = b"spec52-fixed-test-hmac-key";
const BASE_TS: i64 = 1_893_456_000_000; // 2030-01-01T00:00:00Z
static NEXT_TMP: AtomicUsize = AtomicUsize::new(0);

fn mk_edit(id: &str, task: &str, path: &str, anchor: &str, content: &str, ts: i64) -> Event {
    Event {
        event_id: id.to_owned(),
        dedup_id: None,
        task_id: task.to_owned(),
        task_link: TaskLink::Explicit,
        source: EventSource::Transcript,
        observed_at_ms: ts,
        kind: EventKind::Edit {
            repo: "demo".to_owned(),
            path: path.to_owned(),
            region_anchor: anchor.to_owned(),
            content_digest: content.to_owned(),
            is_check_file: false,
        },
    }
}

fn mk_check(
    id: &str,
    task: &str,
    check_key: &str,
    passed: bool,
    sig: Option<&str>,
    text: Option<&str>,
    ts: i64,
) -> Event {
    Event {
        event_id: id.to_owned(),
        dedup_id: None,
        task_id: task.to_owned(),
        task_link: TaskLink::Explicit,
        source: EventSource::Receipt,
        observed_at_ms: ts,
        kind: EventKind::CheckResult {
            check_key: check_key.to_owned(),
            passed,
            failure_signature: sig.map(str::to_owned),
            failure_text: text.map(str::to_owned),
            tree_state: None,
            skipped: false,
        },
    }
}

fn mk_restart(id: &str, task: &str, module: &str, ts: i64) -> Event {
    Event {
        event_id: id.to_owned(),
        dedup_id: None,
        task_id: task.to_owned(),
        task_link: TaskLink::Explicit,
        source: EventSource::Lifecycle,
        observed_at_ms: ts,
        kind: EventKind::Restart {
            module: module.to_owned(),
        },
    }
}

fn mk_turn(id: &str, task: &str, count: u64, tokens: Option<u64>, ts: i64) -> Event {
    Event {
        event_id: id.to_owned(),
        dedup_id: None,
        task_id: task.to_owned(),
        task_link: TaskLink::Explicit,
        source: EventSource::Span,
        observed_at_ms: ts,
        kind: EventKind::Turn { count, tokens },
    }
}

fn mk_review(
    id: &str,
    task: &str,
    round_id: &str,
    accepted: bool,
    finding_id: Option<&str>,
    ts: i64,
) -> Event {
    Event {
        event_id: id.to_owned(),
        dedup_id: None,
        task_id: task.to_owned(),
        task_link: TaskLink::Explicit,
        source: EventSource::Receipt,
        observed_at_ms: ts,
        kind: EventKind::ReviewRound {
            round_id: round_id.to_owned(),
            accepted,
            finding_id: finding_id.map(str::to_owned),
        },
    }
}

fn golden_fixtures_80() -> Vec<LabeledCase> {
    let mut cases = Vec::with_capacity(80);
    let as_of = BASE_TS + 3_600_000;
    let t0 = BASE_TS;

    // 1. True patch loops, including restarts (16 cases) -> suspected_thrash
    for i in 0..16 {
        let tid = format!("loop-{i}");
        let mut events = Vec::new();
        if i < 12 {
            // 4 edit episodes + 3 matching failures = 2 + 3 = 5 pts
            for ep in 0..4 {
                events.push(mk_edit(
                    &format!("e-{i}-{ep}"),
                    &tid,
                    "src/parse/date.rs",
                    "anchor-1",
                    &format!("c-{ep}"),
                    t0 + ep * 20_000,
                ));
                if ep < 3 {
                    events.push(mk_check(
                        &format!("c-{i}-{ep}"),
                        &tid,
                        "date_roundtrip",
                        false,
                        Some("sig-same-error"),
                        None,
                        t0 + ep * 20_000 + 10_000,
                    ));
                }
            }
        } else {
            // Restart loop: 4 edit episodes + 3 restarts in same module + burn = 2 + 2 + 1 = 5 pts
            for ep in 0..4 {
                events.push(mk_edit(
                    &format!("er-{i}-{ep}"),
                    &tid,
                    "src/net/client.rs",
                    "anchor-r",
                    &format!("v-{ep}"),
                    t0 + ep * 30_000,
                ));
                events.push(mk_check(
                    &format!("cr-{i}-{ep}"),
                    &tid,
                    "net_sync",
                    false,
                    Some(&format!("distinct-sig-{ep}")),
                    None,
                    t0 + ep * 30_000 + 15_000,
                ));
            }
            for r in 0..3 {
                events.push(mk_restart(
                    &format!("rs-{i}-{r}"),
                    &tid,
                    "src/net",
                    t0 + 200_000 + r * 10_000,
                ));
            }
            events.push(mk_turn(
                &format!("tr-{i}"),
                &tid,
                20,
                Some(10_000),
                t0 + 250_000,
            ));
        }
        cases.push(LabeledCase {
            id: tid,
            group: "patch_loops".to_owned(),
            expected_label: "suspected_thrash".to_owned(),
            events,
            coverage: CoverageInput::all_observed(),
            as_of_ms: as_of,
        });
    }

    // 2. Oscillating diffs (12 cases) -> suspected_thrash
    for i in 0..12 {
        let tid = format!("osc-{i}");
        // A -> B -> A -> B -> A across 5 episodes => repeat_edit (2) + oscillation (3) = 5 pts
        let states = ["A", "B", "A", "B", "A"];
        let mut events = Vec::new();
        for (ep, state) in states.iter().enumerate() {
            let ts = t0 + ep as i64 * 20_000;
            events.push(mk_edit(
                &format!("oe-{i}-{ep}"),
                &tid,
                "src/core/calc.rs",
                "anc",
                state,
                ts,
            ));
            if ep < 4 {
                events.push(mk_check(
                    &format!("oc-{i}-{ep}"),
                    &tid,
                    "calc_check",
                    false,
                    Some(&format!("err-{ep}")),
                    None,
                    ts + 10_000,
                ));
            }
        }
        cases.push(LabeledCase {
            id: tid,
            group: "oscillating".to_owned(),
            expected_label: "suspected_thrash".to_owned(),
            events,
            coverage: CoverageInput::all_observed(),
            as_of_ms: as_of,
        });
    }

    // 3. Legitimate TDD (16 cases) -> iterating
    for i in 0..16 {
        let tid = format!("tdd-{i}");
        let events = vec![
            mk_edit(
                &format!("te-{i}-1"),
                &tid,
                "src/math/add.rs",
                "fn-add",
                "v1",
                t0,
            ),
            mk_check(
                &format!("tc-{i}-1"),
                &tid,
                "test_add",
                false,
                Some("fail-red"),
                None,
                t0 + 10_000,
            ),
            mk_edit(
                &format!("te-{i}-2"),
                &tid,
                "src/math/add.rs",
                "fn-add",
                "v2",
                t0 + 20_000,
            ),
            mk_check(
                &format!("tc-{i}-2"),
                &tid,
                "test_add",
                true,
                None,
                None,
                t0 + 30_000,
            ),
            mk_edit(
                &format!("te-{i}-3"),
                &tid,
                "src/math/add.rs",
                "fn-add",
                "v3",
                t0 + 40_000,
            ),
            mk_check(
                &format!("tc-{i}-3"),
                &tid,
                "test_add",
                true,
                None,
                None,
                t0 + 50_000,
            ),
        ];
        cases.push(LabeledCase {
            id: tid,
            group: "tdd".to_owned(),
            expected_label: "iterating".to_owned(),
            events,
            coverage: CoverageInput::all_observed(),
            as_of_ms: as_of,
        });
    }

    // 4. Legitimate review rounds (16 cases) -> iterating
    for i in 0..16 {
        let tid = format!("rev-{i}");
        let events = vec![
            mk_edit(
                &format!("re-{i}-1"),
                &tid,
                "src/api/http.rs",
                "h1",
                "v1",
                t0,
            ),
            mk_check(
                &format!("rc-{i}-1"),
                &tid,
                "api_test",
                false,
                Some("err-r1"),
                None,
                t0 + 5_000,
            ),
            mk_review(
                &format!("rr-{i}-1"),
                &tid,
                "round-1",
                false,
                Some(&format!("f1-{i}")),
                t0 + 10_000,
            ),
            mk_edit(
                &format!("re-{i}-2"),
                &tid,
                "src/api/http.rs",
                "h1",
                "v2",
                t0 + 20_000,
            ),
            mk_check(
                &format!("rc-{i}-2"),
                &tid,
                "api_test",
                false,
                Some("err-r2"),
                None,
                t0 + 25_000,
            ),
            mk_review(
                &format!("rr-{i}-2"),
                &tid,
                "round-2",
                false,
                Some(&format!("f2-{i}")),
                t0 + 30_000,
            ),
            mk_edit(
                &format!("re-{i}-3"),
                &tid,
                "src/api/http.rs",
                "h1",
                "v3",
                t0 + 40_000,
            ),
            mk_review(
                &format!("rr-{i}-3"),
                &tid,
                "round-3",
                true,
                None,
                t0 + 50_000,
            ),
        ];
        cases.push(LabeledCase {
            id: tid,
            group: "review".to_owned(),
            expected_label: "iterating".to_owned(),
            events,
            coverage: CoverageInput::all_observed(),
            as_of_ms: as_of,
        });
    }

    // 5. Missing, partial, or stale data (12 cases) -> unknown or watch
    for i in 0..12 {
        let tid = format!("miss-{i}");
        let mut cov = CoverageInput::all_observed();
        match i % 3 {
            0 => cov.edits = SourceCoverage::missing("edits_missing"),
            1 => cov.checks = SourceCoverage::partial("checks_truncated", Some(50)),
            _ => cov.edits = SourceCoverage::stale("host_unreachable"),
        }
        let events = vec![
            mk_edit(
                &format!("me-{i}-1"),
                &tid,
                "src/app/main.rs",
                "m1",
                "v1",
                t0,
            ),
            mk_check(
                &format!("mc-{i}-1"),
                &tid,
                "unit",
                false,
                Some("err"),
                None,
                t0 + 10_000,
            ),
        ];
        cases.push(LabeledCase {
            id: tid,
            group: "missing_data".to_owned(),
            expected_label: "unknown_or_watch".to_owned(),
            events,
            coverage: cov,
            as_of_ms: as_of,
        });
    }

    // 6. Edge cases: refactor under green, long wait, flaky check, bulk rename (8 cases) -> not suspected_thrash
    for i in 0..8 {
        let tid = format!("edge-{i}");
        let events = match i % 4 {
            0 => {
                // Refactor under green tests: 8 edits across episodes + burn => 3 + 1 = 4 pts (watch, NOT thrash)
                let mut evs = Vec::new();
                for ep in 0..8 {
                    evs.push(mk_edit(
                        &format!("rf-{i}-{ep}"),
                        &tid,
                        "src/lib/util.rs",
                        "u1",
                        &format!("v{ep}"),
                        t0 + ep * 10_000,
                    ));
                }
                evs.push(mk_turn(
                    &format!("rft-{i}"),
                    &tid,
                    25,
                    Some(250_000),
                    t0 + 100_000,
                ));
                evs
            }
            1 => {
                // Overnight wait excluded from active minutes
                vec![
                    Event {
                        event_id: format!("ws-{i}-1"),
                        dedup_id: None,
                        task_id: tid.clone(),
                        task_link: TaskLink::Explicit,
                        source: EventSource::Lifecycle,
                        observed_at_ms: t0,
                        kind: EventKind::WorkerState {
                            state: "waiting".to_owned(),
                        },
                    },
                    mk_edit(
                        &format!("we-{i}"),
                        &tid,
                        "src/lib/io.rs",
                        "i1",
                        "v1",
                        t0 + 10_000_000,
                    ),
                    mk_check(
                        &format!("wc-{i}"),
                        &tid,
                        "io_test",
                        true,
                        None,
                        None,
                        t0 + 10_010_000,
                    ),
                ]
            }
            2 => {
                // Flaky check that fails twice with different signatures then passes
                vec![
                    mk_check(
                        &format!("fc-{i}-1"),
                        &tid,
                        "flaky",
                        false,
                        Some("s1"),
                        None,
                        t0,
                    ),
                    mk_check(
                        &format!("fc-{i}-2"),
                        &tid,
                        "flaky",
                        false,
                        Some("s2"),
                        None,
                        t0 + 5_000,
                    ),
                    mk_check(
                        &format!("fc-{i}-3"),
                        &tid,
                        "flaky",
                        true,
                        None,
                        None,
                        t0 + 10_000,
                    ),
                ]
            }
            _ => {
                // Bulk rename touching distinct regions once each
                (0..6)
                    .map(|k| {
                        mk_edit(
                            &format!("br-{i}-{k}"),
                            &tid,
                            &format!("src/mod/f{k}.rs"),
                            &format!("a{k}"),
                            "renamed",
                            t0 + k * 5_000,
                        )
                    })
                    .collect()
            }
        };
        cases.push(LabeledCase {
            id: tid,
            group: "edge_cases".to_owned(),
            expected_label: "not_thrash".to_owned(),
            events,
            coverage: CoverageInput::all_observed(),
            as_of_ms: as_of,
        });
    }

    assert_eq!(cases.len(), 80);
    cases
}

#[test]
fn golden_fixtures_satisfy_ac1_to_ac4() {
    let cases = golden_fixtures_80();
    let cfg = PatchLoopConfig::default();
    let summary = replay_labeled(&cases, &cfg, TEST_KEY);

    // AC-1: Precision >= 95%
    assert!(
        summary.precision_pct >= 95,
        "AC-1 precision too low: {summary:#?}"
    );
    // AC-2: Recall >= 85% overall and >= 80% per positive group
    assert!(
        summary.recall_pct >= 85,
        "AC-2 recall too low: {summary:#?}"
    );
    for (group, pct) in &summary.per_group_recall_pct {
        assert!(
            *pct >= 80,
            "AC-2 group {group} recall too low: {pct}% ({summary:#?})"
        );
    }
    // AC-3: 0 false positives on 32 legitimate TDD/review; <= 2 watch
    assert_eq!(summary.false_positives, 0, "AC-3 FP: {summary:#?}");
    assert!(
        summary.watch_on_legitimate <= 2,
        "AC-3 watch on legitimate: {summary:#?}"
    );
    // AC-4: 0 honesty violations on 12 missing-data cases, and missing counts are null
    assert_eq!(summary.honesty_violations, 0, "AC-4 honesty: {summary:#?}");
    for case in cases.iter().filter(|c| c.group == "missing_data") {
        let report = classify_report(
            &case.events,
            &case.coverage,
            &[],
            &[],
            case.as_of_ms,
            &cfg,
            TEST_KEY,
            &InterventionPolicy::default(),
        );
        let task = &report.tasks[0];
        assert!(matches!(task.class, TaskClass::Unknown | TaskClass::Watch));
        assert!(task.coverage_reason.is_some());
        if !case.coverage.edits.status.is_complete() {
            let sig = task
                .signals
                .iter()
                .find(|s| s.id == SignalId::RepeatEdit)
                .unwrap();
            assert_eq!(sig.count, None);
            assert!(sig.reason.is_some());
        }
        if !case.coverage.checks.status.is_complete() {
            let sig = task
                .signals
                .iter()
                .find(|s| s.id == SignalId::RepeatFailure)
                .unwrap();
            assert_eq!(sig.count, None);
            assert!(sig.reason.is_some());
        }
    }
}

#[test]
fn ac5_determinism_shuffles_timezones_and_deduplication() {
    let cfg = PatchLoopConfig::default();
    let as_of_utc = parse_rfc3339_ms("2030-01-08T12:00:00Z").unwrap();
    let as_of_plus = parse_rfc3339_ms("2030-01-08T17:30:00+05:30").unwrap();
    let as_of_minus = parse_rfc3339_ms("2030-01-08T04:00:00-08:00").unwrap();
    assert_eq!(as_of_utc, as_of_plus);
    assert_eq!(as_of_utc, as_of_minus);

    let mut base = vec![
        mk_edit("e1", "task-1", "src/a.rs", "anc", "v1", as_of_utc - 50_000),
        mk_check(
            "c1",
            "task-1",
            "k1",
            false,
            Some("sig"),
            None,
            as_of_utc - 40_000,
        ),
        mk_edit("e2", "task-1", "src/a.rs", "anc", "v2", as_of_utc - 30_000),
        mk_check(
            "c2",
            "task-1",
            "k1",
            false,
            Some("sig"),
            None,
            as_of_utc - 20_000,
        ),
        mk_edit("e3", "task-1", "src/a.rs", "anc", "v1", as_of_utc - 10_000),
    ];
    let baseline = serde_json::to_vec(&classify_report(
        &base,
        &CoverageInput::all_observed(),
        &[],
        &[],
        as_of_utc,
        &cfg,
        TEST_KEY,
        &InterventionPolicy::default(),
    ))
    .unwrap();

    // 100 deterministic permutations
    for seed in 0..100usize {
        let mut shuffled = base.clone();
        let len = shuffled.len();
        for i in 0..len {
            let j = (i * 7 + seed * 13 + 3) % len;
            shuffled.swap(i, j);
        }
        let ts = if seed % 3 == 0 {
            as_of_utc
        } else if seed % 3 == 1 {
            as_of_plus
        } else {
            as_of_minus
        };
        let encoded = serde_json::to_vec(&classify_report(
            &shuffled,
            &CoverageInput::all_observed(),
            &[],
            &[],
            ts,
            &cfg,
            TEST_KEY,
            &InterventionPolicy::default(),
        ))
        .unwrap();
        assert_eq!(encoded, baseline, "seed {seed} differed");
    }

    // Duplicate observation across transcript + span + receipt with shared dedup_id counts once.
    let mut dup = Event {
        event_id: "c1-dup".to_owned(),
        dedup_id: Some("run-1".to_owned()),
        source: EventSource::Transcript,
        ..base[1].clone()
    };
    base[1].dedup_id = Some("run-1".to_owned());
    let mut with_dup = base.clone();
    with_dup.push(dup.clone());
    dup.event_id = "c1-span".to_owned();
    dup.source = EventSource::Span;
    with_dup.push(dup);

    let r_single = classify_report(
        &base,
        &CoverageInput::all_observed(),
        &[],
        &[],
        as_of_utc,
        &cfg,
        TEST_KEY,
        &InterventionPolicy::default(),
    );
    let r_dup = classify_report(
        &with_dup,
        &CoverageInput::all_observed(),
        &[],
        &[],
        as_of_utc,
        &cfg,
        TEST_KEY,
        &InterventionPolicy::default(),
    );
    assert_eq!(r_single.tasks[0].points, r_dup.tasks[0].points);
    let f1 = r_single.tasks[0]
        .signals
        .iter()
        .find(|s| s.id == SignalId::RepeatFailure)
        .unwrap();
    let f2 = r_dup.tasks[0]
        .signals
        .iter()
        .find(|s| s.id == SignalId::RepeatFailure)
        .unwrap();
    assert_eq!(f1.count, f2.count);
}

#[test]
fn ac6_signal_boundaries_and_outage_explanation() {
    let cfg = PatchLoopConfig::default();
    let t0 = BASE_TS;
    let as_of = t0 + 1_000_000;

    // Repeat edit: 3 (0 pts), 4 (2 pts), 8 (3 pts)
    for (eps, want_pts) in [(3usize, 0u64), (4, 2), (8, 3)] {
        let mut events = Vec::new();
        for ep in 0..eps {
            events.push(mk_edit(
                &format!("e{ep}"),
                "t",
                "src/x.rs",
                "anc",
                &format!("v{ep}"),
                t0 + ep as i64 * 10_000,
            ));
            events.push(mk_check(
                &format!("c{ep}"),
                "t",
                "k",
                false,
                Some(&format!("s{ep}")),
                None,
                t0 + ep as i64 * 10_000 + 5_000,
            ));
        }
        let r = classify_report(
            &events,
            &CoverageInput::all_observed(),
            &[],
            &[],
            as_of,
            &cfg,
            TEST_KEY,
            &InterventionPolicy::default(),
        );
        let s = r.tasks[0]
            .signals
            .iter()
            .find(|s| s.id == SignalId::RepeatEdit)
            .unwrap();
        assert_eq!(s.points, want_pts, "repeat_edit eps={eps}");
    }

    // Repeat failure: 2 (0 pts), 3 (3 pts), 6 (4 pts) + no_edits explanation
    for (fails, want_pts) in [(2usize, 0u64), (3, 3), (6, 4)] {
        let events: Vec<Event> = (0..fails)
            .map(|k| {
                mk_check(
                    &format!("f{k}"),
                    "t",
                    "cmd",
                    false,
                    Some("same"),
                    None,
                    t0 + k as i64 * 5_000,
                )
            })
            .collect();
        let r = classify_report(
            &events,
            &CoverageInput::all_observed(),
            &[],
            &[],
            as_of,
            &cfg,
            TEST_KEY,
            &InterventionPolicy::default(),
        );
        let s = r.tasks[0]
            .signals
            .iter()
            .find(|s| s.id == SignalId::RepeatFailure)
            .unwrap();
        assert_eq!(s.points, want_pts, "repeat_failure fails={fails}");
        assert_eq!(
            r.tasks[0].explanations.contains(&"no_edits".to_owned()),
            want_pts > 0
        );
    }

    // Jaccard >= 90% near-identical failure text matches
    assert!(jaccard_at_least_90_pct(
        "error failed to parse date value 123 at line 45 in module parser",
        "error failed to parse date value 999 at line 88 in module parser",
    ));
    assert!(!jaccard_at_least_90_pct(
        "connection refused to database host",
        "assertion failed left right mismatch",
    ));

    // Oscillation: 1 return (0 pts), 2 returns (3 pts), 4 returns (4 pts)
    for (states, want_pts) in [
        (vec!["a", "b", "a"], 0u64),
        (vec!["a", "b", "a", "b"], 3),
        (vec!["a", "b", "a", "b", "a", "b"], 4),
    ] {
        let events: Vec<Event> = states
            .iter()
            .enumerate()
            .map(|(i, st)| {
                mk_edit(
                    &format!("o{i}"),
                    "t",
                    "src/y.rs",
                    "anc",
                    st,
                    t0 + i as i64 * 1_000,
                )
            })
            .collect();
        let r = classify_report(
            &events,
            &CoverageInput::all_observed(),
            &[],
            &[],
            as_of,
            &cfg,
            TEST_KEY,
            &InterventionPolicy::default(),
        );
        let s = r.tasks[0]
            .signals
            .iter()
            .find(|s| s.id == SignalId::Oscillation)
            .unwrap();
        assert_eq!(s.points, want_pts, "oscillation states={states:?}");
    }

    // Burn alone never yields suspected_thrash
    let burn_only = vec![mk_turn("b1", "t", 50, Some(500_000), t0)];
    let r = classify_report(
        &burn_only,
        &CoverageInput::all_observed(),
        &[],
        &[],
        as_of,
        &cfg,
        TEST_KEY,
        &InterventionPolicy::default(),
    );
    assert_eq!(r.tasks[0].class, TaskClass::Iterating);
    assert_eq!(r.tasks[0].points, 1);

    // Commits and agent claims never reset a segment
    let non_progress = vec![
        mk_edit("e1", "t", "src/p.rs", "a", "v1", t0),
        mk_check("c1", "t", "k", false, Some("s"), None, t0 + 1_000),
        Event {
            event_id: "cm".to_owned(),
            dedup_id: None,
            task_id: "t".to_owned(),
            task_link: TaskLink::Explicit,
            source: EventSource::Git,
            observed_at_ms: t0 + 2_000,
            kind: EventKind::Commit {
                path: "src/p.rs".to_owned(),
            },
        },
        Event {
            event_id: "cl".to_owned(),
            dedup_id: None,
            task_id: "t".to_owned(),
            task_link: TaskLink::Explicit,
            source: EventSource::Transcript,
            observed_at_ms: t0 + 3_000,
            kind: EventKind::AgentClaim {
                claim: "fixed!".to_owned(),
            },
        },
        mk_edit("e2", "t", "src/p.rs", "a", "v2", t0 + 4_000),
        mk_check("c2", "t", "k", false, Some("s"), None, t0 + 5_000),
        mk_edit("e3", "t", "src/p.rs", "a", "v3", t0 + 6_000),
        mk_check("c3", "t", "k", false, Some("s"), None, t0 + 7_000),
        mk_edit("e4", "t", "src/p.rs", "a", "v4", t0 + 8_000),
    ];
    let r = classify_report(
        &non_progress,
        &CoverageInput::all_observed(),
        &[],
        &[],
        as_of,
        &cfg,
        TEST_KEY,
        &InterventionPolicy::default(),
    );
    assert_eq!(r.tasks[0].class, TaskClass::SuspectedThrash);
}

#[test]
fn ac7_hotspots_git_repo_and_two_task_join() {
    let dir = std::env::temp_dir().join(format!(
        "keel-spec52-git-{}-{}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(dir.join("src/parse")).unwrap();
    let run_git = |args: &[&str], date: &str| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    run_git(&["init", "-q"], "2030-01-01T12:00:00Z");

    // Old commit outside 7-day window
    fs::write(dir.join("src/parse/old.rs"), "fn old() {}\n").unwrap();
    run_git(&["add", "."], "2029-12-20T12:00:00Z");
    run_git(&["commit", "-q", "-m", "old"], "2029-12-20T12:00:00Z");

    // Lock file and vendored file inside window (must be skipped)
    fs::create_dir_all(dir.join("vendor")).unwrap();
    fs::write(dir.join("Cargo.lock"), "a\n").unwrap();
    fs::write(dir.join("vendor/dep.rs"), "b\n").unwrap();
    fs::write(dir.join("src/parse/raw_date.rs"), "v0\n").unwrap();
    fs::write(dir.join("src/parse/fmt.rs"), "f0\n").unwrap();
    run_git(&["add", "."], "2030-01-03T12:00:00Z");
    run_git(&["commit", "-q", "-m", "c0"], "2030-01-03T12:00:00Z");

    // Rename raw_date.rs -> date.rs
    run_git(
        &["mv", "src/parse/raw_date.rs", "src/parse/date.rs"],
        "2030-01-04T12:00:00Z",
    );
    fs::write(dir.join("Cargo.lock"), "a2\n").unwrap();
    fs::write(dir.join("vendor/dep.rs"), "b2\n").unwrap();
    run_git(&["add", "."], "2030-01-04T12:00:00Z");
    run_git(&["commit", "-q", "-m", "rename"], "2030-01-04T12:00:00Z");

    // 4 more commits touching date.rs + fmt.rs (shared_contract hypothesis)
    for d in 5..=8 {
        fs::write(dir.join("src/parse/date.rs"), format!("v{d}\nline\n")).unwrap();
        fs::write(dir.join("src/parse/fmt.rs"), format!("f{d}\n")).unwrap();
        fs::write(dir.join("Cargo.lock"), format!("l{d}\n")).unwrap();
        fs::write(dir.join("vendor/dep.rs"), format!("vd{d}\n")).unwrap();
        let ts = format!("2030-01-0{d}T12:00:00Z");
        run_git(&["add", "."], &ts);
        run_git(&["commit", "-q", "-m", &format!("c{d}")], &ts);
    }

    // Bulk commit touching 105 files (must be skipped & counted)
    fs::create_dir_all(dir.join("bulk")).unwrap();
    for k in 0..105 {
        fs::write(dir.join(format!("bulk/f{k}.txt")), "x\n").unwrap();
    }
    run_git(&["add", "."], "2030-01-08T13:00:00Z");
    run_git(&["commit", "-q", "-m", "bulk"], "2030-01-08T13:00:00Z");

    let as_of_ms = parse_rfc3339_ms("2030-01-08T18:00:00Z").unwrap();
    let cfg = PatchLoopConfig::default();
    let (commits, cov) = scan_git_hotspots(&dir, as_of_ms, &cfg);
    assert_eq!(cov.status, CoverageStatus::Observed);

    // Two distinct suspected_thrash tasks in `src/parse` sharing `date_roundtrip`
    let t0 = as_of_ms - 3_600_000;
    let mut events = Vec::new();
    for task in ["task-a", "task-b"] {
        for ep in 0..4 {
            events.push(mk_edit(
                &format!("{task}-e{ep}"),
                task,
                "src/parse/date.rs",
                "anc",
                &format!("v{ep}"),
                t0 + ep * 10_000,
            ));
            if ep < 3 {
                events.push(mk_check(
                    &format!("{task}-c{ep}"),
                    task,
                    "date_roundtrip",
                    false,
                    Some("sig"),
                    None,
                    t0 + ep * 10_000 + 5_000,
                ));
            }
        }
    }
    let report = classify_report(
        &events,
        &CoverageInput {
            hotspots: cov,
            ..CoverageInput::all_observed()
        },
        &commits,
        &["src/parse/date.rs".to_owned()],
        as_of_ms,
        &cfg,
        TEST_KEY,
        &InterventionPolicy::default(),
    );

    assert_eq!(report.hotspots_meta.skipped_bulk_commits, 1);
    assert!(
        !report
            .hotspots
            .iter()
            .any(|h| h.path.contains("Cargo.lock"))
    );
    assert!(!report.hotspots.iter().any(|h| h.path.contains("vendor/")));
    assert!(!report.hotspots.iter().any(|h| h.path.contains("old.rs")));
    let date_spot = report
        .hotspots
        .iter()
        .find(|h| h.path == "src/parse/date.rs")
        .unwrap();
    assert!(
        date_spot.commits >= 5,
        "rename should fold commits: {date_spot:#?}"
    );
    assert!(date_spot.architecture_candidate);
    assert_eq!(date_spot.looping_task_count, 2);
    let kinds: Vec<&str> = date_spot
        .hypotheses
        .iter()
        .map(|h| h.kind.as_str())
        .collect();
    assert!(kinds.contains(&"shared_contract"), "{kinds:?}");
    assert!(kinds.contains(&"coupled_check"), "{kinds:?}");
    assert!(kinds.contains(&"contention"), "{kinds:?}");
    assert!(date_spot.hypotheses.iter().all(|h| h.label == "hypothesis"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ac8_ac9_ac10_ac11_parity_isolation_safety_and_privacy() {
    let cfg = PatchLoopConfig::default();
    let t0 = BASE_TS;
    let as_of = t0 + 1_000_000;
    let secret = format!("sk-{}", "supersecretvalue123");
    let abs_path = "/opt/private/secret/file.rs";

    let events = vec![
        mk_edit("e1", "task-priv", abs_path, "a", "v1", t0),
        mk_check(
            "c1",
            "task-priv",
            "chk",
            false,
            None,
            Some(&format!("failed with {secret}")),
            t0 + 5_000,
        ),
        mk_edit("e2", "task-priv", abs_path, "a", "v2", t0 + 10_000),
        mk_check(
            "c2",
            "task-priv",
            "chk",
            false,
            None,
            Some(&format!("failed with {secret}")),
            t0 + 15_000,
        ),
        mk_edit("e3", "task-priv", abs_path, "a", "v1", t0 + 20_000),
        mk_check(
            "c3",
            "task-priv",
            "chk",
            false,
            None,
            Some(&format!("failed with {secret}")),
            t0 + 25_000,
        ),
        mk_edit("e4", "task-priv", abs_path, "a", "v2", t0 + 30_000),
    ];
    let report = classify_report(
        &events,
        &CoverageInput::all_observed(),
        &[],
        &[],
        as_of,
        &cfg,
        TEST_KEY,
        &InterventionPolicy::default(),
    );
    let report_json = serde_json::to_string(&report).unwrap();
    let mcp_json = redact_for_mcp(&report, TEST_KEY).to_string();
    let pin = pin_to_eval_preview(
        &report.tasks[0],
        "confirmed_thrash",
        Some(&secret),
        TEST_KEY,
    )
    .unwrap();
    let pin_json = pin.to_string();
    let nudge = build_safe_nudge_message(&report.tasks[0].signals);

    // AC-11 Privacy: no secret, no absolute path in any output
    for (name, body) in [
        ("report", report_json.as_str()),
        ("mcp", mcp_json.as_str()),
        ("pin", pin_json.as_str()),
        ("nudge", nudge.as_str()),
    ] {
        assert!(!body.contains(&secret), "{name} leaked secret");
        assert!(!body.contains(abs_path), "{name} leaked abs_path");
    }

    // AC-8 Parity: totals and classes match between report and MCP redacted view
    let mcp_val: Value = serde_json::from_str(&mcp_json).unwrap();
    assert_eq!(mcp_val["schema"], REPORT_SCHEMA);
    assert_eq!(
        mcp_val["totals"]["suspected_thrash"],
        report.totals.suspected_thrash
    );
    assert_eq!(mcp_val["tasks"][0]["class"], "suspected_thrash");

    // AC-9 Governor isolation: advisory is strictly separate
    let adv = PatchLoopAdvisory::from_report(&report);
    assert_eq!(adv.schema, ADVISORY_SCHEMA);
    assert_eq!(adv.suspected_thrash_count, 1);
    assert_eq!(adv.status, "suspected_thrash");

    // AC-10 Safety: unknown/watch never trigger contact; pause fails closed
    for cls in [TaskClass::Unknown, TaskClass::Watch, TaskClass::Iterating] {
        let dec = evaluate_intervention(
            cls,
            &report.tasks[0].signals,
            &CoverageInput::all_observed(),
            &InterventionPolicy {
                max_intervention: InterventionStep::Pause,
                policy_preauthorized_pause: true,
                global_emergency_stop: false,
            },
            &InterventionContext {
                nudge_channel_available: true,
                human_confirmed_pause: true,
                harness_supports_safe_pause: true,
                ..InterventionContext::default()
            },
            Some(10),
            Some(30),
        );
        assert_eq!(dec.eligible, InterventionStep::Observe);
        assert_eq!(dec.taken, "none");
        assert!(dec.nudge_message.is_none());
    }
    // Pause fails closed without human confirm / policy preauth
    let denied = evaluate_intervention(
        TaskClass::SuspectedThrash,
        &report.tasks[0].signals,
        &CoverageInput::all_observed(),
        &InterventionPolicy {
            max_intervention: InterventionStep::Pause,
            policy_preauthorized_pause: false,
            global_emergency_stop: false,
        },
        &InterventionContext {
            nudge_channel_available: true,
            human_confirmed_pause: false,
            harness_supports_safe_pause: true,
            ..InterventionContext::default()
        },
        Some(1),
        Some(1),
    );
    assert_ne!(denied.eligible, InterventionStep::Pause);
    // Emergency stop overrides pause even with human confirm
    let stopped = evaluate_intervention(
        TaskClass::SuspectedThrash,
        &report.tasks[0].signals,
        &CoverageInput::all_observed(),
        &InterventionPolicy {
            max_intervention: InterventionStep::Pause,
            policy_preauthorized_pause: true,
            global_emergency_stop: true,
        },
        &InterventionContext {
            human_confirmed_pause: true,
            harness_supports_safe_pause: true,
            ..InterventionContext::default()
        },
        Some(10),
        Some(30),
    );
    assert_eq!(stopped.eligible, InterventionStep::Observe);
    assert_eq!(stopped.reason.as_deref(), Some("global_emergency_stop"));
}

#[test]
fn ac12_overhead_10k_events_and_cli_replay() {
    let mut events = Vec::with_capacity(10_000);
    for i in 0..10_000usize {
        let task = format!("task-{}", i % 25);
        let ts = BASE_TS + i as i64 * 100;
        if i % 2 == 0 {
            events.push(mk_edit(
                &format!("e{i}"),
                &task,
                "src/mod/a.rs",
                "anc",
                &format!("v{}", i % 3),
                ts,
            ));
        } else {
            events.push(mk_check(
                &format!("c{i}"),
                &task,
                "chk",
                false,
                Some("sig"),
                None,
                ts,
            ));
        }
    }
    let started = Instant::now();
    let report = classify_report(
        &events,
        &CoverageInput::all_observed(),
        &[],
        &[],
        BASE_TS + 2_000_000,
        &PatchLoopConfig::default(),
        TEST_KEY,
        &InterventionPolicy::default(),
    );
    let elapsed = started.elapsed();
    assert_eq!(report.tasks.len(), 25);
    assert!(
        elapsed.as_millis() < 2_000,
        "10k event classification took too long: {elapsed:?}"
    );

    // CLI smoke: `keel patch-loops --json` and `keel patch-loops replay --input FILE --json`
    let bin = env!("CARGO_BIN_EXE_keel");
    let out = Command::new(bin)
        .args(["patch-loops", "--as-of", "2030-01-08T12:00:00Z", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["schema"], REPORT_SCHEMA);

    let fixture_path = std::env::temp_dir().join(format!(
        "keel-spec52-replay-{}-{}.json",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(
        &fixture_path,
        serde_json::to_vec(&golden_fixtures_80()).unwrap(),
    )
    .unwrap();
    let replay_out = Command::new(bin)
        .args([
            "patch-loops",
            "replay",
            "--input",
            fixture_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    let _ = fs::remove_file(&fixture_path);
    assert!(
        replay_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&replay_out.stderr)
    );
    let replay_val: Value = serde_json::from_slice(&replay_out.stdout).unwrap();
    assert_eq!(replay_val["total"], 80);
    assert!(replay_val["precision_pct"].as_u64().unwrap() >= 95);
    assert!(replay_val["recall_pct"].as_u64().unwrap() >= 85);
}
