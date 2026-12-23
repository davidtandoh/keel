//! Pure Sans-I/O event derivation, grace delays, cooldown, quiet hours, and routing.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{
    DeliveryOutcome, EvidenceSource, FleetCoverage, NotificationChannel, NotificationChannelConfig,
    NotificationChannelKind, NotificationEvent, NotificationKind, NotificationReceipt,
    NotificationRole, NotificationSeverity, NotificationSubject, Notifications, OS_DESKTOP_TIMEOUT,
    QuietHoursConfig, WEBHOOK_TIMEOUT, build_receipt, event_id, redact_host_summary,
    redact_identifier,
};
use crate::workers::LifecycleState;

pub const MAX_ACTIVE_KEYS: usize = 512;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerSnapshot {
    pub host: String,
    pub worker_id: String,
    pub project: Option<String>,
    pub lifecycle: LifecycleState,
    pub probe_complete: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopSnapshot {
    pub host: String,
    pub lane_id: String,
    pub project: Option<String>,
    /// Normalized phase: `active`, `awaiting_human`, `awaiting_quota`, `complete`, `circuit_breaker`, `paused`.
    pub phase: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobSnapshot {
    pub host: String,
    pub job_id: String,
    pub kind: String,
    /// `queued`, `running`, `succeeded`, `failed`, `cancelled`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reap_reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookBlockSnapshot {
    pub host: String,
    pub block_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmergencyStopSnapshot {
    pub host: String,
    pub paused: bool,
    pub block_new: bool,
    pub revoke_l3: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSnapshot {
    pub host: String,
    pub proposal_id: String,
    pub summary: String,
    pub source: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostHealthSnapshot {
    pub host: String,
    /// `green`, `yellow`, `red`, `unknown`.
    pub governor_state: String,
    #[serde(default)]
    pub critical_security_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostReachabilitySnapshot {
    pub host: String,
    pub reachable: bool,
    #[serde(default)]
    pub stale: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitorSnapshot {
    #[serde(default)]
    pub workers: Vec<WorkerSnapshot>,
    #[serde(default)]
    pub loops: Vec<LoopSnapshot>,
    #[serde(default)]
    pub jobs: Vec<JobSnapshot>,
    #[serde(default)]
    pub hook_blocks: Vec<HookBlockSnapshot>,
    #[serde(default)]
    pub emergency_stops: Vec<EmergencyStopSnapshot>,
    #[serde(default)]
    pub approvals: Vec<ApprovalSnapshot>,
    #[serde(default)]
    pub host_health: Vec<HostHealthSnapshot>,
    #[serde(default)]
    pub host_reachability: Vec<HostReachabilitySnapshot>,
    /// Active alert dedupe keys that have already emitted.
    #[serde(default)]
    pub active_alerts: BTreeSet<String>,
    /// First-seen Unix timestamp (seconds) for debounced `worker_needs_input` keys.
    #[serde(default)]
    pub grace_pending: BTreeMap<String, u64>,
}

#[derive(Clone, Copy, Debug)]
pub struct DeriveOptions {
    pub worker_needs_input_grace_secs: u64,
    pub notify_on_recovery: bool,
}

impl Default for DeriveOptions {
    fn default() -> Self {
        Self {
            worker_needs_input_grace_secs: crate::schema::DEFAULT_WORKER_NEEDS_INPUT_GRACE_SECS,
            notify_on_recovery: false,
        }
    }
}

pub fn derive_transitions(
    prior: &MonitorSnapshot,
    current: &MonitorSnapshot,
    now_utc: &str,
) -> (MonitorSnapshot, Vec<NotificationEvent>) {
    derive_transitions_with_options(prior, current, now_utc, DeriveOptions::default())
}

pub fn derive_transitions_with_options(
    prior: &MonitorSnapshot,
    current: &MonitorSnapshot,
    now_utc: &str,
    opts: DeriveOptions,
) -> (MonitorSnapshot, Vec<NotificationEvent>) {
    let now_s = parse_rfc3339_secs(now_utc).unwrap_or(0);
    let mut events = Vec::new();
    let mut next_active = BTreeSet::new();
    let mut next_grace = BTreeMap::new();
    let mut next = current.clone();

    // Index prior states for edge detection and incomplete-probe preservation.
    let prior_workers: BTreeMap<(&str, &str), &WorkerSnapshot> = prior
        .workers
        .iter()
        .map(|w| ((w.host.as_str(), w.worker_id.as_str()), w))
        .collect();
    let prior_loops: BTreeMap<(&str, &str), &LoopSnapshot> = prior
        .loops
        .iter()
        .map(|l| ((l.host.as_str(), l.lane_id.as_str()), l))
        .collect();
    let prior_jobs: BTreeMap<(&str, &str), &JobSnapshot> = prior
        .jobs
        .iter()
        .map(|j| ((j.host.as_str(), j.job_id.as_str()), j))
        .collect();
    let prior_blocks: BTreeSet<(&str, &str)> = prior
        .hook_blocks
        .iter()
        .map(|b| (b.host.as_str(), b.block_id.as_str()))
        .collect();
    let prior_stops: BTreeMap<&str, &EmergencyStopSnapshot> = prior
        .emergency_stops
        .iter()
        .map(|s| (s.host.as_str(), s))
        .collect();
    let prior_approvals: BTreeSet<(&str, &str)> = prior
        .approvals
        .iter()
        .map(|a| (a.host.as_str(), a.proposal_id.as_str()))
        .collect();
    let prior_health: BTreeMap<&str, &HostHealthSnapshot> = prior
        .host_health
        .iter()
        .map(|h| (h.host.as_str(), h))
        .collect();

    // Track hosts whose worker probe was incomplete so we never falsely clear active alerts on them.
    let mut incomplete_worker_keys = BTreeSet::new();
    let mut seen_worker_keys = BTreeSet::new();

    // 1a. Workers -> worker_needs_input (ALWAYS warn/amber, with grace delay).
    for (idx, worker) in current.workers.iter().enumerate() {
        let host = non_empty_host(&worker.host);
        let dedupe_key = format!("worker_needs_input:{host}:{}", worker.worker_id);
        seen_worker_keys.insert(dedupe_key.clone());

        if !worker.probe_complete || worker.lifecycle == LifecycleState::Unknown {
            // Fail closed: preserve prior state, active alert, and pending grace timer.
            incomplete_worker_keys.insert(dedupe_key.clone());
            if let Some(prev) =
                prior_workers.get(&(worker.host.as_str(), worker.worker_id.as_str()))
            {
                next.workers[idx] = (*prev).clone();
            }
            if prior.active_alerts.contains(&dedupe_key) {
                next_active.insert(dedupe_key.clone());
            }
            if let Some(&first_seen) = prior.grace_pending.get(&dedupe_key) {
                next_grace.insert(dedupe_key, first_seen);
            }
            continue;
        }

        if worker.lifecycle == LifecycleState::NeedsCaptain {
            if prior.active_alerts.contains(&dedupe_key) {
                next_active.insert(dedupe_key);
                continue;
            }
            let first_seen = prior
                .grace_pending
                .get(&dedupe_key)
                .copied()
                .unwrap_or(now_s);
            let elapsed = now_s.saturating_sub(first_seen);
            if elapsed >= opts.worker_needs_input_grace_secs {
                next_active.insert(dedupe_key.clone());
                let project_suffix = worker
                    .project
                    .as_deref()
                    .filter(|p| !p.trim().is_empty())
                    .map(|p| format!(" ({})", redact_identifier(p)))
                    .unwrap_or_default();
                let id = event_id(
                    NotificationKind::WorkerNeedsInput,
                    host,
                    &worker.worker_id,
                    &first_seen.to_string(),
                );
                events.push(NotificationEvent {
                    id,
                    dedupe_key,
                    kind: NotificationKind::WorkerNeedsInput,
                    severity: NotificationSeverity::Warn,
                    source_host: redact_identifier(host),
                    subject: NotificationSubject {
                        worker_id: Some(redact_identifier(&worker.worker_id)),
                        project: worker.project.as_deref().map(redact_identifier),
                        ..NotificationSubject::default()
                    },
                    observed_utc: now_utc.to_owned(),
                    summary: redact_host_summary(
                        host,
                        &format!(
                            "Worker {} needs input{project_suffix}",
                            redact_identifier(&worker.worker_id)
                        ),
                    ),
                    deep_link: Some("/#/workers".into()),
                    evidence_source: EvidenceSource::WorkerProbe,
                });
            } else {
                next_grace.insert(dedupe_key, first_seen);
            }
        } else if prior.active_alerts.contains(&dedupe_key) && opts.notify_on_recovery {
            let id = event_id(
                NotificationKind::WorkerNeedsInput,
                host,
                &worker.worker_id,
                &format!("recovered:{now_utc}"),
            );
            events.push(NotificationEvent {
                id,
                dedupe_key,
                kind: NotificationKind::WorkerNeedsInput,
                severity: NotificationSeverity::Info,
                source_host: redact_identifier(host),
                subject: NotificationSubject {
                    worker_id: Some(redact_identifier(&worker.worker_id)),
                    project: worker.project.as_deref().map(redact_identifier),
                    ..NotificationSubject::default()
                },
                observed_utc: now_utc.to_owned(),
                summary: redact_host_summary(
                    host,
                    &format!(
                        "Worker {} recovered (no longer waiting for input)",
                        redact_identifier(&worker.worker_id)
                    ),
                ),
                deep_link: Some("/#/workers".into()),
                evidence_source: EvidenceSource::WorkerProbe,
            });
        }
    }

    // Preserve active worker alerts for workers missing from an incomplete poll if their host is unreachable.
    let unreachable_hosts: BTreeSet<&str> = current
        .host_reachability
        .iter()
        .filter(|h| !h.reachable || h.stale)
        .map(|h| h.host.as_str())
        .collect();
    for key in &prior.active_alerts {
        if let Some(rest) = key.strip_prefix("worker_needs_input:")
            && !seen_worker_keys.contains(key)
            && !incomplete_worker_keys.contains(key)
            && let Some((host, _)) = rest.split_once(':')
            && unreachable_hosts.contains(host)
        {
            next_active.insert(key.clone());
        }
    }

    // 1b. Loops -> worker_needs_input (awaiting_human / awaiting_quota, ALWAYS warn) and lane_finished.
    for lane in &current.loops {
        let host = non_empty_host(&lane.host);
        let prev_phase = prior_loops
            .get(&(lane.host.as_str(), lane.lane_id.as_str()))
            .map(|l| l.phase.as_str());
        let needs_key = format!("worker_needs_input:{host}:lane:{}", lane.lane_id);
        match lane.phase.as_str() {
            "awaiting_human" | "awaiting_quota" => {
                if prior.active_alerts.contains(&needs_key) {
                    next_active.insert(needs_key);
                } else {
                    let first_seen = prior
                        .grace_pending
                        .get(&needs_key)
                        .copied()
                        .unwrap_or(now_s);
                    let elapsed = now_s.saturating_sub(first_seen);
                    if elapsed >= opts.worker_needs_input_grace_secs {
                        next_active.insert(needs_key.clone());
                        let reason = if lane.phase == "awaiting_quota" {
                            "awaiting quota"
                        } else {
                            "awaiting human input"
                        };
                        let id = event_id(
                            NotificationKind::WorkerNeedsInput,
                            host,
                            &format!("lane:{}", lane.lane_id),
                            &format!("{}:{first_seen}", lane.phase),
                        );
                        events.push(NotificationEvent {
                            id,
                            dedupe_key: needs_key,
                            kind: NotificationKind::WorkerNeedsInput,
                            severity: NotificationSeverity::Warn,
                            source_host: redact_identifier(host),
                            subject: NotificationSubject {
                                lane_id: Some(redact_identifier(&lane.lane_id)),
                                project: lane.project.as_deref().map(redact_identifier),
                                ..NotificationSubject::default()
                            },
                            observed_utc: now_utc.to_owned(),
                            summary: redact_host_summary(
                                host,
                                &format!(
                                    "Lane {} needs input ({reason})",
                                    redact_identifier(&lane.lane_id)
                                ),
                            ),
                            deep_link: Some("/#/workers".into()),
                            evidence_source: EvidenceSource::LoopLedger,
                        });
                    } else {
                        next_grace.insert(needs_key, first_seen);
                    }
                }
            }
            "complete" | "circuit_breaker" => {
                let done_key = format!("lane_finished:{host}:{}", lane.lane_id);
                let transitioned = prev_phase != Some(lane.phase.as_str())
                    && !prior.active_alerts.contains(&done_key);
                next_active.insert(done_key.clone());
                if transitioned {
                    let (severity, label) = if lane.phase == "complete" {
                        (NotificationSeverity::Info, "completed")
                    } else {
                        (NotificationSeverity::Warn, "halted by circuit breaker")
                    };
                    let id = event_id(
                        NotificationKind::LaneFinished,
                        host,
                        &lane.lane_id,
                        &lane.phase,
                    );
                    events.push(NotificationEvent {
                        id,
                        dedupe_key: done_key,
                        kind: NotificationKind::LaneFinished,
                        severity,
                        source_host: redact_identifier(host),
                        subject: NotificationSubject {
                            lane_id: Some(redact_identifier(&lane.lane_id)),
                            project: lane.project.as_deref().map(redact_identifier),
                            ..NotificationSubject::default()
                        },
                        observed_utc: now_utc.to_owned(),
                        summary: redact_host_summary(
                            host,
                            &format!("Lane {} {label}", redact_identifier(&lane.lane_id)),
                        ),
                        deep_link: Some("/#/workers".into()),
                        evidence_source: EvidenceSource::LoopLedger,
                    });
                }
            }
            _ => {}
        }
    }

    // 2. Jobs -> job_finished (terminal receipt or abnormal reap).
    for job in &current.jobs {
        let host = non_empty_host(&job.host);
        let abnormal_reap = matches!(
            job.reap_reason.as_deref(),
            Some("owner_gone" | "lease_expired")
        );
        let terminal = matches!(job.status.as_str(), "succeeded" | "failed" | "cancelled");
        if !terminal && !abnormal_reap {
            continue;
        }
        let dedupe_key = format!("job_finished:{host}:{}", job.job_id);
        let prev = prior_jobs.get(&(job.host.as_str(), job.job_id.as_str()));
        let was_done = prev.is_some_and(|p| {
            matches!(p.status.as_str(), "succeeded" | "failed" | "cancelled")
                || matches!(
                    p.reap_reason.as_deref(),
                    Some("owner_gone" | "lease_expired")
                )
        });
        next_active.insert(dedupe_key.clone());
        if !was_done && !prior.active_alerts.contains(&dedupe_key) {
            let (severity, label) = if abnormal_reap {
                let reason = job.reap_reason.as_deref().unwrap_or("reaped");
                (
                    NotificationSeverity::Warn,
                    format!("reaped ({})", redact_identifier(reason)),
                )
            } else if job.status == "succeeded" {
                (NotificationSeverity::Info, "succeeded".to_owned())
            } else {
                (NotificationSeverity::Warn, redact_identifier(&job.status))
            };
            let token = job.reap_reason.as_deref().unwrap_or(job.status.as_str());
            let id = event_id(NotificationKind::JobFinished, host, &job.job_id, token);
            events.push(NotificationEvent {
                id,
                dedupe_key,
                kind: NotificationKind::JobFinished,
                severity,
                source_host: redact_identifier(host),
                subject: NotificationSubject {
                    job_id: Some(redact_identifier(&job.job_id)),
                    ..NotificationSubject::default()
                },
                observed_utc: now_utc.to_owned(),
                summary: redact_host_summary(
                    host,
                    &format!(
                        "Job {} ({}) {label}",
                        redact_identifier(&job.job_id),
                        redact_identifier(&job.kind)
                    ),
                ),
                deep_link: Some("/#/workers".into()),
                evidence_source: EvidenceSource::JobReceipt,
            });
        }
    }

    // 3. Hook blocks & emergency stops -> guard_blocked.
    for block in &current.hook_blocks {
        let host = non_empty_host(&block.host);
        let dedupe_key = format!("guard_blocked:{host}:{}", block.block_id);
        next_active.insert(dedupe_key.clone());
        if !prior_blocks.contains(&(block.host.as_str(), block.block_id.as_str()))
            && !prior.active_alerts.contains(&dedupe_key)
        {
            let id = event_id(
                NotificationKind::GuardBlocked,
                host,
                &block.block_id,
                "block",
            );
            events.push(NotificationEvent {
                id,
                dedupe_key,
                kind: NotificationKind::GuardBlocked,
                severity: NotificationSeverity::Warn,
                source_host: redact_identifier(host),
                subject: NotificationSubject::default(),
                observed_utc: now_utc.to_owned(),
                summary: redact_host_summary(
                    host,
                    &format!("Guard blocked: {}", redact_identifier(&block.reason)),
                ),
                deep_link: Some("/#/decisions".into()),
                evidence_source: EvidenceSource::HookRing,
            });
        }
    }

    for stop in &current.emergency_stops {
        let host = non_empty_host(&stop.host);
        let prev = prior_stops.get(stop.host.as_str()).copied();
        for (flag_name, current_on, prior_on) in [
            ("paused", stop.paused, prev.is_some_and(|s| s.paused)),
            (
                "block_new",
                stop.block_new,
                prev.is_some_and(|s| s.block_new),
            ),
            (
                "revoke_l3",
                stop.revoke_l3,
                prev.is_some_and(|s| s.revoke_l3),
            ),
        ] {
            let dedupe_key = format!("guard_blocked:{host}:stop:{flag_name}");
            if current_on {
                next_active.insert(dedupe_key.clone());
                if !prior_on && !prior.active_alerts.contains(&dedupe_key) {
                    let id = event_id(
                        NotificationKind::GuardBlocked,
                        host,
                        &format!("stop:{flag_name}"),
                        "active",
                    );
                    events.push(NotificationEvent {
                        id,
                        dedupe_key,
                        kind: NotificationKind::GuardBlocked,
                        severity: NotificationSeverity::Critical,
                        source_host: redact_identifier(host),
                        subject: NotificationSubject::default(),
                        observed_utc: now_utc.to_owned(),
                        summary: redact_host_summary(
                            host,
                            &format!("Emergency stop activated: {flag_name}"),
                        ),
                        deep_link: Some("/#/decisions".into()),
                        evidence_source: EvidenceSource::HookRing,
                    });
                }
            }
        }
    }

    // 4. Approvals -> approval_pending.
    for approval in &current.approvals {
        let host = non_empty_host(&approval.host);
        let dedupe_key = format!("approval_pending:{host}:{}", approval.proposal_id);
        next_active.insert(dedupe_key.clone());
        if !prior_approvals.contains(&(approval.host.as_str(), approval.proposal_id.as_str()))
            && !prior.active_alerts.contains(&dedupe_key)
        {
            let id = event_id(
                NotificationKind::ApprovalPending,
                host,
                &approval.proposal_id,
                "pending",
            );
            events.push(NotificationEvent {
                id,
                dedupe_key,
                kind: NotificationKind::ApprovalPending,
                severity: NotificationSeverity::Warn,
                source_host: redact_identifier(host),
                subject: NotificationSubject {
                    proposal_id: Some(redact_identifier(&approval.proposal_id)),
                    ..NotificationSubject::default()
                },
                observed_utc: now_utc.to_owned(),
                summary: redact_host_summary(
                    host,
                    &format!("Approval pending: {}", redact_identifier(&approval.summary)),
                ),
                deep_link: Some("/#/decisions".into()),
                evidence_source: EvidenceSource::McpProposal,
            });
        }
    }

    // 5. Host health -> host_health_critical (governor RED or critical Spec 35 finding).
    for health in &current.host_health {
        let host = non_empty_host(&health.host);
        let prev = prior_health.get(health.host.as_str()).copied();
        let red_key = format!("host_health_critical:{host}:governor");
        if health.governor_state.eq_ignore_ascii_case("red") {
            next_active.insert(red_key.clone());
            if !prior.active_alerts.contains(&red_key) {
                let id = event_id(
                    NotificationKind::HostHealthCritical,
                    host,
                    "governor",
                    "red",
                );
                events.push(NotificationEvent {
                    id,
                    dedupe_key: red_key,
                    kind: NotificationKind::HostHealthCritical,
                    severity: NotificationSeverity::Critical,
                    source_host: redact_identifier(host),
                    subject: NotificationSubject::default(),
                    observed_utc: now_utc.to_owned(),
                    summary: redact_host_summary(host, "Host health critical (governor RED)"),
                    deep_link: Some("/#/machines".into()),
                    evidence_source: EvidenceSource::GovernorProbe,
                });
            }
        } else if prior.active_alerts.contains(&red_key) && opts.notify_on_recovery {
            let id = event_id(
                NotificationKind::HostHealthCritical,
                host,
                "governor",
                &format!("recovered:{now_utc}"),
            );
            events.push(NotificationEvent {
                id,
                dedupe_key: red_key,
                kind: NotificationKind::HostHealthCritical,
                severity: NotificationSeverity::Info,
                source_host: redact_identifier(host),
                subject: NotificationSubject::default(),
                observed_utc: now_utc.to_owned(),
                summary: redact_host_summary(host, "Host health recovered"),
                deep_link: Some("/#/machines".into()),
                evidence_source: EvidenceSource::GovernorProbe,
            });
        }

        let prev_sec: BTreeSet<&str> = prev
            .map(|h| h.critical_security_ids.iter().map(String::as_str).collect())
            .unwrap_or_default();
        for finding_id in &health.critical_security_ids {
            let sec_key = format!("host_health_critical:{host}:security:{finding_id}");
            next_active.insert(sec_key.clone());
            if !prev_sec.contains(finding_id.as_str()) && !prior.active_alerts.contains(&sec_key) {
                let id = event_id(
                    NotificationKind::HostHealthCritical,
                    host,
                    &format!("security:{finding_id}"),
                    "critical",
                );
                events.push(NotificationEvent {
                    id,
                    dedupe_key: sec_key,
                    kind: NotificationKind::HostHealthCritical,
                    severity: NotificationSeverity::Critical,
                    source_host: redact_identifier(host),
                    subject: NotificationSubject::default(),
                    observed_utc: now_utc.to_owned(),
                    summary: redact_host_summary(
                        host,
                        &format!(
                            "Critical security finding: {}",
                            redact_identifier(finding_id)
                        ),
                    ),
                    deep_link: Some("/#/machines".into()),
                    evidence_source: EvidenceSource::SecurityScan,
                });
            }
        }
    }

    // 6. Host reachability -> host_offline.
    for reach in &current.host_reachability {
        let host = non_empty_host(&reach.host);
        let key = format!("host_offline:{host}:connectivity");
        if !reach.reachable || reach.stale {
            next_active.insert(key.clone());
            if !prior.active_alerts.contains(&key) {
                let state = if !reach.reachable {
                    "unreachable"
                } else {
                    "stale"
                };
                let id = event_id(NotificationKind::HostOffline, host, "connectivity", state);
                events.push(NotificationEvent {
                    id,
                    dedupe_key: key,
                    kind: NotificationKind::HostOffline,
                    severity: NotificationSeverity::Critical,
                    source_host: redact_identifier(host),
                    subject: NotificationSubject::default(),
                    observed_utc: now_utc.to_owned(),
                    summary: redact_host_summary(host, &format!("Host offline ({state})")),
                    deep_link: Some("/#/machines".into()),
                    evidence_source: EvidenceSource::HostProbe,
                });
            }
        } else if prior.active_alerts.contains(&key) && opts.notify_on_recovery {
            let id = event_id(
                NotificationKind::HostOffline,
                host,
                "connectivity",
                &format!("recovered:{now_utc}"),
            );
            events.push(NotificationEvent {
                id,
                dedupe_key: key,
                kind: NotificationKind::HostOffline,
                severity: NotificationSeverity::Info,
                source_host: redact_identifier(host),
                subject: NotificationSubject::default(),
                observed_utc: now_utc.to_owned(),
                summary: redact_host_summary(host, "Host back online"),
                deep_link: Some("/#/machines".into()),
                evidence_source: EvidenceSource::HostProbe,
            });
        }
    }

    // Enforce bounded key caps on persisted snapshot maps.
    while next_active.len() > MAX_ACTIVE_KEYS {
        if let Some(first) = next_active.iter().next().cloned() {
            next_active.remove(&first);
        } else {
            break;
        }
    }
    while next_grace.len() > MAX_ACTIVE_KEYS {
        if let Some(oldest_key) = next_grace
            .iter()
            .min_by_key(|&(_, &ts)| ts)
            .map(|(k, _)| k.clone())
        {
            next_grace.remove(&oldest_key);
        } else {
            break;
        }
    }

    next.active_alerts = next_active;
    next.grace_pending = next_grace;
    (next, events)
}

fn non_empty_host(host: &str) -> &str {
    let trimmed = host.trim();
    if trimmed.is_empty() { "local" } else { trimmed }
}

pub fn compute_coverage(snapshot: &MonitorSnapshot) -> FleetCoverage {
    let mut unreachable: Vec<String> = snapshot
        .host_reachability
        .iter()
        .filter(|h| !h.reachable || h.stale)
        .map(|h| redact_identifier(non_empty_host(&h.host)))
        .collect();
    unreachable.sort();
    unreachable.dedup();
    FleetCoverage {
        coverage: if unreachable.is_empty() {
            "complete".into()
        } else {
            "partial".into()
        },
        unreachable_hosts: unreachable,
    }
}

pub fn parse_rfc3339_secs(raw: &str) -> Option<u64> {
    let text = raw.trim();
    if text.len() < 20 {
        return None;
    }
    let b = text.as_bytes();
    if b[4] != b'-'
        || b[7] != b'-'
        || (b[10] != b'T' && b[10] != b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let parse_u32 = |s: &str| s.parse::<u32>().ok();
    let year = text.get(0..4)?.parse::<i64>().ok()?;
    let month = parse_u32(text.get(5..7)?)?;
    let day = parse_u32(text.get(8..10)?)?;
    let hour = parse_u32(text.get(11..13)?)?;
    let minute = parse_u32(text.get(14..16)?)?;
    let second = parse_u32(text.get(17..19)?)?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour >= 24
        || minute >= 60
        || second >= 60
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    let mut secs =
        days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
    // Optional fractional seconds and timezone offset.
    let mut rest = text.get(19..)?;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        rest = after_dot.get(digits..)?;
    }
    if rest.is_empty() || rest == "Z" || rest == "z" {
        return u64::try_from(secs).ok();
    }
    let offset = parse_fixed_tz_offset_secs(rest)?;
    secs -= offset;
    u64::try_from(secs).ok()
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_fixed_tz_offset_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if matches!(s, "UTC" | "Etc/UTC" | "GMT" | "Z" | "z") {
        return Some(0);
    }
    let (sign, rest) = if let Some(r) = s.strip_prefix('+') {
        (1_i64, r)
    } else {
        let r = s.strip_prefix('-')?;
        (-1_i64, r)
    };
    let (h, m) = if rest.len() == 5 && rest.as_bytes()[2] == b':' {
        (
            rest.get(0..2)?.parse::<i64>().ok()?,
            rest.get(3..5)?.parse::<i64>().ok()?,
        )
    } else if rest.len() == 4 {
        (
            rest.get(0..2)?.parse::<i64>().ok()?,
            rest.get(2..4)?.parse::<i64>().ok()?,
        )
    } else {
        return None;
    };
    if h >= 24 || m >= 60 {
        return None;
    }
    Some(sign * (h * 3600 + m * 60))
}

fn resolve_tz_offset_secs(tz: &str, now_s: u64) -> i64 {
    if let Some(fixed) = parse_fixed_tz_offset_secs(tz) {
        return fixed;
    }
    if tz.eq_ignore_ascii_case("local") {
        return tzif_offset_at(Path::new("/etc/localtime"), now_s).unwrap_or(0);
    }
    if !tz.contains("..")
        && !tz.starts_with('/')
        && tz
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+'))
    {
        let path = Path::new("/usr/share/zoneinfo").join(tz);
        if let Some(offset) = tzif_offset_at(&path, now_s) {
            return offset;
        }
    }
    0
}

/// Safe pure-Rust TZif v1/v2 reader for standard zoneinfo files (bounded 64 KiB).
fn tzif_offset_at(path: &Path, unix_s: u64) -> Option<i64> {
    const MAX_TZIF: u64 = 64 * 1024;
    let file = std::fs::File::open(path).ok()?;
    let mut data = Vec::new();
    file.take(MAX_TZIF).read_to_end(&mut data).ok()?;
    if data.len() < 44 || &data[0..4] != b"TZif" {
        return None;
    }
    let read_u32 = |buf: &[u8], off: usize| -> Option<usize> {
        let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
        Some(u32::from_be_bytes(bytes) as usize)
    };
    let read_i32 = |buf: &[u8], off: usize| -> Option<i32> {
        let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
        Some(i32::from_be_bytes(bytes))
    };
    let version = data[4];
    let ttisgmtcnt = read_u32(&data, 20)?;
    let ttisstdcnt = read_u32(&data, 24)?;
    let leapcnt = read_u32(&data, 28)?;
    let timecnt = read_u32(&data, 32)?;
    let typecnt = read_u32(&data, 36)?;
    let charcnt = read_u32(&data, 40)?;
    let v1_body = timecnt
        .checked_mul(4)?
        .checked_add(timecnt)?
        .checked_add(typecnt.checked_mul(6)?)?
        .checked_add(charcnt)?
        .checked_add(leapcnt.checked_mul(8)?)?
        .checked_add(ttisstdcnt)?
        .checked_add(ttisgmtcnt)?;
    let target = i64::try_from(unix_s).ok()?;

    if version >= b'2' {
        let v2_hdr = 44usize.checked_add(v1_body)?;
        if data.get(v2_hdr..v2_hdr + 4) == Some(b"TZif") {
            let t2_timecnt = read_u32(&data, v2_hdr + 32)?;
            let t2_typecnt = read_u32(&data, v2_hdr + 36)?;
            let times_off = v2_hdr.checked_add(44)?;
            let idxs_off = times_off.checked_add(t2_timecnt.checked_mul(8)?)?;
            let types_off = idxs_off.checked_add(t2_timecnt)?;
            let mut chosen_type = 0usize;
            for i in 0..t2_timecnt {
                let bytes: [u8; 8] = data
                    .get(times_off + i * 8..times_off + (i + 1) * 8)?
                    .try_into()
                    .ok()?;
                let trans = i64::from_be_bytes(bytes);
                if trans <= target {
                    chosen_type = usize::from(*data.get(idxs_off + i)?);
                } else {
                    break;
                }
            }
            if chosen_type < t2_typecnt {
                return Some(i64::from(read_i32(&data, types_off + chosen_type * 6)?));
            }
        }
    }

    let times_off = 44usize;
    let idxs_off = times_off.checked_add(timecnt.checked_mul(4)?)?;
    let types_off = idxs_off.checked_add(timecnt)?;
    let mut chosen_type = 0usize;
    for i in 0..timecnt {
        let trans = i64::from(read_i32(&data, times_off + i * 4)?);
        if trans <= target {
            chosen_type = usize::from(*data.get(idxs_off + i)?);
        } else {
            break;
        }
    }
    if chosen_type < typecnt {
        Some(i64::from(read_i32(&data, types_off + chosen_type * 6)?))
    } else {
        None
    }
}

fn parse_hhmm_minutes(text: &str) -> Option<u32> {
    let (h, m) = text.split_once(':')?;
    let hour = h.parse::<u32>().ok()?;
    let min = m.parse::<u32>().ok()?;
    (hour < 24 && min < 60).then_some(hour * 60 + min)
}

pub fn is_quiet_hours(cfg: &QuietHoursConfig, now_s: u64) -> bool {
    if !cfg.enabled {
        return false;
    }
    let (Some(start), Some(end)) = (parse_hhmm_minutes(&cfg.start), parse_hhmm_minutes(&cfg.end))
    else {
        return false;
    };
    if start == end {
        return false;
    }
    let offset = resolve_tz_offset_secs(&cfg.timezone, now_s);
    let local_s = i64::try_from(now_s).unwrap_or(0).saturating_add(offset);
    let minute_of_day = (local_s.rem_euclid(86_400) / 60) as u32;
    if start < end {
        minute_of_day >= start && minute_of_day < end
    } else {
        // Overnight wrap window (e.g., 22:00 -> 07:00).
        minute_of_day >= start || minute_of_day < end
    }
}

/// Filter, deduplicate by cooldown, apply quiet hours, role gating, rate limits,
/// and deliver across configured channels.
pub struct NotificationRouter<'a> {
    pub config: &'a Notifications,
    pub channels: Vec<Box<dyn NotificationChannel>>,
}

#[derive(Default)]
pub struct RoutingOutput {
    pub receipts: Vec<NotificationReceipt>,
    pub studio_events: Vec<NotificationEvent>,
}

impl<'a> NotificationRouter<'a> {
    pub fn process_events(
        &self,
        events: &[NotificationEvent],
        cooldowns: &mut BTreeMap<String, u64>,
        rate_windows: &mut BTreeMap<String, Vec<u64>>,
        now_utc: &str,
        now_s: u64,
    ) -> RoutingOutput {
        let mut out = RoutingOutput::default();
        if !self.config.enabled || events.is_empty() {
            return out;
        }
        let quiet_active = is_quiet_hours(&self.config.quiet_hours, now_s);
        let window_secs = self.config.rate_limit.window_secs;
        let max_per_window = self.config.rate_limit.max_per_window as usize;

        // Track per-channel burst overflows within this batch.
        let mut burst_events: BTreeMap<String, Vec<NotificationEvent>> = BTreeMap::new();

        for event in events {
            if !self.config.kinds.enabled_for(event.kind) {
                continue;
            }
            // Cooldown suppresses rapid flapping per dedupe_key (skip for synthetic test events).
            if event.kind != NotificationKind::Test
                && self.config.cooldown_secs > 0
                && let Some(&last_sent) = cooldowns.get(&event.dedupe_key)
                && now_s.saturating_sub(last_sent) < self.config.cooldown_secs
            {
                continue;
            }
            let mut recorded_delivery = false;
            for channel in &self.channels {
                let Some(ch_cfg) = self
                    .config
                    .channels
                    .iter()
                    .find(|c| c.id == channel.id() && c.enabled)
                else {
                    continue;
                };
                if !channel_accepts(ch_cfg, event) {
                    continue;
                }
                if self.config.role == NotificationRole::ProducerOnly
                    && ch_cfg.kind == NotificationChannelKind::Webhook
                {
                    out.receipts.push(build_receipt(
                        event,
                        channel.id(),
                        "skipped_producer_only".into(),
                        None,
                        0,
                        0,
                        now_utc,
                    ));
                    continue;
                }
                if quiet_active
                    && !(self.config.quiet_hours.allow_critical
                        && event.severity == NotificationSeverity::Critical)
                {
                    out.receipts.push(build_receipt(
                        event,
                        channel.id(),
                        "suppressed_quiet_hours".into(),
                        None,
                        0,
                        0,
                        now_utc,
                    ));
                    continue;
                }
                let window = rate_windows.entry(channel.id().to_owned()).or_default();
                window.retain(|&ts| now_s.saturating_sub(ts) < window_secs);
                if window.len() >= max_per_window && event.kind != NotificationKind::Test {
                    out.receipts.push(build_receipt(
                        event,
                        channel.id(),
                        "suppressed_rate_limit".into(),
                        None,
                        0,
                        0,
                        now_utc,
                    ));
                    if self.config.rate_limit.digest_on_burst {
                        burst_events
                            .entry(channel.id().to_owned())
                            .or_default()
                            .push(event.clone());
                    }
                    continue;
                }

                let timeout = match ch_cfg.kind {
                    NotificationChannelKind::Webhook => WEBHOOK_TIMEOUT,
                    NotificationChannelKind::OsDesktop => OS_DESKTOP_TIMEOUT,
                    NotificationChannelKind::StudioUi => Duration::from_secs(1),
                };
                let started = Instant::now();
                let (outcome, attempts) = if ch_cfg.kind == NotificationChannelKind::Webhook {
                    let (_cancel_tx, cancel_rx) = std::sync::mpsc::sync_channel::<()>(1);
                    super::webhook::deliver_with_retry(
                        channel.as_ref(),
                        event,
                        timeout,
                        &self.config.retry,
                        &cancel_rx,
                    )
                } else {
                    let res = channel.deliver(event, timeout);
                    let n = if matches!(res, DeliveryOutcome::Skipped { .. }) {
                        0
                    } else {
                        1
                    };
                    (res, n)
                };
                let elapsed_ms = started.elapsed().as_millis() as u64;
                if matches!(outcome, DeliveryOutcome::Delivered { .. }) {
                    window.push(now_s);
                    recorded_delivery = true;
                    if ch_cfg.kind == NotificationChannelKind::StudioUi {
                        out.studio_events.push(event.clone());
                    }
                }
                out.receipts.push(build_receipt(
                    event,
                    channel.id(),
                    outcome.outcome_label(),
                    outcome.http_status(),
                    attempts,
                    elapsed_ms,
                    now_utc,
                ));
            }
            if recorded_delivery && event.kind != NotificationKind::Test {
                cooldowns.insert(event.dedupe_key.clone(), now_s);
            }
        }

        // Collapse burst overflows into one digest notification per channel.
        for (channel_id, collapsed) in burst_events {
            if collapsed.is_empty() {
                continue;
            }
            let Some(channel) = self.channels.iter().find(|c| c.id() == channel_id) else {
                continue;
            };
            let highest = collapsed
                .iter()
                .map(|e| e.severity)
                .max()
                .unwrap_or(NotificationSeverity::Info);
            let mut hosts: Vec<String> = collapsed.iter().map(|e| e.source_host.clone()).collect();
            hosts.sort();
            hosts.dedup();
            let host_label = if hosts.len() == 1 {
                hosts[0].clone()
            } else {
                "fleet".to_owned()
            };
            let digest_event = NotificationEvent {
                id: event_id(
                    NotificationKind::Test,
                    &host_label,
                    "burst-digest",
                    &format!("{}:{channel_id}", collapsed.len()),
                ),
                dedupe_key: format!("digest:{host_label}:{channel_id}"),
                kind: collapsed[0].kind,
                severity: highest,
                source_host: host_label.clone(),
                subject: NotificationSubject::default(),
                observed_utc: now_utc.to_owned(),
                summary: redact_host_summary(
                    &host_label,
                    &format!(
                        "Digest: {} additional notifications suppressed by rate limit",
                        collapsed.len()
                    ),
                ),
                deep_link: Some("/#/decisions".into()),
                evidence_source: collapsed[0].evidence_source,
            };
            let timeout = match channel.kind() {
                NotificationChannelKind::Webhook => WEBHOOK_TIMEOUT,
                NotificationChannelKind::OsDesktop => OS_DESKTOP_TIMEOUT,
                NotificationChannelKind::StudioUi => Duration::from_secs(1),
            };
            let started = Instant::now();
            let outcome = channel.deliver(&digest_event, timeout);
            let elapsed_ms = started.elapsed().as_millis() as u64;
            if matches!(outcome, DeliveryOutcome::Delivered { .. })
                && channel.kind() == NotificationChannelKind::StudioUi
            {
                out.studio_events.push(digest_event.clone());
            }
            out.receipts.push(build_receipt(
                &digest_event,
                &channel_id,
                format!("digest_{}", outcome.outcome_label()),
                outcome.http_status(),
                if matches!(outcome, DeliveryOutcome::Skipped { .. }) {
                    0
                } else {
                    1
                },
                elapsed_ms,
                now_utc,
            ));
        }

        out
    }
}

pub fn channel_accepts(cfg: &NotificationChannelConfig, event: &NotificationEvent) -> bool {
    if !cfg.enabled {
        return false;
    }
    if event.severity < cfg.min_severity {
        return false;
    }
    if event.kind == NotificationKind::Test {
        return true;
    }
    cfg.kinds.is_empty() || cfg.kinds.contains(&event.kind)
}
