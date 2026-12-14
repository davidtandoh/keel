use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn fixture() -> PathBuf {
    loop {
        let path = std::env::temp_dir().join(format!(
            "keel-learning-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::create_dir(&path) {
            Ok(()) => return path,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("{error}"),
        }
    }
}

fn keel(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(args)
        .arg("--json")
        .output()
        .unwrap()
}

fn report(args: &[&str], success: bool) -> Value {
    let output = keel(args);
    assert_eq!(
        output.status.success(),
        success,
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn propose(root: &Path, title: &str, body: &str, policy: &str, success: bool) -> Value {
    let file = root.join("body.txt");
    fs::write(&file, body).unwrap();
    report(
        &[
            "kb",
            "propose",
            "--kb-dir",
            root.to_str().unwrap(),
            "--kind",
            "decision",
            "--title",
            title,
            "--body-file",
            file.to_str().unwrap(),
            "--provenance",
            "commit:0000001",
            "--tag",
            "runtime",
            "--repo",
            "sample",
            "--source-path",
            "src/absent.rs",
            "--policy",
            policy,
        ],
        success,
    )
}

#[test]
fn lifecycle_and_curation_preserve_audit_history() {
    let root = fixture();
    let dir = root.to_str().unwrap();
    let proposal = propose(
        &root,
        "Process ownership",
        "Keep ownership local.",
        "proposal-first",
        true,
    );
    let id = proposal["id"].as_str().unwrap();
    let pending = root.join("proposals").join(format!("{id}.md"));
    let canonical = root.join("records").join(format!("{id}.md"));
    let curate = ["kb", "curate", "--kb-dir", dir, "--repo-root", dir];
    assert_eq!(
        report(&curate, true)["findings"][0]["kind"],
        "pending_proposal"
    );
    assert_eq!(
        report(&["kb", "approve", id, "--kb-dir", dir], true)["applied"],
        false
    );
    assert_eq!(
        report(&["kb", "approve", id, "--kb-dir", dir, "--dry-run"], true)["applied"],
        false
    );
    assert!(!canonical.exists());
    let apply = ["kb", "approve", id, "--kb-dir", dir, "--apply"];
    assert_eq!(report(&apply, true)["applied"], true);
    assert_eq!(report(&apply, true)["already_approved"], true);
    assert!(
        fs::read_to_string(pending)
            .unwrap()
            .contains("status: approved")
    );
    assert!(
        fs::read_to_string(canonical)
            .unwrap()
            .contains("status: active")
    );
    assert_eq!(
        report(&curate, true)["findings"][0]["kind"],
        "missing_source_path"
    );

    let staged = propose(
        &root,
        "Managed staging",
        "A second record.",
        "auto-staged",
        true,
    );
    let staged_id = staged["id"].as_str().unwrap();
    assert_ne!(id, staged_id);
    assert!(
        root.join("staging")
            .join(format!("{staged_id}.md"))
            .is_file()
    );
    report(
        &["kb", "approve", staged_id, "--kb-dir", dir, "--apply"],
        true,
    );
}

#[test]
fn bm25_ranks_title_hits_and_honors_the_shared_budget_and_repo_filter() {
    let root = fixture();
    let dir = root.to_str().unwrap();
    for (title, body) in [
        (
            "Process ownership",
            "A bounded note on ownership of local runtime state.",
        ),
        (
            "Operator runtime",
            "A process can be inspected with its runtime state.",
        ),
    ] {
        let proposal = propose(&root, title, body, "proposal-first", true);
        report(
            &[
                "kb",
                "approve",
                proposal["id"].as_str().unwrap(),
                "--kb-dir",
                dir,
                "--apply",
            ],
            true,
        );
    }
    let hits = report(&["kb", "query", "process", "--kb-dir", dir], true);
    assert_eq!(hits["results"][0]["title"], "Process ownership");
    assert_eq!(hits["results"].as_array().unwrap().len(), 2);
    let capped = report(
        &[
            "kb",
            "query",
            "process",
            "--kb-dir",
            dir,
            "--max-tokens",
            "22",
        ],
        true,
    );
    let first = &capped["results"][0];
    assert_eq!(first["truncated"], true);
    let size = first["title"].as_str().unwrap().len() + first["body"].as_str().unwrap().len();
    assert!(size <= 22);
    assert_eq!(capped["results"].as_array().unwrap().len(), 1);
    assert_eq!(
        report(
            &[
                "kb",
                "query",
                "process",
                "--repo",
                "elsewhere",
                "--kb-dir",
                dir
            ],
            true
        )["results"],
        json!([])
    );
}

#[test]
fn rejected_writes_leave_no_proposal() {
    let root = fixture();
    for secret in [
        "sk-example",
        "-----BEGIN PRIVATE KEY-----",
        concat!("gh", "p_example"),
        concat!("AK", "IAEXAMPLE"),
        "Bearer example",
    ] {
        let result = propose(&root, "Sample", secret, "proposal-first", false);
        let message = result["error"].as_str().unwrap();
        assert!(message.contains("secret"));
        assert!(!message.contains(secret));
    }
    assert!(
        propose(&root, "Sample", "A safe note.", "read-only", false)["error"]
            .as_str()
            .unwrap()
            .contains("read-only")
    );
    assert!(!root.join("proposals").exists());
    propose(
        &root,
        "Disk-pressure defaults",
        "The task-runner uses disk-space limits.",
        "proposal-first",
        true,
    );
}

#[test]
fn backpass_routes_signals_using_ordered_session_evidence() {
    let root = fixture();
    let skills = root.join("skills");
    for skill in ["review", "unused", "old"] {
        fs::create_dir_all(skills.join(skill)).unwrap();
        fs::write(skills.join(skill).join("SKILL.md"), "# Sample").unwrap();
    }
    let traces = root.join("traces.jsonl");
    let mut receipt_lines = Vec::new();
    for (id, day, model, loaded, retries, blocks, outcome, notes) in [
        (
            "s3",
            "2025-03-03",
            "new",
            vec!["review"],
            6,
            2,
            "failed",
            vec!["Fact: Runtime owns adapter state.", "Retry the review."],
        ),
        (
            "s1",
            "2025-01-01",
            "old",
            vec!["review", "old"],
            0,
            0,
            "merged",
            vec![],
        ),
        (
            "s4",
            "2025-03-04",
            "new",
            vec!["review", "review"],
            6,
            2,
            "failed",
            vec!["Fact: Runtime owns adapter state.", "Retry the review."],
        ),
        (
            "s2",
            "2025-03-02",
            "old",
            vec!["review"],
            0,
            0,
            "merged",
            vec![],
        ),
        ("s5", "2025-03-04", "new", vec![], 0, 0, "merged", vec![]),
        ("s6", "2025-03-04", "new", vec![], 0, 0, "merged", vec![]),
        ("s7", "2025-03-04", "new", vec![], 0, 0, "merged", vec![]),
        ("s8", "2025-03-04", "new", vec![], 0, 0, "merged", vec![]),
    ] {
        receipt_lines.push(
            json!({
                "session_id": id, "timestamp": format!("{day}T12:00:00Z"), "model": model,
                "skills_loaded": loaded, "tool_retries": retries, "hook_blocks": blocks,
                "tokens_used": 100, "outcome": outcome, "notes": notes,
            })
            .to_string(),
        );
    }
    fs::write(&traces, receipt_lines.join("\n")).unwrap();
    let args = [
        "backpass",
        "--traces",
        traces.to_str().unwrap(),
        "--skills-dir",
        skills.to_str().unwrap(),
    ];
    let results = report(&args, true);
    let proposals = results["skill_proposals"].as_array().unwrap();
    for (kind, skill) in [
        ("dead_weight", "unused"),
        ("dead_weight", "old"),
        ("friction_hotspot", "review"),
        ("model_shift_drift", "review"),
    ] {
        assert!(
            proposals
                .iter()
                .any(|item| item["kind"] == kind && item["skill"] == skill),
            "{results}"
        );
    }
    let friction = proposals
        .iter()
        .find(|item| item["kind"] == "friction_hotspot")
        .unwrap();
    assert_eq!(friction["session_ids"], json!(["s1", "s2", "s3", "s4"]));
    assert_eq!(friction["ratio"], 2.0);
    let shift = proposals
        .iter()
        .find(|item| item["kind"] == "model_shift_drift")
        .unwrap();
    assert_eq!(shift["before_model"], "old");
    assert_eq!(shift["after_session_ids"], json!(["s3", "s4"]));
    let behavior = proposals
        .iter()
        .find(|item| item["kind"] == "behavioral_note")
        .unwrap();
    assert_eq!(behavior["skill"], "review");
    assert_eq!(behavior["session_ids"], json!(["s3", "s4"]));
    assert_eq!(behavior["note"], "Retry the review.");
    let candidates = results["kb_candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0]["session_ids"], json!(["s3", "s4"]));
    assert!(candidates[0]["command"].as_array().unwrap().starts_with(&[
        json!("keel"),
        json!("kb"),
        json!("propose")
    ]));
    assert_eq!(
        fs::read_to_string(skills.join("review/SKILL.md")).unwrap(),
        "# Sample"
    );
}

#[test]
fn curate_reports_old_uncited_notes_and_duplicate_titles_and_ids() {
    let root = fixture();
    let records = root.join("records");
    fs::create_dir(&records).unwrap();
    let markup = "---\nid: LES-2000-001\nkind: lesson\ntitle: Shared runtime\nstatus: active\nprovenance: sample\ncreated_at: 2000-01-01\ncitations: 0\n---\nA sample note.";
    fs::write(records.join("first.md"), markup).unwrap();
    fs::write(records.join("second.md"), markup).unwrap();
    let result = report(
        &[
            "kb",
            "curate",
            "--kb-dir",
            root.to_str().unwrap(),
            "--stale-days",
            "30",
        ],
        true,
    );
    let findings = result["findings"].as_array().unwrap();
    for kind in ["stale_uncited", "duplicate_id", "duplicate_title"] {
        assert!(findings.iter().any(|item| item["kind"] == kind), "{result}");
    }
}

#[test]
fn apply_preserves_existing_canonical_content_and_repairs_partial_promotion() {
    let root = fixture();
    let receipt = propose(&root, "Promotion", "Original body.", "proposal-first", true);
    let id = receipt["id"].as_str().unwrap();
    let dir = root.to_str().unwrap();
    let queued = root.join("proposals").join(format!("{id}.md"));
    let pending = fs::read_to_string(&queued).unwrap();
    let records = root.join("records");
    fs::create_dir(&records).unwrap();
    let active = pending.replace("status: proposed", "status: active");
    let canonical = records.join(format!("{id}.md"));
    let conflict = active.replace("Original body.", "Edited body.");
    fs::write(&canonical, &conflict).unwrap();
    let args = ["kb", "approve", id, "--kb-dir", dir, "--apply"];
    assert!(
        report(&args, false)["error"]
            .as_str()
            .unwrap()
            .contains("different content")
    );
    assert_eq!(fs::read_to_string(&canonical).unwrap(), conflict);
    assert_eq!(fs::read_to_string(&queued).unwrap(), pending);

    fs::write(&canonical, &active).unwrap();
    assert_eq!(report(&args, true)["applied"], true);
    assert_eq!(fs::read_to_string(canonical).unwrap(), active);
    assert!(
        fs::read_to_string(queued)
            .unwrap()
            .contains("status: approved")
    );
}

#[test]
fn inputs_are_bounded_and_symlink_reads_are_rejected() {
    let root = fixture();
    let dir = root.to_str().unwrap();
    let traces = root.join("oversized.jsonl");
    fs::File::create(&traces)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    let result = report(&["backpass", "--traces", traces.to_str().unwrap()], false);
    assert!(result["error"].as_str().unwrap().contains("byte limit"));
    let records = root.join("records");
    fs::create_dir(&records).unwrap();
    let note = records.join("oversized.md");
    fs::File::create(&note)
        .unwrap()
        .set_len(64 * 1024 + 1)
        .unwrap();
    let result = report(&["kb", "query", "record", "--kb-dir", dir], false);
    assert!(result["error"].as_str().unwrap().contains("byte limit"));

    let link = root.join("linked.jsonl");
    let actual = root.join("valid.jsonl");
    fs::write(&actual, "").unwrap();
    std::os::unix::fs::symlink(&actual, &link).unwrap();
    report(&["backpass", "--traces", link.to_str().unwrap()], false);
}

#[test]
fn concurrent_proposals_allocate_distinct_ids() {
    let root = fixture();
    let body = root.join("body.md");
    fs::write(&body, "Concurrent test.").unwrap();
    let mut writers = Vec::new();
    for _ in 0..4 {
        writers.push(
            Command::new(env!("CARGO_BIN_EXE_keel"))
                .args([
                    "kb",
                    "propose",
                    "--kb-dir",
                    root.to_str().unwrap(),
                    "--kind",
                    "lesson",
                    "--title",
                    "Concurrent test",
                    "--body-file",
                    body.to_str().unwrap(),
                    "--provenance",
                    "fixture",
                    "--json",
                ])
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    let mut ids = std::collections::BTreeSet::new();
    for writer in writers {
        let output = writer.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(ids.insert(receipt["id"].as_str().unwrap().to_owned()));
    }
    assert_eq!(fs::read_dir(root.join("proposals")).unwrap().count(), 4);
}
