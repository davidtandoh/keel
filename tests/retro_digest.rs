#![allow(dead_code)]
include!("support/interactive.rs");

fn digest(f: &Fixture) -> Value {
    let output = f
        .command()
        .args(["retro", "digest", "--date", "2020-01-01", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn retro_digest_empty_unreadable_and_idempotent() {
    let f = Fixture::new();
    let first = digest(&f);
    assert_eq!(first["status"], "zero_activity");
    assert_eq!(first["sources"][0]["evidence"]["status"], "not_configured");
    assert_eq!(first, digest(&f));
    assert_eq!(fs::read_dir(f.root.join(".keel/retro")).unwrap().count(), 2);
    fs::create_dir_all(f.root.join(".keel/traces")).unwrap();
    fs::write(f.root.join(".keel/traces/broken.jsonl"), "invalid json").unwrap();
    let unreadable = digest(&f);
    assert_eq!(unreadable["status"], "partial");
    assert_eq!(
        unreadable["sources"][0]["evidence"]["status"],
        "source_unavailable"
    );
}

#[test]
fn retro_digest_reads_51_traces_and_reports_scan_truncation() {
    let f = Fixture::new();
    fs::create_dir_all(f.root.join(".keel/traces")).unwrap();
    let rows = (0..51).map(|i| json!({"trace_id":format!("trace-{i}"),"timestamp_ms":1577836800000_u64,"spans":[{"tool":"read"}]}).to_string()).collect::<Vec<_>>().join("\n");
    fs::write(f.root.join(".keel/traces/day.jsonl"), rows).unwrap();
    let report = digest(&f);
    assert_eq!(
        report["sources"][0]["evidence"]["traces"]
            .as_array()
            .unwrap()
            .len(),
        51
    );
    for i in 0..513 {
        fs::write(f.root.join(format!(".keel/traces/overflow-{i}.jsonl")), "").unwrap();
    }
    assert_eq!(digest(&f)["status"], "truncated");
}

#[test]
fn retro_digest_sessions_only_and_complete_day_default() {
    let f = Fixture::new();
    fs::create_dir_all(f.root.join(".claude/projects/demo")).unwrap();
    for i in 0..51 {
        fs::write(
            f.root
                .join(format!(".claude/projects/demo/session-{i}.jsonl")),
            r#"{"type":"user","timestamp":"2020-01-01T12:00:00Z","message":{"content":"hello"}}"#,
        )
        .unwrap();
    }
    let report = digest(&f);
    assert_eq!(report["status"], "activity", "{report}");
    assert_eq!(
        report["sources"][1]["evidence"]["traces"]
            .as_array()
            .unwrap()
            .len(),
        51
    );
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let output = f
        .command()
        .args(["retro", "digest", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert!(
        (before / 86_400_000 * 86_400_000..=now / 86_400_000 * 86_400_000)
            .contains(&report["end_ms"].as_u64().unwrap())
    );
    assert_eq!(report["incomplete_day"], false);
    let output = f
        .command()
        .args(["retro", "digest", "--date", "9999-01-01", "--json"])
        .output()
        .unwrap();
    let future: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(future["status"], "partial");
    let dated = fs::read(f.root.join(".keel/retro/2020-01-01.json")).unwrap();
    assert!(
        f.command()
            .args(["retro", "digest", "--window", "24h", "--json"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        dated,
        fs::read(f.root.join(".keel/retro/2020-01-01.json")).unwrap()
    );
    assert!(
        fs::read_dir(f.root.join(".keel/retro"))
            .unwrap()
            .any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with("-window-24h.json"))
    );
}

#[test]
fn retro_digest_session_caps_and_undated_counts_are_explicit() {
    let f = Fixture::new();
    let root = f.root.join(".claude/projects/demo");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("undated.jsonl"),
        r#"{"type":"user","message":{"content":"hello"}}"#,
    )
    .unwrap();
    let report = digest(&f);
    assert_eq!(report["sources"][1]["evidence"]["undated"], 1);
    assert_eq!(report["sources"][1]["evidence"]["truncated"], false);
    for i in 0..65 {
        fs::write(
            root.join(format!("session-{i}.jsonl")),
            r#"{"type":"user","timestamp":"2021-01-01T12:00:00Z","message":{"content":"hello"}}"#,
        )
        .unwrap();
    }
    let report = digest(&f);
    assert_eq!(report["sources"][1]["evidence"]["truncated"], true);
    assert_eq!(report["status"], "truncated");
}

#[test]
fn retro_digest_walk_budget_is_explicit_without_trace_candidates() {
    let f = Fixture::new();
    let root = f.root.join(".claude/projects/demo");
    fs::create_dir_all(&root).unwrap();
    for i in 0..4096 {
        fs::write(root.join(format!("other-{i}.txt")), "").unwrap();
    }
    assert_eq!(digest(&f)["sources"][1]["evidence"]["truncated"], true);
}
