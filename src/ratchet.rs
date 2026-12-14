//! Offline frozen-finding metrics and guard-first proposals.
use crate::{component, local_file, managed_fs, projects, sessions, traces};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

const FINDINGS_BYTES: usize = 2 * 1024 * 1024;
const TRACE_SOURCE: &str = "mlflow_trace";
const CODE_GUARD: &str = "code_guard";

fn findings_path(home: &Path, dir: &str) -> Result<PathBuf> {
    managed_fs::absolute(&home.join(dir).join("frozen-findings.jsonl"))
}

fn read_ledger(path: &Path) -> Result<(Vec<u8>, Vec<Value>)> {
    if managed_fs::regular_file(path)?.is_none() {
        return Ok((Vec::new(), Vec::new()));
    }
    let bytes = managed_fs::read_prefix(path, FINDINGS_BYTES + 1)?;
    ensure!(
        bytes.len() <= FINDINGS_BYTES,
        "frozen findings exceed limit"
    );
    let text = std::str::from_utf8(&bytes)?;
    ensure!(
        text.is_empty() || text.ends_with('\n'),
        "incomplete frozen finding"
    );
    let cases = text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    Ok((bytes, cases))
}

fn append_records(path: &Path, mut bytes: Vec<u8>, records: &[Value]) -> Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    for record in records {
        serde_json::to_writer(&mut bytes, record)?;
        bytes.push(b'\n');
        ensure!(
            bytes.len() <= FINDINGS_BYTES,
            "frozen findings exceed limit"
        );
    }
    managed_fs::atomic_write(path, &bytes, None)
}

fn findings() -> Result<Vec<Value>> {
    let home = sessions::home()?;
    let (_, mut cases) = read_ledger(&findings_path(&home, ".keel/evals")?)?;
    cases.extend(read_ledger(&findings_path(&home, ".keel")?)?.1);
    Ok(cases)
}

fn trace_label(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|text| traces::valid_id(text) && local_file::display_metadata(text, 128).is_some())
}

fn trace_finding(row: &Value) -> Result<Option<Value>> {
    let reason = if row["arize_loop_warning"] == true {
        "trace_loop"
    } else if row["retry_count"].as_u64().is_some_and(|count| count >= 2) {
        "trace_retried"
    } else if row["state"] != "OK" {
        "trace_failed"
    } else {
        return Ok(None);
    };
    let trace_id = row["trace_id"].as_str().context("missing trace ID")?;
    let digest = component::digest(trace_id.as_bytes(), 128)?;
    Ok(Some(json!({
        "id": digest,
        "source": TRACE_SOURCE,
        "project": trace_label(&row["project"]),
        "harness": trace_label(&row["harness"]),
        "reason": reason,
        "suggested_remediation_tier": CODE_GUARD,
    })))
}

pub fn ingest_traces(rows: &[Value], apply: bool) -> Result<Value> {
    let mut records = rows
        .iter()
        .filter_map(|row| trace_finding(row).transpose())
        .collect::<Result<Vec<_>>>()?;
    let home = sessions::home()?;
    let path = findings_path(&home, ".keel")?;
    let _lock = if apply && !records.is_empty() {
        Some(managed_fs::lock_directory(
            path.parent().context("missing findings directory")?,
            true,
        )?)
    } else {
        None
    };
    let (bytes, cases) = read_ledger(&path)?;
    let mut seen: BTreeSet<_> = cases
        .iter()
        .filter(|case| case["source"] == TRACE_SOURCE)
        .filter_map(|case| case["id"].as_str().map(str::to_owned))
        .collect();
    records.retain(|record| {
        record["id"]
            .as_str()
            .is_some_and(|id| seen.insert(id.to_owned()))
    });
    if !apply {
        return Ok(json!({"dry_run":true,"appended":0,"findings":records}));
    }
    let (_, loop_cases) = read_ledger(&findings_path(&home, ".keel/evals")?)?;
    let summary = summarize(loop_cases.iter().chain(&cases).chain(&records))?;
    append_records(&path, bytes, &records)?;
    Ok(json!({"dry_run":false,"appended":records.len(),"findings":records,"ratchet":summary}))
}

