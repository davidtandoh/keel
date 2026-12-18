use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "keel-share-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn seed(&self) {
        let dir = self.0.join(".keel/receipts");
        fs::create_dir_all(&dir).unwrap();
        for (name, receipt) in [
            (
                "alice-macbook-receipt.json",
                json!({
                    "kind": "session", "id": "alice <secret> & friends", "user": "alice",
                    "cwd": "/Users/alice/secret-repo", "host": "mac-mini.tail1234.ts.net",
                    "ip": "100.64.1.9", "pid": 987654, "prompt": "private instructions",
                    "text": "private transcript", "token": "sk-secret-token-xyz",
                    "evidence": ["private evidence"], "harness": "codex", "host_role": "laptop",
                    "tasks_completed": 9, "prs_opened": 3, "prs_merged": 2, "gate_passed": 6
                }),
            ),
            (
                "task.json",
                json!({
                    "kind": "task", "tasks_completed": 4, "prs_opened": 2, "prs_merged": 1,
                    "gate_passed": 1, "gate_failed": 1, "harness": "codex", "host_role": "station"
                }),
            ),
            (
                "governor.json",
                json!({
                    "kind": "governor", "governor_alerts": 1, "governor_band": "YELLOW",
                    "hosts_online": 3, "workers_active": 2, "workers_idle": 1,
                    "skills_observed": 6, "skills_total": 8,
                    "harness": "claude-alice", "host_role": "mac-mini.tail1234.ts.net"
                }),
            ),
            (
                "governor-dirty.json",
                json!({
                    "kind": "governor", "governor_band": "alice", "host_role": "alice"
                }),
            ),
            (
                "cleanup.json",
                json!({"kind": "cleanup", "status": "applied", "bytes_reclaimed": 4096}),
            ),
            (
                "backpass.json",
                json!({
                    "kind": "backpass", "skill_proposals_filed": 1,
                    "skill_proposals": ["alice", "private transcript"]
                }),
            ),
            (
                "upgrade.json",
                json!({
                    "component": "tool", "target_sha": "abc", "status": "upgraded", "mode": "apply"
                }),
            ),
            (
                "private-host-xyz.json",
                json!({
                    "kind": "unknown", "tasks_completed": 999, "harness": "kiro", "host_role": "station"
                }),
            ),
        ] {
            fs::write(dir.join(name), receipt.to_string()).unwrap();
        }
    }

    fn report(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_keel"))
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", "")
            .current_dir(&self.0)
            .arg("report")
            .args(args)
            .output()
            .unwrap()
    }

    fn share(&self, args: &[&str]) -> String {
        let output = self.report(&[&["--share"][..], args].concat());
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert_anonymous(&text);
        text
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn assert_anonymous(text: &str) {
    let text = text.to_ascii_lowercase();
    for bait in [
        "alice",
        "/users",
        "secret-repo",
        "mac-mini",
        "tail1234",
        "100.64.1.9",
        "987654",
        "private instructions",
        "private transcript",
        "sk-secret-token-xyz",
        "alice-macbook",
        "private-host-xyz",
        "evidence",
        "skipped",
        "<secret>",
    ] {
        assert!(!text.contains(bait), "leaked {bait}");
    }
}

#[test]
fn spec30_report_share_json_is_an_exact_allowlist() {
    let home = Home::new();
    home.seed();
    let text = home.share(&["--receipts-dir", ".keel/receipts", "--format", "json"]);
    assert_eq!(text, home.share(&["--json"]));
    assert_eq!(text, home.share(&["--format", "svg", "--json"]));
    let expected = json!({
        "schema_version": 1, "kind": "keel.share.v1", "governor_band": "YELLOW",
        "hosts_online": 3, "sessions_observed": 1, "workers_active": 2, "workers_idle": 1,
        "skill_coverage_rate": 0.75, "receipts_read": 8, "tasks_completed": 13, "prs_opened": 5,
        "prs_merged": 3, "gate_passed": 7, "gate_failed": 1, "gate_pass_rate": 0.875,
        "bytes_reclaimed": 4096, "governor_alerts": 1, "skill_proposals_filed": 1,
        "skill_proposals_generated": 2, "upgrades_completed": 1,
        "harness_counts": {"codex": 2}, "host_role_counts": {"laptop": 1, "station": 1}
    });
    assert_eq!(text, format!("{expected:#}\n"));
}

#[test]
fn spec30_report_share_markdown_and_svg_have_the_same_totals() {
    let home = Home::new();
    home.seed();
    let markdown = home.share(&["--receipts-dir", ".keel/receipts", "--format", "markdown"]);
    assert_eq!(markdown, home.share(&[]));
    assert!(markdown.starts_with("## Keel"));
    assert!(markdown.contains("Generated by keel report --share (anonymized aggregate only)"));

    let svg = home.share(&["--receipts-dir", ".keel/receipts", "--format", "svg"]);
    assert!(svg.starts_with("<svg"));
    assert!(svg.contains(r#"viewBox="0 0 720 364""#));
    assert!(svg.contains("&amp;"));
    for external in ["<image", "<link", "href=", "url(", "<script", "@import"] {
        assert!(!svg.contains(external));
    }
    // Parse with the standard library to check nesting, entities and the SVG namespace.
    let parsed = Command::new("python3")
        .args([
            "-I",
            "-c",
            r#"
import sys, xml.etree.ElementTree as ET
root = ET.fromstring(sys.argv[1])
assert root.tag == "{http://www.w3.org/2000/svg}svg"
for element in root.iter("{http://www.w3.org/2000/svg}text"):
    print(element.text)
"#,
            &svg,
        ])
        .output()
        .unwrap();
    assert!(parsed.status.success(), "{parsed:?}");
    let labels = String::from_utf8(parsed.stdout).unwrap();
    for (label, value) in [
        ("Hosts online", "3"),
        ("Sessions observed", "1"),
        ("Workers active / idle", "2 / 1"),
        ("Skill coverage", "75.0%"),
        ("Receipts read", "8"),
        ("Tasks completed", "13"),
        ("PRs opened", "5"),
        ("PRs merged", "3"),
        ("Gates passed", "7"),
        ("Gates failed", "1"),
        ("Gate pass rate", "87.5%"),
        ("Bytes reclaimed", "4096"),
        ("Governor alerts", "1"),
        ("Skill proposals filed", "1"),
        ("Skill proposals generated", "2"),
        ("Upgrades completed", "1"),
    ] {
        assert!(
            markdown.contains(&format!("| {label} | {value} |")),
            "{markdown}"
        );
        assert!(labels.contains(&format!("{label}\n{value}\n")), "{labels}");
    }
    for text in [&markdown, &labels] {
        for item in ["YELLOW", "codex 2", "laptop 1", "station 1"] {
            assert!(text.contains(item), "{text}");
        }
    }
}

#[test]
fn spec30_report_share_is_optional_and_offline() {
    let home = Home::new();
    assert!(home.share(&[]).contains("| Receipts read | 0 |"));
    let empty: Value = serde_json::from_str(&home.share(&["--json"])).unwrap();
    assert_eq!(empty["governor_band"], "UNKNOWN");
    assert_eq!(empty["hosts_online"], Value::Null);
    assert_eq!(empty["sessions_observed"], 0);
    assert_eq!(empty["workers_active"], Value::Null);
    assert_eq!(empty["gate_pass_rate"], Value::Null);
    assert_eq!(fs::read_dir(&home.0).unwrap().count(), 0);

    let output = home.report(&[]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("--receipts-dir is required unless --share is set")
    );
    assert!(
        !home
            .report(&["--share", "--html-out", "raw.html"])
            .status
            .success()
    );
    let err_json = home.report(&["--share", "--format", "json", "--html-out", "raw.html"]);
    assert_eq!(err_json.status.code(), Some(2));
    assert!(err_json.stderr.is_empty());
    let parsed_err: Value = serde_json::from_slice(&err_json.stdout).unwrap();
    assert!(parsed_err["error"].is_string());
    assert!(!home.0.join("raw.html").exists());
}

#[test]
fn spec30_report_share_invalid_flags_do_not_echo_private_values() {
    let home = Home::new();
    for args in [
        ["--share", "--format", "/Users/alice/secret-repo"],
        ["--json", "--share", "sk-secret-token-xyz"],
    ] {
        let output = home.report(&args);
        assert_eq!(output.status.code(), Some(2));
        assert_anonymous(&String::from_utf8(output.stderr).unwrap());
        assert_anonymous(&String::from_utf8(output.stdout).unwrap());
    }
}

#[test]
fn spec30_report_share_out_creates_one_private_file_without_overwriting() {
    let home = Home::new();
    home.seed();
    let path = home.0.join("alice.json");
    let args = ["--format", "json", "--out", "alice.json"];
    assert!(home.share(&args).is_empty());
    let expected = home.share(&["--json"]);
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    symlink(&path, home.0.join("alice-link")).unwrap();
    for destination in ["alice.json", "alice-link", "../alice.json"] {
        let output = home.report(&["--share", "--format", "json", "--out", destination]);
        assert!(!output.status.success());
        let error: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(error["error"].is_string());
        assert_anonymous(&error.to_string());
        assert!(output.stderr.is_empty());
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
}

#[test]
fn spec30_report_share_ignores_bad_automatic_inputs_but_fails_closed_for_explicit_ones() {
    let home = Home::new();
    home.seed();
    let dir = home.0.join(".keel/receipts");
    let private = home.0.join("alice.json");
    fs::write(&private, r#"{"kind":"task","tasks_completed":999}"#).unwrap();
    symlink(private, dir.join("alice-link.json")).unwrap();
    fs::write(dir.join("alice-oversize.json"), vec![b' '; 65_537]).unwrap();
    fs::write(dir.join("alice-broken.json"), "{").unwrap();
    fs::write(
        dir.join("alice-invalid.json"),
        r#"{"kind":"task","tasks_completed":999,"prs_opened":"alice"}"#,
    )
    .unwrap();
    fs::write(
        dir.join("alert.json"),
        r#"{"kind":"governor","governor_alerts":1}"#,
    )
    .unwrap();
    let card: Value = serde_json::from_str(&home.share(&["--json"])).unwrap();
    assert_eq!(card["receipts_read"], 9);
    assert_eq!(card["tasks_completed"], 13);
    assert_eq!(card["governor_alerts"], 2);
    assert_eq!(card["governor_band"], "YELLOW");
    for path in [".keel/receipts", "/Users/alice/secret-repo"] {
        let output = home.report(&["--share", "--json", "--receipts-dir", path]);
        assert!(!output.status.success());
        assert_anonymous(&String::from_utf8(output.stdout).unwrap());
        assert!(output.stderr.is_empty());
    }

    // Automatic discovery must still fail explicitly when the default directory overflows MAX_RECEIPTS.
    for index in 0..4100 {
        fs::write(dir.join(format!("extra-{index:04}.json")), "{}").unwrap();
    }
    let overflow = home.report(&["--share", "--format=json"]);
    assert!(!overflow.status.success());
    let overflow_err: Value = serde_json::from_slice(&overflow.stdout).unwrap();
    assert!(overflow_err["error"].is_string());
    assert_anonymous(&overflow_err.to_string());
}
