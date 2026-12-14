//! A deterministic read contract for operator attention across Keel sources.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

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
}

#[derive(Clone, Serialize)]
pub struct Report {
    pub generated_utc: String,
    pub total: usize,
    pub urgent: usize,
    pub warnings: usize,
    pub items: Vec<Item>,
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

fn hold_path(fleet: Option<&Fleet>) -> Option<(String, PathBuf)> {
    let home = sessions::home().ok()?;
    let configured = fleet.and_then(|fleet| {
        fleet.hosts.iter().find_map(|(id, host)| {
            if !matches!(host.connection, Connection::Local {}) {
                return None;
            }
            host.firstmate_checkout
                .as_ref()
                .map(|path| (id.clone(), path.clone()))
        })
    });
    let (host, path) =
        configured.unwrap_or_else(|| ("local".into(), "~/workspace/firstmate".into()));
    let checkout = if let Some(relative) = path.strip_prefix("~/") {
        home.join(relative)
    } else {
        PathBuf::from(path)
    };
    Some((host, checkout.join("data/backlog.md")))
}

fn holds(fleet: Option<&Fleet>) -> Vec<Item> {
    let Some((host, path)) = hold_path(fleet) else {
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
            })
        })
        .take(20)
        .collect()
}

fn severity_rank(severity: &str) -> u8 {
    match severity {
        "urgent" => 0,
        "warning" => 1,
        _ => 2,
    }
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
    }]
}

pub(crate) fn host_pressure_items(
    hosts: &[(&str, &probe::Metrics, &schema::Resources)],
    config_path: Option<&Path>,
) -> Vec<Item> {
    let config_flag = config_path.and_then(|path| {
        path.to_str()
            .map(|text| format!(" --config {}", crate::process::shell_word(text)))
    });
    let config_suffix = config_flag.as_deref().unwrap_or_default();
    let mut items = Vec::new();
    for &(host_id, metrics, policy) in hosts {
        let swap_bytes = metrics.swap_used_bytes;
        let attribution = metrics.swap_attribution.as_ref();
        let active = attribution.is_some_and(|attr| attr.cause == "active_pressure");
        if !active
            && !swap_bytes.is_some_and(|bytes| bytes > u64::from(policy.max_swap_mb) * schema::MIB)
        {
            continue;
        }
        let swap_gib = swap_bytes.map_or_else(
            || "unknown".to_owned(),
            |bytes| format!("{:.2} GiB", bytes as f64 / schema::GIB as f64),
        );
        let severity =
            if active || swap_bytes.is_some_and(|bytes| bytes > policy.critical_swap_bytes()) {
                "urgent"
            } else {
                "warning"
            };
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
                            "Review sampled holder PID {} ({}); recheck with `keel governor status{config_suffix} --json`",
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
        items.push(Item {
            id: format!("host_swap:{host_id}"),
            source: "keel_host_pressure",
            severity,
            category: "merge_infra",
            host: host_id.to_owned(),
            title: jobs::redact(&title),
            why: jobs::redact(&why),
            command_hint: Some(jobs::redact(&command_hint)),
            action_id: None,
            action_params: json!({}),
            pressure_cause: attribution.map(|attr| attr.cause),
        });
    }
    items
}

pub fn collect(fleet: Option<&Fleet>) -> Report {
    let include_tools = fleet.is_some_and(crate::component::has_sibling_lock);
    collect_with_reports(fleet, &crate::diagnostic_reports(fleet, include_tools))
}

pub(crate) fn collect_with_reports(
    fleet: Option<&Fleet>,
    reports: &[crate::HostReport<probe::System>],
) -> Report {
    let mut items = Vec::new();
    if let Ok(state) = jobs::state_dir()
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
            });
        }
    }
    items.extend(holds(fleet));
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
    items.extend(host_pressure_items(&host_metrics, config_path));
    let tracing_health = fleet.and_then(crate::tracing::probe_health);
    items.extend(tracing_health_items(tracing_health.as_ref(), config_path));
    if let Some(fleet) = fleet {
        items.extend(crate::component::decision_items(fleet, reports));
    }
    if let Ok(value) = loop_engine::list_read_only()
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
                why: if profile.floor_untrusted {
                    "Quota floor is untrusted because its evidence is stale.".into()
                } else if profile.path_drift {
                    "Declared profile path is missing while an alternate exists.".into()
                } else if profile.pak_drifted {
                    "Agent Kit instructions are missing or drifted.".into()
                } else if !profile.trace_aligned {
                    "Tracing configuration is not aligned.".into()
                } else {
                    "Profile sign-in needs operator attention.".into()
                },
                command_hint: profile.recovery_command.clone(),
                action_id: None,
                action_params: json!({}),
                pressure_cause: None,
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
            });
        }
    }
    rank(report);
}

fn rank(report: &mut Report) {
    let items = &mut report.items;
    items.sort_by(|left, right| {
        severity_rank(left.severity)
            .cmp(&severity_rank(right.severity))
            .then(left.id.cmp(&right.id))
    });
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
    fn severity_order_is_stable() {
        assert!(severity_rank("urgent") < severity_rank("warning"));
        assert!(severity_rank("warning") < severity_rank("info"));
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
        let items = host_pressure_items(
            &[
                ("healthy", &healthy, &policy),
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
}
