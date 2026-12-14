use serde_json::{Value, json};
use std::{fs, process::Command};

const SAMPLE: &str = include_str!("../docs/experiment-case.json");

#[test]
fn offline_plan_is_repeatable_and_never_dispatches() {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("keel-offline-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("case.json");
    fs::write(&path, SAMPLE).unwrap();
    let run = |action: &str| {
        Command::new(env!("CARGO_BIN_EXE_keel"))
            .env_clear()
            .env("HOME", &dir)
            .env("PATH", "")
            .current_dir(&dir)
            .args(["experiment", action, "--json", "--case", "case.json"])
            .output()
            .unwrap()
    };
    let first = run("plan");
    assert!(first.status.success(), "{first:?}");
    assert_eq!(first.stdout, run("plan").stdout);
    let mut plan: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(plan["off"], json!(["formatter", "policy"]));
    assert_eq!(plan["on"], json!(["design-skill", "formatter", "policy"]));
    assert_eq!(plan["max_microdollars"], 750000);
    assert_eq!(plan["execution_authorized"], false);
    let orders = plan["order"].as_array().unwrap();
    assert_eq!(orders.len(), 3);
    for pair in orders {
        assert!(pair == &json!(["off", "on"]) || pair == &json!(["on", "off"]));
    }
    let digest = plan.as_object_mut().unwrap().remove("plan_sha256").unwrap();
    assert_eq!(
        digest,
        keel::dispatch::sha256(&serde_json::to_vec(&plan).unwrap())
    );
    assert!(!run("run").status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), SAMPLE);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    let mut case: Value = serde_json::from_str(SAMPLE).unwrap();
    case["seed"] = json!(43);
    fs::write(&path, case.to_string()).unwrap();
    let changed: Value = serde_json::from_slice(&run("plan").stdout).unwrap();
    assert_ne!(digest, changed["plan_sha256"]);
    for (key, bad) in [
        ("vary", json!("policy")),
        ("vary", json!("missing")),
        ("pairs", json!(2)),
        ("pairs", json!(65)),
        ("required", json!([])),
        ("required", case["optional"].clone()),
        ("max_microdollars_per_attempt", json!(u64::MAX)),
        ("apply", json!(true)),
        ("frozen_case_sha256", json!("bad")),
    ] {
        let mut invalid = case.clone();
        invalid[key] = bad;
        fs::write(&path, invalid.to_string()).unwrap();
        assert!(!run("plan").status.success(), "{key}");
    }
    fs::write(&path, format!("{SAMPLE}{}", " ".repeat(65536))).unwrap();
    assert!(!run("plan").status.success());
    fs::remove_file(&path).unwrap();
    fs::remove_dir(&dir).unwrap();
}
