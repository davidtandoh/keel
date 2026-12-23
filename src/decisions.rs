//! A deterministic read contract for operator attention across Keel sources.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    ProbeResult, accounts, coordinators, jobs, loop_engine, managed_fs, probe,
    schema::{self, Connection, Fleet},
    sessions,
};

#[derive(Clone, Serialize)]
pub struct Item {
    pub id: String,
    pub source: &'static str,
    pub severity: &'static str,
    pub category: &'static str,
    pub host: String,
    pub title: String,
    pub why: String,
    pub command_hint: Option<String>,
    pub action_id: Option<String>,
    pub action_params: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pressure_cause: Option<&'static str>,
    /// Additive structured fields (Spec 01). Absent fields keep today's card.
    #[serde(flatten)]
    pub structured: Structured,
}

/// How soon a person must answer. `p0` means the work is stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    P0,
    P1,
    P2,
    P3,
}

impl Priority {
    /// The rank an item without `priority` sorts at.
    fn for_severity(severity: &str) -> Self {
        match severity {
            "urgent" => Self::P0,
            "warning" => Self::P1,
            _ => Self::P3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Recommendation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OptionKind {
    /// Runs through the guarded Plan -> Confirm path.
    Action,
    /// Sends `reply_text` to the worker through the nudge sender. Keel
    /// declares no reply options yet; the contract and its checks exist.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "contract variant without a producer yet")
    )]
    Reply,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DecisionOption {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub kind: OptionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_params: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_text: Option<String>,
}

impl DecisionOption {
    fn action(id: &str, label: &str, detail: &str, action_id: &str, params: Value) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            detail: Some(detail.into()),
            kind: OptionKind::Action,
            action_id: Some(action_id.into()),
            action_params: Some(params),
            reply_text: None,
        }
    }

