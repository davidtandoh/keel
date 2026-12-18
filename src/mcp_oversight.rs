//! Standalone read-only oversight projections, wired by the integration layer.
use anyhow::{Result, bail, ensure};
use keel::{local_file::reject_secrets, schema::Fleet, workers::Roster};
use serde_json::{Value, json};
use std::path::Path;

type Projects<'a> = Box<dyn Fn(Option<&Path>) -> Result<Value> + 'a>;
type FleetRead<'a> = Box<dyn Fn(Option<&Fleet>) -> Result<Value> + 'a>;
type Workers<'a> = Box<dyn Fn(Option<&Fleet>, Option<&str>) -> Result<Roster> + 'a>;
type TracesList<'a> = Box<dyn Fn(Option<&Fleet>, usize, Option<&str>) -> Result<Value> + 'a>;
type TracesShow<'a> = Box<dyn Fn(Option<&Fleet>, &str) -> Result<Value> + 'a>;
pub struct ReadContext<'a> {
    pub workspace_root: Option<&'a Path>,
    pub projects: Projects<'a>,
    pub skills: FleetRead<'a>,
    pub workers: Workers<'a>,
    pub traces_list: TracesList<'a>,
    pub traces_show: TracesShow<'a>,
    pub health_summary: FleetRead<'a>,
}
const NAMES: [&str; 6] = [
    "keel_projects",
    "keel_skills",
    "keel_workers",
    "keel_traces_list",
    "keel_traces_show",
    "keel_health_summary",
];
fn secret(text: &str) -> bool {
    let folded = text.to_ascii_lowercase();
    reject_secrets(text).is_err()
        || [
            "sk-",
            concat!("gh", "p_"),
            "gho_",
            "ghu_",
            "ghs_",
            "ghr_",
            "github_pat_",
            "eyj",
            "tskey-",
            "xoxb-",
            "akia",
            "aiza",
            "bearer",
            "password",
            "token=",
            "api-key",
            "-----begin",
        ]
        .iter()
        .any(|marker| folded.contains(marker))
}
fn valid_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 96
        && !text.contains("..")
        && !secret(text)
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
pub fn redact_value(value: &mut Value) {
    scrub(value, 0, &mut 16_384);
}
fn scrub(value: &mut Value, depth: usize, budget: &mut usize) {
    if depth >= 8 || *budget == 0 {
        *value = Value::Null;
        return;
    }
    *budget -= 1;
    match value {
        Value::String(text) => {
            if secret(text) {
                *text = "[REDACTED]".into();
            } else {
                *text = text.chars().filter(|c| !c.is_control()).take(512).collect();
            }
        }
        Value::Array(rows) => {
            rows.truncate(200);
            for row in rows {
                scrub(row, depth + 1, budget);
            }
        }
        Value::Object(map) => {
            let old = std::mem::take(map);
            for (key, mut item) in old.into_iter().take(64) {
                let folded = key.to_ascii_lowercase();
                if secret(&key)
                    || key.len() > 96
                    || [
                        "transcript",
                        "messages",
                        "prompt",
                        "content",
                        "current_action",
                        "last_tool",
                        "raw",
                        "token",
                        "credential",
                    ]
                    .iter()
                    .any(|word| folded.contains(word))
                {
                    continue;
                }
                scrub(&mut item, depth + 1, budget);
                map.insert(key, item);
            }
        }
        _ => {}
    }
}
pub fn handles(name: &str) -> bool {
    NAMES.contains(&name)
}
pub fn tool_definitions() -> Vec<Value> {
    NAMES.iter().map(|name| {
        let properties = match *name {
            "keel_workers" => json!({"host":{"type":"string"},"state":{"type":"string","enum":["working","idle"]},"lifecycle":{"type":"string","enum":["starting","working","waiting","needs_captain","recovering","stopping","stopped","unknown"]},"project":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":100,"default":50}}),
            "keel_projects" => json!({"limit":{"type":"integer","minimum":1,"maximum":100,"default":50}}),
            "keel_skills" => json!({"limit":{"type":"integer","minimum":1,"maximum":200,"default":100}}),
            "keel_traces_list" => json!({"host":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":50,"default":20}}),
            "keel_traces_show" => json!({"id":{"type":"string"}}),
            _ => json!({}),
        };
        let mut schema = json!({"type":"object","properties":properties,"additionalProperties":false});
        if *name == "keel_traces_show" { schema["required"] = json!(["id"]); }
        json!({"name":name,"description":"Bounded, redacted fleet oversight","inputSchema":schema,"annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}})
    }).collect()
}
pub fn project_workers_enriched(roster: &Roster) -> Value {
    let workers: Vec<_> = roster.workers.iter().take(100).map(|worker| {
        json!({"harness":worker.harness,"state":worker.state,"cpu_percent":worker.cpu_percent,"rss_mb":worker.rss_mb,"lifecycle":worker.lifecycle,"host":if keel::schema::valid_id(&worker.host) && !secret(&worker.host) {Some(worker.host.as_str())} else {None},"project":worker.project.as_deref().filter(|id| valid_id(id))})
    }).collect();
    let mut value = json!({"total_workers":roster.total_workers,"working":roster.working,"idle":roster.idle,"hosts_probed":roster.hosts_probed,"hosts_unavailable_count":roster.hosts_unavailable.len(),"lifecycle_counts":roster.lifecycle_counts,"workers":workers});
    redact_value(&mut value);
    value
}
fn id<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    let text = value
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("invalid identifier"))?;
    ensure!(valid_id(text), "invalid identifier");
    Ok(Some(text))
}
fn limit(args: &Value, default: usize, max: usize) -> Result<usize> {
    match args.get("limit") {
        None => Ok(default),
        Some(value) => Ok(value
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("invalid limit"))?
            .clamp(1, max as u64) as usize),
    }
}
fn truncate(value: &mut Value, count: usize) {
    match value {
        Value::Array(rows) => rows.truncate(count),
        Value::Object(map) => {
            for value in map.values_mut() {
                if let Value::Array(rows) = value {
                    rows.truncate(count);
                }
            }
        }
        _ => {}
    }
}
pub fn dispatch(
    ctx: &ReadContext<'_>,
    fleet: Option<&Fleet>,
    name: &str,
    args: &Value,
) -> Result<Value> {
    ensure!(handles(name), "unknown oversight tool");
    let descriptor = tool_definitions()
        .into_iter()
        .find(|item| item["name"] == name)
        .ok_or_else(|| anyhow::anyhow!("unknown tool"))?;
    let object = args
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("arguments must be an object"))?;
    for key in object.keys() {
        ensure!(
            descriptor["inputSchema"]["properties"].get(key).is_some(),
            "unknown argument"
        );
    }
    let mut value = match name {
        "keel_projects" => {
            let count = limit(args, 50, 100)?;
            let mut value = (ctx.projects)(ctx.workspace_root)?;
            truncate(&mut value, count);
            value
        }
        "keel_skills" => {
            let count = limit(args, 100, 200)?;
            let mut value = (ctx.skills)(fleet)?;
            truncate(&mut value, count);
            value
        }
        "keel_traces_list" => {
            let count = limit(args, 20, 50)?;
            let mut value = (ctx.traces_list)(fleet, count, id(args, "host")?)?;
            truncate(&mut value, count);
            value
        }
        "keel_traces_show" => (ctx.traces_show)(
            fleet,
            id(args, "id")?.ok_or_else(|| anyhow::anyhow!("id required"))?,
        )?,
        "keel_health_summary" => (ctx.health_summary)(fleet)?,
        "keel_workers" => {
            let count = limit(args, 50, 100)?;
            let host = id(args, "host")?;
            let state = id(args, "state")?;
            let lifecycle = id(args, "lifecycle")?;
            let project = id(args, "project")?;
            ensure!(
                state.is_none_or(|s| matches!(s, "working" | "idle")),
                "invalid state"
            );
            ensure!(
                lifecycle.is_none_or(|s| s == "unknown"
                    || keel::workers::LifecycleState::parse_fail_closed(Some(s))
                        .is_dispatch_safe_known()),
                "invalid lifecycle"
            );
            let mut roster = (ctx.workers)(fleet, host)?;
            roster.workers.retain(|w| {
                host.is_none_or(|h| h == w.host)
                    && state.is_none_or(|s| s == w.state.as_str())
                    && lifecycle.is_none_or(|s| s == w.lifecycle.as_str())
                    && project.is_none_or(|p| Some(p) == w.project.as_deref())
            });
            roster.workers.truncate(count);
            project_workers_enriched(&roster)
        }
        _ => bail!("unknown oversight tool"),
    };
    redact_value(&mut value);
    ensure!(
        serde_json::to_vec(&value)?.len() <= 128 * 1024,
        "oversight output oversized"
    );
    Ok(value)
}
