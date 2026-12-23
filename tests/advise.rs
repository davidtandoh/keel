use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

const PRIVATE_TEXT: &str = "fixture-private-prompt";
const PRIVATE_TOKEN: &str = concat!("sk", "-advisor_offline_fixture_only");
const CONFIG: &str = r#"
schema_version: "2"
rung: 3
hosts:
  local:
    profile: laptop
    connection: {kind: local}
  worker:
    profile: station
    connection: {kind: ssh, identity: fixture-remote}
  offline:
    profile: station
    connection: {kind: ssh, identity: fixture-offline}
method: {path: kit, traces_path: traces.jsonl}
knowledge: {source_path: kb}
"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "keel-advisor-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let fixture = Self(path.canonicalize().unwrap());
        fixture.write("fleet fixture.yaml", CONFIG);
        fixture.executable(
            "sh",
            r#"#!/bin/sh
printf 'hostname\tfixture-private-prompt\nos\tLinux\narch\tfixture\n'
printf 'ram_total_bytes\t17179869184\nram_used_bytes\t4294967296\n'
printf 'psi_some_avg10\t0\nswap_used_bytes\t0\nfree_disk_bytes\t42949672960\ngit\tgit version 2.3.0\n'
"#,
        );
        fixture.executable(
            "quota-adapter",
            "#!/bin/sh\nprintf called > unexpected-quota\nexit 99\n",
        );
        fixture
    }

    fn write(&self, name: &str, content: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn executable(&self, name: &str, content: &str) {
        let path = format!("bin/{name}");
        self.write(&path, content);
        fs::set_permissions(self.0.join(path), fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", &self.0)
            .env("KEEL_QUOTA_PROBE_MODE", "cli_only")
            .env("KEEL_QUOTA_CMD", "quota-adapter")
            .env("PATH", self.0.join("bin"))
            .arg("advise");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command()
            .args(["--config", "fleet fixture.yaml"])
            .args(args)
            .output()
            .unwrap()
    }

    fn note(&self, tier: &str, id: &str, kind: &str, state: &str) {
        self.write(
            &format!("kb/{tier}/{id}.md"),
            &format!(
                "---\nid: {id}\nkind: {kind}\ntitle: {PRIVATE_TEXT}\nstatus: {state}\nprovenance: fixture\ncreated_at: '2020-01-01'\n---\n{PRIVATE_TEXT}\n"
            ),
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn snapshot(path: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(path).unwrap() {
        let entry = entry.unwrap();
        if entry.path().is_dir() {
            files.insert(entry.path(), Vec::new());
            files.extend(snapshot(&entry.path()));
        } else {
            files.insert(entry.path(), fs::read(entry.path()).unwrap());
        }
    }
    files
}

fn packet(output: &Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    let body = std::str::from_utf8(&output.stdout).unwrap();
    assert!(!body.contains(PRIVATE_TEXT));
    assert!(!body.contains(PRIVATE_TOKEN));
    assert!(body.len() < 20_000, "fixture packet exceeded its budget");
    let packet: Value = serde_json::from_str(body).unwrap();
    assert_eq!(
        body,
        format!("{}\n", serde_json::to_string_pretty(&packet).unwrap())
    );
    packet
}

#[test]
fn local_packet_is_ranked_bounded_and_read_only() {
    let fixture = Fixture::new();
    fixture.executable("ssh", "#!/bin/sh\nprintf ran > unexpected-ssh\n");
    fixture.write(
        "kit/global-instructions/AGENTS.md",
        "Expected instructions\n",
    );
    fixture.write(".codex/AGENTS.md", &format!("## {PRIVATE_TEXT}\n"));
    fixture.write(
        "kit/skills/review/SKILL.md",
        &format!("---\nname: review\ndescription: {PRIVATE_TEXT}\n---\n"),
    );
    fixture.write("kit/skills/active/SKILL.md", "# Active\n");
    for index in 0..20 {
        fixture.write(
            &format!("kit/skills/dormant-{index:02}/SKILL.md"),
            "# Dormant\n",
        );
        fixture.note(
            "proposals",
            &format!("DEC-2020-{:03}", index + 1),
            "decision",
            "proposed",
        );
    }
    fixture.note("records", "DEC-2020-101", "decision", "active");
    fixture.note("records", "LES-2020-101", "lesson", "active");
    let mut trace_lines = format!(
        "{{\"timestamp\":\"2020-01-01T00:00:00Z\",\"skill\":\"review\",\"friction_count\":3,\"notes\":[\"{PRIVATE_TEXT} {PRIVATE_TOKEN}\"]}}\n"
    );
    for index in 0..20 {
        trace_lines.push_str(&format!(
            "{{\"timestamp\":\"2020-01-01T00:00:00Z\",\"skill\":\"dormant-{index:02}\",\"friction_count\":0}}\n"
        ));
    }
    fixture.write("traces.jsonl", &trace_lines);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    fixture.write(
        ".claude/history.jsonl",
        &format!(
            "{{\"timestamp\":{now_ms},\"display\":\"/active {PRIVATE_TEXT} {PRIVATE_TOKEN}\"}}\n"
        ),
    );

    let before = snapshot(&fixture.0);
    let output = fixture.run(&["--local-only", "--json"]);
    let data = packet(&output);
    assert_eq!(
        output.stdout,
        fixture.run(&["--local-only", "--json"]).stdout
    );
    let terminal = fixture.run(&["--local-only"]);
    assert!(terminal.status.success());
    assert!(String::from_utf8_lossy(&terminal.stdout).contains("PRIORITY"));
    assert!(!String::from_utf8_lossy(&terminal.stdout).contains(PRIVATE_TEXT));
    assert_eq!(snapshot(&fixture.0), before);

    assert_eq!(data["fleet_health"]["governor"]["state"], "GREEN");
    assert_eq!(data["fleet_health"]["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(data["fleet_health"]["quota"]["status"], "unavailable");
    assert_eq!(data["fleet_health"]["quota"]["providers"], json!([]));
    assert_eq!(data["drift"]["tools"]["status"], "skipped");
    assert_eq!(
        data["drift"]["instructions"][0]["path"],
        "~/.codex/AGENTS.md"
    );
    let method = &data["method_and_skills"];
    assert_eq!(method["active_skill_count"], 1);
    assert_eq!(method["review_needed_skills"], json!(["review"]));
    assert_eq!(method["dormant_skill_count"], 20);
    assert_eq!(method["dormant_skill_sample"].as_array().unwrap().len(), 15);
    assert_eq!(method["knowledge_base"]["canonical_decisions"], 1);
    assert_eq!(method["knowledge_base"]["canonical_lessons"], 1);
    assert_eq!(method["knowledge_base"]["stale_citation_count"], 2);
    assert_eq!(method["knowledge_base"]["pending_proposals"]["count"], 20);
    assert_eq!(
        method["knowledge_base"]["pending_proposals"]["ids"]
            .as_array()
            .unwrap()
            .len(),
        15
    );

    let recommendations = data["prioritized_recommendations"].as_array().unwrap();
    assert!(
        recommendations
            .iter()
            .all(|row| row["category"] != "provider_auth")
    );
    for category in [
        "instruction_drift",
        "skill_review",
        "skill_retirement",
        "kb_curation",
    ] {
        assert!(
            recommendations
                .iter()
                .any(|row| row["category"] == category)
        );
    }
    let priorities: Vec<_> = recommendations
        .iter()
        .map(|row| match row["priority"].as_str() {
            Some("high") => 0,
            Some("medium") => 1,
            Some("low") => 2,
            other => panic!("unexpected priority {other:?}"),
        })
        .collect();
    assert!(priorities.is_sorted());
    for row in recommendations {
        for key in ["title", "evidence", "suggested_action"] {
            assert!(!row[key].as_str().unwrap().is_empty());
        }
    }
}

#[test]
fn fleet_packet_reports_remote_pressure_and_exact_remediation() {
    let fixture = Fixture::new();
    fixture.executable(
        "ssh",
        r#"#!/bin/sh
for arg do
  [ "$arg" != fixture-offline ] || exit 1
done
printf 'hostname\tfixture-private-prompt\nos\tLinux\narch\tfixture\n'
printf 'ram_total_bytes\t17179869184\nram_used_bytes\t4294967296\n'
printf 'swap_used_bytes\t4294967296\nfree_disk_bytes\t4294967296\ngit\tgit version 2.2.0\n'
"#,
    );
    let before = snapshot(&fixture.0);
    let data = packet(&fixture.run(&["--json"]));
    assert_eq!(snapshot(&fixture.0), before);
    let hosts = data["fleet_health"]["hosts"].as_array().unwrap();
    assert_eq!(hosts[1]["id"], "offline");
    assert_eq!(hosts[1]["reachability"], "unavailable");
    assert_eq!(hosts[2]["id"], "worker");
    assert_eq!(hosts[2]["reachability"], "reachable");
    assert_eq!(hosts[2]["warnings"].as_array().unwrap().len(), 2);
    let drift = &data["drift"]["tools"];
    assert_eq!(drift["status"], "partial");
    assert_eq!(drift["count"], 1);
    assert_eq!(drift["lagging_tool_names"], json!(["git"]));
    assert_eq!(drift["remediation"][0]["host"], "worker");
    assert_eq!(
        drift["remediation"][0]["argv"],
        json!(["apt-get", "install", "--only-upgrade", "git"])
    );
    let recommendations = data["prioritized_recommendations"].as_array().unwrap();
    assert!(
        recommendations
            .iter()
            .any(|row| row["category"] == "tool_drift"
                && row["suggested_action"] == "keel component sync --config 'fleet fixture.yaml'")
    );
    assert!(
        recommendations
            .iter()
            .any(|row| row["category"] == "fleet_health" && row["priority"] == "high")
    );
}

#[test]
fn mild_active_memory_pressure_matches_governor() {
    assert_pressure_advice("Linux", "psi_some_avg10\t24.9", "YELLOW", "medium");
    assert_pressure_advice("Darwin", "memory_free_percent\t6", "YELLOW", "medium");
}

#[test]
fn critical_active_memory_pressure_matches_governor() {
    assert_pressure_advice("Linux", "psi_some_avg10\t25", "RED", "high");
    assert_pressure_advice("Darwin", "memory_free_percent\t5", "RED", "high");
}

fn assert_pressure_advice(os: &str, sample: &str, state: &str, priority: &str) {
    let fixture = Fixture::new();
    let probe = format!(
        r#"#!/bin/sh
printf 'hostname\tfixture\nos\t{os}\narch\tfixture\n'
printf 'ram_total_bytes\t17179869184\nram_used_bytes\t4294967296\n'
printf 'swap_used_bytes\t0\nfree_disk_bytes\t42949672960\n{sample}\n'
"#
    );
    fixture.executable("sh", &probe);
    fixture.executable("ssh", &probe);
    let data = packet(&fixture.run(&["--json"]));
    let fleet = &data["fleet_health"];
    assert_eq!(fleet["governor"]["state"], state, "{sample}");
    let findings: Vec<_> = data["prioritized_recommendations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["category"] == "fleet_health")
        .collect();
    assert_eq!(findings.len(), 2);
    for finding in findings {
        assert_eq!(finding["priority"], priority, "{sample}: {finding}");
    }
    for host in fleet["hosts"].as_array().unwrap() {
        assert_eq!(host["swap_attribution"]["cause"], "active_pressure");
        assert_eq!(
            host["warnings"],
            json!([{"severity": state, "reason": host["swap_attribution"]["summary"]}]),
            "{sample}: {}",
            host["id"]
        );
    }
}

#[test]
fn fleet_diagnostics_report_missing_pressure_failed_and_timed_out_hosts() {
    let fixture = Fixture::new();
    fixture.executable(
        "sh",
        "#!/bin/sh\nprintf 'hostname\tfixture\nos\tLinux\narch\tfixture\npsi_some_avg10\t24\n'\n",
    );
    fixture.executable(
        "ssh",
        "#!/bin/sh\nfor arg do [ \"$arg\" != fixture-offline ] || exit 1; done\nexec /bin/sleep 30\n",
    );
    let data = packet(&fixture.run(&["--json"]));
    let hosts = data["fleet_health"]["hosts"].as_array().unwrap();
    assert_eq!(hosts[0]["diagnostic_status"], "partial");
    assert_eq!(hosts[0]["swap_attribution"]["cause"], "active_pressure");
    assert!(
        hosts[0]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| {
                warning["reason"]
                    .as_str()
                    .is_some_and(|text| text.contains("swap usage unknown"))
            })
    );
    assert_eq!(hosts[1]["diagnostic_status"], "unavailable");
    assert_eq!(hosts[2]["diagnostic_status"], "timed_out");
    assert!(!fixture.0.join("unexpected-quota").exists());
}

#[test]
fn operator_advisor_ranks_auth_and_low_quota_from_explicit_evidence() {
    let fixture = Fixture::new();
    fixture.executable(
        "quota-adapter",
        r#"#!/bin/sh
printf called > quota-called
printf '%s\n' '{"providers":[{"provider":"claude","status":"auth_required"},{"provider":"codex","status":"low"}]}'
"#,
    );
    let diagnostic = packet(&fixture.run(&["--local-only", "--json"]));
    assert_eq!(diagnostic["fleet_health"]["quota"]["status"], "unavailable");
    assert!(!fixture.0.join("quota-called").exists());
    let operator = packet(&fixture.run(&["--local-only", "--operator-evidence", "--json"]));
    assert!(fixture.0.join("quota-called").is_file());
    let recommendations = operator["prioritized_recommendations"].as_array().unwrap();
    for title in [
        "Restore provider authentication",
        "Review provider capacity",
    ] {
        assert!(
            recommendations.iter().any(|row| row["title"] == title),
            "{operator}"
        );
    }
    assert!(String::from_utf8_lossy(&fixture.run(&["--local-only"]).stdout).contains("measured"));
    fixture.executable(
        "sh",
        "#!/bin/sh\nprintf 'hostname\tfixture\nos\tLinux\narch\tx86_64\n'\n",
    );
    let output = fixture.run(&["--local-only"]);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.lines()
            .any(|line| line.contains("reachable") && line.contains("missing"))
    );
}

#[test]
fn no_manifest_uses_local_defaults_and_reports_missing_evidence() {
    let fixture = Fixture::new();
    fixture.executable("quota-adapter", "#!/bin/sh\nexit 2\n");
    fixture.executable("ssh", "#!/bin/sh\nprintf ran > unexpected-ssh\n");
    let before = snapshot(&fixture.0);
    let data = packet(&fixture.command().arg("--json").output().unwrap());
    assert_eq!(snapshot(&fixture.0), before);
    assert_eq!(data["fleet_health"]["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(data["fleet_health"]["quota"]["status"], "unavailable");
    assert_eq!(data["drift"]["tools"]["status"], "skipped");
    assert!(data["method_and_skills"]["knowledge_base"].is_null());
    assert_eq!(data["prioritized_recommendations"], json!([]));
}

#[test]
fn advisor_skill_has_public_frontmatter() {
    let body = include_str!("../skills/keel-advisor/SKILL.md");
    let mut sections = body.splitn(3, "---\n");
    assert_eq!(sections.next(), Some(""));
    let meta: serde_yaml_ng::Value = serde_yaml_ng::from_str(sections.next().unwrap()).unwrap();
    assert_eq!(meta["name"].as_str(), Some("keel-advisor"));
    assert!(
        meta["description"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    );
    let instructions = sections.next().unwrap();
    for term in [
        "keel_advise",
        "keel replay hooks",
        "keel kb propose",
        "proposal-first",
    ] {
        assert!(instructions.contains(term));
    }
}