    fn valid(&self) -> bool {
        let filled = |text: &Option<String>| text.as_deref().is_some_and(|t| !t.trim().is_empty());
        !self.id.is_empty()
            && !self.label.trim().is_empty()
            && match self.kind {
                OptionKind::Action => filled(&self.action_id),
                OptionKind::Reply => {
                    filled(&self.reply_text)
                        && self
                            .reply_text
                            .as_deref()
                            .is_some_and(|t| t.trim().len() <= MAX_ANSWER_BYTES)
                }
            }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WorkerRef {
    pub host: String,
    pub worker_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Evidence {
    pub derived_from: Vec<&'static str>,
    /// False when Keel could only derive part of the question.
    pub complete: bool,
}

/// Optional structured decision fields. Every field is omitted when unset.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Structured {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<Recommendation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<DecisionOption>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub allow_free_text: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_ref: Option<WorkerRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked_utc: Option<String>,
}

/// Options map to keys A-F in Studio.
pub const MAX_OPTIONS: usize = 6;
/// A free-text or reply answer, after trimming.
pub const MAX_ANSWER_BYTES: usize = 2000;
const MAX_CONTEXT_CHARS: usize = 600;

impl Structured {
    /// Enforce the contract: valid unique options, at most one recommended
    /// option, a parseable UTC timestamp, and no options at all when the
    /// evidence is partial (fail closed).
    pub fn normalized(mut self) -> Self {
        let mut seen = std::collections::BTreeSet::new();
        self.options
            .retain(|option| option.valid() && seen.insert(option.id.clone()));
        self.options.truncate(MAX_OPTIONS);
        if self.evidence.as_ref().is_some_and(|e| !e.complete) {
            self.options.clear();
        }
        self.recommendation =
            self.recommendation
                .take()
                .filter(|rec| match rec.option_id.as_deref() {
                    Some(id) => self.options.iter().any(|option| option.id == id),
                    None => self.options.is_empty() && !rec.text.trim().is_empty(),
                });
        self.context = self
            .context
            .take()
            .map(|text| {
                jobs::redact(text.trim())
                    .chars()
                    .take(MAX_CONTEXT_CHARS)
                    .collect::<String>()
            })
            .filter(|text| !text.is_empty());
        self.asked_utc = self
            .asked_utc
            .take()
            .and_then(|text| crate::utc::timestamp(&text))
            .and_then(crate::utc::format_timestamp);
        self
    }
}

#[derive(Clone, Serialize)]
pub struct Report {
    pub generated_utc: String,
    pub total: usize,
    pub urgent: usize,
    pub warnings: usize,
    pub items: Vec<Item>,
    #[serde(skip)]
    pub mcp_pending: Option<usize>,
    pub attention_budget: Value,
    pub pressure_coverage: Vec<PressureCoverage>,
    pub account_evidence: &'static str,
    pub coordinator_evidence: &'static str,
}

#[derive(Clone, Serialize)]
pub struct PressureCoverage {
    pub host: String,
    pub status: &'static str,
}

fn hold_path(fleet: Option<&Fleet>, home_override: Option<&Path>) -> Option<(String, PathBuf)> {
    let home = match home_override {
        Some(path) => path.to_path_buf(),
        None => sessions::home().ok()?,
    };
    let (host, path) =
        coordinators::local_checkout(fleet, coordinators::env_checkout().as_deref())?;
    let checkout = if let Some(relative) = path.strip_prefix("~/") {
        home.join(relative)
    } else {
        PathBuf::from(path)
    };
    Some((host, coordinators::holds_file(&checkout)?))
}

fn holds(fleet: Option<&Fleet>, home_override: Option<&Path>) -> Vec<Item> {
    let Some((host, path)) = hold_path(fleet, home_override) else {
        return Vec::new();
    };
    let Ok(Some(meta)) = managed_fs::regular_file(&path) else {
        return Vec::new();
    };
    if meta.len() > 256 * 1024 {
        return Vec::new();
    }
    let Ok(bytes) = managed_fs::read_prefix(&path, 256 * 1024 + 1) else {
        return Vec::new();
    };
    if bytes.len() > 256 * 1024 {
        return Vec::new();
    }
    let body = String::from_utf8_lossy(&bytes);
    body.lines()
        .enumerate()
        .filter_map(|(line, text)| {
            let lower = text.to_ascii_lowercase();
            if !(lower.trim_start().starts_with("- [ ]") || lower.trim_start().starts_with("* [ ]"))
                || !(lower.contains("hold") || lower.contains("decision"))
            {
                return None;
            }
            let redacted = jobs::redact(text);
            let title: String = redacted.chars().take(240).collect();
            Some(Item {
                id: format!("hold:{host}:{line:06}"),
                source: "coordinator_hold",
                severity: "warning",
                category: "product_ambiguity",
                host: host.clone(),
                title,
                why: "Open coordinator hold or decision.".into(),
                command_hint: None,
                action_id: None,
                action_params: json!({}),
                pressure_cause: None,
                structured: Structured::default(),
            })
        })
        .take(20)
        .collect()
}

/// Queue order: priority (or the severity's rank), oldest `asked_utc`
/// first with undated items last, then `id` for stable refreshes.
fn queue_order(left: &Item, right: &Item) -> std::cmp::Ordering {
    let priority = |item: &Item| {
        item.structured
            .priority
            .unwrap_or_else(|| Priority::for_severity(item.severity))
    };
    let asked = |item: &Item| {
        item.structured
            .asked_utc
            .as_deref()
            .and_then(crate::utc::timestamp)
    };
    priority(left)
        .cmp(&priority(right))
        .then_with(|| match (asked(left), asked(right)) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        })
        .then_with(|| left.id.cmp(&right.id))
}

/// Keel owns the proposal decision, so it declares Approve and Dismiss.
fn proposal_structured(proposal_id: &str) -> Structured {
    let decide = |approve| json!({"proposal_id": proposal_id, "approve": approve});
    Structured {
        priority: Some(Priority::P2),
        recommendation: Some(Recommendation {
            option_id: Some("approve".into()),
            text: "Approval is recorded only; the change is applied separately.".into(),
        }),
        options: vec![
            DecisionOption::action(
                "approve",
                "Approve",
                "Record approval. Apply the change separately.",
                "mcp.proposal_decide",
                decide(true),
            ),
            DecisionOption::action(
                "dismiss",
                "Dismiss",
                "Close the proposal without changing anything",
                "mcp.proposal_decide",
                decide(false),
            ),
        ],
        evidence: Some(Evidence {
            derived_from: vec!["pending_proposal"],
            complete: true,
        }),
        ..Structured::default()
    }
    .normalized()
}

/// Worker questions for `needs_captain` workers in a roster snapshot.
///
/// Keel reads only the lifecycle state and the structured `current_action`.
/// It never parses choices out of terminal text, so these items carry no
/// options and mark their evidence as partial. Workers that an existing
/// decision already names are skipped, so one question never counts twice.
pub(crate) fn add_worker_questions(report: &mut Report, roster: &Value) {
    let workers = roster["workers"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for worker in workers {
        if worker["lifecycle"].as_str() != Some("needs_captain") {
            continue;
        }
        let (Some(host), Some(pid)) = (
            worker["host"].as_str().filter(|host| !host.is_empty()),
            worker["pid"]
                .as_u64()
                .and_then(|pid| u32::try_from(pid).ok()),
        ) else {
            continue;
        };
        let worker_id = format!("{host}:{pid}");
        let id = format!("worker:{worker_id}");
        let named = report.items.iter().any(|item| {
            item.id == id
                || item
                    .structured
                    .worker_ref
                    .as_ref()
                    .is_some_and(|known| known.worker_id == worker_id)
                || (item.action_params["pid"].as_u64() == Some(u64::from(pid))
                    && item.action_params["host"].as_str().unwrap_or(&item.host) == host)
        });
        if named {
            continue;
        }
        let activity = worker["current_action"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let mut derived_from = vec!["lifecycle"];
        if activity.is_some() {
            derived_from.push("structured_activity");
        }
        let summary = worker["summary"].as_str().unwrap_or("Worker");
        let about = ["project", "branch"]
            .iter()
            .find_map(|key| worker[*key].as_str().filter(|text| !text.is_empty()))
            .map(jobs::redact);
        report.items.push(Item {
            id,
            source: "keel_worker",
            severity: "urgent",
            category: "product_ambiguity",
            host: host.to_owned(),
            title: jobs::redact(&format!("{summary} on {host} needs you")),
            why: "The worker is waiting for a person. Keel sees no structured question, \
                  so it offers no answer options."
                .into(),
            command_hint: Some("Open the worker and answer in its session.".into()),
            action_id: None,
            action_params: json!({"host": host, "pid": pid}),
            pressure_cause: None,
            structured: Structured {
                priority: Some(Priority::P0),
                context: activity.map(str::to_owned),
                allow_free_text: true,
                worker_ref: Some(WorkerRef {
                    host: host.to_owned(),
                    worker_id,
                }),
                about,
                evidence: Some(Evidence {
                    derived_from,
                    complete: false,
                }),
                ..Structured::default()
            }
            .normalized(),
        });
    }
    rank(report);
}

pub(crate) fn tracing_health_items(
    health: Option<&crate::tracing::TracingHealth>,
    config_path: Option<&Path>,
) -> Vec<Item> {
    let Some(health) = health.filter(|health| !health.healthy) else {
        return Vec::new();
    };
    let config_flag = config_path.and_then(|path| {
        path.to_str()
            .map(|text| format!(" --config {}", crate::process::shell_word(text)))
    });
    let config_suffix = config_flag.as_deref().unwrap_or_default();
    let collector_down =
        health.collector_ready_status != 200 || health.collector_health_status != 200;
    let store_down = health.store_health_status != 200;
    let subject = match (collector_down, store_down) {
        (true, true) => "collector and trace-store down",
        (true, false) => "collector unhealthy",
        (false, true) => "trace-store down",
        (false, false) => "tracing unhealthy",
    };
    vec![Item {
        id: format!("tracing_health:{}", health.primary_host),
        source: "keel_tracing",
        severity: "urgent",
        category: "merge_infra",
        host: health.primary_host.clone(),
        title: jobs::redact(&format!("Host {}: {subject}", health.primary_host)),
        why: jobs::redact(&health.issues.join("; ")),
        command_hint: Some(jobs::redact(&format!(
            "keel tracing status{config_suffix} --json"
        ))),
        action_id: None,
        action_params: json!({}),
        pressure_cause: None,
        structured: Structured::default(),
    }]
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "retained wrapper for existing callers and tests")
)]
pub(crate) fn host_pressure_items(
    hosts: &[(&str, &probe::Metrics, &schema::Resources)],
    config_path: Option<&Path>,
) -> Vec<Item> {
    host_pressure_items_with_reclaim(hosts, config_path, &BTreeMap::new())
}

fn swap_partition_percent(metrics: &probe::Metrics) -> Option<u8> {
    let (used, total) = (metrics.swap_used_bytes?, metrics.swap_total_bytes?);
    if total == 0 || used > total {
        return None;
    }
    let pct = (u128::from(used) * 100 / u128::from(total)).min(100);
    Some(pct as u8)
}

fn swap_decision_severity(
    metrics: &probe::Metrics,
    policy: &schema::Resources,
) -> Option<&'static str> {
    let attribution = metrics.swap_attribution.as_ref();
    let active = attribution.is_some_and(|attr| attr.cause == "active_pressure")
        || metrics.active_memory_pressure == Some(true);
    let tmpfs_bloat = attribution.is_some_and(|attr| attr.cause == "tmpfs_bloat");
    let partition_pct = swap_partition_percent(metrics);
    let swap_bytes = metrics.swap_used_bytes;
    let explicit_ceiling_breach = policy.cold_swap_ceiling_mb.is_some_and(|ceiling_mb| {
        swap_bytes.is_some_and(|bytes| bytes > u64::from(ceiling_mb) * schema::MIB)
    });
    if active || partition_pct.is_some_and(|pct| pct >= 95) || explicit_ceiling_breach {
        return Some("urgent");
    }
    if partition_pct.is_some_and(|pct| pct >= 85) {
        return Some("warning");
    }
    if tmpfs_bloat {
        return Some(
            if swap_bytes.is_some_and(|bytes| bytes > policy.critical_swap_bytes()) {
                "urgent"
            } else {
                "warning"
            },
        );
    }
    if metrics.active_memory_pressure == Some(false) {
        return None;
    }
    if let Some(bytes) = swap_bytes
        && bytes > u64::from(policy.max_swap_mb) * schema::MIB
    {
        return Some(if bytes > policy.critical_swap_bytes() {
            "urgent"
        } else {
            "warning"
        });
    }
    None
}

