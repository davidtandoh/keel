use std::process::Command;

#[test]
fn offline_entry_points_are_discoverable() {
    for args in [["proposals", "--help"], ["rollback", "--help"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}

use keel::dispatch::sha256;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
};

const H0_BYTES: &[u8] = include_bytes!("../examples/proposals/config.json");
const EVIDENCE: &str = include_str!("../examples/proposals/evidence.json");
const CHANGE: &str = include_str!("../examples/proposals/change.json");
const RESULTS: &str = include_str!("../examples/benchmarks/results.json");
const SUITE: &str = include_str!("../examples/benchmarks/suite.json");

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "keel-proposals-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let fixture = Self(dir);
        for (name, text) in [
            ("evidence", EVIDENCE),
            ("suite", SUITE),
            ("results", RESULTS),
            ("change", CHANGE),
        ] {
            fs::write(fixture.path(name), text).unwrap();
        }
        fs::write(fixture.path("config"), H0_BYTES).unwrap();
        fixture
    }

    fn path(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }

    fn read(&self, file: &str) -> Vec<u8> {
        fs::read(self.path(file)).unwrap()
    }

    fn write(&self, file: &str, value: &Value) {
        fs::write(self.path(file), value.to_string()).unwrap();
    }

    fn run(&self, args: &[&str], ok: bool) -> Value {
        let run = Command::new(env!("CARGO_BIN_EXE_keel"))
            .current_dir(&self.0)
            .env_clear()
            .env("PATH", "")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(run.status.success(), ok, "{args:?} {run:?}");
        assert!(run.stderr.is_empty(), "{run:?}");
        serde_json::from_slice(&run.stdout).unwrap()
    }

    fn lifecycle(&self, args: &[&str], extra: &[&str], ok: bool) -> Value {
        let mut cmd = args.to_vec();
        cmd.extend(["--store", "store", "--config", "config"]);
        cmd.extend_from_slice(extra);
        self.run(&cmd, ok)
    }

    fn propose(&self, extra: &[&str], ok: bool) -> Value {
        self.lifecycle(
            &[
                "proposals",
                "propose",
                "--suite",
                "suite",
                "--results",
                "results",
                "--evidence",
                "evidence",
                "--active-epoch",
                "1",
                "--change",
                "change",
            ],
            extra,
            ok,
        )
    }

    fn decide(&self, action: &str, id: &str, decision: &str, extra: &[&str], ok: bool) -> Value {
        self.lifecycle(
            &[
                "proposals",
                action,
                "--id",
                id,
                "--owner",
                "reviewer",
                "--decision",
                decision,
            ],
            extra,
            ok,
        )
    }

    fn transition(&self, rollback: bool, write: bool, ok: bool) -> Value {
        let args: &[&str] = if rollback {
            &["rollback", "--grant", "grant"]
        } else {
            &["proposals", "apply", "--grant", "grant"]
        };
        self.lifecycle(args, if write { &["--apply"] } else { &[] }, ok)
    }

    fn approved(&self) -> (String, Value) {
        let p = self.propose(&["--apply"], true);
        let id = p["id"].as_str().unwrap();
        let grant = self.decide("approve", id, "2", &["--apply"], true);
        self.write("grant", &grant);
        (id.into(), grant)
    }

    fn withheld(&self) -> Value {
        let receipt = self.propose(&["--apply"], false);
        assert_eq!(receipt["status"], "withheld");
        assert!(!self.path("store").exists());
        assert_eq!(self.read("config"), H0_BYTES);
        receipt
    }

    // A digest matching a tainted scorecard must still fail pin and pair guards.
    fn refresh_projection(&self, case: &str) {
        let score = self.run(
            &[
                "benchmark",
                "score",
                "--suite",
                "suite",
                "--results",
                "results",
            ],
            true,
        );
        let row = &score["cases"][case];
        self.write(
            "evidence",
            &json!({"case":case,"epoch":1,"score_sha256":hash(&score),
            "baseline":[row["baseline"]["accepted"], row["baseline"]["planned"]],
            "challenger":[row["challenger"]["accepted"], row["challenger"]["planned"]]}),
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn value(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}
fn hash(value: &Value) -> String {
    sha256(&serde_json::to_vec(value).unwrap())
}

#[test]
fn verifies_projection_epoch_and_strict_paired_counts_before_writing() {
    let f = Fixture::new();
    fs::remove_file(f.path("evidence")).unwrap();
    f.withheld();
    for bytes in [b"".as_slice(), b"null", b"{"] {
        fs::write(f.path("evidence"), bytes).unwrap();
        f.withheld();
    }
    for (field, data) in [
        ("epoch", json!(0)),
        ("case", json!("queue")),
        ("case", json!("../private")),
        ("score_sha256", json!("0".repeat(64))),
        ("baseline", json!([3, 4])),
        ("challenger", json!([0, 3])),
        ("case", json!(concat!("sk-", "fixture"))),
    ] {
        let mut evidence = value(EVIDENCE);
        evidence[field] = data;
        f.write("evidence", &evidence);
        f.withheld();
    }
}

#[test]
fn withholds_even_a_matching_score_digest_for_drift_or_inconclusive_pairs() {
    let f = Fixture::new();
    for pin in ["observed_config_sha256", "observed_case_sha256"] {
        let mut results = value(RESULTS);
        results["attempts"][0][pin] = json!("0".repeat(64));
        f.write("results", &results);
        f.refresh_projection("review");
        assert_eq!(f.withheld()["reason"], "unverified benchmark pins");
    }
    let mut results = value(RESULTS);
    results["attempts"]
        .as_array_mut()
        .unwrap()
        .retain(|a| !(a["case"] == "review" && a["pair"] == 1 && a["side"] == "challenger"));
    f.write("results", &results);
    f.refresh_projection("review");
    assert_eq!(f.withheld()["reason"], "incomplete comparison");
}

#[test]
fn requires_the_selected_case_to_meet_the_declared_criterion() {
    let f = Fixture::new();
    let mut change = value(CHANGE);
    change["case"] = json!("queue");
    f.write("change", &change);
    f.refresh_projection("queue");
    f.withheld();
    assert_eq!(
        f.propose(&["--criterion", "improvement"], true)["status"],
        "preview"
    );
    let mut results = value(RESULTS);
    for a in results["attempts"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .filter(|a| a["case"] == "queue")
    {
        a["outcome"] = json!("accepted");
    }
    f.write("results", &results);
    f.refresh_projection("queue");
    f.withheld();
    assert_eq!(
        f.propose(&["--criterion", "improvement", "--apply"], false)["status"],
        "withheld"
    );
    assert!(!f.path("store").exists());
}

#[test]
fn strict_cost_ceiling_and_safe_integer_arithmetic() {
    let f = Fixture::new();
    assert_eq!(f.propose(&[], true)["status"], "preview");
    let mut change = value(CHANGE);
    let field = "max_microdollars_per_attempt";
    change.as_object_mut().unwrap().remove(field);
    f.write("change", &change);
    f.withheld();
    for invalid in [
        json!(0),
        json!(-1),
        json!(1.0),
        json!("1"),
        Value::Null,
        json!(true),
        json!(250_001),
    ] {
        change[field] = invalid;
        f.write("change", &change);
        f.withheld();
    }
    assert_eq!(f.propose(&["--cap", "250001"], true)["status"], "preview");
    change[field] = json!(9_007_199_254_740_992_u64);
    f.write("change", &change);
    assert_eq!(
        f.propose(&["--apply", "--cap", "9007199254740991"], false)["status"],
        "withheld"
    );
    change[field] = json!(9_007_199_254_740_991_u64);
    f.write("change", &change);
    assert_eq!(
        f.propose(&["--cap", "9007199254740991"], true)["status"],
        "preview"
    );
    // Overflow in the original benchmark's planned total invalidates evidence too.
    let mut suite = value(SUITE);
    suite[field] = change[field].clone();
    f.write("suite", &suite);
    assert_eq!(
        f.propose(&["--cap", "9007199254740991", "--apply"], false)["status"],
        "withheld"
    );
    assert!(!f.path("store").exists());
}

#[test]
fn canonical_hash_key_deduplicates_and_conflicts_without_replacing_bytes() {
    let f = Fixture::new();
    let preview = f.propose(&[], true);
    assert_eq!(preview["status"], "preview");
    assert!(!f.path("store").exists());
    let created = f.propose(&["--apply"], true);
    let key = &created["key"];
    assert_eq!(key["baseline_sha256"], sha256(H0_BYTES));
    assert_eq!(key["change_sha256"], hash(&value(CHANGE)));
    assert_eq!(key["evidence_digest"], hash(&value(EVIDENCE)));
    let id = hash(key);
    assert_eq!(created["id"], id);
    let record = f.path(&format!("store/{id}.json"));
    let original = fs::read(&record).unwrap();
    let inode = fs::metadata(&record).unwrap().ino();
    f.write("evidence", &value(EVIDENCE));
    f.write("change", &value(CHANGE));
    assert_eq!(f.propose(&["--apply"], true)["status"], "deduplicated");
    assert_eq!(fs::read(&record).unwrap(), original);
    assert_eq!(fs::metadata(&record).unwrap().ino(), inode);
    let mut conflicting = original;
    conflicting.push(b' ');
    fs::write(&record, &conflicting).unwrap();
    assert_eq!(f.propose(&["--apply"], false)["error"], "proposal conflict");
    assert_eq!(fs::read(&record).unwrap(), conflicting);
    assert_eq!(fs::read_dir(f.path("store")).unwrap().count(), 1);
}

#[test]
fn separate_processes_preserve_decisions_refusals_exact_bytes_and_consumption() {
    let f = Fixture::new();
    let p = f.propose(&["--apply"], true);
    let id = p["id"].as_str().unwrap();
    let h0 = sha256(H0_BYTES);
    let h1 = p["target"].as_str().unwrap();
    assert_ne!(h0, h1);
    f.decide("reject", id, "1", &[], true);
    assert!(!f.path("store/audit.jsonl").exists());
    f.decide("reject", id, "1", &["--apply"], true);
    assert_eq!(f.read("config"), H0_BYTES);
    let rejection = f.read("store/audit.jsonl");
    f.decide("approve", id, "1", &["--apply"], false);
    assert_eq!(f.read("store/audit.jsonl"), rejection);
    let grant = f.decide("approve", id, "2", &["--apply"], true);
    let decisions = f.read("store/audit.jsonl");
    assert!(decisions.starts_with(&rejection));
    let mut wrong = grant.clone();
    wrong["grant"]["prior"] = json!("0".repeat(64));
    f.write("grant", &wrong);
    assert_eq!(
        f.transition(false, false, false)["status"],
        "prior mismatch"
    );
    assert_eq!(f.read("store/audit.jsonl"), decisions);
    assert_eq!(f.transition(false, true, false)["status"], "prior mismatch");
    assert_eq!(f.read("config"), H0_BYTES);
    f.write("grant", &grant);
    let prefix = f.read("store/audit.jsonl");
    assert_eq!(f.transition(false, false, true)["status"], "preview");
    assert_eq!(f.read("store/audit.jsonl"), prefix);
    assert_eq!(f.read("config"), H0_BYTES);
    assert_eq!(f.transition(false, true, true)["config_sha256"], h1);
    let target = f.read("config");
    assert_eq!(sha256(&target), h1);
    assert_eq!(target, br#"{"review_model":"baseline-001"}"#);
    assert_eq!(f.transition(false, true, false)["status"], "prior mismatch");
    let applied = f.read("store/audit.jsonl");
    assert_eq!(f.transition(true, false, true)["status"], "preview");
    assert_eq!(f.read("config"), target);
    assert_eq!(f.read("store/audit.jsonl"), applied);
    assert_eq!(f.transition(true, true, true)["config_sha256"], h0);
    assert_eq!(f.read("config"), H0_BYTES);
    assert_eq!(
        f.transition(false, true, false)["status"],
        "invalid or consumed"
    );
    assert_eq!(f.read("config"), H0_BYTES);
    let audit = f.read("store/audit.jsonl");
    assert!(
        audit.starts_with(&applied)
            && applied.starts_with(&prefix)
            && prefix.starts_with(&decisions)
    );
    let events: Vec<_> = std::str::from_utf8(&audit)
        .unwrap()
        .lines()
        .map(value)
        .collect();
    let actions: Vec<_> = events
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "reject",
            "approve",
            "refuse-prior",
            "apply",
            "refuse-prior",
            "rollback",
            "refuse-token"
        ]
    );
    let hashes: Vec<_> = events
        .iter()
        .map(|e| e["config_sha256"].as_str().unwrap())
        .collect();
    assert_eq!(hashes, [&h0, &h0, &h0, h1, h1, &h0, &h0]);
    assert_eq!(events[0]["decision"], 1);
    assert_eq!(events[1]["decision"], 2);
    assert_eq!(events[5]["prior"], h1);
    for event in &events {
        assert_eq!(event["owner"], "reviewer");
        assert_eq!(event["key"], p["key"]);
    }
    let status = f.lifecycle(&["proposals", "status", "--id", id], &[], true);
    assert_eq!(status["history"], json!(events));
    assert_eq!(status["consumed_decisions"], json!([2]));
}

#[test]
fn tampered_proposal_or_forged_receipt_cannot_authorize_a_transition() {
    let f = Fixture::new();
    let (id, grant) = f.approved();
    for (field, alt) in [
        ("target", json!("a".repeat(64))),
        ("owner", json!("other")),
        ("decision", json!(3)),
        ("proposal_sha256", json!("b".repeat(64))),
    ] {
        let mut wrong = grant.clone();
        wrong["grant"][field] = alt;
        f.write("grant", &wrong);
        assert_eq!(
            f.transition(false, true, false)["status"],
            "invalid or consumed"
        );
    }
    // Manually placing target bytes at H1 does not constitute an apply.
    f.write("grant", &grant);
    fs::write(f.path("config"), br#"{"review_model":"baseline-001"}"#).unwrap();
    assert_eq!(
        f.transition(true, true, false)["status"],
        "invalid or consumed"
    );
    fs::write(f.path("config"), H0_BYTES).unwrap();
    let file = f.path(&format!("store/{id}.json"));
    let mut text = fs::read(&file).unwrap();
    text.push(b'\n');
    fs::write(file, &text).unwrap();
    assert_eq!(
        f.transition(false, true, false)["status"],
        "invalid or consumed"
    );
    assert_eq!(f.read("config"), H0_BYTES);
}

fn link(path: &Path, hard: bool) -> PathBuf {
    let original = path.with_extension("original");
    fs::rename(path, &original).unwrap();
    if hard {
        fs::hard_link(&original, path).unwrap();
    } else {
        symlink(&original, path).unwrap();
    }
    original
}

#[test]
fn links_on_inputs_store_grant_target_record_or_audit_fail_closed() {
    for hard in [false, true] {
        for name in ["suite", "results", "evidence", "change", "config"] {
            let f = Fixture::new();
            link(&f.path(name), hard);
            f.withheld();
        }
        for name in ["config", "record", "store/audit.jsonl", "grant"] {
            let f = Fixture::new();
            let (id, _) = f.approved();
            let record = format!("store/{id}.json");
            let path = f.path(if name == "record" { &record } else { name });
            let before = fs::read(&path).unwrap();
            let decisions = f.read("store/audit.jsonl");
            let linked = link(&path, hard);
            f.transition(false, true, false);
            assert_eq!(fs::read(linked).unwrap(), before);
            assert_eq!(f.read("config"), H0_BYTES);
            assert_eq!(f.read("store/audit.jsonl"), decisions);
        }
    }
    let f = Fixture::new();
    fs::create_dir(f.path("elsewhere")).unwrap();
    symlink(f.path("elsewhere"), f.path("store")).unwrap();
    f.propose(&["--apply"], false);
    assert_eq!(fs::read_dir(f.path("elsewhere")).unwrap().count(), 0);
}

#[test]
fn rejects_unsafe_payloads_oversized_files_or_incomplete_audit() {
    let f = Fixture::new();
    let mut change = value(CHANGE);
    for target in [
        json!({"path":"/private/example"}),
        json!({"password":"sample"}),
        json!({"model":"Bearer example"}),
    ] {
        change["target"] = target;
        f.write("change", &change);
        f.withheld();
    }
    fs::write(f.path("change"), vec![b' '; 65537]).unwrap();
    f.withheld();
    f.write("change", &value(CHANGE));
    f.approved();
    let mut truncated = f.read("store/audit.jsonl");
    truncated.pop();
    fs::write(f.path("store/audit.jsonl"), &truncated).unwrap();
    f.transition(false, true, false);
    assert_eq!(f.read("config"), H0_BYTES);
    assert_eq!(f.read("store/audit.jsonl"), truncated);
}

#[test]
fn byte_drift_is_logged_and_rollback_requires_the_applied_hash() {
    let f = Fixture::new();
    f.approved();
    let drift = [0xff, 0x80];
    fs::write(f.path("config"), drift).unwrap();
    assert_eq!(
        f.transition(false, true, false)["config_sha256"],
        sha256(&drift)
    );
    assert_eq!(f.read("config"), drift);
    fs::write(f.path("config"), H0_BYTES).unwrap();
    f.transition(false, true, true);
    fs::write(f.path("config"), drift).unwrap();
    assert_eq!(f.transition(true, true, false)["status"], "prior mismatch");
    assert_eq!(f.read("config"), drift);
    let log = f.read("store/audit.jsonl");
    let last = value(std::str::from_utf8(&log).unwrap().lines().last().unwrap());
    assert_eq!(last["action"], "refuse-prior");
    assert_eq!(last["config_sha256"], sha256(&drift));
}

#[test]
fn oversized_stored_bytes_conflict_on_repeat_and_invalidate_approval() {
    let f = Fixture::new();
    let (id, _) = f.approved();
    let record = f.path(&format!("store/{id}.json"));
    let altered = vec![b' '; 256 * 1024];
    fs::write(&record, &altered).unwrap();
    let audit = f.read("store/audit.jsonl");
    assert_eq!(f.propose(&["--apply"], false)["error"], "proposal conflict");
    assert_eq!(f.read("store/audit.jsonl"), audit);
    assert_eq!(
        f.transition(false, true, false)["status"],
        "invalid or consumed"
    );
    assert_eq!(f.read("config"), H0_BYTES);
    assert_eq!(fs::read(record).unwrap(), altered);
}
