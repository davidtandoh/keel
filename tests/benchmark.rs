use serde_json::{Value, json};
use std::process::{Command, Output};

const SUITE: &str = "examples/benchmarks/suite.json";
const RESULTS: &str = "examples/benchmarks/results.json";

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_keel"))
        .env_clear()
        .env("PATH", "")
        .arg("benchmark")
        .args(args)
        .output()
        .unwrap()
}

fn output(args: &[&str]) -> Value {
    let run = cli(args);
    assert!(run.status.success(), "{run:?}");
    serde_json::from_slice(&run.stdout).unwrap()
}

#[test]
fn decision_plans_share_the_task_but_pin_different_controls() {
    let model = output(&["plan", "--suite", "examples/decision/suite.json", "--json"]);
    let run = Command::new(env!("CARGO_BIN_EXE_keel"))
        .env_clear()
        .env("PATH", "")
        .args([
            "experiment",
            "plan",
            "--case",
            "examples/decision/method.json",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    let method: Value = serde_json::from_slice(&run.stdout).unwrap();
    let fixture: Value =
        serde_json::from_slice(&std::fs::read("examples/decision/fixture.json").unwrap()).unwrap();
    let digest = |value: &Value| keel::dispatch::sha256(&serde_json::to_vec(value).unwrap());
    let task = &fixture["task"];
    assert_eq!(
        task["first_useful_event"],
        "The response first correctly cites decision 2 at revision C."
    );
    let suite = &model["suite"];
    let case = &method["case"];
    assert_eq!(
        suite["cases"],
        json!([{"id": task["id"], "sha256": digest(task)}])
    );
    assert_eq!(
        case["frozen_case_sha256"],
        digest(&json!({"task": task, "model": suite["baseline"]}))
    );
    assert_eq!(
        case["required"],
        json!([{"id":"read-only","sha256":digest(&task["control"])}])
    );
    assert_eq!(
        case["optional"],
        json!([{"id":"decision-lookup","sha256":digest(&fixture["skill"])}])
    );
    assert_eq!(method["off"], json!(["read-only"]));
    assert_eq!(method["on"], json!(["decision-lookup", "read-only"]));
    assert_eq!(task["enabled"], method["off"]);
    for key in ["seed", "pairs", "max_microdollars_per_attempt"] {
        assert_eq!(suite[key], case[key]);
    }
    for plan in [&method, &model] {
        assert_eq!(plan["execution_authorized"], false);
        assert_eq!(plan["attempts"], 6);
    }
    assert_ne!(model["plan_sha256"], method["plan_sha256"]);
    assert!(
        !cli(&[
            "score",
            "--suite",
            "examples/decision/suite.json",
            "--results",
            RESULTS,
            "--json"
        ])
        .status
        .success()
    );
}

#[test]
fn decision_score_keeps_failed_cost_and_excludes_incomplete_pairs_from_timing() {
    let report = output(&[
        "score",
        "--suite",
        "examples/decision/suite.json",
        "--results",
        "examples/decision/results.json",
        "--json",
    ]);
    assert_eq!(report["evidence"], "synthetic");
    assert_eq!(report["execution_authorized"], false);
    let total = &report["total"];
    let baseline = &total["baseline"];
    let challenger = &total["challenger"];
    assert_eq!(baseline["accepted"], 2);
    assert_eq!(baseline["rejected"], 1);
    assert_eq!(baseline["total_microdollars"], 300_000);
    assert_eq!(baseline["microdollars_per_acceptance"], 150_000.0);
    assert_eq!(challenger["planned"], 3);
    assert_eq!(challenger["accepted"], 2);
    assert_eq!(challenger["missing"], 1);
    assert_eq!(challenger["total_microdollars"], Value::Null);
    assert_eq!(challenger["microdollars_per_acceptance"], Value::Null);
    assert_eq!(total["pairs"]["inconclusive"], 1);
    assert_eq!(total["pairs"]["challenger_wins"], 1);
    for (key, a, b) in [
        ("first_useful", 2000.0, 1500.0),
        ("completion", 8000.0, 7000.0),
    ] {
        assert_eq!(total[key]["samples"], 1);
        assert_eq!(total[key]["baseline_median_ms"], a);
        assert_eq!(total[key]["challenger_median_ms"], b);
    }
}

#[test]
fn offline_model_plan_is_pinned_bounded_and_repeatable() {
    let args = ["plan", "--suite", SUITE, "--json"];
    let mut plan = output(&args);
    assert_eq!(plan, output(&args));
    assert_eq!(plan["execution_authorized"], false);
    assert_eq!(plan["comparison"], "model");
    assert_eq!(plan["attempts"], 24);
    assert_eq!(plan["max_microdollars"], 6_000_000);
    let order = plan["order"].as_array().unwrap();
    assert_eq!(order.len(), 12);
    for batch in order.as_chunks::<3>().0 {
        assert_ne!(batch[0]["first"], batch[1]["first"]);
    }
    let digest = plan.as_object_mut().unwrap().remove("plan_sha256").unwrap();
    assert_eq!(
        digest,
        keel::dispatch::sha256(&serde_json::to_vec(&plan).unwrap())
    );
    assert!(!cli(&["run", "--suite", SUITE]).status.success());
    assert!(!cli(&["plan", "--suite", SUITE, "--apply"]).status.success());
}

#[test]
fn scorecard_keeps_the_review_regression_and_matches_the_worked_example() {
    let report = output(&["score", "--suite", SUITE, "--results", RESULTS, "--json"]);
    assert_eq!(report["evidence"], "synthetic");
    assert_eq!(report["execution_authorized"], false);
    let total = &report["total"];
    assert_eq!(total["baseline"]["accepted"], 8);
    assert_eq!(total["challenger"]["accepted"], 9);
    assert_eq!(total["baseline"]["microdollars_per_acceptance"], 200000.0);
    assert_eq!(total["challenger"]["microdollars_per_acceptance"], 150000.0);
    assert_eq!(
        total["pairs"],
        json!({"baseline_wins":2, "challenger_wins":3, "both_accepted":6, "both_rejected":1, "inconclusive":0})
    );
    assert_eq!(
        total["first_useful"],
        json!({"samples":6,"baseline_median_ms":3100.0,"challenger_median_ms":2200.0})
    );
    assert_eq!(report["regressions"], json!(["review"]));
}

fn fixture(name: &str, run: impl FnOnce(&str)) {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("keel-benchmark-{}-{name}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("input.json");
    run(path.to_str().unwrap());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

fn read(path: &str) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn save(path: &str, value: &Value) {
    std::fs::write(path, value.to_string()).unwrap();
}

#[test]
fn benchmark_read_errors_keep_paths_out_of_both_streams() {
    fn check(args: &[&str], message: &str) {
        let text = cli(args);
        assert!(!text.status.success());
        assert!(text.stdout.is_empty());
        assert_eq!(
            String::from_utf8_lossy(&text.stderr).trim(),
            format!("keel: {message}")
        );

        let mut args = args.to_vec();
        args.push("--json");
        let machine = cli(&args);
        assert!(!machine.status.success());
        assert!(machine.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&machine.stdout).unwrap(),
            json!({"error": message})
        );
    }

    fixture("private-input-marker", |path| {
        let suite = || {
            let message = "cannot read benchmark suite";
            check(&["plan", "--suite", path], message);
            check(&["score", "--suite", path, "--results", RESULTS], message);
        };
        let results = || {
            check(
                &["score", "--suite", SUITE, "--results", path],
                "cannot read benchmark results",
            )
        };
        suite();
        results();
        std::fs::write(path, " ".repeat(65537)).unwrap();
        suite();
        std::fs::write(path, " ".repeat(1024 * 1024 + 1)).unwrap();
        results();
        std::fs::write(path, [0xff]).unwrap();
        suite();
        results();
    });
}

#[test]
fn changing_the_setup_requires_new_evidence_and_a_configuration_label() {
    fixture("suite", |path| {
        let mut suite = read(SUITE);
        let args = ["plan", "--suite", path, "--json"];
        suite["challenger"]["harness_build"] = json!("other-1");
        suite["synthetic"] = json!(false);
        save(path, &suite);
        let plan = output(&args);
        assert_eq!(plan["comparison"], "configuration");
        assert_ne!(plan["plan_sha256"], read(RESULTS)["plan_sha256"]);
        assert!(
            !cli(&["score", "--suite", path, "--results", RESULTS, "--json"])
                .status
                .success()
        );
        let mut dup = suite["cases"].clone();
        dup[1]["sha256"] = dup[0]["sha256"].clone();
        for (key, bad) in [
            ("challenger", suite["baseline"].clone()),
            ("version", json!(2)),
            ("pairs", json!(2)),
            ("pairs", json!(17)),
            ("cases", dup),
            ("cases", json!([])),
            ("max_microdollars_per_attempt", json!(0)),
            ("max_microdollars_per_attempt", json!(u64::MAX)),
            ("private_prompt", json!("do-not-echo")),
        ] {
            let mut invalid = suite.clone();
            invalid[key] = bad;
            save(path, &invalid);
            let error = cli(&args);
            assert!(!error.status.success(), "{key}");
            assert!(!String::from_utf8_lossy(&error.stderr).contains("do-not-echo"));
        }
    });
}

#[test]
fn absence_and_drift_do_not_create_wins_savings_or_fast_replies() {
    fixture("partial", |path| {
        let mut data = read(RESULTS);
        let args = ["score", "--suite", SUITE, "--results", path, "--json"];
        let attempts = data["attempts"].as_array_mut().unwrap();
        attempts
            .retain(|a| !(a["case"] == "review" && a["pair"] == 2 && a["side"] == "challenger"));
        attempts.reverse();
        save(path, &data);
        let report = output(&args);
        let total = &report["total"];
        assert_eq!(total["challenger"]["planned"], 12);
        assert_eq!(total["challenger"]["accepted"], 8);
        assert_eq!(total["challenger"]["missing"], 1);
        assert_eq!(total["pairs"]["inconclusive"], 1);
        assert_eq!(total["first_useful"]["samples"], 5);
        assert!(total["challenger"]["microdollars_per_acceptance"].is_null());
        let before = std::fs::read(path).unwrap();
        assert_eq!(output(&args), report);
        assert_eq!(std::fs::read(path).unwrap(), before);

        for a in data["attempts"].as_array_mut().unwrap() {
            if a["side"] == "challenger" {
                a["observed_config_sha256"] = json!("0".repeat(64));
            }
        }
        save(path, &data);
        let report = output(&args);
        let total = &report["total"];
        assert_eq!(total["challenger"]["unverified"], 11);
        assert_eq!(total["challenger"]["accepted"], 0);
        assert_eq!(total["pairs"]["inconclusive"], 12);
        assert_eq!(total["first_useful"]["samples"], 0);
        assert!(total["completion"]["baseline_median_ms"].is_null());
    });
}

#[test]
fn invalid_attempts_are_rejected_and_failed_attempts_stay_in_costs() {
    fixture("evidence", |path| {
        let mut data = read(RESULTS);
        let args = ["score", "--suite", SUITE, "--results", path, "--json"];
        for (key, bad) in [
            ("pair", json!(0)),
            ("case", json!("not-in-suite")),
            ("first_useful_ms", json!(999999)),
            ("cost_microdollars", json!(u64::MAX)),
            ("outcome", json!("not-graded")),
            ("prompt", json!("do-not-echo")),
        ] {
            let mut invalid = data.clone();
            invalid["attempts"][0][key] = bad;
            save(path, &invalid);
            assert!(!cli(&args).status.success(), "{key}");
        }
        let mut invalid = data.clone();
        invalid["attempts"][0] = data["attempts"][1].clone();
        save(path, &invalid);
        assert!(!cli(&args).status.success());
        for a in data["attempts"].as_array_mut().unwrap() {
            if a["case"] == "queue" && a["side"] == "challenger" {
                a["outcome"] = match a["pair"].as_u64() {
                    Some(1) => json!("critical_failure"),
                    Some(2) => json!("timeout"),
                    _ => json!("infrastructure_error"),
                };
            }
            if a["side"] == "baseline" {
                a["cost_microdollars"] = Value::Null;
            }
        }
        save(path, &data);
        let report = output(&args);
        let total = &report["total"];
        assert_eq!(total["pairs"]["inconclusive"], 2);
        assert_eq!(total["challenger"]["accepted"], 6);
        assert_eq!(total["challenger"]["critical_failures"], 1);
        assert_eq!(total["challenger"]["timeouts"], 1);
        assert_eq!(total["challenger"]["infrastructure_errors"], 1);
        assert_eq!(total["challenger"]["microdollars_per_acceptance"], 225000.0);
        assert!(total["baseline"]["total_microdollars"].is_null());
        assert_eq!(total["baseline"]["unpriced"], 12);
        // Unknown earlier costs must not suppress overflow checks on known charges.
        let mut previous = data["attempts"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .filter(|a| a["side"] == "baseline")
            .skip(1);
        previous.next().unwrap()["cost_microdollars"] = json!(9_007_199_254_740_991_u64);
        previous.next().unwrap()["cost_microdollars"] = json!(1);
        save(path, &data);
        assert!(!cli(&args).status.success());
    });
}
