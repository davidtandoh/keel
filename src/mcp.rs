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
    config: Option<PathBuf>,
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
    SessionsList,
    SessionsSearch,
    SessionsRead,
}

const TOOLS: &[(&str, &str, Handler)] = &[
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
                        &["dirty_worktree", "process_holder", "stateful_db_compaction"],
                    )
                })
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            json!({
                "mode": label(&report["mode"], &["dry_run", "apply"]),
                "tier": label(&report["tier"], &["observe", "safe"]),
                "coverage": label(&report["coverage"], &["complete", "truncated", "timed_out", "unknown"]),
                "pressure_cause": cause(&report["pressure_cause"]),
                "elapsed_ms": report["elapsed_ms"].as_u64(),
                "estimated_reclaimable_bytes": report["estimated_reclaimable_bytes"].as_u64(),
                "reclaimed_bytes": report["reclaimed_bytes"].as_u64(),
                "candidate_count": report["candidates"].as_array().map(Vec::len),
                "refusal_count": report["refusals"].as_array().map(Vec::len),
                "tier2_proposal_count": report["tier2_proposals"].as_array().map(Vec::len),
                "categories": rows(&report["categories"], |cat| json!({
                    "category": label(&cat["category"], &["regenerable_caches", "unowned_worktrees", "scratch_clones", "expired_leases", "cold_swap_holders", "tracing_stores"]),
                    "coverage": label(&cat["coverage"], &["complete", "truncated", "timed_out", "unknown"]),
                    "candidate_count": cat["candidate_count"].as_u64(),
                    "estimated_reclaimable_bytes": cat["estimated_reclaimable_bytes"].as_u64(),
                    "reclaimed_bytes": cat["reclaimed_bytes"].as_u64(),
                })),
                "refusal_reasons": refusal_reasons,
                "tier2_categories": tier2_categories,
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
            "checks": rows(&report["checks"], |check| json!({
                "id": label(&check["id"], &["host_probe", "fleet_config", "git", "ssh", "gh",
                    "firstmate", "omnigent", "agent_cli", "tailscale", "free_disk", "swap", "memory_pressure",
                    "governor", "spotlight", "component_pins"]),
                "outcome": label(&check["outcome"], &["pass", "warn", "fail"])
            }))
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
                    "coordinator_hold", "keel_host_pressure", "keel_loop"]),
                "severity": label(&item["severity"], &["urgent", "warning", "info"]),
                "pressure_cause": cause(&item["pressure_cause"]),
                "category": label(&item["category"], &["credentials", "quota_spend", "merge_infra",
                    "irreversible", "product_ambiguity", "circuit_breaker"])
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

fn tool_result(call: Call<'_>, config: Option<&Path>) -> Result<Value, RpcError> {
    let Some((_, _, handler)) = TOOLS.iter().find(|(name, _, _)| *name == call.name) else {
        return Err(METHOD_NOT_FOUND);
    };

    let mut buffer = Vec::new();
    let options = crate::Options {
        config: config.map(Path::to_path_buf),
        json: true,
    };
    let mut arguments = call.arguments.unwrap_or_default();
    if matches!(
        handler,
        Handler::SessionsList | Handler::SessionsSearch | Handler::SessionsRead
    ) {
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
        Handler::Diagnostic(_) => return Err(INVALID_PARAMS),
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
            let tools: Vec<_> = TOOLS
                .iter()
                .map(|(name, description, handler)| {
                    let mut schema = json!({"type": "object", "additionalProperties": false});
                    if matches!(handler, Handler::Advisor) {
                        schema["properties"] = json!({
                            "local_only": {"type": "boolean", "default": false, "description": "Skip SSH and cross-host tool comparison."}
                        });
                    }
                    match handler {
                        Handler::SessionsList => schema["properties"] = json!({"harness": {"type":"string","enum":["claude","codex","antigravity"]}, "since":{"type":"string"}, "limit":{"type":"integer","minimum":0,"maximum":100}}),
                        Handler::SessionsSearch => { schema["properties"] = json!({"query":{"type":"string"}, "harness": {"type":"string","enum":["claude","codex","antigravity"]}, "limit":{"type":"integer","minimum":0,"maximum":50}}); schema["required"] = json!(["query"]); },
                        Handler::SessionsRead => { schema["properties"] = json!({"session_id":{"type":"string"}, "from":{"type":"integer","minimum":0}, "to":{"type":"integer","minimum":0}, "max_bytes":{"type":"integer","minimum":1,"maximum":65536}}); schema["required"] = json!(["session_id"]); },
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
            Ok(json!({"tools": tools}))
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
    }
}
