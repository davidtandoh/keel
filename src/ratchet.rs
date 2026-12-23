//! Offline frozen-finding metrics and guard-first proposals.
use crate::schema::TracingBackend;
use crate::{local_file, managed_fs, projects, sessions, traces, workspace_roots};
use anyhow::{Context, Result, ensure};
use keel::setup_hub::method_pack::{L0_BUDGET_BYTES, L0_BUDGET_LINES};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

const FINDINGS_BYTES: usize = 2 * 1024 * 1024;
const MAX_LOOP_TOOLS: usize = 8;
const CODE_GUARD: &str = "code_guard";
const SKILL_EDIT: &str = "skill_edit";

fn findings_path(home: &Path, dir: &str) -> Result<PathBuf> {
    let state = keel::state_dir::for_home(home)?;
    managed_fs::absolute(&state.join(dir).join("frozen-findings.jsonl"))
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
    let (_, mut cases) = read_ledger(&findings_path(&home, "evals")?)?;
    cases.extend(read_ledger(&findings_path(&home, "")?)?.1);
    Ok(cases)
}

fn safe_label(text: &str) -> Option<&str> {
    traces::safe_id(text).then_some(text)
}

fn trace_label(value: &Value) -> Option<&str> {
    value.as_str().and_then(safe_label)
}

fn evidence_reason(row: &Value) -> Option<&'static str> {
    if row["arize_loop_warning"] == true || row["loop_fingerprint"]["detected"] == true {
        Some("trace_loop")
    } else if row["retry_count"].as_u64().is_some_and(|count| count >= 2) {
        Some("trace_retried")
    } else if row["state"] == "ERROR" {
        Some("trace_failed")
    } else {
        None
    }
}

fn loop_tools(case: &Value) -> impl Iterator<Item = &str> {
    case["top_loop_tools"]
        .as_array()
        .or_else(|| case["loop_tools"].as_array())
        .or_else(|| case["loop_fingerprint"]["cycle_tools"].as_array())
        .into_iter()
        .flatten()
        .chain(case.get("loop_tool"))
        .take(MAX_LOOP_TOOLS)
        .filter_map(|value| value.as_str().and_then(traces::tool_label))
}

// Both automated findings and operator pins cross the durable boundary as
// a digest and a small set of normalized labels. Never serialize the story.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TracePin {
    id: String,
    source_backend: TracingBackend,
    reason: String,
    harness: Option<String>,
    project: Option<String>,
    skill: Option<String>,
    loop_tools: Vec<String>,
}

impl TracePin {
    fn from_trace(row: &Value, source_backend: TracingBackend, reason: &str) -> Result<Self> {
        let trace_id = trace_label(&row["trace_id"]).context("missing or unsafe trace ID")?;
        Ok(Self {
            id: keel::dispatch::sha256(trace_id.as_bytes()),
            source_backend,
            reason: reason.into(),
            harness: trace_label(&row["harness"]).map(str::to_owned),
            project: trace_label(&row["project"]).map(str::to_owned),
            skill: trace_label(&row["skill"]).map(str::to_owned),
            loop_tools: loop_tools(row).map(str::to_owned).collect(),
        })
    }

    fn finding(&self) -> Result<Value> {
        ensure!(
            self.id.len() == 64 && self.id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid trace digest"
        );
        let reason = reason(&self.reason).context("invalid pin reason")?;
        let skill = self.skill.as_deref().and_then(safe_label);
        let tier = if skill.is_some() && matches!(reason, "trace_loop" | "trace_retried") {
            SKILL_EDIT
        } else {
            CODE_GUARD
        };
        let tools: Vec<_> = self
            .loop_tools
            .iter()
            .take(MAX_LOOP_TOOLS)
            .filter_map(|s| traces::tool_label(s))
            .collect();
        Ok(json!({
            "id":self.id, "source_backend":self.source_backend,
            "source":format!("{}_trace",self.source_backend.as_str()),
            "reason":reason, "skill":skill, "loop_tools":tools,
            "project":self.project.as_deref().and_then(safe_label),
            "harness":self.harness.as_deref().and_then(safe_label),
            "suggested_remediation_tier":tier,
        }))
    }
}