pub(crate) fn host_pressure_items_with_reclaim(
    hosts: &[(&str, &probe::Metrics, &schema::Resources)],
    config_path: Option<&Path>,
    reclaimable_bytes_by_host: &BTreeMap<String, u64>,
) -> Vec<Item> {
    let config_flag = config_path.and_then(|path| {
        path.to_str()
            .map(|text| format!(" --config {}", crate::process::shell_word(text)))
    });
    let config_suffix = config_flag.as_deref().unwrap_or_default();
    let mut items = Vec::new();
    for &(host_id, metrics, policy) in hosts {
        let Some(severity) = swap_decision_severity(metrics, policy) else {
            continue;
        };
        let swap_bytes = metrics.swap_used_bytes;
        let attribution = metrics.swap_attribution.as_ref();
        let swap_gib = swap_bytes.map_or_else(
            || "unknown".to_owned(),
            |bytes| format!("{:.2} GiB", bytes as f64 / schema::GIB as f64),
        );
        let reclaimable = reclaimable_bytes_by_host.get(host_id).copied().unwrap_or(0);
        let (title, why, command_hint) = match attribution {
            Some(attr) if attr.cause == "tmpfs_bloat" => (
                format!("Host {host_id}: {swap_gib} swap, with high tmpfs use"),
                attr.summary.clone(),
                format!("keel inspect{config_suffix} --json"),
            ),
            Some(attr) if attr.cause == "active_pressure" => (
                format!("Host {host_id}: active memory pressure ({swap_gib} swap)"),
                attr.summary.clone(),
                format!("keel doctor{config_suffix} --json"),
            ),
            Some(attr) => {
                if let Some(holder) = attr.top_processes.first() {
                    (
                        format!(
                            "Host {host_id}: {swap_gib} swap (sampled holder: {})",
                            holder.command
                        ),
                        attr.summary.clone(),
                        format!(
                            "Review sampled holder PID {} ({}); recheck with keel governor status{config_suffix} --json",
                            holder.pid, holder.command
                        ),
                    )
                } else {
                    (
                        format!(
                            "Host {host_id}: {swap_gib} swap exceeds {} MiB",
                            policy.max_swap_mb
                        ),
                        attr.summary.clone(),
                        format!("keel doctor{config_suffix} --json"),
                    )
                }
            }
            None if metrics.active_memory_pressure == Some(true) => (
                format!("Host {host_id}: active memory pressure ({swap_gib} swap)"),
                "OS reported active memory pressure.".to_owned(),
                format!("keel doctor{config_suffix} --json"),
            ),
            None if swap_partition_percent(metrics).is_some_and(|pct| pct >= 85) => {
                let pct = swap_partition_percent(metrics).unwrap_or_default();
                (
                    format!("Host {host_id}: swap partition at {pct}% ({swap_gib})"),
                    format!("Swap partition utilization is {pct}% (warn at 85%, critical at 95%)."),
                    format!("keel doctor{config_suffix} --json"),
                )
            }
            None => (
                format!(
                    "Host {host_id}: {swap_gib} swap exceeds {} MiB",
                    policy.max_swap_mb
                ),
                format!(
                    "Swap usage is {swap_gib} (target <= {} MiB).",
                    policy.max_swap_mb
                ),
                format!("keel doctor{config_suffix} --json"),
            ),
        };
        let (action_id, action_params) = if reclaimable > 0 {
            (
                Some("housekeep.safe_reclaim".to_owned()),
                json!({
                    "host": host_id,
                    "estimated_reclaimable_bytes": reclaimable,
                }),
            )
        } else if attribution.is_some_and(|attr| attr.cause == "tmpfs_bloat") {
            (
                Some("inspect.clean".to_owned()),
                json!({
                    "host": host_id,
                }),
            )
        } else {
            let suggested_ceiling = policy.cold_swap_ceiling_mb.unwrap_or_else(|| {
                policy
                    .max_swap_mb
                    .saturating_mul(3)
                    .max(policy.max_swap_mb.saturating_add(1024))
            });
            let suggested_workers = policy
                .yellow_max_background_workers
                .max(1)
                .min(policy.max_concurrent_workers.max(1));
            (
                Some("host.tune_resources".to_owned()),
                json!({
                    "host": host_id,
                    "cold_swap_ceiling_mb": suggested_ceiling,
                    "yellow_max_background_workers": suggested_workers,
                }),
            )
        };
        items.push(Item {
            id: format!("host_swap:{host_id}"),
            source: "keel_host_pressure",
            severity,
            category: "merge_infra",
            host: host_id.to_owned(),
            title: jobs::redact(&title),
            why: jobs::redact(&why),
            command_hint: Some(jobs::redact(&command_hint).replace('`', "")),
            action_id,
            action_params,
            pressure_cause: attribution.map(|attr| attr.cause),
            structured: Structured::default(),
        });
    }
    items
}

