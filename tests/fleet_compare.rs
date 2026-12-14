use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Case {
    root: PathBuf,
    target: Value,
    rows: Value,
}

impl Case {
    fn split() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "keel-compare-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self {
            root,
            target: serde_json::from_str(include_str!("../examples/compare/target.json")).unwrap(),
            rows: serde_json::from_str::<Value>(include_str!("../examples/compare/split.json"))
                .unwrap()["observations"]
                .take(),
        }
    }

    fn invoke(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_keel"))
            .current_dir(&self.root)
            .env_clear()
            .env("HOME", &self.root)
            .env("PATH", "")
            .args([
                "fleet",
                "compare",
                "--target",
                "target",
                "--evidence",
                "private-marker",
            ])
            .args(args)
            .output()
            .unwrap()
    }

    fn run(&self, exit: i32) -> Value {
        fs::write(self.root.join("target"), self.target.to_string()).unwrap();
        let input = json!({"version":1,"observations":self.rows}).to_string();
        fs::write(self.root.join("private-marker"), &input).unwrap();
        let out = self.invoke(&["--as-of", "2026-01-01T00:00:30Z", "--json"]);
        assert_eq!(out.status.code(), Some(exit), "{out:?}");
        assert!(out.stderr.is_empty());
        assert_eq!(
            fs::read_to_string(self.root.join("private-marker")).unwrap(),
            input
        );
        assert_eq!(fs::read_dir(&self.root).unwrap().count(), 2);
        serde_json::from_slice(&out.stdout).unwrap()
    }
}
impl Drop for Case {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn given_split_copies_when_replayed_then_keep_each_layer_separate() {
    let case = Case::split();
    let report = case.run(1);
    assert_eq!(report["live_status"], "unknown");
    assert!(report["comparison_us"].is_u64());
    assert_eq!(report["source"]["age_s"], 10);
    assert_eq!(report["source"]["dirty"], true);
    assert_eq!(report["source"]["active"], true);
    assert_eq!(report["user"]["status"], "match");
    for layer in ["system", "running", "client"] {
        assert_eq!(report[layer]["status"], "drift");
    }
    assert!(!report.to_string().contains(&"d".repeat(64)));
}

fn matched() -> Case {
    let mut case = Case::split();
    let rows = &mut case.rows;
    rows[0]["reading"]["checkout"]["dirty"] = json!(false);
    rows[0]["reading"]["checkout"]["active"] = json!(false);
    for (i, name) in [(2, "installed"), (3, "process")] {
        rows[i]["reading"][name]["artifact"] = case.target["artifact"].clone();
    }
    for (i, name) in [(3, "process"), (4, "catalogue")] {
        rows[i]["reading"][name]["generation_sha256"] = case.target["generation_sha256"].clone();
    }
    rows[4]["reading"]["catalogue"]["catalogue_sha256"] = case.target["catalogue_sha256"].clone();
    case
}

#[test]
fn given_newer_failure_when_delayed_match_arrives_then_no_revival() {
    let mut case = matched();
    let report = case.run(0);
    assert_eq!(report["all_observations_match"], true);
    assert_eq!(report["live_status"], "unknown");
    let old = case.rows[0].clone();
    case.rows[0]["reading"] = json!({"failure":"offline"});
    case.rows.as_array_mut().unwrap().reverse();
    assert_eq!(case.run(1)["source"]["reason"], "offline");
    case.rows.as_array_mut().unwrap().push(old);
    assert_eq!(case.run(1)["source"]["status"], "ambiguous");
    case.rows[2]["reading"] = json!({"failure":"stopped"});
    case.rows[1]["reading"] = json!({"failure":"unsupported"});
    let report = case.run(1);
    assert_eq!(report["running"]["reason"], "stopped");
    assert_eq!(report["client"]["status"], "unsupported");
}

#[test]
fn given_untrusted_or_incomplete_rows_then_no_current_claim() {
    for key in ["origin_sha256", "scope_sha256", "ref_sha256"] {
        let mut case = matched();
        case.rows[0]["binding"][key] = json!("9".repeat(64));
        assert_eq!(case.run(1)["source"]["reason"], "binding");
    }
    for (field, value, reason) in [
        ("active", Value::Null, "ownership_or_edits"),
        ("active", json!(true), "local_work"),
        ("dirty", json!(true), "local_work"),
        ("verified", Value::Null, "unverified"),
        ("verified", json!(false), "unverified"),
        ("remote_head", json!("0".repeat(40)), "remote_head"),
        ("tree", json!("0".repeat(40)), "content"),
        ("content_sha256", json!("0".repeat(64)), "content"),
    ] {
        let mut case = matched();
        case.rows[0]["reading"]["checkout"][field] = value;
        assert_eq!(case.run(1)["source"]["reason"], reason);
    }
    let mut case = matched();
    case.rows[2]["reading"]["installed"]["artifact"]["sha256"] = json!("0".repeat(64));
    assert_eq!(case.run(1)["system"]["status"], "drift");
    case.rows[4]["observed_utc"] = json!("2026-01-01T00:01:00Z");
    assert_eq!(case.run(1)["client"]["reason"], "future");
    case.target["max_age_s"] = json!(1);
    assert_eq!(case.run(1)["running"]["status"], "stale");
    case.rows = json!([]);
    assert_eq!(case.run(1)["source"]["reason"], "missing");
}

#[test]
fn given_invalid_inputs_then_neither_stream_discloses_paths_or_payloads() {
    let mut case = matched();
    case.rows[0]["target"] = json!("private-marker");
    assert!(case.run(1)["error"].is_string());
    for args in [&[][..], &["--json"][..]] {
        for data in [b"private-marker".to_vec(), vec![0xff], vec![b' '; 1048577]] {
            fs::write(case.root.join("private-marker"), data).unwrap();
            let out = case.invoke(args);
            assert!(!out.status.success());
            for stream in [out.stdout, out.stderr] {
                assert!(!String::from_utf8_lossy(&stream).contains("private-marker"));
            }
        }
    }
    assert!(!case.invoke(&["--apply"]).status.success());
}

#[test]
fn given_exact_limits_then_reject_one_extra_byte_or_observation() {
    let mut case = matched();
    let row = case.rows[0].clone();
    case.rows.as_array_mut().unwrap().resize(500, row.clone());
    assert_eq!(case.run(0)["all_observations_match"], true);
    let path = case.root.join("private-marker");
    let mut bytes = fs::read(&path).unwrap();
    bytes.resize(1048576 - case.target.to_string().len(), b' ');
    fs::write(&path, &bytes).unwrap();
    let args = ["--as-of", "2026-01-01T00:00:30Z", "--json"];
    assert!(case.invoke(&args).status.success());
    bytes.push(b' ');
    fs::write(&path, bytes).unwrap();
    assert!(!case.invoke(&args).status.success());
    case.rows.as_array_mut().unwrap().push(row);
    assert!(case.run(1)["error"].is_string());
}

#[test]
fn given_trusted_pins_when_inputs_are_rejected_then_no_fallback_or_write() {
    let case = matched();
    case.run(0);
    let pin = case.root.join("target");
    let original = fs::read(&pin).unwrap();
    let evidence = case.root.join("private-marker");
    let expected = fs::read(&evidence).unwrap();
    let link = case.root.join("saved");
    fs::rename(&evidence, &link).unwrap();
    let reject = || {
        for args in [&[][..], &["--json"][..]] {
            let out = case.invoke(args);
            assert!(!out.status.success());
            let text = "invalid or unreadable fleet comparison input";
            if args.is_empty() {
                assert!(out.stdout.is_empty());
                assert_eq!(
                    String::from_utf8(out.stderr).unwrap().trim(),
                    format!("keel: {text}")
                );
            } else {
                assert!(out.stderr.is_empty());
                assert_eq!(
                    serde_json::from_slice::<Value>(&out.stdout).unwrap(),
                    json!({"error":text})
                );
            }
        }
    };
    reject();
    std::os::unix::fs::symlink(&link, &evidence).unwrap();
    reject();
    assert_eq!(fs::read(&pin).unwrap(), original);
    assert_eq!(fs::read(&link).unwrap(), expected);
    fs::remove_file(&evidence).unwrap();
    fs::rename(&link, &evidence).unwrap();
    fs::write(&pin, b"private-marker").unwrap();
    reject();
}

#[test]
fn given_match_when_target_moves_then_require_new_evidence() {
    let mut case = matched();
    case.target["issued_utc"] = json!("2026-01-01T00:00:21Z");
    assert_eq!(case.run(1)["source"]["reason"], "before_target");
    case.target["issued_utc"] = json!("2026-01-01T00:00:00Z");
    case.target["generation_sha256"] = json!("1".repeat(64));
    let report = case.run(1);
    assert_eq!(report["source"]["status"], "match");
    assert_eq!(report["running"]["reason"], "generation");
    assert_eq!(report["client"]["reason"], "server_generation");
    case.target["selected"] = json!("system");
    let report = case.run(1);
    assert_eq!(report["user"]["reason"], "selection");
    assert_eq!(report["system"]["reason"], "selection");
}

#[test]
fn given_replay_at_expiry_then_show_time_and_hold_after_boundary() {
    let mut case = matched();
    case.target["max_age_s"] = json!(30);
    let at_limit = case.run(0);
    assert_eq!(at_limit["replay"], true);
    assert_eq!(at_limit["target_age_s"], 30);
    let later = case.invoke(&["--as-of", "2026-01-01T00:00:31Z"]);
    assert_eq!(later.status.code(), Some(1));
    let text = String::from_utf8(later.stdout).unwrap();
    assert!(
        text.contains("replay=true")
            && text.contains("expired")
            && text.contains("Live status unknown")
    );
    assert!(later.stderr.is_empty());
    let now = case.invoke(&["--json"]);
    let report: Value = serde_json::from_slice(&now.stdout).unwrap();
    assert_eq!(report["replay"], false);
    assert_eq!(report["live_status"], "unknown");
}

#[test]
fn given_ambiguous_alias_or_review_export_then_never_promote_to_release() {
    let mut case = matched();
    case.rows[0]["reading"] = json!({"failure":"ambiguous"});
    assert_eq!(case.run(1)["source"]["status"], "ambiguous");
    let mut review = matched();
    review.target["binding"]["ref_sha256"] = json!("f".repeat(64));
    let report = review.run(1);
    for layer in ["source", "user", "system", "running", "client"] {
        assert_eq!(report[layer]["status"], "ambiguous");
    }
    let mut missing = matched();
    missing.rows.as_array_mut().unwrap().remove(4);
    assert_eq!(missing.run(1)["client"]["reason"], "missing");
}

#[test]
fn given_malformed_arguments_then_hide_the_parser_diagnostic_in_both_modes() {
    let marker = "--PRIVATE/synthetic.json";
    for args in [
        &["--target", marker, "--evidence", "input"][..],
        &["--target", "pins", "--evidence", marker],
        &["--target", "pins", "--evidence", "input", "--as-of", marker],
        &[
            "--target",
            "pins",
            "--evidence",
            "input",
            "PRIVATE/synthetic.json",
        ],
    ] {
        for machine in [false, true] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_keel"));
            cmd.env_clear().args(["fleet", "compare"]).args(args);
            if machine {
                cmd.arg("--json");
            }
            let out = cmd.output().unwrap();
            assert_eq!(out.status.code(), Some(2));
            let message = "invalid fleet comparison arguments";
            if machine {
                assert!(out.stderr.is_empty());
                assert_eq!(
                    serde_json::from_slice::<Value>(&out.stdout).unwrap(),
                    json!({"error":message})
                );
            } else {
                assert!(out.stdout.is_empty());
                assert_eq!(
                    String::from_utf8(out.stderr).unwrap().trim(),
                    format!("keel: {message}")
                );
            }
        }
    }
    for args in [
        &["fleet", "compare", "--help"][..],
        &["--version"],
        &["fleet", "sync", "--help"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_keel"))
            .env_clear()
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(!out.stdout.is_empty());
        assert!(out.stderr.is_empty());
    }
}