fn kind(value: &Value) -> &'static str {
    match value["guard_kind"]
        .as_str()
        .or_else(|| value["category"].as_str())
        .or_else(|| value["suggested_remediation_tier"].as_str())
    {
        Some("lint_rule") => "lint_rule",
        Some("conformance_test") => "conformance_test",
        Some("prose") => "prose",
        _ => CODE_GUARD,
    }
}
fn rank(kind: &str) -> u8 {
    match kind {
        CODE_GUARD => 0,
        "lint_rule" => 1,
        "conformance_test" => 2,
        _ => 3,
    }
}
fn prose_allowed(root: &Path) -> bool {
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let path = root.join(name);
        let meta = match managed_fs::regular_file(&path) {
            Ok(Some(meta)) => meta,
            Ok(None) => continue,
            Err(_) => return false,
        };
        if meta.len() > 12_288 {
            return false;
        }
        let Ok(bytes) = managed_fs::read_prefix(&path, 12_289) else {
            return false;
        };
        if bytes.iter().filter(|byte| **byte == b'\n').count()
            + usize::from(!bytes.ends_with(b"\n"))
            > 100
        {
            return false;
        }
    }
    true
}
pub fn eval() -> Result<Value> {
    let cases = findings()?;
    let mut by_category = BTreeMap::<String, usize>::new();
    let verified = cases
        .iter()
        .filter(|case| case["verified"] == true || case["status"] == "verified")
        .count();
    for case in &cases {
        *by_category.entry(kind(case).to_owned()).or_default() += 1;
    }
    let total = cases.len();
    Ok(
        json!({"total_cases":total,"verified_fixes":verified,"open_findings":total-verified,
        "by_category":by_category,"pass_rate_pct":if total == 0 { 0.0 } else { verified as f64 * 100.0 / total as f64 }}),
    )
}
pub fn ratchet() -> Result<Value> {
    summarize(&findings()?)
}

fn summarize<'a>(cases: impl IntoIterator<Item = &'a Value>) -> Result<Value> {
    let workspace = managed_fs::absolute(&sessions::home()?.join("workspace"))?;
    let projects = if managed_fs::directory(&workspace)?.is_some() {
        projects::discover(Some(&workspace))?
    } else {
        json!({"total_projects":0,"projects":[]})
    };
    let sessions = sessions::summary()?;
    let mut proposals = Vec::new();
    for (index, finding) in cases.into_iter().enumerate() {
        let guard = kind(finding);
        let repo = finding["repo"]
            .as_str()
            .or_else(|| finding["project"].as_str())
            .unwrap_or("");
        let project = projects["projects"].as_array().and_then(|rows| {
            rows.iter()
                .find(|row| row["name"] == repo || row["path"] == repo)
        });
        if guard == "prose" {
            let root = project.and_then(|row| row["path"].as_str()).or_else(|| {
                if repo.starts_with('/') {
                    Some(repo)
                } else {
                    None
                }
            });
            if root.is_none_or(|root| !prose_allowed(Path::new(root))) {
                continue;
            }
        }
        let summary = finding["summary"]
            .as_str()
            .or_else(|| finding["reason"].as_str())
            .and_then(|text| local_file::display_metadata(text, 512))
            .unwrap_or_else(|| "Review frozen finding".into());
        proposals.push(json!({"rank":rank(guard),"kind":guard,"project":repo,
            "summary":summary,"finding_index":index}));
    }
    proposals.sort_by(|left, right| {
        left["rank"]
            .as_u64()
            .cmp(&right["rank"].as_u64())
            .then(left["project"].as_str().cmp(&right["project"].as_str()))
            .then(
                left["finding_index"]
                    .as_u64()
                    .cmp(&right["finding_index"].as_u64()),
            )
    });
    let recent_friction = sessions["recent"].as_array().map_or(0, |rows| {
        rows.iter()
            .filter(|row| {
                let preview = row["preview"].as_str().unwrap_or("").to_ascii_lowercase();
                ["retry", "failed", "blocked"]
                    .iter()
                    .any(|marker| preview.contains(marker))
            })
            .count()
    });
    Ok(
        json!({"proposals":proposals,"projects_seen":projects["total_projects"],
        "recent_session_count":sessions["total_sessions"],"recent_session_friction":recent_friction}),
    )
}