pub fn collect(fleet: Option<&Fleet>) -> Report {
    let include_tools = fleet.is_some_and(crate::component::has_sibling_lock);
    collect_with_reports(fleet, &crate::diagnostic_reports(fleet, include_tools))
}

pub(crate) const MCP_QUEUE_ERROR: &str =
    "MCP proposal queue unavailable. Check for unreadable records or too many pending proposals.";

pub(crate) fn mcp_proposals(state_dir: Option<&Path>) -> Result<Vec<Value>> {
    crate::mcp_write::list_pending_proposals(state_dir.context("missing state directory")?)?
        .into_iter()
        .map(|row| {
            let proposal_id = row["proposal_id"].as_str().context("missing proposal id")?;
            let digest = row["digest"].as_str().unwrap_or(proposal_id);
            let tool = row["tool"].as_str().context("missing proposal tool")?;
            let args = row["arguments"]
                .as_object()
                .context("missing proposal arguments")?;
            let is_method = tool == "keel_propose_method_update";
            let mut out = json!({
                "proposal_id": proposal_id,
                "digest": digest,
                "tool": tool,
                "queue": if is_method { "method_proposals" } else { "decisions" },
                "status": "pending_review",
                "auto_applied": false,
                "action_id": "mcp.proposal_decide",
            });
            for (key, value) in args {
                let sanitized = match value {
                    Value::String(text) => json!(jobs::redact(text)),
                    Value::Array(items) => json!(
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(jobs::redact))
                            .collect::<Vec<_>>()
                    ),
                    other => other.clone(),
                };
                out[key] = sanitized;
            }
            Ok(out)
        })
        .collect()
}

pub(crate) fn collect_with_reports(
    fleet: Option<&Fleet>,
    reports: &[crate::HostReport<probe::System>],
) -> Report {
    collect_with_reports_in(fleet, reports, None)
}