pub fn ingest_traces(
    rows: &[Value],
    source: TracingBackend,
    apply: bool,
    reviewed: Option<&str>,
) -> Result<Value> {
    let mut records = rows
        .iter()
        .filter_map(|row| {
            evidence_reason(row).map(|reason| TracePin::from_trace(row, source, reason)?.finding())
        })
        .collect::<Result<Vec<_>>>()?;
    let home = sessions::home()?;
    let path = findings_path(&home, "")?;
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
        .filter_map(|case| case["id"].as_str().map(str::to_owned))
        .collect();
    records.retain(|record| {
        record["id"]
            .as_str()
            .is_some_and(|id| seen.insert(id.to_owned()))
    });
    // Confirm the exact sanitized, deduplicated batch under the write lock.
    // Do not re-read the trace store between this comparison and the append.
    let digest = keel::dispatch::sha256(&serde_json::to_vec(&records)?);
    if let Some(expected) = reviewed {
        ensure!(
            expected == digest,
            "trace findings changed since preview, replan"
        );
    }
    if !apply {
        return Ok(json!({"dry_run":true,"appended":0,"findings":records,"batch_sha256":digest}));
    }
    let (_, loop_cases) = read_ledger(&findings_path(&home, "evals")?)?;
    let summary = summarize(loop_cases.iter().chain(&cases).chain(&records))?;
    append_records(&path, bytes, &records)?;
    Ok(
        json!({"dry_run":false,"appended":records.len(),"findings":records,"batch_sha256":digest,"ratchet":summary}),
    )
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
        Some(SKILL_EDIT) => SKILL_EDIT,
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
        if meta.len() > L0_BUDGET_BYTES as u64 {
            return false;
        }
        let Ok(bytes) = managed_fs::read_prefix(&path, L0_BUDGET_BYTES + 1) else {
            return false;
        };
        if bytes.iter().filter(|byte| **byte == b'\n').count()
            + usize::from(!bytes.ends_with(b"\n"))
            > L0_BUDGET_LINES
        {
            return false;
        }
    }
    true
}
pub fn eval() -> Result<Value> {
    Ok(eval_summary(&findings()?))
}

fn eval_summary(cases: &[Value]) -> Value {
    let mut by_category = BTreeMap::<String, usize>::new();
    let verified = cases
        .iter()
        .filter(|case| case["verified"] == true || case["status"] == "verified")
        .count();
    for case in cases {
        *by_category.entry(kind(case).to_owned()).or_default() += 1;
    }
    let total = cases.len();
    json!({
        "total_cases": total,
        "verified_fixes": verified,
        "open_findings": total - verified,
        "by_category": by_category,
        "pass_rate_pct": if total == 0 { 0.0 } else { verified as f64 * 100.0 / total as f64 },
    })
}

pub fn ratchet() -> Result<Value> {
    summarize(&findings()?)
}

