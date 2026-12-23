#[path = "mcp_swap.rs"]
mod swap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Result;
use clap::Args;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::input::MESSAGE_BYTES;

const PROTOCOL: &str = "2025-11-25";

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    pub(super) config: Option<PathBuf>,
}

type Diagnostic = fn(crate::Options, &mut Vec<u8>) -> Result<ExitCode>;

fn doctor(options: crate::Options, out: &mut Vec<u8>) -> Result<ExitCode> {
    crate::render_doctor_checks(
        crate::DoctorOptions {
            options,
            lock: None,
        },
        true,
        out,
    )
}

enum Handler {
    Diagnostic(Diagnostic),
    Advisor,
    OversightWorkers,
    SessionsList,
    SessionsSearch,
    SessionsRead,
    FleetSyncPlan,
    SwapWorkloads,
    PatchLoops,
}

const TOOLS: &[(&str, &str, Handler)] = &[
    (
        "keel_swap_workloads",
        "Inspect local Linux cgroup v2 swap charges and memory pressure; optionally select an existing configured host ID. No cleanup; nested rows cannot be added to parents.",
        Handler::SwapWorkloads,
    ),
    (
        "keel_status",
        "Report hardware and tools on configured hosts.",
        Handler::Diagnostic(crate::run_status),
    ),
    (
        "keel_doctor",
        "Check local prerequisites and validate the fleet configuration.",
        Handler::Diagnostic(doctor),
    ),
    (
        "keel_inspect",
        "Audit configured hosts for hygiene findings.",
        Handler::Diagnostic(crate::run_inspect),
    ),
    (
        "keel_governor_status",
        "Report local load and worker admission.",
        Handler::Diagnostic(crate::run_governor),
    ),
    (
        "keel_advise",
        "Assemble bounded fleet and method evidence for proposal-only advisor review.",
        Handler::Advisor,
    ),
    (
        "keel_decisions",
        "List open captain decisions including attributed host memory and swap pressure.",
        Handler::Diagnostic(crate::run_decisions),
    ),
    (
        "keel_housekeep",
        "Inspect bounded host housekeeping candidates, coverage, and Tier 2 proposal counts without mutating.",
        Handler::Diagnostic(crate::run_housekeep),
    ),
    (
        "keel_workers",
        "Report active and idle coding worker counts and lifecycle states across configured hosts without exposing paths or prompts.",
        Handler::OversightWorkers,
    ),
    (
        "keel_proposals",
        "Summarize local Spec 19 benchmark proposals and experiment counts without exposing paths or private labels.",
        Handler::Diagnostic(crate::run_proposals_mcp),
    ),
    (
        "keel_patch_loops",
        "Report redacted Spec 52 patch-loop classifications and 7-day churn hotspots without exposing raw paths, prompts, or failure text.",
        Handler::PatchLoops,
    ),
    (
        "keel_sessions_list",
        "List bounded local harness sessions.",
        Handler::SessionsList,
    ),
    (
        "keel_sessions_search",
        "Search local harness session turns.",
        Handler::SessionsSearch,
    ),
    (
        "keel_sessions_read",
        "Read a redacted session turn range.",
        Handler::SessionsRead,
    ),
    (
        "keel_fleet_sync_plan",
        "Preview fleet changes and portable profiles. Offline hosts appear as unavailable. Setting values and workspace paths stay private.",
        Handler::FleetSyncPlan,
    ),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionListArgs {
    harness: Option<String>,
    since: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionSearchArgs {
    query: String,
    harness: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionReadArgs {
    session_id: String,
    from: Option<usize>,
    to: Option<usize>,
    max_bytes: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call<'a> {
    name: &'a str,
    arguments: Option<Map<String, Value>>,
    #[serde(rename = "_meta")]
    _meta: Option<Map<String, Value>>,
}

#[derive(Clone, Copy)]
struct RpcError(i32, &'static str);

const PARSE_ERROR: RpcError = RpcError(-32700, "Parse error");
const INVALID_REQUEST: RpcError = RpcError(-32600, "Invalid Request");
const METHOD_NOT_FOUND: RpcError = RpcError(-32601, "Method or tool not found");
const INVALID_PARAMS: RpcError = RpcError(-32602, "Invalid params");

impl RpcError {
    fn response(self, id: &Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": self.0, "message": self.1}})
    }
}

// Diagnostic CLI fields may contain operator data even after text redaction.
// Copy only numeric observations and explicitly known labels into MCP.
fn diagnostic_projection(tool: &str, report: &Value) -> Value {
    let rows = |value: &Value, project: fn(&Value) -> Value| {
        value
            .as_array()
            .into_iter()
            .flatten()
            .map(project)
            .collect::<Vec<_>>()
    };
    let health = |value: &Value| {
        json!({
            "state": label(&value["state"], &["GREEN", "YELLOW", "RED"]),
            "stopped": value["stopped"].as_bool(),
            "allow_background_spawns": value["allow_background_spawns"].as_bool(),
            "recommended_worker_idle_timeout_s": value["recommended_worker_idle_timeout_s"].as_u64()
        })
    };
    match tool {
        "keel_governor_status" => {
            let mut result = health(report);
            result["soft_yellow_eligible"] =
                json!(report["soft_yellow_eligible"].as_bool().unwrap_or(false));
            result["housekeeping_nudge_present"] = json!(report["housekeeping_nudge"].is_string());
            result["metrics"] = memory(&report["metrics"]);
            result
        }
        "keel_housekeep" => {
            let refusal_reasons: Vec<&str> = report["refusals"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| {
                    label(
                        &row["reason"],
                        &[
                            "primary_checkout",
                            "dirty_worktree",
                            "active_lease",
                            "symlink_target",
                            "path_escape",
                            "git_status_uncertain",
                            "lease_store_unavailable",
                            "budget_incomplete",
                            "reclaim_failed",
                            "active_process",
                            "activity_unknown",
                            "protected_path",
                            "container_with_nested_repos",
                            "container_with_state_files",
                            "container_not_understood",
                            "lease_status_unknown",
                            "unusable_worktree_root",
                            "nested_scan_incomplete",
                        ],
                    )
                })
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            let tier2_categories: Vec<&str> = report["tier2_proposals"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| {
                    label(
                        &row["category"],
                        &[
                            "dirty_worktree",
                            "uncertain_git_status",
                            "process_holder",
                            "stateful_db_compaction",
                            "idle_build_outputs",
                            "merged_worktrees",
                            "unmerged_worktrees",
                            "docker_volumes",
                            "declared_caches",
                            "tagged_caches",
                            "superseded_docker_images",
                            "container_worktree",
                            "scratch_folder",
                        ],
                    )
                })
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            json!({
                "mode": label(&report["mode"], &["dry_run", "apply"]),
                "tier": label(&report["tier"], &["observe", "safe"]),
                "coverage": label(&report["coverage"], &["complete", "truncated", "timed_out", "unknown"]),
                "truncated": report["truncated"].as_bool(),
                "approval_reclaimable_bytes": report["approval_reclaimable_bytes"].as_u64(),
                "build_output_count": report["build_outputs"].as_array().map(Vec::len),
                "build_outputs_by_status": report["build_outputs"].as_array().map(|outputs| build_outputs_by_status(outputs)),
                "worktree_bucket_counts": json!({
                    "merged_clean": report["worktree_buckets"]["merged_clean"].as_array().map(Vec::len),
                    "unmerged_clean": report["worktree_buckets"]["unmerged_clean"].as_array().map(Vec::len),
                    "dirty_or_active": report["worktree_buckets"]["dirty_or_active"].as_array().map(Vec::len),
                    "prunable": report["worktree_buckets"]["prunable"].as_array().map(Vec::len),
                }),
                "pressure_cause": cause(&report["pressure_cause"]),
                "elapsed_ms": report["elapsed_ms"].as_u64(),
                "estimated_reclaimable_bytes": report["estimated_reclaimable_bytes"].as_u64(),
                "reclaimed_bytes": report["reclaimed_bytes"].as_u64(),
                "candidate_count": report["candidates"].as_array().map(Vec::len),
                "refusal_count": report["refusals"].as_array().map(Vec::len),
                "tier2_proposal_count": report["tier2_proposals"].as_array().map(Vec::len),
                "categories": rows(&report["categories"], |cat| json!({
                    "category": label(&cat["category"], &["regenerable_caches", "unowned_worktrees", "scratch_clones", "expired_leases", "cold_swap_holders", "tracing_stores", "orphan_temp", "container_caches", "build_outputs", "live_worktrees"]),
                    "coverage": label(&cat["coverage"], &["complete", "truncated", "timed_out", "unknown"]),
                    "candidate_count": cat["candidate_count"].as_u64(),
                    "estimated_reclaimable_bytes": cat["estimated_reclaimable_bytes"].as_u64(),
                    "reclaimed_bytes": cat["reclaimed_bytes"].as_u64(),
                })),
                "refusal_reasons": refusal_reasons,
                "tier2_categories": tier2_categories,
            })
        }
        "keel_workers" => json!({
            "total_workers": report["total_workers"].as_u64(),
            "working": report["working"].as_u64(),
            "idle": report["idle"].as_u64(),
            "hosts_probed": report["hosts_probed"].as_u64(),
            "hosts_unavailable_count": report["hosts_unavailable"].as_array().map(Vec::len),
            "workers": rows(&report["workers"], |worker| json!({
                "harness": label(&worker["harness"], &["codex", "claude", "antigravity", "kiro", "keel-loop", "other"]),
                "state": label(&worker["state"], &["working", "idle"]),
                "cpu_percent": worker["cpu_percent"].as_f64(),
                "rss_mb": worker["rss_mb"].as_u64(),
            })),
        }),
        "keel_proposals" => {
            let projected_proposals = rows(&report["proposals"], |item| {
                json!({
                    "origin": label(&item["origin"], &["benchmark", "housekeep", "advisor", "manual"]),
                    "risk_tier": label(&item["risk_tier"], &["safe", "review", "tier2", "high", "medium", "low"]),
                    "status": label(
                        &item["status"],
                        &["pending", "approved", "applied", "rolled_back", "rejected"],
                    ),
                    "max_microdollars_per_attempt": item["max_microdollars_per_attempt"].as_u64(),
                    "decision_count": item["decision_history"].as_array().map(Vec::len),
                })
            });
            let count_status = |target: &str| -> usize {
                projected_proposals
                    .iter()
                    .filter(|item| item["status"].as_str() == Some(target))
                    .count()
            };
            json!({
                "has_evidence_dir": report["has_evidence_dir"].as_bool().unwrap_or(false),
                "proposal_count": projected_proposals.len(),
                "experiment_count": report["experiments"].as_array().map(Vec::len).unwrap_or(0),
                "audit_events_count": report["audit_events_count"].as_u64().unwrap_or(0),
                "by_status": {
                    "pending": count_status("pending"),
                    "approved": count_status("approved"),
                    "applied": count_status("applied"),
                    "rolled_back": count_status("rolled_back"),
                    "rejected": count_status("rejected"),
                },
                "proposals": projected_proposals,
            })
        }
        "keel_status" => json!({"hosts": rows(&report["hosts"], |host| json!({
            "status": coverage_status(&host["diagnostic_status"]),
            "metrics": memory(&host["data"]["metrics"])
        }))}),
        "keel_inspect" => json!({
            "estimated_reclaimable_bytes": report["estimated_reclaimable_bytes"].as_u64(),
            "hosts": rows(&report["hosts"], |host| json!({
                "status": coverage_status(&host["diagnostic_status"]),
                "finding_count": host["data"]["findings"].as_array().map(Vec::len),
                "error_count": host["data"]["errors"].as_array().map(Vec::len),
                "tmpfs_coverage": label(&host["data"]["tmpfs_coverage"], &["complete", "partial", "unavailable", "not_applicable", "below_threshold"])
            }))
        }),
        "keel_doctor" => json!({
            "outcome": label(&report["outcome"], &["pass", "warn", "fail"]),
            "checks": rows(&report["checks"], |check| {
                let mut projected = json!({
                "id": label(&check["id"], &["host_probe", "fleet_config", "coordinator", "control_plane",
                    "agent_cli", "free_disk", "swap", "memory_pressure", "governor", "spotlight", "component_pins"])
                    .or_else(|| label(&check["id"], crate::probe::TOOLS)),
                "outcome": label(&check["outcome"], &["pass", "warn", "fail"])
                });
                if let Some(stopped) = check["governor"]["stopped"].as_bool() {
                    projected["stopped"] = json!(stopped);
                }
                projected
            })
        }),
        "keel_advise" => json!({
            "fleet_health": {
                "governor": health(&report["fleet_health"]["governor"]),
                "quota": {"status": "unavailable"},
                "hosts": rows(&report["fleet_health"]["hosts"], |host| json!({
                    "diagnostic_status": coverage_status(&host["diagnostic_status"]),
                    "swap_attribution": attribution(&host["swap_attribution"]),
                    "warning_count": host["warnings"].as_array().map(Vec::len)
                }))
            },
            "drift": {"tools": {
                "status": label(&report["drift"]["tools"]["status"], &["skipped", "compared", "insufficient_hosts", "checked", "partial", "unknown"]),
                "count": report["drift"]["tools"]["count"].as_u64()
            }},
            "prioritized_recommendations": rows(&report["prioritized_recommendations"], |row| json!({
                "priority": label(&row["priority"], &["high", "medium", "low"]),
                "category": label(&row["category"], &["fleet_health", "tool_drift", "instruction_drift",
                    "skill_review", "skill_retirement", "backpass_hygiene", "kb_curation", "provider_auth"])
            }))
        }),
        "keel_decisions" => json!({
            "total": report["total"].as_u64(),
            "urgent": report["urgent"].as_u64(),
            "warnings": report["warnings"].as_u64(),
            "attention_budget": {"total_interruptions": report["attention_budget"]["total_interruptions"].as_u64()},
            "account_evidence": "unavailable",
            "coordinator_evidence": "unavailable",
            "pressure_coverage": rows(&report["pressure_coverage"], |row| json!({"status": coverage_status(&row["status"])})),
            "items": rows(&report["items"], |item| json!({
                "source": label(&item["source"], &["keel_account", "keel_coordinator", "keel_job",
                    "coordinator_hold", "keel_host_pressure", "keel_loop", "keel_mcp_proposal",
                    "keel_worker"]),
                "severity": label(&item["severity"], &["urgent", "warning", "info"]),
                "pressure_cause": cause(&item["pressure_cause"]),
                "category": label(&item["category"], &["credentials", "quota_spend", "merge_infra",
                    "irreversible", "product_ambiguity", "circuit_breaker"]),
                // Structured decision fields, as typed observations only.
                "priority": label(&item["priority"], &["p0", "p1", "p2", "p3"]),
                "asked_utc": item["asked_utc"].as_str()
                    .and_then(crate::utc::timestamp)
                    .and_then(crate::utc::format_timestamp),
                "option_kinds": item["options"].as_array().into_iter().flatten()
                    .map(|option| label(&option["kind"], &["action", "reply"]))
                    .collect::<Vec<_>>(),
                "has_recommendation": item["recommendation"].is_object(),
                "allow_free_text": item["allow_free_text"].as_bool().unwrap_or(false),
                "evidence": item["evidence"].is_object().then(|| json!({
                    "derived_from": item["evidence"]["derived_from"].as_array().into_iter().flatten()
                        .map(|source| label(source,
                            &["lifecycle", "structured_activity", "pending_proposal", "approval_request"]))
                        .collect::<Vec<_>>(),
                    "complete": item["evidence"]["complete"].as_bool().unwrap_or(false)
                }))
            }))
        }),
        _ => Value::Null,
    }
}

fn label<'a>(value: &Value, allowed: &[&'a str]) -> Option<&'a str> {
    allowed
        .iter()
        .copied()
        .find(|candidate| value.as_str() == Some(candidate))
}

/// Path-free review totals. `size_complete` is false when any size is a lower bound.
fn build_outputs_by_status(outputs: &[Value]) -> Value {
    ["idle", "recent", "active", "unknown"]
        .into_iter()
        .map(|status| {
            let rows = || outputs.iter().filter(move |row| row["status"] == status);
            let bytes = rows()
                .filter_map(|row| row["bytes"].as_u64())
                .fold(0_u64, u64::saturating_add);
            let totals = json!({
                "count": rows().count(),
                "bytes": bytes,
                "size_complete": rows().all(|row| row["size_coverage"] == "complete"),
            });
            (status.to_owned(), totals)
        })
        .collect::<Map<_, _>>()
        .into()
}

fn coverage_status(value: &Value) -> Option<&'static str> {
    label(
        value,
        &["measured", "partial", "missing", "timed_out", "unavailable"],
    )
}