pub(crate) fn collect_with_reports_in(
    fleet: Option<&Fleet>,
    reports: &[crate::HostReport<probe::System>],
    home_override: Option<&Path>,
) -> Report {
    let mut items = Vec::new();
    let state_dir = match home_override {
        Some(home) => managed_fs::absolute(&keel::state_dir::default_in(home)).ok(),
        None => jobs::state_dir().ok(),
    };
    if let Some(state) = state_dir.as_deref()
        && let Ok(entries) = managed_fs::bounded_entries(&state.join("jobs"), 128)
    {
        // jobs::list refreshes dead running jobs on disk. This read API uses
        // the same bounded records without invoking that write path.
        for entry in entries {
            let dir = entry.path();
            let id = entry.file_name().to_string_lossy().into_owned();
            if !jobs::valid_id(&id) {
                continue;
            }
            let Ok(bytes) = managed_fs::read_prefix(&dir.join("job.json"), 16 * 1024 + 1) else {
                continue;
            };
            if bytes.len() > 16 * 1024 {
                continue;
            }
            let Ok(job) = serde_json::from_slice::<jobs::Job>(&bytes) else {
                continue;
            };
            if job.job_id != id || job.log_path != dir.join("output.log") {
                continue;
            }
            let status = job.status.as_str();
            if !matches!(status, "failed" | "running") {
                continue;
            }
            items.push(Item {
                id: format!("job:{id}"),
                source: "keel_job",
                severity: if status == "failed" { "urgent" } else { "info" },
                category: "circuit_breaker",
                host: "local".into(),
                title: format!("Job {status}"),
                why: format!("Job {} is {status}.", jobs::redact(&id)),
                command_hint: Some(format!("keel jobs logs {id}")),
                action_id: None,
                action_params: json!({}),
                pressure_cause: None,
                structured: Structured::default(),
            });
        }
    }
    items.extend(holds(fleet, home_override));
    let proposals = mcp_proposals(state_dir.as_deref());
    let mcp_pending = proposals.as_ref().ok().map(Vec::len);
    if let Ok(proposals) = proposals {
        for proposal in proposals {
            if proposal["queue"].as_str() != Some("decisions") {
                continue;
            }
            let Some(proposal_id) = proposal["proposal_id"].as_str() else {
                continue;
            };
            let category = match proposal["category"].as_str() {
                Some("security") => "credentials",
                Some("benchmark") => "quota_spend",
                Some("fleet_health") => "merge_infra",
                _ => "product_ambiguity",
            };
            items.push(Item {
                id: format!("mcp_proposal:{proposal_id}"),
                source: "keel_mcp_proposal",
                severity: "warning",
                category,
                host: proposal["host"].as_str().unwrap_or("local").to_owned(),
                title: proposal["title"]
                    .as_str()
                    .unwrap_or("MCP proposal awaits review")
                    .to_owned(),
                why: proposal["summary"]
                    .as_str()
                    .unwrap_or("Pending MCP proposal awaiting operator approval.")
                    .to_owned(),
                command_hint: proposal["action_hint"].as_str().map(str::to_owned),
                action_id: Some("mcp.proposal_decide".into()),
                action_params: json!({
                    "proposal_id": proposal_id,
                    "approve": true,
                }),
                pressure_cause: None,
                structured: proposal_structured(proposal_id),
            });
        }
    } else {
        items.push(Item {
            id: "mcp_proposal_queue".into(),
            source: "keel_mcp_proposal",
            severity: "warning",
            category: "circuit_breaker",
            host: "local".into(),
            title: "MCP proposal queue unavailable".into(),
            why: MCP_QUEUE_ERROR.into(),
            command_hint: None,
            action_id: None,
            action_params: json!({}),
            pressure_cause: None,
            structured: Structured::default(),
        });
    }
    let defaults = schema::Resources::default();
    let pressure_coverage = reports
        .iter()
        .map(|report| PressureCoverage {
            host: report.id.clone(),
            status: report.diagnostic_status.unwrap_or("unavailable"),
        })
        .collect();
    let host_metrics: Vec<_> = reports
        .iter()
        .filter_map(|report| match &report.result {
            ProbeResult::Available { data } => {
                let policy = fleet
                    .and_then(|fleet| fleet.hosts.get(&report.id))
                    .map_or(&defaults, |host| &host.resources);
                Some((report.id.as_str(), &data.metrics, policy))
            }
            ProbeResult::Unavailable { .. } => None,
        })
        .collect();
    let config_path = fleet.and_then(|fleet| fleet.config_path.as_deref());
    let mut reclaimable_by_host = BTreeMap::new();
    for &(host_id, metrics, policy) in &host_metrics {
        let pressured = swap_decision_severity(metrics, policy).is_some();
        let is_local = fleet.map_or(host_id == "local", |f| {
            f.hosts
                .get(host_id)
                .is_some_and(|h| matches!(h.connection, Connection::Local {}))
        });
        if pressured
            && is_local
            && let Ok(hk) = crate::housekeep::run_local_with_system(
                &crate::housekeep::dry_run_options(),
                false,
                None,
            )
        {
            reclaimable_by_host.insert(host_id.to_owned(), hk.estimated_reclaimable_bytes);
        }
    }
    items.extend(host_pressure_items_with_reclaim(
        &host_metrics,
        config_path,
        &reclaimable_by_host,
    ));
    let tracing_health = fleet.and_then(crate::tracing::probe_health);
    items.extend(tracing_health_items(tracing_health.as_ref(), config_path));
    if let Some(fleet) = fleet {
        items.extend(crate::component::decision_items(fleet, reports));
    }
    if home_override.is_none()
        && let Ok(value) = loop_engine::list_read_only()
        && let Some(milestones) = value["milestones"].as_array()
    {
        for milestone in milestones {
            let id = milestone["milestone_id"].as_str().unwrap_or("");
            let phase = &milestone["phase"];
            let kind = phase["kind"].as_str().unwrap_or("");
            if kind != "awaiting_human" && kind != "awaiting_quota" {
                continue;
            }
            let category = if kind == "awaiting_quota" {
                "quota_spend"
            } else {
                match phase["category"].as_str().unwrap_or("") {
                    "credentials" => "credentials",
                    "quota_spend" => "quota_spend",
                    "merge_infra" => "merge_infra",
                    "irreversible" => "irreversible",
                    "circuit_breaker" => "circuit_breaker",
                    _ => "product_ambiguity",
                }
            };
            items.push(Item {
                id: format!("loop:{id}"),
                source: "keel_loop",
                severity: "urgent",
                category,
                host: "local".into(),
                title: format!("Milestone {id} awaits attention"),
                why: jobs::redact(phase["reason"].as_str().unwrap_or("Milestone is blocked.")),
                command_hint: Some(format!("keel loop status {id} --json")),
                action_id: None,
                action_params: json!({}),
                pressure_cause: None,
                // Keel owns the loop, so it can say how blocked the work is.
                structured: Structured {
                    priority: Some(if kind == "awaiting_human" {
                        Priority::P0
                    } else {
                        Priority::P1
                    }),
                    about: Some(format!("Milestone {id}")),
                    evidence: Some(Evidence {
                        derived_from: vec!["lifecycle"],
                        complete: true,
                    }),
                    ..Structured::default()
                }
                .normalized(),
            });
        }
    }
    let mut report = Report {
        generated_utc: accounts::generated_utc(),
        total: 0,
        urgent: 0,
        warnings: 0,
        attention_budget: Value::Null,
        items,
        mcp_pending,
        pressure_coverage,
        account_evidence: "unavailable",
        coordinator_evidence: "unavailable",
    };
    rank(&mut report);
    report
}

// Operator evidence is supplied by the caller. Ranking performs no probes.
pub(crate) fn add_operator_evidence(
    report: &mut Report,
    accounts: Option<&accounts::Report>,
    coordinators: Option<&coordinators::Report>,
) {
    let items = &mut report.items;
    if let Some(accounts) = accounts {
        report.account_evidence = if accounts.hosts.iter().all(|host| host.reachable) {
            "available"
        } else {
            "partial"
        };
        for profile in accounts
            .profiles
            .iter()
            .filter(|profile| profile.needs_attention)
        {
            let severity = if matches!(
                profile.auth_state.as_str(),
                "sign_in_required" | "keychain_locked" | "missing_profile"
            ) {
                "urgent"
            } else {
                "warning"
            };
            let remediation = profile
                .remediation
                .clone()
                .or_else(|| accounts::remediation_for_profile(profile));
            let (action_id, action_params, command_hint) = match remediation {
                Some(rem) => (
                    Some(rem.action_id),
                    rem.action_params,
                    rem.command_hint
                        .or_else(|| profile.recovery_command.clone())
                        .map(|s| s.replace('`', "")),
                ),
                None => (
                    None,
                    json!({}),
                    profile
                        .recovery_command
                        .as_ref()
                        .map(|s| s.replace('`', "")),
                ),
            };
            items.push(Item {
                id: format!("account:{}:{}", profile.host, profile.id),
                source: "keel_account",
                severity,
                category: if profile.floor_untrusted
                    || profile.remaining_percent.is_some_and(|pct| pct < 40)
                {
                    "quota_spend"
                } else {
                    "credentials"
                },
                host: profile.host.clone(),
                title: format!("{}: {}", profile.label, profile.auth_state),
                why: account_why(profile),
                command_hint,
                action_id,
                action_params,
                pressure_cause: None,
                structured: Structured::default(),
            });
        }
    }
    if let Some(coordinators) = coordinators {
        report.coordinator_evidence = if coordinators.hosts.iter().all(|host| host.reachable) {
            "available"
        } else {
            "partial"
        };
        for (index, recommendation) in coordinators.recommendations.iter().enumerate() {
            items.push(Item {
                id: format!(
                    "coordinator:{}:{}:{index:03}",
                    recommendation.host, recommendation.kind
                ),
                source: "keel_coordinator",
                severity: recommendation.severity,
                category: "merge_infra",
                host: recommendation.host.clone(),
                title: recommendation.title.into(),
                why: recommendation.detail.clone(),
                command_hint: recommendation.command_hint.clone(),
                action_id: None,
                action_params: json!({}),
                pressure_cause: None,
                structured: Structured::default(),
            });
        }
    }
    rank(report);
}