fn summarize<'a>(cases: impl IntoIterator<Item = &'a Value>) -> Result<Value> {
    let roots = workspace_roots::resolve(&sessions::home()?)?;
    let projects = if workspace_roots::any_exists(&roots)? {
        projects::discover_in(&roots)?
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

fn reason(label: &str) -> Option<&str> {
    matches!(
        label,
        "trace_loop" | "trace_retried" | "trace_failed" | "operator_pinned"
    )
    .then_some(label)
}

fn recent_finding(case: &Value) -> Value {
    json!({
        "id": trace_label(&case["id"]),
        "source": trace_label(&case["source"]),
        "source_backend": trace_label(&case["source_backend"]),
        "loop_tools": loop_tools(case).collect::<Vec<_>>(),
        "trace_id": trace_label(&case["trace_id"]),
        "milestone_id": trace_label(&case["milestone_id"]),
        "project": trace_label(&case["project"]).or_else(|| trace_label(&case["repo"])),
        "skill": trace_label(&case["skill"]),
        "harness": trace_label(&case["harness"]),
        "reason": case["reason"].as_str().and_then(reason),
        "suggested_remediation_tier": kind(case),
        "verified": case["verified"] == true || case["status"] == "verified",
    })
}

// Eval export is a projection of the two bounded ledgers. It never enumerates
// harness histories, even if the ledgers are empty.
pub fn eval_dataset(dir: Option<&Path>, expected: Option<&str>) -> Result<Value> {
    let cases = findings()?;
    let mut data = Vec::new();
    for case in &cases {
        let mut row = recent_finding(case);
        if let Some(fields) = row.as_object_mut() {
            fields.remove("trace_id");
        }
        serde_json::to_writer(&mut data, &row)?;
        data.push(b'\n');
        ensure!(
            data.len() <= FINDINGS_BYTES * 2,
            "eval dataset exceeds limit"
        );
    }
    let digest = keel::dispatch::sha256(&data);
    ensure!(
        expected.is_none_or(|old| old == digest),
        "frozen findings changed, replan"
    );
    if let Some(dir) = dir {
        let _lock = managed_fs::lock_directory(dir, true)?;
        let path = dir.join("eval.jsonl");
        ensure!(
            managed_fs::regular_file(&path)?.is_none(),
            "eval dataset already exists"
        );
        managed_fs::atomic_write(&path, &data, None)?;
    }
    Ok(
        json!({"source":"frozen_findings","total_cases":cases.len(),"sha256":digest,"applied":dir.is_some()}),
    )
}

#[cfg(feature = "ui")]
pub use retro::{PinTraceParams, pin_trace, retro_overview};

#[cfg(feature = "ui")]
mod retro {
    use super::*;
    use crate::{method, schema::Fleet};
    use std::time::{SystemTime, UNIX_EPOCH};

    const RECENT: usize = 20;

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct PinTraceParams {
        trace_id: String,
        source_backend: Option<TracingBackend>,
        // Accepted from older Studio clients. Recompute from the actual trace.
        #[serde(rename = "reason")]
        _client_reason: Option<String>,
        harness: Option<String>,
        project: Option<String>,
        skill: Option<String>,
        #[serde(default)]
        loop_tools: Vec<String>,
    }

    pub fn pin_trace(fleet: Option<&Fleet>, params: PinTraceParams) -> Result<TracePin> {
        let backend = traces::backend(fleet);
        ensure!(
            params.source_backend.is_none_or(|s| s == backend),
            "trace backend changed, replan"
        );
        ensure!(
            params.loop_tools.len() <= MAX_LOOP_TOOLS,
            "too many loop tools"
        );
        let mut story = traces::get_trace_story(fleet, &params.trace_id)?;
        // Older clients send trace_failed even for voluntary pins. The current
        // trace is authoritative for reason and any explicit skill membership.
        let reason = evidence_reason(&story).unwrap_or_else(|| {
            if story["retry_count"].as_u64().is_some_and(|count| count > 0) {
                "trace_retried"
            } else {
                "operator_pinned"
            }
        });
        if story["trace_id"].is_null() {
            story["trace_id"] = json!(params.trace_id);
        }
        if story["harness"].is_null() {
            story["harness"] = json!(params.harness);
        }
        if story["project"].is_null() {
            story["project"] = json!(params.project);
        }
        if story["skill"].is_null()
            && let Some(name) = params.skill.as_deref().and_then(safe_label)
            && method::discover_method(fleet)
                .skills
                .iter()
                .any(|s| s.name == name)
        {
            story["skill"] = json!(name);
        }
        if reason == "trace_loop" && loop_tools(&story).next().is_none() {
            story["loop_tools"] = json!(params.loop_tools);
        }
        TracePin::from_trace(&story, backend, reason)
    }

    impl TracePin {
        pub fn record(&self, apply: bool) -> Result<Value> {
            let finding = self.finding()?;
            let path = findings_path(&sessions::home()?, "")?;
            let _lock = if apply {
                Some(managed_fs::lock_directory(
                    path.parent().context("missing findings directory")?,
                    true,
                )?)
            } else {
                None
            };
            let (bytes, cases) = read_ledger(&path)?;
            let duplicate = cases.iter().any(|case| case["id"] == self.id);
            if apply && !duplicate {
                append_records(&path, bytes, std::slice::from_ref(&finding))?;
            }
            Ok(json!({
                "dry_run": !apply,
                "applied": apply,
                "added": apply && !duplicate,
                "duplicate": duplicate,
                "finding": finding,
            }))
        }
    }

    #[derive(Default)]
    struct Evidence<'a> {
        ids: Vec<&'a str>,
        tools: BTreeMap<&'a str, usize>,
        skill_edit: bool,
    }

    impl<'a> Evidence<'a> {
        fn observe(&mut self, case: &'a Value) {
            // Earlier imports can carry a public trace ID. Pins only retain its digest.
            let id = trace_label(&case["trace_id"]).or_else(|| {
                trace_label(&case["id"]).filter(|_| {
                    case["source"]
                        .as_str()
                        .is_some_and(|s| s.ends_with("_trace"))
                })
            });
            if self.ids.len() < RECENT
                && let Some(id) = id
                && !self.ids.contains(&id)
            {
                self.ids.push(id);
            }
            self.skill_edit |= kind(case) == SKILL_EDIT;
            for tool in loop_tools(case) {
                *self.tools.entry(tool).or_default() += 1;
            }
        }

        fn top_tools(self) -> Vec<&'a str> {
            let mut tools: Vec<_> = self.tools.into_iter().collect();
            tools.sort_by_key(|&(name, count)| (std::cmp::Reverse(count), name));
            tools.into_iter().take(5).map(|(name, _)| name).collect()
        }
    }

    fn skill_attributions(fleet: Option<&Fleet>, cases: &[Value]) -> Result<Vec<Value>> {
        let skills = method::discover_method(fleet)
            .skills
            .into_iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()?;
        let mut cohort_calls = 0.0;
        let mut cohort_friction = 0.0;
        for skill in &skills {
            // Friction counts cover all observations, not only the last 30 days.
            cohort_calls += skill["invocations_total"].as_u64().unwrap_or(0) as f64;
            cohort_friction += skill["friction_count"].as_u64().unwrap_or(0) as f64;
        }

        let mut evidence = BTreeMap::<_, Evidence>::new();
        for case in cases.iter().rev() {
            if let Some(name) = trace_label(&case["skill"]) {
                evidence.entry(name).or_default().observe(case);
            }
        }

        let mut reports = Vec::new();
        for skill in &skills {
            let Some(name) = trace_label(&skill["name"]) else {
                continue;
            };
            let observed = evidence.remove(name).unwrap_or_default();
            let calls = skill["invocations_total"].as_u64().unwrap_or(0);
            let friction = skill["friction_count"].as_u64().unwrap_or(0);
            let ratio = if calls > 0 && cohort_friction > 0.0 {
                (friction as f64 / calls as f64) / (cohort_friction / cohort_calls)
            } else {
                0.0
            };
            let (tier, action) = if observed.skill_edit {
                (
                    SKILL_EDIT,
                    "Review the skill instructions against the pinned retries.",
                )
            } else if friction > 0 || !observed.ids.is_empty() || !observed.tools.is_empty() {
                (
                    CODE_GUARD,
                    "Inspect retries and add deterministic preflight before tool invocation.",
                )
            } else {
                (
                    CODE_GUARD,
                    "Collect trace evidence before changing this skill.",
                )
            };
            reports.push(json!({
                "skill": name,
                "health_status": skill["health_status"],
                "status":skill["health_status"],
                "invocations_30d": skill["invocations_30d"],
                "last_used_at": skill["last_invoked_utc"],
                "friction_count": friction,
                "friction_ratio": ratio,
                "attributed_trace_ids": observed.ids,
                "top_loop_tools": observed.top_tools(),
                "remediation_tier": tier,
                "recommended_action": action,
            }));
        }
        Ok(reports)
    }

    pub(super) fn resolvable_trace_ids(cases: &[Value]) -> Vec<String> {
        cases
            .iter()
            .filter_map(|case| trace_label(&case["trace_id"]).map(str::to_owned))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn retro_overview(fleet: Option<&Fleet>) -> Result<Value> {
        // Use one ledger snapshot for all four views, including during concurrent pins.
        let cases = findings()?;
        let eval = eval_summary(&cases);
        let attributions = skill_attributions(fleet, &cases)?;
        let recent: Vec<_> = cases
            .iter()
            .rev()
            .take(RECENT)
            .map(recent_finding)
            .collect();
        let mut ratchet = summarize(&cases)?;
        let total = cases.len();
        let guards = cases.iter().filter(|case| rank(kind(case)) < 3).count();
        let edits = total - guards;
        let percent = |count: usize| count as f64 * 100.0 / total.max(1) as f64;
        ratchet["total_findings"] = json!(total);
        ratchet["code_guard_count"] = json!(guards);
        ratchet["code_guard_pct"] = json!(percent(guards));
        ratchet["skill_edit_count"] = json!(edits);
        ratchet["skill_edit_pct"] = json!(percent(edits));
        ratchet["tiers"] = json!({"code_guard":guards,"skill_edit":edits});
        // The CLI permits local paths and free-form summaries. Keep them out of Studio.
        for proposal in ratchet["proposals"].as_array_mut().into_iter().flatten() {
            proposal["project"] = json!(trace_label(&proposal["project"]));
            proposal["summary"] = json!(
                proposal["summary"]
                    .as_str()
                    .and_then(reason)
                    .unwrap_or("Review frozen finding")
            );
        }
        let generated_utc = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .and_then(|secs| crate::utc::format_timestamp((secs, 0)));
        let resolvable = resolvable_trace_ids(&cases);
        Ok(json!({
            "status": "ok",
            "generated_utc": generated_utc,
            "resolvable_trace_ids": resolvable,
            "ratchet": ratchet,
            "eval": eval,
            "findings_recent": recent,
            "skill_attributions": attributions,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn prose_allowed_enforces_canonical_l0_budget() {
        let dir = std::env::temp_dir().join(format!(
            "keel-ratchet-l0-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();

        fs::write(dir.join("AGENTS.md"), "x\n".repeat(L0_BUDGET_LINES)).unwrap();
        assert!(prose_allowed(&dir));

        fs::write(dir.join("AGENTS.md"), "x\n".repeat(L0_BUDGET_LINES + 1)).unwrap();
        assert!(!prose_allowed(&dir));

        fs::write(dir.join("AGENTS.md"), "x".repeat(L0_BUDGET_BYTES)).unwrap();
        assert!(prose_allowed(&dir));

        fs::write(dir.join("AGENTS.md"), "x".repeat(L0_BUDGET_BYTES + 1)).unwrap();
        assert!(!prose_allowed(&dir));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "ui")]
    #[test]
    fn resolvable_trace_ids_deduplicates_and_excludes_digest_only_pins() {
        let digest = "a".repeat(64);
        let cases = vec![
            json!({"id": digest, "source": "local_trace"}),
            json!({"id": "f-1", "trace_id": "tr-beta"}),
            json!({"id": "f-2", "trace_id": "tr-alpha"}),
            json!({"id": "f-3", "trace_id": "tr-alpha"}),
            json!({"id": "f-4", "trace_id": "../unsafe"}),
        ];
        assert_eq!(
            retro::resolvable_trace_ids(&cases),
            vec!["tr-alpha".to_owned(), "tr-beta".to_owned()]
        );
    }
}