fn cause(value: &Value) -> Option<&'static str> {
    label(
        value,
        &[
            "active_pressure",
            "tmpfs_bloat",
            "cold_process_swap",
            "normal",
            "unknown",
        ],
    )
}

fn attribution(value: &Value) -> Value {
    if !value.is_object() {
        return Value::Null;
    }
    json!({
        "cause": cause(&value["cause"]),
        "psi_some_avg10": value["psi_some_avg10"].as_f64(),
        "memory_free_percent": value["memory_free_percent"].as_u64(),
        "tmpfs_tmp_bytes": value["tmpfs_tmp_bytes"].as_u64()
    })
}

fn memory(value: &Value) -> Value {
    json!({
        "ram_total_bytes": value["ram_total_bytes"].as_u64(),
        "ram_used_bytes": value["ram_used_bytes"].as_u64(),
        "swap_used_bytes": value["swap_used_bytes"].as_u64(),
        "free_disk_bytes": value["free_disk_bytes"].as_u64(),
        "load_1m": value["load_1m"].as_f64(),
        "cpu_cores": value["cpu_cores"].as_u64(),
        "active_workers": value["active_workers"].as_u64(),
        "swap_attribution": attribution(&value["swap_attribution"])
    })
}

fn validate_against_schema(schema: &Value, args: &Map<String, Value>) -> Result<(), RpcError> {
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for key in required {
            let Some(name) = key.as_str() else {
                return Err(INVALID_PARAMS);
            };
            if !args.contains_key(name) {
                return Err(INVALID_PARAMS);
            }
        }
    }
    let props = schema.get("properties").and_then(Value::as_object);
    if schema.get("additionalProperties").and_then(Value::as_bool) == Some(false) {
        for key in args.keys() {
            if !props.is_some_and(|map| map.contains_key(key)) {
                return Err(INVALID_PARAMS);
            }
        }
    }
    for (key, value) in args {
        let Some(prop) = props.and_then(|map| map.get(key)) else {
            continue;
        };
        if let Some(allowed) = prop.get("enum").and_then(Value::as_array)
            && !allowed.contains(value)
        {
            return Err(INVALID_PARAMS);
        }
        match prop.get("type").and_then(Value::as_str) {
            Some("string") if !value.is_string() => return Err(INVALID_PARAMS),
            Some("boolean") if !value.is_boolean() => return Err(INVALID_PARAMS),
            Some("integer") => {
                let Some(num) = value.as_u64() else {
                    return Err(INVALID_PARAMS);
                };
                if let Some(min) = prop.get("minimum").and_then(Value::as_u64)
                    && num < min
                {
                    return Err(INVALID_PARAMS);
                }
                if let Some(max) = prop.get("maximum").and_then(Value::as_u64)
                    && num > max
                {
                    return Err(INVALID_PARAMS);
                }
            }
            Some("object") if !value.is_object() => return Err(INVALID_PARAMS),
            Some("array") => {
                let Some(items) = value.as_array() else {
                    return Err(INVALID_PARAMS);
                };
                if prop
                    .get("items")
                    .and_then(|item| item.get("type"))
                    .and_then(Value::as_str)
                    == Some("string")
                    && !items.iter().all(Value::is_string)
                {
                    return Err(INVALID_PARAMS);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(feature = "ui")]
fn action_catalog() -> Result<Value> {
    Ok(crate::actions::catalog())
}

#[cfg(not(feature = "ui"))]
fn action_catalog() -> Result<Value> {
    anyhow::bail!("feature_unavailable: actions require the 'ui' feature")
}

#[cfg(feature = "ui")]
fn action_plan(
    config: Option<&Path>,
    state_dir: &Path,
    action_id: &str,
    params: &Value,
) -> Result<Value> {
    let plan = crate::actions::plan_action(
        config,
        crate::actions::Request {
            action_id: action_id.to_owned(),
            params: params.clone(),
        },
        state_dir,
    )?;
    let (tier, confirm_label) = crate::actions::action_meta(&plan.action_id);
    let mut out = json!({
        "plan_id": plan.plan_id,
        "action_id": plan.action_id,
        "tier": tier,
        "confirm_label": confirm_label,
        "summary": plan.summary,
        "command_preview": plan.command_preview,
        "blast_radius": plan.blast_radius,
        "affected_paths": plan.affected_paths,
        "expires_utc": plan.expires_utc,
        "requires_confirm": plan.requires_confirm,
    });
    if let Some(preview) = plan.preview {
        out["preview"] = preview;
    }
    Ok(out)
}

#[cfg(not(feature = "ui"))]
fn action_plan(
    _config: Option<&Path>,
    _state_dir: &Path,
    _action_id: &str,
    _params: &Value,
) -> Result<Value> {
    anyhow::bail!("feature_unavailable: actions require the 'ui' feature")
}

#[cfg(feature = "ui")]
fn action_confirm(config: Option<&Path>, state_dir: &Path, plan_id: &str) -> Result<Value> {
    let receipt = crate::actions::confirm_action_with_config(plan_id, state_dir, config)?;
    Ok(serde_json::to_value(receipt)?)
}

#[cfg(not(feature = "ui"))]
fn action_confirm(_config: Option<&Path>, _state_dir: &Path, _plan_id: &str) -> Result<Value> {
    anyhow::bail!("feature_unavailable: actions require the 'ui' feature")
}

fn project_oversight_projects(workspace_root: Option<&Path>) -> Result<Value> {
    match crate::projects::discover(workspace_root) {
        Ok(report) => {
            let items: Vec<Value> = report["projects"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| {
                    let hub = p["context_hub"].as_str().map(|s| {
                        Path::new(s)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(s)
                            .to_owned()
                    });
                    json!({
                        "name": p["name"],
                        "kind": p["kind"],
                        "stack": p["delivery"]["stack"],
                        "catalog_status": p.get("catalog").map(|c| c["lifecycle"].clone()).unwrap_or(Value::Null),
                        "health_score": p["health_score"],
                        "context_hub": hub,
                        "stage_0": p["stage_0"],
                        "delivery": {
                            "branch": p["delivery"]["branch"],
                            "dirty": p["delivery"]["dirty"],
                            "worktree_count": p["delivery"]["worktree_count"],
                        },
                        "proposals": p["proposals"],
                    })
                })
                .collect();
            Ok(json!({
                "total_projects": report["total_projects"],
                "hubs": report["hubs"],
                "projects": items,
            }))
        }
        Err(_) => Ok(json!({
            "total_projects": 0,
            "hubs": 0,
            "projects": [],
        })),
    }
}

fn project_oversight_skills(fleet: Option<&keel::schema::Fleet>) -> Result<Value> {
    let summary = crate::method::discover_method(fleet);
    let mut active = 0usize;
    let mut review_needed = 0usize;
    let mut dormant = 0usize;
    let mut not_seen_in_sample = 0usize;
    let mut unused = 0usize;
    let mut unobserved = 0usize;
    let skills: Vec<Value> = summary
        .skills
        .iter()
        .map(|skill| {
            let raw = serde_json::to_value(skill).unwrap_or(Value::Null);
            let health = raw["health_status"].as_str().unwrap_or("unobserved");
            let coverage = raw["coverage_status"].as_str().unwrap_or("unobserved");
            match health {
                "active" => active += 1,
                "review_needed" => review_needed += 1,
                "dormant" => dormant += 1,
                "unused" => unused += 1,
                _ => {}
            }
            match coverage {
                "not_seen_in_sample" => not_seen_in_sample += 1,
                "unobserved" => unobserved += 1,
                _ => {}
            }
            json!({
                "name": skill.name,
                "sources": skill.sources,
                "scope": skill.scope,
                "origin": skill.origin,
                "project": skill.project,
                "health_status": health,
                "coverage_status": coverage,
                "invocations_7d": raw["invocations_7d"].as_u64().unwrap_or(0),
                "invocations_30d": raw["invocations_30d"].as_u64().unwrap_or(0),
                "invocations_total": raw["invocations_total"].as_u64().unwrap_or(0),
                "friction_count": raw["friction_count"].as_u64().unwrap_or(0),
            })
        })
        .collect();
    Ok(json!({
        "coverage": summary.telemetry_coverage,
        "summary_counts": {
            "total": summary.skills.len(),
            "active": active,
            "review_needed": review_needed,
            "dormant": dormant,
            "not_seen_in_sample": not_seen_in_sample,
            "unused": unused,
            "unobserved": unobserved,
        },
        "skills": skills,
    }))
}

fn project_oversight_health(
    fleet: Option<&keel::schema::Fleet>,
    config: Option<&Path>,
) -> Result<Value> {
    let state_dir = crate::jobs::state_dir()?;
    let ctrl = crate::control::read(&state_dir)?;
    let system = crate::probe::local_snapshot(true);
    let fallback = crate::probe::Metrics::default();
    let gov = crate::local_governor(&system, &fallback, fleet);
    let mut doc_buf = Vec::new();
    let doc_ok = doctor(
        crate::Options {
            config: config.map(Path::to_path_buf),
            json: true,
        },
        &mut doc_buf,
    );
    let doc_report: Value = if doc_ok.is_ok() {
        serde_json::from_slice(&doc_buf).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let readiness_outcome = doc_report["outcome"].as_str().unwrap_or("unknown");
    let hosts: Vec<Value> = doc_report["host_checks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| {
            json!({
                "host": h["host"],
                "status": h["status"],
                "isolation_posture": h["isolation_posture"],
            })
        })
        .collect();
    let dec = crate::decisions::collect(fleet);
    let sec = crate::security::scan(config)
        .ok()
        .and_then(|report| serde_json::to_value(report).ok());
    let method_summary = crate::method::discover_method(fleet);
    let drifted_instructions = method_summary.drifted_instructions().count();
    let overall = if ctrl.blocks_new_dispatch() {
        "blocked"
    } else if gov.state == crate::governor::State::Red || readiness_outcome == "fail" {
        "degraded"
    } else {
        "ok"
    };
    Ok(json!({
        "status": overall,
        "governor": {
            "stopped": gov.stopped,
            "state": gov.state.to_string(),
            "allow_background_spawns": gov.allow_background_spawns,
            "reasons": gov.reasons,
        },
        "control": {
            "paused": ctrl.paused,
            "block_new": ctrl.block_new,
            "revoke_l3": ctrl.revoke_l3,
        },
        "hosts": hosts,
        "readiness_outcome": readiness_outcome,
        "open_decisions": {
            "total": dec.total,
            "urgent": dec.urgent,
            "warnings": dec.warnings,
            "mcp_pending": dec.mcp_pending,
        },
        "security_posture": sec.map(|report| json!({
            "grade": report["posture"]["grade"],
            "open_findings": report["posture"]["open_findings"],
            "high_count": report["posture"]["high_count"],
            "medium_count": report["posture"]["medium_count"],
            "low_count": report["posture"]["low_count"],
        })),
        "drift_summary": {
            "drifted_instructions": drifted_instructions,
        },
    }))
}

fn tools_list_entries() -> Vec<Value> {
    let oversight_defs = crate::mcp_oversight::tool_definitions();
    let mut tools: Vec<Value> = TOOLS
        .iter()
        .map(|(name, description, handler)| {
            if matches!(handler, Handler::OversightWorkers)
                && let Some(def) = oversight_defs.iter().find(|item| item["name"] == *name)
            {
                let mut entry = def.clone();
                entry["description"] = json!(description);
                return entry;
            }
            let mut schema = json!({"type": "object", "additionalProperties": false});
            if matches!(handler, Handler::Advisor) {
                schema["properties"] = json!({
                    "local_only": {"type": "boolean", "default": false, "description": "Skip SSH and cross-host tool comparison."}
                });
            }
            match handler {
                Handler::SwapWorkloads => schema["properties"] = json!({"host_id":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9_-]+$"}}),
                Handler::FleetSyncPlan => schema["properties"] = json!({"include_profiles": {"type": "boolean", "default": true}}),
                Handler::SessionsList => schema["properties"] = json!({"harness": {"type": "string", "enum": ["claude", "codex", "antigravity"]}, "since": {"type": "string"}, "limit": {"type": "integer", "minimum": 0, "maximum": 100}}),
                Handler::SessionsSearch => {
                    schema["properties"] = json!({"query": {"type": "string"}, "harness": {"type": "string", "enum": ["claude", "codex", "antigravity"]}, "limit": {"type": "integer", "minimum": 0, "maximum": 50}});
                    schema["required"] = json!(["query"]);
                }
                Handler::SessionsRead => {
                    schema["properties"] = json!({"session_id": {"type": "string"}, "from": {"type": "integer", "minimum": 0}, "to": {"type": "integer", "minimum": 0}, "max_bytes": {"type": "integer", "minimum": 1, "maximum": 65536}});
                    schema["required"] = json!(["session_id"]);
                }
                _ => {}
            }
            json!({
                "name": name,
                "description": description,
                "inputSchema": schema,
                "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
            })
        })
        .collect();
    for def in oversight_defs {
        if def["name"].as_str() != Some("keel_workers") {
            tools.push(def);
        }
    }
    tools.extend(crate::mcp_write::tool_definitions());
    tools
}

fn tool_result(call: Call<'_>, config: Option<&Path>) -> Result<Value, RpcError> {
    let arguments = call.arguments.unwrap_or_default();
    if crate::mcp_oversight::handles(call.name) {
        let defs = crate::mcp_oversight::tool_definitions();
        let def = defs
            .iter()
            .find(|item| item["name"] == call.name)
            .ok_or(METHOD_NOT_FOUND)?;
        validate_against_schema(&def["inputSchema"], &arguments)?;
        let fleet = match config {
            Some(path) => match keel::schema::load(path) {
                Ok(fleet) => Some(fleet),
                Err(_) => {
                    return Ok(json!({
                        "content": [{"type": "text", "text": json!({"error": "Diagnostic unavailable"}).to_string()}],
                        "isError": true
                    }));
                }
            },
            None => None,
        };
        let ctx = crate::mcp_oversight::ReadContext {
            workspace_root: None,
            projects: Box::new(project_oversight_projects),
            skills: Box::new(project_oversight_skills),
            workers: Box::new(crate::worker_roster),
            traces_list: Box::new(|fleet, limit, host| {
                let mut list = crate::traces::list_traces(fleet, limit, None);
                if let Some(host) = host
                    && let Some(rows) = list["traces"].as_array_mut()
                {
                    rows.retain(|row| row["host"].as_str() == Some(host));
                }
                Ok(list)
            }),
            traces_show: Box::new(crate::traces::get_trace_story),
            health_summary: Box::new(|fleet| project_oversight_health(fleet, config)),
        };
        return Ok(
            match crate::mcp_oversight::dispatch(
                &ctx,
                fleet.as_ref(),
                call.name,
                &Value::Object(arguments),
            ) {
                Ok(value) => {
                    json!({"content": [{"type": "text", "text": value.to_string()}], "isError": false})
                }
                Err(error) => json!({
                    "content": [{"type": "text", "text": json!({"error": crate::jobs::redact(&format!("{error:#}"))}).to_string()}],
                    "isError": true
                }),
            },
        );
    }
    if crate::mcp_write::handles(call.name) {
        let defs = crate::mcp_write::tool_definitions();
        let def = defs
            .iter()
            .find(|item| item["name"] == call.name)
            .ok_or(METHOD_NOT_FOUND)?;
        validate_against_schema(&def["inputSchema"], &arguments)?;
        let Ok(state_dir) = crate::jobs::state_dir() else {
            return Ok(json!({
                "content": [{"type": "text", "text": json!({"error": "State directory unavailable"}).to_string()}],
                "isError": true
            }));
        };
        let state_for_ready = state_dir.clone();
        let config_for_ready = config.map(Path::to_path_buf);
        let state_for_plan = state_dir.clone();
        let state_for_confirm = state_dir.clone();
        let ctx = crate::mcp_write::WriteContext {
            state_dir,
            read_readiness: Box::new(move || {
                crate::read_admission_readiness(&state_for_ready, config_for_ready.as_deref())
            }),
            list_actions: Box::new(action_catalog),
            plan_action: Box::new(move |action_id, params| {
                action_plan(config, &state_for_plan, action_id, params)
            }),
            confirm_action: Box::new(move |plan_id| {
                action_confirm(config, &state_for_confirm, plan_id)
            }),
            redact: Box::new(crate::jobs::redact),
        };
        return Ok(
            match crate::mcp_write::dispatch(&ctx, call.name, &Value::Object(arguments)) {
                Ok(value) => {
                    json!({"content": [{"type": "text", "text": value.to_string()}], "isError": false})
                }
                Err(error) => json!({
                    "content": [{"type": "text", "text": json!({"error": crate::jobs::redact(&format!("{error:#}"))}).to_string()}],
                    "isError": true
                }),
            },
        );
    }

    let Some((_, _, handler)) = TOOLS.iter().find(|(name, _, _)| *name == call.name) else {
        return Err(METHOD_NOT_FOUND);
    };

    let mut buffer = Vec::new();
    let options = crate::Options {
        config: config.map(Path::to_path_buf),
        json: true,
    };
    let mut arguments = arguments;
    if matches!(
        handler,
        Handler::SessionsList | Handler::SessionsSearch | Handler::SessionsRead
    ) {
        if let Some(def) = tools_list_entries()
            .iter()
            .find(|item| item["name"] == call.name)
        {
            validate_against_schema(&def["inputSchema"], &arguments)?;
        }
        let value = Value::Object(arguments);
        let home = crate::sessions::home().map_err(|_| INVALID_PARAMS)?;
        let result = match handler {
            Handler::SessionsList => {
                let args: SessionListArgs =
                    serde_json::from_value(value).map_err(|_| INVALID_PARAMS)?;
                crate::sessions::list(
                    &home,
                    args.harness.as_deref(),
                    args.since.as_deref(),
                    args.limit.unwrap_or(20),
                )
                .and_then(|rows| serde_json::to_string(&rows).map_err(Into::into))
            }
            Handler::SessionsSearch => {
                let args: SessionSearchArgs =
                    serde_json::from_value(value).map_err(|_| INVALID_PARAMS)?;
                crate::sessions::search(
                    &home,
                    &args.query,
                    args.harness.as_deref(),
                    args.limit.unwrap_or(10),
                )
                .and_then(|rows| serde_json::to_string(&rows).map_err(Into::into))
            }
            Handler::SessionsRead => {
                let args: SessionReadArgs =
                    serde_json::from_value(value).map_err(|_| INVALID_PARAMS)?;
                crate::sessions::read(
                    &home,
                    &args.session_id,
                    args.from.unwrap_or(0),
                    args.to,
                    args.max_bytes.unwrap_or(32768),
                )
                .and_then(|rows| serde_json::to_string(&rows).map_err(Into::into))
            }
            _ => unreachable!(),
        };
        return Ok(match result {
            Ok(text) => json!({"content": [{"type": "text", "text": text}], "isError": false}),
            Err(error) => {
                json!({"content": [{"type": "text", "text": json!({"error": format!("{error:#}")}).to_string()}], "isError": true})
            }
        });
    }
    let result = match handler {
        Handler::SwapWorkloads => {
            let host = match arguments.remove("host_id") {
                None => None,
                Some(Value::String(id))
                    if !id.is_empty()
                        && id.len() <= 128
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) =>
                {
                    Some(id)
                }
                _ => return Err(INVALID_PARAMS),
            };
            if !arguments.is_empty() {
                return Err(INVALID_PARAMS);
            }
            let result = match host {
                None => swap::report(),
                Some(id) => swap::configured_report(config.ok_or(INVALID_PARAMS)?, &id),
            };
            return Ok(
                json!({"content":[{"type":"text","text":result.to_string()}],"isError":false}),
            );
        }
        Handler::Diagnostic(run) if arguments.is_empty() => run(options, &mut buffer),
        Handler::Advisor => {
            let local_only = match arguments.remove("local_only") {
                None => false,
                Some(Value::Bool(value)) => value,
                _ => return Err(INVALID_PARAMS),
            };
            if !arguments.is_empty() {
                return Err(INVALID_PARAMS);
            }
            crate::advise::run(options, local_only, false, &mut buffer)
        }
        Handler::FleetSyncPlan => {
            let include = match arguments.remove("include_profiles") {
                None => true,
                Some(Value::Bool(value)) => value,
                _ => return Err(INVALID_PARAMS),
            };
            if !arguments.is_empty() {
                return Err(INVALID_PARAMS);
            }
            // A partial preview is a successful tool call. Only the redacted
            // projection may cross this boundary, including for unavailable peers.
            let (text, failed) = match crate::fleet_sync::agent_plan(config, include) {
                Ok(plan) => (plan.to_string(), false),
                Err(_) => (
                    json!({"error":"Fleet preview unavailable"}).to_string(),
                    true,
                ),
            };
            return Ok(json!({"content":[{"type":"text","text":text}],"isError":failed}));
        }
        Handler::PatchLoops => {
            if !arguments.is_empty() {
                return Err(INVALID_PARAMS);
            }
            let as_of_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| {
                    i64::try_from(d.as_secs())
                        .unwrap_or(0)
                        .saturating_mul(1_000)
                })
                .unwrap_or(0);
            let report = keel::patch_loop::collect_report(
                None,
                as_of_ms,
                &keel::patch_loop::PatchLoopConfig::default(),
            );
            let redacted = keel::patch_loop::redact_for_mcp(&report, b"keel-mcp-redaction-key");
            return Ok(
                json!({"content":[{"type":"text","text":redacted.to_string()}],"isError":false}),
            );
        }
        Handler::Diagnostic(_) | Handler::OversightWorkers => return Err(INVALID_PARAMS),
        Handler::SessionsList | Handler::SessionsSearch | Handler::SessionsRead => {
            return Err(INVALID_PARAMS);
        }
    };
    let (text, is_error) = match result {
        Ok(code) => {
            let report = serde_json::from_slice(&buffer)
                .map_err(|_| RpcError(-32603, "Invalid tool output"))?;
            (
                diagnostic_projection(call.name, &report).to_string(),
                code != ExitCode::SUCCESS,
            )
        }
        Err(_) => (json!({"error": "Diagnostic unavailable"}).to_string(), true),
    };
    Ok(json!({"content": [{"type": "text", "text": text.trim_end()}], "isError": is_error}))
}

fn dispatch(
    method: &str,
    params: Option<&Value>,
    config: Option<&Path>,
) -> Result<Value, RpcError> {
    if params.is_some_and(|params| !params.is_object()) {
        return Err(INVALID_PARAMS);
    }

    match method {
        "initialize" => {
            let requested = params
                .and_then(|params| params.get("protocolVersion"))
                .and_then(Value::as_str)
                .ok_or(INVALID_PARAMS)?;
            let version = match requested {
                "2024-11-05" | "2025-06-18" => requested,
                _ => PROTOCOL,
            };
            Ok(json!({
                "protocolVersion": version,
                "serverInfo": {"name": "keel", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"tools": {}},
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => {
            if params.is_some_and(|params| params.get("cursor").is_some()) {
                return Err(INVALID_PARAMS);
            }
            Ok(json!({"tools": tools_list_entries()}))
        }
        "tools/call" => {
            let params = params.ok_or(INVALID_PARAMS)?;
            if params
                .get("arguments")
                .is_some_and(|value| !value.is_object())
            {
                return Err(INVALID_PARAMS);
            }
            let call = Call::deserialize(params).map_err(|_| INVALID_PARAMS)?;
            tool_result(call, config)
        }
        _ => Err(METHOD_NOT_FOUND),
    }
}

fn response(line: &[u8], config: Option<&Path>) -> Option<Value> {
    if line.len() > MESSAGE_BYTES {
        return Some(PARSE_ERROR.response(&Value::Null));
    }
    let Ok(request) = serde_json::from_slice::<Value>(line) else {
        return Some(PARSE_ERROR.response(&Value::Null));
    };
    let id = request.get("id");
    if let Some(method) = request.get("method").and_then(Value::as_str)
        && request.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && id.is_none_or(|id| id.is_string() || id.is_i64() || id.is_u64())
    {
        // No notification runs a diagnostic or writes a response.
        return id.map(|id| match dispatch(method, request.get("params"), config) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => error.response(id),
        });
    }
    Some(INVALID_REQUEST.response(&Value::Null))
}

pub fn run(options: Options, mut input: impl BufRead, out: &mut impl Write) -> Result<ExitCode> {
    let mut line = Vec::new();
    loop {
        line.clear();
        // Space for a delimiter and one overflow byte after the payload.
        let read =
            io::Read::take(&mut input, (MESSAGE_BYTES + 2) as u64).read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(ExitCode::SUCCESS);
        }
        if let Some(payload) = line.strip_suffix(b"\n") {
            line.truncate(payload.len());
        } else if line.len() > MESSAGE_BYTES {
            input.skip_until(b'\n')?;
        }
        if let Some(message) = response(&line, options.config.as_deref()) {
            serde_json::to_writer(&mut *out, &message)?;
            writeln!(out)?;
            out.flush()?;
        }
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn housekeep_projection_groups_build_outputs_without_paths() {
        let output = |status: &str, bytes: u64, size_coverage: &str| {
            json!({"path": "/home/fixture-private/app/target", "project_root": "/home/fixture-private/app",
                "status": status, "bytes": bytes, "size_coverage": size_coverage})
        };
        let report = json!({"build_outputs": [
            output("idle", 10, "complete"),
            output("idle", 5, "complete"),
            output("active", 7, "timed_out"),
            output("fixture-private-status", 1, "complete"),
        ]});
        let projected = diagnostic_projection("keel_housekeep", &report);
        let groups = &projected["build_outputs_by_status"];
        assert_eq!(
            groups["idle"],
            json!({"count": 2, "bytes": 15, "size_complete": true})
        );
        assert_eq!(
            groups["active"],
            json!({"count": 1, "bytes": 7, "size_complete": false})
        );
        assert_eq!(groups["recent"]["count"], 0);
        assert!(!projected.to_string().contains("fixture-private"));
        let missing = diagnostic_projection("keel_housekeep", &json!({}));
        assert!(missing["build_outputs_by_status"].is_null());
    }

    #[test]
    fn mcp_swap_workloads_accepts_reads_and_rejects_apply() {
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"keel_swap_workloads\",\"arguments\":{}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"keel_swap_workloads\",\"arguments\":{\"apply\":true}}}\n",
        );
        let mut output = Vec::new();
        assert_eq!(
            run(Options { config: None }, input.as_bytes(), &mut output).unwrap(),
            ExitCode::SUCCESS
        );
        let rows: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let tool = rows[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "keel_swap_workloads")
            .unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        let result: Value =
            serde_json::from_str(rows[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(result["scope"], "local");
        assert_eq!(result["source"], "linux_cgroup_v2");
        assert_eq!(rows[2]["error"]["code"], -32602);
    }

    #[test]
    fn admission_projection_preserves_stopped_flags() {
        for stopped in [false, true] {
            let governor =
                json!({"state": if stopped { "RED" } else { "GREEN" }, "stopped":stopped});
            assert_eq!(
                diagnostic_projection("keel_governor_status", &governor)["stopped"],
                stopped
            );
            assert_eq!(
                diagnostic_projection(
                    "keel_advise",
                    &json!({"fleet_health":{"governor":governor}})
                )["fleet_health"]["governor"]["stopped"],
                stopped
            );
            assert_eq!(
                diagnostic_projection(
                    "keel_doctor",
                    &json!({"checks":[{"id":"governor", "governor":governor}]})
                )["checks"][0]["stopped"],
                stopped
            );
        }
    }

    #[test]
    fn doctor_projection_preserves_tailscale_failure_and_redacts_details() {
        let private = "fixture-private-host /fixture/private sk-fixture-token";
        let result = diagnostic_projection(
            "keel_doctor",
            &json!({"host": private, "outcome": "fail", "checks": [
                {"id": "tailscale", "outcome": "fail", "detail": private, "fix_hint": private},
                {"id": private, "outcome": "warn", "detail": private, "fix_hint": private}
            ]}),
        );
        assert_eq!(
            result,
            json!({"outcome": "fail", "checks": [
                {"id": "tailscale", "outcome": "fail"}, {"id": null, "outcome": "warn"}
            ]})
        );
    }

    #[test]
    fn advisor_projection_preserves_tool_comparison_outcomes() {
        for (status, expected) in [
            ("insufficient_hosts", json!("insufficient_hosts")),
            ("compared", json!("compared")),
            ("fixture-private-value", Value::Null),
        ] {
            let report = json!({"drift": {"tools": {"status": status}}});
            let projected = diagnostic_projection("keel_advise", &report);
            assert_eq!(projected["drift"]["tools"]["status"], expected);
        }
    }

    #[test]
    fn decision_projection_types_structured_fields_and_drops_their_text() {
        let line = "fixture-private-name sk-fixture-token";
        let projected = diagnostic_projection(
            "keel_decisions",
            &json!({"items": [
                {"source": "keel_worker", "severity": "urgent", "priority": "p0",
                 "context": line, "about": line, "allow_free_text": true,
                 "asked_utc": "2026-12-20T10:00:00+02:00",
                 "worker_ref": {"host": line, "worker_id": line},
                 "recommendation": {"text": line},
                 "options": [{"id": line, "label": line, "kind": "reply", "reply_text": line},
                             {"id": "b", "label": line, "kind": line}],
                 "evidence": {"derived_from": ["lifecycle", line], "complete": false}},
                {"source": "keel_job", "severity": "info", "priority": line, "asked_utc": line}
            ]}),
        );
        let first = &projected["items"][0];
        assert_eq!(first["source"], "keel_worker");
        assert_eq!(first["priority"], "p0");
        assert_eq!(first["asked_utc"], "2026-12-20T08:00:00Z");
        assert_eq!(first["option_kinds"], json!(["reply", null]));
        assert_eq!(first["has_recommendation"], true);
        assert_eq!(first["allow_free_text"], true);
        assert_eq!(
            first["evidence"],
            json!({"derived_from": ["lifecycle", null], "complete": false})
        );
        // A legacy item keeps the old shape with empty structured fields.
        let legacy = &projected["items"][1];
        assert!(legacy["priority"].is_null() && legacy["asked_utc"].is_null());
        assert!(legacy["evidence"].is_null());
        assert_eq!(legacy["option_kinds"], json!([]));
        assert!(!projected.to_string().contains("fixture-private"));
    }

    #[test]
    fn diagnostic_projection_copies_only_typed_observations_and_known_labels() {
        let line = "fixture-private-name /fixture/private sk-fixture-token";
        let decisions = diagnostic_projection(
            "keel_decisions",
            &json!({
                "total": 1,
                "pressure_coverage": [{"host": line, "status": "timed_out"}],
                "items": [{"host": line, "id": line, "title": line, "why": line,
                    "action_params": {"path": line}, "command_hint": line,
                    "source": "keel_host_pressure", "severity": "urgent", "category": line}]
            }),
        );
        assert_eq!(
            decisions["pressure_coverage"],
            json!([{"status":"timed_out"}])
        );
        assert_eq!(decisions["items"][0]["severity"], "urgent");
        assert!(decisions["items"][0]["category"].is_null());
        assert!(!decisions.to_string().contains("fixture-private"));
        let status = diagnostic_projection(
            "keel_status",
            &json!({
                "hosts": [{"id": line, "data": {"hostname": line, "metrics": {
                    "swap_used_bytes": null,
                    "swap_attribution": {"cause": "active_pressure", "summary": line,
                        "top_processes": [{"pid": 77773, "command": line}]}
                }}}]
            }),
        );
        let metrics = &status["hosts"][0]["metrics"];
        assert!(metrics["swap_used_bytes"].is_null());
        assert_eq!(metrics["swap_attribution"]["cause"], "active_pressure");
        assert!(!status.to_string().contains("fixture-private"));
        assert!(!status.to_string().contains("77773"));

        let workers = diagnostic_projection(
            "keel_workers",
            &json!({
                "total_workers": 2,
                "working": 1,
                "idle": 1,
                "hosts_probed": 2,
                "hosts_unavailable": [line],
                "workers": [{
                    "host": line,
                    "pid": 77773,
                    "harness": "codex",
                    "state": "working",
                    "cpu_percent": 42.5,
                    "rss_mb": 256,
                    "worktree": line,
                    "branch": line,
                    "summary": line,
                    "current_action": line,
                    "last_tool": line,
                }]
            }),
        );
        assert_eq!(workers["total_workers"], 2);
        assert_eq!(workers["hosts_unavailable_count"], 1);
        assert_eq!(workers["workers"][0]["harness"], "codex");
        assert_eq!(workers["workers"][0]["state"], "working");
        assert!(!workers.to_string().contains("fixture-private"));
        assert!(!workers.to_string().contains("77773"));

        let proposals = diagnostic_projection(
            "keel_proposals",
            &json!({
                "has_evidence_dir": true,
                "audit_events_count": 3,
                "experiments": [{"id": line, "title": line}],
                "proposals": [
                    {
                        "id": line,
                        "proposal_hash": line,
                        "origin": "benchmark",
                        "risk_tier": "review",
                        "status": "applied",
                        "case": line,
                        "summary": line,
                        "affected_items": [line],
                        "max_microdollars_per_attempt": 500,
                        "baseline_sha256": line,
                        "change_sha256": line,
                        "evidence_digest": line,
                        "decision_history": [{"action": "apply", "owner": line, "target": line}],
                        "cli_commands": {"apply": line}
                    },
                    {
                        "id": line,
                        "origin": "housekeep",
                        "risk_tier": "tier2",
                        "status": line,
                        "decision_history": []
                    }
                ]
            }),
        );
        assert_eq!(proposals["has_evidence_dir"], true);
        assert_eq!(proposals["proposal_count"], 2);
        assert_eq!(proposals["experiment_count"], 1);
        assert_eq!(proposals["audit_events_count"], 3);
        assert_eq!(proposals["by_status"]["applied"], 1);
        assert!(proposals["proposals"][1]["status"].is_null());
        assert!(!proposals.to_string().contains("fixture-private"));
    }

    #[cfg(feature = "ui")]
    #[test]
    fn k18_mcp_tool_counts_action_tiers_exclusions_and_docs_stay_aligned() {
        let tools = tools_list_entries();
        assert_eq!(
            tools.len(),
            25,
            "MCP tool count must match approved specs (incl. Spec 52 keel_patch_loops)"
        );
        let read_only = tools
            .iter()
            .filter(|tool| tool["annotations"]["readOnlyHint"] == true)
            .count();
        let destructive: Vec<_> = tools
            .iter()
            .filter(|tool| tool["annotations"]["destructiveHint"] == true)
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(read_only, 21);
        assert_eq!(destructive, ["keel_action_apply"]);

        let propose_count = tools
            .iter()
            .filter(|t| {
                matches!(
                    t["name"].as_str(),
                    Some("keel_propose_decision" | "keel_propose_method_update")
                )
            })
            .count();
        let act_count = tools
            .iter()
            .filter(|t| {
                matches!(
                    t["name"].as_str(),
                    Some("keel_action_catalog" | "keel_action_plan" | "keel_action_apply")
                )
            })
            .count();
        let read_band = tools.len() - propose_count - act_count;
        assert_eq!((read_band, propose_count, act_count), (20, 2, 3));

        let catalog = crate::actions::catalog();
        let all_actions = catalog.as_array().unwrap();
        assert_eq!(all_actions.len(), 37);
        for (id, tier) in [
            ("notifications.configure", "confirm"),
            ("notifications.test", "preview"),
        ] {
            let action = all_actions
                .iter()
                .find(|action| action["action_id"] == id)
                .unwrap();
            assert_eq!(action["tier"], tier, "{id}");
            assert_eq!(crate::actions::action_meta(id).0, tier, "{id}");
        }

        let state_dir = std::env::temp_dir().join(format!(
            "keel-k18-{}-{}",
            std::process::id(),
            crate::jobs::new_id().unwrap()
        ));
        std::fs::create_dir_all(&state_dir).unwrap();
        let ctx = crate::mcp_write::WriteContext {
            state_dir: state_dir.clone(),
            read_readiness: Box::new(|| {
                Ok(crate::mcp_write::ReadinessSnapshot {
                    governor_state: "GREEN".into(),
                    allow_background_spawns: true,
                    control_paused: false,
                    control_block_new: false,
                    control_revoke_l3: false,
                    reasons: vec![],
                })
            }),
            list_actions: Box::new(|| Ok(catalog.clone())),
            plan_action: Box::new(|_, _| anyhow::bail!("must not plan")),
            confirm_action: Box::new(|_| anyhow::bail!("must not confirm")),
            redact: Box::new(|s| s.to_owned()),
        };

        let listed = crate::mcp_write::dispatch(&ctx, "keel_action_catalog", &json!({})).unwrap();
        let mcp_actions = listed["actions"].as_array().unwrap();
        assert_eq!(mcp_actions.len(), 16);
        let mut immediate = 0usize;
        let mut preview = 0usize;
        let mut confirm = 0usize;
        let mut mcp_ids = std::collections::BTreeSet::new();
        for item in mcp_actions {
            let id = item["action_id"].as_str().unwrap();
            let (tier, _) = crate::actions::action_meta(id);
            assert_eq!(item["tier"], tier, "{id}");
            match tier {
                "immediate" => immediate += 1,
                "preview" => preview += 1,
                "confirm" => confirm += 1,
                other => panic!("unexpected tier {other} for {id}"),
            }
            mcp_ids.insert(id.to_owned());
        }
        assert_eq!((immediate, preview, confirm), (4, 8, 4));

        let excluded = [
            "tracing.auth_init",
            "fleet.deploy_self",
            "fleet.deploy_self_release",
            "host.onboard",
            "host.tune_resources",
            "account.refresh_token",
            "account.guided_auth",
            "setup.tracing",
            "setup.schedules",
            "setup.method_root",
            "retro.run",
            "retro.dataset",
            "backpass.run",
            "security.bootstrap",
            "backpass.dataset",
            "project.evaluate",
            "job.dispatch",
            "notifications.configure",
            "notifications.test",
            "benchmark.prepare",
            "benchmark.run",
        ];
        assert_eq!(excluded.len(), 21);
        let all_ids: std::collections::BTreeSet<_> = all_actions
            .iter()
            .map(|action| action["action_id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(all_ids.len(), all_actions.len(), "duplicate action IDs");
        let covered_ids = mcp_ids
            .iter()
            .cloned()
            .chain(excluded.iter().map(|id| (*id).to_owned()))
            .collect();
        assert_eq!(all_ids, covered_ids, "MCP coverage must match the catalog");
        for id in excluded.into_iter().chain(["network.sample"]) {
            assert!(!mcp_ids.contains(id), "{id} must stay excluded from MCP");
            let err = crate::mcp_write::dispatch(
                &ctx,
                "keel_action_plan",
                &json!({"action_id": id, "params": {}}),
            )
            .unwrap_err();
            assert_eq!(err.to_string(), "action_not_allowed", "{id}");
        }
        let _ = std::fs::remove_dir_all(&state_dir);

        let cli_ref = include_str!("../docs/cli-reference.md");
        let readme = include_str!("../README.md");
        let skill = include_str!("../SKILL.md");
        let context_doc = include_str!("../docs/context.md");
        for snippet in [
            "**25 tools**",
            "**20 Read**",
            "**21 tools read-only**",
            "`keel_swap_workloads`",
            "`keel_patch_loops`",
            "Capability Matrix: MCP vs Studio vs CLI",
            "16 of 37",
            "Studio / Loopback-Only Actions (21)",
            "`notifications.configure` | `confirm`",
            "`notifications.test` | `preview`",
        ] {
            assert!(cli_ref.contains(snippet), "cli-reference missing {snippet}");
        }
        for id in excluded {
            assert!(cli_ref.contains(id), "cli-reference missing {id}");
        }
        assert!(readme.contains("25 Model Context Protocol (MCP) tools"));
        assert!(readme.contains("| **Read** | 20 |"));
        assert!(skill.contains("has 25 tools"));
        assert!(skill.contains("21 are read-only (20 Read tools and `keel_action_catalog`)"));
        assert!(context_doc.contains("25 tools"));
    }
}