fn account_why(profile: &accounts::ProfileCheck) -> String {
    match profile.auth_state.as_str() {
        "keychain_locked" => {
            "Profile sign-in is locked behind macOS Keychain — unlock or allow keychain access."
                .into()
        }
        "sign_in_required" => {
            "Profile sign-in is required — run provider login to re-authenticate.".into()
        }
        "refresh_required" | "token_refresh" | "expired_refreshable" => {
            "Stored OAuth token needs refresh — run non-interactive token refresh.".into()
        }
        "missing_profile" => {
            if profile.path_drift {
                "Declared profile path is missing while an alternate exists.".into()
            } else {
                "Declared profile directory is missing on this host.".into()
            }
        }
        "unavailable" => {
            "Host or credential probe is unavailable — check host reachability.".into()
        }
        _ if profile.floor_untrusted => {
            "Quota floor is untrusted because its evidence is stale.".into()
        }
        _ if profile.path_drift => {
            "Declared profile path is missing while an alternate exists.".into()
        }
        _ if profile.pak_drifted => "Method instructions are missing or drifted.".into(),
        _ if !profile.trace_aligned => "Tracing configuration is not aligned.".into(),
        _ => "Profile sign-in needs operator attention.".into(),
    }
}

fn rank(report: &mut Report) {
    let items = &mut report.items;
    items.sort_by(queue_order);
    let mut urgent_by_category = BTreeMap::from([
        ("credentials", 0usize),
        ("quota_spend", 0),
        ("merge_infra", 0),
        ("irreversible", 0),
        ("product_ambiguity", 0),
        ("circuit_breaker", 0),
    ]);
    for item in items.iter().filter(|item| item.severity == "urgent") {
        if let Some(count) = urgent_by_category.get_mut(item.category) {
            *count += 1;
        }
    }
    let total_interruptions = urgent_by_category.values().sum::<usize>();
    report.total = items.len();
    report.urgent = items
        .iter()
        .filter(|item| item.severity == "urgent")
        .count();
    report.warnings = items
        .iter()
        .filter(|item| item.severity == "warning")
        .count();
    report.attention_budget =
        json!({"urgent_by_category":urgent_by_category,"total_interruptions":total_interruptions});
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn active_pressure_is_urgent_with_unknown_or_zero_swap() {
        for swap_used_bytes in [None, Some(0)] {
            let metrics = probe::Metrics {
                swap_used_bytes,
                swap_attribution: Some(probe::SwapAttribution {
                    cause: "active_pressure",
                    summary: "fixture pressure".into(),
                    psi_some_avg10: Some(24.0),
                    memory_free_percent: None,
                    shmem_bytes: None,
                    tmpfs_tmp_bytes: None,
                    process_swap_bytes: None,
                    compressor_stored_bytes: None,
                    top_processes: Vec::new(),
                }),
                ..probe::Metrics::default()
            };
            let policy = schema::Resources::default();
            let items = host_pressure_items(&[("fixture", &metrics, &policy)], None);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].severity, "urgent");
            assert_eq!(
                items[0].title.contains("unknown"),
                swap_used_bytes.is_none()
            );
        }
    }

    #[test]
    fn severity_maps_to_priority_ranks() {
        assert_eq!(Priority::for_severity("urgent"), Priority::P0);
        assert_eq!(Priority::for_severity("warning"), Priority::P1);
        assert_eq!(Priority::for_severity("info"), Priority::P3);
        assert_eq!(Priority::for_severity("other"), Priority::P3);
    }
    #[test]
    fn host_pressure_items_attribute_tmpfs_cold_and_active_swap() {
        let policy = schema::Resources::default();
        let healthy = probe::Metrics {
            swap_used_bytes: Some(256 * schema::MIB),
            ..probe::Metrics::default()
        };
        let tmpfs = probe::Metrics {
            swap_used_bytes: Some(8 * schema::GIB),
            swap_attribution: Some(probe::SwapAttribution {
                cause: "tmpfs_bloat",
                summary: "/tmp tmpfs holds 12.00 GiB while process VmSwap is 2 MiB".into(),
                psi_some_avg10: Some(0.0),
                memory_free_percent: None,
                shmem_bytes: Some(3 * schema::GIB),
                tmpfs_tmp_bytes: Some(12 * schema::GIB),
                process_swap_bytes: Some(2 * schema::MIB),
                compressor_stored_bytes: None,
                top_processes: Vec::new(),
            }),
            ..probe::Metrics::default()
        };
        let cold = probe::Metrics {
            swap_used_bytes: Some(2 * schema::GIB),
            swap_attribution: Some(probe::SwapAttribution {
                cause: "cold_process_swap",
                summary:
                    "Low active pressure (47% free); sampled holders: Codex (PID 83655, 4.50 GiB)"
                        .into(),
                psi_some_avg10: None,
                memory_free_percent: Some(47),
                shmem_bytes: None,
                tmpfs_tmp_bytes: None,
                process_swap_bytes: None,
                compressor_stored_bytes: Some(4 * schema::GIB),
                top_processes: vec![probe::SwapProcess {
                    pid: 83655,
                    command: "Codex".into(),
                    bytes: 4 * schema::GIB,
                }],
            }),
            ..probe::Metrics::default()
        };
        let active = probe::Metrics {
            swap_used_bytes: Some(2 * schema::GIB),
            swap_attribution: Some(probe::SwapAttribution {
                cause: "active_pressure",
                summary: "Active memory pressure (PSI avg10 22.00%)".into(),
                psi_some_avg10: Some(22.0),
                memory_free_percent: None,
                shmem_bytes: None,
                tmpfs_tmp_bytes: None,
                process_swap_bytes: Some(2 * schema::GIB),
                compressor_stored_bytes: None,
                top_processes: Vec::new(),
            }),
            ..probe::Metrics::default()
        };
        let healthy_cold_no_pressure = probe::Metrics {
            swap_used_bytes: Some(6 * schema::GIB),
            active_memory_pressure: Some(false),
            swap_attribution: Some(probe::SwapAttribution {
                cause: "cold_process_swap",
                summary: "Low active pressure (44% free)".into(),
                psi_some_avg10: None,
                memory_free_percent: Some(44),
                shmem_bytes: None,
                tmpfs_tmp_bytes: None,
                process_swap_bytes: None,
                compressor_stored_bytes: Some(2 * schema::GIB),
                top_processes: Vec::new(),
            }),
            ..probe::Metrics::default()
        };
        let items = host_pressure_items(
            &[
                ("healthy", &healthy, &policy),
                ("cold_ok", &healthy_cold_no_pressure, &policy),
                ("worker", &tmpfs, &policy),
                ("laptop", &cold, &policy),
                ("hot", &active, &policy),
            ],
            Some(Path::new("/tmp/fleet.yaml")),
        );
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].id, "host_swap:worker");
        assert_eq!(items[0].source, "keel_host_pressure");
        assert_eq!(items[0].severity, "urgent");
        assert_eq!(items[0].category, "merge_infra");
        assert!(items[0].title.contains("high tmpfs use"));
        assert!(
            items[0]
                .command_hint
                .as_deref()
                .is_some_and(|cmd| cmd.contains("keel inspect --config '/tmp/fleet.yaml' --json"))
        );

        assert_eq!(items[1].id, "host_swap:laptop");
        assert_eq!(items[1].severity, "warning");
        assert!(items[1].title.contains("sampled holder: Codex"));
        assert!(
            items[1]
                .command_hint
                .as_deref()
                .is_some_and(|cmd| cmd.contains("sampled holder PID 83655 (Codex)"))
        );

        assert_eq!(items[2].id, "host_swap:hot");
        assert_eq!(items[2].severity, "urgent");
        assert!(items[2].title.contains("active memory pressure"));
    }

    #[test]
    fn tracing_health_items_raise_urgent_decisions_when_collector_or_store_is_down() {
        let healthy = crate::tracing::classify_health("worker", 200, 200, 200);
        assert!(tracing_health_items(Some(&healthy), None).is_empty());
        assert!(tracing_health_items(None, None).is_empty());

        let store_down = crate::tracing::classify_health("worker", 200, 200, 0);
        let items = tracing_health_items(Some(&store_down), Some(Path::new("/tmp/fleet.yaml")));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "tracing_health:worker");
        assert_eq!(items[0].source, "keel_tracing");
        assert_eq!(items[0].severity, "urgent");
        assert_eq!(items[0].category, "merge_infra");
        assert!(items[0].title.contains("trace-store down"));
        assert!(
            items[0]
                .command_hint
                .as_deref()
                .is_some_and(|cmd| cmd.contains("keel tracing status --config '/tmp/fleet.yaml'"))
        );

        let both_down = crate::tracing::classify_health("worker", 0, 0, 0);
        let both = tracing_health_items(Some(&both_down), None);
        assert_eq!(both.len(), 1);
        assert!(both[0].title.contains("collector and trace-store down"));
    }

    fn item(id: &str, severity: &'static str, structured: Structured) -> Item {
        Item {
            id: id.into(),
            source: "keel_job",
            severity,
            category: "circuit_breaker",
            host: "host-a".into(),
            title: id.into(),
            why: "fixture".into(),
            command_hint: None,
            action_id: None,
            action_params: json!({}),
            pressure_cause: None,
            structured,
        }
    }

    fn report(items: Vec<Item>) -> Report {
        Report {
            generated_utc: String::new(),
            total: 0,
            urgent: 0,
            warnings: 0,
            items,
            attention_budget: Value::Null,
            pressure_coverage: Vec::new(),
            account_evidence: "unavailable",
            coordinator_evidence: "unavailable",
            mcp_pending: Some(0),
        }
    }

    fn reply(id: &str, text: &str) -> DecisionOption {
        DecisionOption {
            id: id.into(),
            label: id.into(),
            detail: None,
            kind: OptionKind::Reply,
            action_id: None,
            action_params: None,
            reply_text: Some(text.into()),
        }
    }

    fn act(id: &str) -> DecisionOption {
        DecisionOption::action(id, id, "fixture", "fleet.sync_preview", json!({}))
    }

    #[test]
    fn legacy_items_serialize_without_structured_fields() {
        let value = serde_json::to_value(item("job:1", "warning", Structured::default())).unwrap();
        for key in [
            "priority",
            "context",
            "recommendation",
            "options",
            "allow_free_text",
            "worker_ref",
            "about",
            "evidence",
            "asked_utc",
        ] {
            assert!(value.get(key).is_none(), "{key} must be absent");
        }
        assert_eq!(value["severity"], "warning");
    }

    #[test]
    fn structured_fields_serialize_flat_with_the_contract_names() {
        let value =
            serde_json::to_value(item("mcp_proposal:x", "warning", proposal_structured("x")))
                .unwrap();
        assert_eq!(value["priority"], "p2");
        assert_eq!(value["recommendation"]["option_id"], "approve");
        assert_eq!(value["options"][0]["kind"], "action");
        assert_eq!(value["options"][0]["action_id"], "mcp.proposal_decide");
        assert_eq!(
            value["options"][1]["action_params"],
            json!({"proposal_id": "x", "approve": false})
        );
        assert!(value["options"][0].get("reply_text").is_none());
        assert_eq!(
            value["evidence"],
            json!({"derived_from": ["pending_proposal"], "complete": true})
        );
    }

    #[test]
    fn normalization_keeps_valid_unique_options_and_one_recommendation() {
        let mut blank = act("blank");
        blank.action_id = Some(" ".into());
        let structured = Structured {
            options: vec![
                act("a"),
                act("a"),
                blank,
                reply("empty", "  "),
                reply("long", &"x".repeat(MAX_ANSWER_BYTES + 1)),
                reply("edge", &"é".repeat(MAX_ANSWER_BYTES / 2)),
                act("c"),
                act("d"),
                act("e"),
                act("f"),
                act("g"),
            ],
            recommendation: Some(Recommendation {
                option_id: Some("g".into()),
                text: "fixture".into(),
            }),
            ..Structured::default()
        }
        .normalized();
        let ids: Vec<_> = structured.options.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, ["a", "edge", "c", "d", "e", "f"]);
        // "g" was cut by the A-F bound, so it cannot stay recommended.
        assert!(structured.recommendation.is_none());

        let kept = Structured {
            options: vec![act("a"), act("b")],
            recommendation: Some(Recommendation {
                option_id: Some("b".into()),
                text: String::new(),
            }),
            ..Structured::default()
        }
        .normalized();
        assert_eq!(kept.recommendation.unwrap().option_id.as_deref(), Some("b"));
    }

    #[test]
    fn recommendation_text_stands_alone_only_without_options() {
        let text = |options: Vec<DecisionOption>, text: &str| {
            Structured {
                options,
                recommendation: Some(Recommendation {
                    option_id: None,
                    text: text.into(),
                }),
                ..Structured::default()
            }
            .normalized()
            .recommendation
        };
        assert_eq!(text(Vec::new(), "Restart it").unwrap().text, "Restart it");
        assert!(text(Vec::new(), "  ").is_none());
        assert!(text(vec![act("a")], "Restart it").is_none());
    }

    #[test]
    fn partial_evidence_offers_no_options() {
        let structured = Structured {
            options: vec![act("a"), reply("b", "yes")],
            recommendation: Some(Recommendation {
                option_id: Some("a".into()),
                text: String::new(),
            }),
            evidence: Some(Evidence {
                derived_from: vec!["lifecycle"],
                complete: false,
            }),
            ..Structured::default()
        }
        .normalized();
        assert!(structured.options.is_empty());
        assert!(structured.recommendation.is_none());
    }

    #[test]
    fn asked_utc_is_validated_and_normalized_to_utc() {
        let asked = |text: &str| {
            Structured {
                asked_utc: Some(text.into()),
                ..Structured::default()
            }
            .normalized()
            .asked_utc
        };
        assert_eq!(
            asked("2026-12-20T10:00:00+02:00").as_deref(),
            Some("2026-12-20T08:00:00Z")
        );
        assert_eq!(
            asked("2026-12-20T08:00:00Z").as_deref(),
            Some("2026-12-20T08:00:00Z")
        );
        assert!(asked("yesterday").is_none());
        assert!(asked("").is_none());
    }

    #[test]
    fn queue_orders_by_priority_then_oldest_question_then_id() {
        let at = |priority, asked: Option<&str>| Structured {
            priority,
            asked_utc: asked.map(str::to_owned),
            ..Structured::default()
        };
        let mut queue = report(vec![
            item("z-info", "info", Structured::default()),
            item("p3", "urgent", at(Some(Priority::P3), None)),
            item("p2", "warning", at(Some(Priority::P2), None)),
            item("b-warning", "warning", Structured::default()),
            item("a-warning", "warning", Structured::default()),
            item("p1-undated", "warning", at(Some(Priority::P1), None)),
            item(
                "p1-new",
                "warning",
                at(Some(Priority::P1), Some("2026-12-20T09:00:00Z")),
            ),
            item(
                "p1-old",
                "warning",
                at(Some(Priority::P1), Some("2026-12-20T08:00:00Z")),
            ),
            item("urgent", "urgent", Structured::default()),
            item("p0", "info", at(Some(Priority::P0), None)),
        ]);
        rank(&mut queue);
        let ids: Vec<_> = queue.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "p0",
                "urgent",
                "p1-old",
                "p1-new",
                "a-warning",
                "b-warning",
                "p1-undated",
                "p2",
                "p3",
                "z-info"
            ]
        );
        // Counts still follow severity, so existing badges keep their meaning.
        assert_eq!((queue.urgent, queue.warnings), (2, 6));
    }

    #[test]
    fn worker_questions_fail_closed_on_partial_evidence() {
        let mut queue = report(vec![item("job:1", "warning", Structured::default())]);
        add_worker_questions(
            &mut queue,
            &json!({"workers": [
                {"host": "host-a", "pid": 41, "lifecycle": "needs_captain",
                 "summary": "Codex worker", "project": "project-1",
                 "current_action": "Asked: run the migration? [y/N]"},
                {"host": "host-a", "pid": 42, "lifecycle": "needs_captain", "summary": "Claude worker"},
                {"host": "host-b", "pid": 43, "lifecycle": "working"},
                {"host": "", "pid": 44, "lifecycle": "needs_captain"},
                {"host": "host-b", "pid": -1, "lifecycle": "needs_captain"},
            ]}),
        );
        assert_eq!(queue.total, 3);
        assert_eq!(queue.urgent, 2);
        let first = &queue.items[0];
        assert_eq!(first.id, "worker:host-a:41");
        assert_eq!(first.source, "keel_worker");
        let structured = &first.structured;
        assert_eq!(structured.priority, Some(Priority::P0));
        // Terminal text is context only; it never becomes options.
        assert!(structured.options.is_empty());
        assert!(structured.recommendation.is_none());
        assert_eq!(
            structured.context.as_deref(),
            Some("Asked: run the migration? [y/N]")
        );
        assert_eq!(
            structured.evidence,
            Some(Evidence {
                derived_from: vec!["lifecycle", "structured_activity"],
                complete: false
            })
        );
        assert!(structured.allow_free_text);
        assert_eq!(structured.about.as_deref(), Some("project-1"));
        assert_eq!(
            structured.worker_ref,
            Some(WorkerRef {
                host: "host-a".into(),
                worker_id: "host-a:41".into()
            })
        );
        let second = &queue.items[1].structured;
        assert!(second.context.is_none());
        assert_eq!(
            second.evidence.as_ref().unwrap().derived_from,
            ["lifecycle"]
        );
    }

    #[test]
    fn worker_questions_skip_workers_an_existing_decision_names() {
        let mut named = item("loop:m1", "urgent", Structured::default());
        named.action_params = json!({"host": "host-a", "pid": 7});
        let mut queue = report(vec![named]);
        let roster = json!({"workers": [
            {"host": "host-a", "pid": 7, "lifecycle": "needs_captain"},
            {"host": "host-a", "pid": 8, "lifecycle": "needs_captain"},
        ]});
        add_worker_questions(&mut queue, &roster);
        add_worker_questions(&mut queue, &roster);
        let ids: Vec<_> = queue.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["loop:m1", "worker:host-a:8"]);
        add_worker_questions(&mut queue, &json!({}));
        assert_eq!(queue.total, 2);
    }
}
