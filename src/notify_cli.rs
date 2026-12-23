//! CLI face (`keel notify`) and failure-isolated headless evaluation hooks (Spec 46).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use serde_json::{Value, json};

use crate::{control, governor, jobs, managed_fs, security};
use keel::notifications::engine::{
    ApprovalSnapshot, DeriveOptions, EmergencyStopSnapshot, HookBlockSnapshot, HostHealthSnapshot,
    HostReachabilitySnapshot, JobSnapshot, LoopSnapshot, MonitorSnapshot, NotificationRouter,
    WorkerSnapshot, compute_coverage, derive_transitions_with_options, is_quiet_hours,
};
use keel::notifications::os_desktop::OsDesktopChannel;
use keel::notifications::storage;
use keel::notifications::webhook::{ALLOW_LOCAL_HTTP_ENV, WebhookChannel, format_webhook_payload};
use keel::notifications::{
    ChannelAvailability, NotificationChannel, NotificationChannelConfig, NotificationChannelKind,
    NotificationEvent, NotificationSeverity, Notifications, StudioUiChannel, build_receipt,
    build_test_event,
};
use keel::schema::{Fleet, WebhookPreset};
use keel::workers::LifecycleState;

#[derive(Subcommand)]
pub enum Command {
    /// Show notification enabled state, channel readiness, quiet hours, and fleet coverage.
    Status {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// List recent notification events and redacted delivery receipts.
    List {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Send or preview a synthetic test notification.
    Test {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long, default_value = "info")]
        severity: String,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        allow_local_http: bool,
        #[arg(long)]
        json: bool,
    },
    /// Run one headless transition-evaluation tick (used by `keel watch` and user schedules).
    Eval {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::Status { json, .. }
            | Self::List { json, .. }
            | Self::Test { json, .. }
            | Self::Eval { json, .. } => *json,
        }
    }

    pub fn config_mut(&mut self) -> &mut Option<PathBuf> {
        match self {
            Self::Status { config, .. }
            | Self::List { config, .. }
            | Self::Test { config, .. }
            | Self::Eval { config, .. } => config,
        }
    }
}

fn now_utc_and_secs() -> Result<(String, u64)> {
    let dur = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let secs = dur.as_secs();
    let utc = crate::utc::format_timestamp((secs as i64, dur.subsec_nanos()))
        .context("timestamp out of range")?;
    Ok((utc, secs))
}

pub fn parse_severity(raw: &str) -> Result<NotificationSeverity> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "info" => Ok(NotificationSeverity::Info),
        "warn" | "warning" => Ok(NotificationSeverity::Warn),
        "critical" | "crit" => Ok(NotificationSeverity::Critical),
        _ => bail!("invalid severity '{raw}'; expected info, warn, or critical"),
    }
}

fn local_host_id(fleet: Option<&Fleet>) -> String {
    if let Some(f) = fleet
        && let Some((id, _)) = f
            .hosts
            .iter()
            .find(|(_, h)| matches!(h.connection, keel::schema::Connection::Local {}))
    {
        return id.clone();
    }
    "local".to_owned()
}

fn effective_config(fleet: Option<&Fleet>) -> Notifications {
    fleet
        .and_then(|f| f.notifications.clone())
        .unwrap_or_default()
}

pub fn allow_local_http_env() -> bool {
    std::env::var(ALLOW_LOCAL_HTTP_ENV)
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn build_channels(
    cfg: &Notifications,
    allow_local_http: bool,
) -> Vec<Box<dyn NotificationChannel>> {
    let mut out: Vec<Box<dyn NotificationChannel>> = Vec::new();
    for ch in &cfg.channels {
        if !ch.enabled {
            continue;
        }
        match ch.kind {
            NotificationChannelKind::OsDesktop => {
                out.push(Box::new(OsDesktopChannel::new(ch.id.clone())));
            }
            NotificationChannelKind::StudioUi => {
                out.push(Box::new(StudioUiChannel::new(ch.id.clone())));
            }
            NotificationChannelKind::Webhook => {
                if let Ok(wh) = WebhookChannel::from_config(ch, allow_local_http) {
                    out.push(Box::new(wh));
                }
            }
        }
    }
    out
}

pub fn channel_status_json(ch: &NotificationChannelConfig, allow_local_http: bool) -> Value {
    match ch.kind {
        NotificationChannelKind::OsDesktop => {
            let adapter = OsDesktopChannel::new(ch.id.clone());
            let availability = adapter.availability();
            json!({
                "id": ch.id,
                "kind": ch.kind,
                "enabled": ch.enabled,
                "min_severity": ch.min_severity,
                "kinds": ch.kinds,
                "availability": availability,
            })
        }
        NotificationChannelKind::StudioUi => {
            json!({
                "id": ch.id,
                "kind": ch.kind,
                "enabled": ch.enabled,
                "min_severity": ch.min_severity,
                "kinds": ch.kinds,
                "availability": ChannelAvailability::Available,
            })
        }
        NotificationChannelKind::Webhook => {
            let url_env_set = ch
                .url_env
                .as_deref()
                .is_some_and(|n| std::env::var(n).ok().is_some_and(|v| !v.trim().is_empty()));
            let token_env_set = ch
                .token_env
                .as_deref()
                .is_some_and(|n| std::env::var(n).ok().is_some_and(|v| !v.trim().is_empty()));
            let auth_header_env_set = ch
                .auth_header_env
                .as_deref()
                .is_some_and(|n| std::env::var(n).ok().is_some_and(|v| !v.trim().is_empty()));
            let availability = WebhookChannel::from_config(ch, allow_local_http)
                .map(|w| w.availability())
                .unwrap_or_else(|_| ChannelAvailability::Unavailable {
                    reason: "invalid_config".into(),
                });
            json!({
                "id": ch.id,
                "kind": ch.kind,
                "enabled": ch.enabled,
                "min_severity": ch.min_severity,
                "kinds": ch.kinds,
                "preset": ch.preset.unwrap_or(WebhookPreset::Generic),
                "url_env": ch.url_env,
                "url_env_set": url_env_set,
                "token_env": ch.token_env,
                "token_env_set": token_env_set,
                "auth_header_env": ch.auth_header_env,
                "auth_header_env_set": auth_header_env_set,
                "availability": availability,
            })
        }
    }
}

pub fn status_report(fleet: Option<&Fleet>, state_dir: &Path) -> Result<Value> {
    let cfg = effective_config(fleet);
    let (_, now_s) = now_utc_and_secs()?;
    let state = storage::load_state(state_dir).unwrap_or_default();
    let allow_http = allow_local_http_env();
    let channels: Vec<Value> = cfg
        .channels
        .iter()
        .map(|ch| channel_status_json(ch, allow_http))
        .collect();
    let receipts = storage::read_receipts(state_dir, 50).unwrap_or_default();
    let unread = state.recent_events.len();
    Ok(json!({
        "enabled": cfg.enabled,
        "role": cfg.role,
        "cooldown_secs": cfg.cooldown_secs,
        "worker_needs_input_grace_secs": cfg.worker_needs_input_grace_secs,
        "notify_on_recovery": cfg.notify_on_recovery,
        "quiet_hours": {
            "enabled": cfg.quiet_hours.enabled,
            "start": cfg.quiet_hours.start,
            "end": cfg.quiet_hours.end,
            "timezone": cfg.quiet_hours.timezone,
            "allow_critical": cfg.quiet_hours.allow_critical,
            "active": is_quiet_hours(&cfg.quiet_hours, now_s),
        },
        "quiet_hours_active": is_quiet_hours(&cfg.quiet_hours, now_s),
        "coverage": state.coverage.coverage,
        "unreachable_hosts": state.coverage.unreachable_hosts,
        "active_alerts_count": state.snapshot.active_alerts.len(),
        "unread_count": unread,
        "channels": channels,
        "events": state.recent_events.iter().rev().take(50).cloned().collect::<Vec<_>>(),
        "receipts": receipts,
    }))
}

pub fn list_report(state_dir: &Path, limit: usize) -> Result<Value> {
    let cap = limit.min(storage::MAX_RECEIPTS_ENTRIES);
    let state = storage::load_state(state_dir).unwrap_or_default();
    let events: Vec<NotificationEvent> = state
        .recent_events
        .iter()
        .rev()
        .take(cap)
        .cloned()
        .collect();
    let receipts = storage::read_receipts(state_dir, cap).unwrap_or_default();
    Ok(json!({
        "coverage": state.coverage.coverage,
        "unreachable_hosts": state.coverage.unreachable_hosts,
        "events": events,
        "receipts": receipts,
    }))
}

pub fn test_preview(
    fleet: Option<&Fleet>,
    channel_filter: Option<&str>,
    severity: NotificationSeverity,
    allow_local_http: bool,
) -> Result<(
    NotificationEvent,
    Vec<Value>,
    Vec<NotificationChannelConfig>,
)> {
    let cfg = effective_config(fleet);
    let (now_utc, _) = now_utc_and_secs()?;
    let host = local_host_id(fleet);
    let event = build_test_event(&host, severity, &now_utc);
    let mut selected: Vec<NotificationChannelConfig> = Vec::new();
    for ch in &cfg.channels {
        if let Some(target) = channel_filter {
            if ch.id == target {
                selected.push(ch.clone());
            }
        } else if ch.enabled {
            selected.push(ch.clone());
        }
    }
    if let Some(target) = channel_filter
        && selected.is_empty()
    {
        bail!("notification channel '{target}' not found in configuration");
    }
    let allow_http = allow_local_http || allow_local_http_env();
    let targets: Vec<Value> = selected
        .iter()
        .map(|ch| {
            let mut status = channel_status_json(ch, allow_http);
            if ch.kind == NotificationChannelKind::Webhook {
                let preset = ch.preset.unwrap_or(WebhookPreset::Generic);
                status["payload_preview"] = format_webhook_payload(&event, preset);
            }
            status
        })
        .collect();
    Ok((event, targets, selected))
}

pub fn execute_test(
    fleet: Option<&Fleet>,
    state_dir: &Path,
    channel_filter: Option<&str>,
    severity: NotificationSeverity,
    dry_run: bool,
    allow_local_http: bool,
) -> Result<Value> {
    let (event, targets, selected) =
        test_preview(fleet, channel_filter, severity, allow_local_http)?;
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "event": event,
            "channels": targets,
        }));
    }
    let cfg = effective_config(fleet);
    let (now_utc, _) = now_utc_and_secs()?;
    let allow_http = allow_local_http || allow_local_http_env();
    let mut receipts = Vec::new();
    let mut studio_delivered = false;
    let (_cancel_tx, cancel_rx) = std::sync::mpsc::sync_channel::<()>(1);
    for ch in &selected {
        let adapter: Box<dyn NotificationChannel> = match ch.kind {
            NotificationChannelKind::OsDesktop => Box::new(OsDesktopChannel::new(ch.id.clone())),
            NotificationChannelKind::StudioUi => Box::new(StudioUiChannel::new(ch.id.clone())),
            NotificationChannelKind::Webhook => match WebhookChannel::from_config(ch, allow_http) {
                Ok(wh) => Box::new(wh),
                Err(_) => {
                    receipts.push(build_receipt(
                        &event,
                        &ch.id,
                        "failed_invalid_config".into(),
                        None,
                        0,
                        0,
                        &now_utc,
                    ));
                    continue;
                }
            },
        };
        let timeout = match ch.kind {
            NotificationChannelKind::Webhook => keel::notifications::WEBHOOK_TIMEOUT,
            NotificationChannelKind::OsDesktop => keel::notifications::OS_DESKTOP_TIMEOUT,
            NotificationChannelKind::StudioUi => Duration::from_secs(1),
        };
        let started = std::time::Instant::now();
        let (outcome, attempts) = if ch.kind == NotificationChannelKind::Webhook {
            keel::notifications::webhook::deliver_with_retry(
                adapter.as_ref(),
                &event,
                timeout,
                &cfg.retry,
                &cancel_rx,
            )
        } else {
            let res = adapter.deliver(&event, timeout);
            let n = if matches!(res, keel::notifications::DeliveryOutcome::Skipped { .. }) {
                0
            } else {
                1
            };
            (res, n)
        };
        let duration_ms = started.elapsed().as_millis() as u64;
        if ch.kind == NotificationChannelKind::StudioUi
            && matches!(
                outcome,
                keel::notifications::DeliveryOutcome::Delivered { .. }
            )
        {
            studio_delivered = true;
        }
        receipts.push(build_receipt(
            &event,
            &ch.id,
            outcome.outcome_label(),
            outcome.http_status(),
            attempts,
            duration_ms,
            &now_utc,
        ));
    }
    let _ = storage::append_receipts(state_dir, &receipts);
    if studio_delivered {
        let mut st = storage::load_state(state_dir).unwrap_or_default();
        st.push_events(std::slice::from_ref(&event));
        st.updated_utc = now_utc;
        let _ = storage::save_state(state_dir, &mut st);
    }
    Ok(json!({
        "dry_run": false,
        "event": event,
        "channels": targets,
        "receipts": receipts,
    }))
}

fn collect_snapshot(
    fleet: Option<&Fleet>,
    state_dir: &Path,
    governor_state: Option<&str>,
    security_report: Option<&security::Report>,
) -> MonitorSnapshot {
    let host = local_host_id(fleet);
    let mut snap = MonitorSnapshot::default();

    // Control stop flags.
    if let Ok(flags) = control::read(state_dir) {
        snap.emergency_stops.push(EmergencyStopSnapshot {
            host: host.clone(),
            paused: flags.paused,
            block_new: flags.block_new,
            revoke_l3: flags.revoke_l3,
        });
    }

    // Detached jobs.
    if let Ok(list) = jobs::list(state_dir, 64) {
        for item in list.jobs {
            let job = &item["job"];
            if let (Some(id), Some(kind), Some(status)) = (
                job["job_id"].as_str(),
                job["kind"].as_str(),
                job["status"].as_str(),
            ) {
                snap.jobs.push(JobSnapshot {
                    host: host.clone(),
                    job_id: id.to_owned(),
                    kind: kind.to_owned(),
                    status: status.to_owned(),
                    reap_reason: None,
                });
            }
        }
    }

    // Pending MCP proposals & Spec 19 proposals.
    if let Ok(pending) = crate::mcp_write::list_pending_proposals(state_dir) {
        for p in pending {
            if let Some(id) = p["proposal_id"].as_str() {
                snap.approvals.push(ApprovalSnapshot {
                    host: host.clone(),
                    proposal_id: id.to_owned(),
                    summary: p["summary"]
                        .as_str()
                        .unwrap_or("Pending MCP proposal")
                        .to_owned(),
                    source: "mcp_proposal".into(),
                });
            }
        }
    }
    if let Ok(entries) = managed_fs::bounded_entries(&state_dir.join("proposals"), 64) {
        for entry in entries {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(bytes) = managed_fs::read_prefix(&path, 16 * 1024)
                && let Ok(val) = serde_json::from_slice::<Value>(&bytes)
                && val["status"].as_str() == Some("pending")
                && let Some(id) = val["id"].as_str()
            {
                let title = val["title"]
                    .as_str()
                    .or_else(|| val["summary"].as_str())
                    .unwrap_or("Pending proposal");
                snap.approvals.push(ApprovalSnapshot {
                    host: host.clone(),
                    proposal_id: id.to_owned(),
                    summary: format!("Pending proposal: {title}"),
                    source: "proposal".into(),
                });
            }
        }
    }

    // Loop engine states (local).
    if let Ok(loops_val) = crate::loop_engine::list_read_only()
        && let Some(rows) = loops_val.get("milestones").and_then(Value::as_array)
    {
        for row in rows {
            if let Some(lane_id) = row.get("milestone_id").and_then(Value::as_str) {
                let phase_kind = row
                    .pointer("/phase/kind")
                    .or_else(|| row.get("stage"))
                    .and_then(Value::as_str)
                    .unwrap_or("active");
                snap.loops.push(LoopSnapshot {
                    host: host.clone(),
                    lane_id: lane_id.to_owned(),
                    project: row
                        .get("factory")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    phase: phase_kind.to_owned(),
                });
            }
        }
    }

    // Workers (bounded probe; incomplete probes fail closed to Unknown).
    if let Ok(roster) = crate::worker_roster(fleet, None) {
        let unavailable: std::collections::BTreeSet<&str> = roster
            .hosts_unavailable
            .iter()
            .map(String::as_str)
            .collect();
        if let Some(f) = fleet {
            for id in f.hosts.keys() {
                snap.host_reachability.push(HostReachabilitySnapshot {
                    host: id.clone(),
                    reachable: !unavailable.contains(id.as_str()),
                    stale: false,
                });
            }
        } else {
            snap.host_reachability.push(HostReachabilitySnapshot {
                host: host.clone(),
                reachable: !unavailable.contains(host.as_str()),
                stale: false,
            });
        }
        for w in &roster.workers {
            snap.workers.push(WorkerSnapshot {
                host: w.host.clone(),
                worker_id: format!("{:?}:{}", w.harness, w.pid).to_ascii_lowercase(),
                project: w.project.clone(),
                lifecycle: w.lifecycle,
                probe_complete: w.lifecycle != LifecycleState::Unknown,
            });
        }
    }

    // Host health (governor + critical Spec 35 security findings).
    let crit_ids = security_report
        .map(security::Report::critical_finding_titles)
        .unwrap_or_default();
    if governor_state.is_some() || !crit_ids.is_empty() {
        snap.host_health.push(HostHealthSnapshot {
            host,
            governor_state: governor_state.unwrap_or("green").to_ascii_lowercase(),
            critical_security_ids: crit_ids,
        });
    }

    snap
}

pub fn evaluate_headless_tick(
    fleet: Option<&Fleet>,
    gov: Option<&governor::Governor<'_>>,
) -> Result<Value> {
    let cfg = effective_config(fleet);
    if !cfg.enabled {
        return Ok(json!({"enabled": false, "emitted": 0}));
    }
    let state_dir = jobs::state_dir()?;
    let (now_utc, now_s) = now_utc_and_secs()?;
    let mut state = storage::load_state(&state_dir).unwrap_or_default();
    let gov_label = gov.map(|g| format!("{:?}", g.state).to_ascii_lowercase());
    let current = collect_snapshot(fleet, &state_dir, gov_label.as_deref(), None);
    let opts = DeriveOptions {
        worker_needs_input_grace_secs: cfg.worker_needs_input_grace_secs,
        notify_on_recovery: cfg.notify_on_recovery,
    };
    let (next_snapshot, events) =
        derive_transitions_with_options(&state.snapshot, &current, &now_utc, opts);
    let coverage = compute_coverage(&next_snapshot);
    let channels = build_channels(&cfg, allow_local_http_env());
    let router = NotificationRouter {
        config: &cfg,
        channels,
    };
    let routed = router.process_events(
        &events,
        &mut state.cooldowns,
        &mut state.rate_windows,
        &now_utc,
        now_s,
    );
    let _ = storage::append_receipts(&state_dir, &routed.receipts);
    state.snapshot = next_snapshot;
    state.coverage = coverage;
    state.updated_utc = now_utc;
    if !routed.studio_events.is_empty() {
        state.push_events(&routed.studio_events);
    } else if !events.is_empty() {
        state.push_events(&events);
    }
    storage::save_state(&state_dir, &mut state)?;
    Ok(json!({
        "enabled": true,
        "emitted": events.len(),
        "receipts": routed.receipts.len(),
        "coverage": state.coverage.coverage,
        "unreachable_hosts": state.coverage.unreachable_hosts,
    }))
}

/// Failure-isolated hook called when a detached job reaches a terminal receipt.
pub fn notify_job_terminal(state_dir: &Path, job: &jobs::Job) {
    let Ok(cfg_path) = crate::discover_config() else {
        return;
    };
    let Ok(fleet) = crate::load_fleet(cfg_path.as_deref()) else {
        return;
    };
    let cfg = effective_config(fleet.as_ref());
    if !cfg.enabled {
        return;
    }
    let Ok((now_utc, now_s)) = now_utc_and_secs() else {
        return;
    };
    let mut state = storage::load_state(state_dir).unwrap_or_default();
    let mut current = state.snapshot.clone();
    let host = local_host_id(fleet.as_ref());
    current.jobs.retain(|j| j.job_id != job.job_id);
    current.jobs.push(JobSnapshot {
        host,
        job_id: job.job_id.clone(),
        kind: job.kind.clone(),
        status: job.status.clone(),
        reap_reason: None,
    });
    let opts = DeriveOptions {
        worker_needs_input_grace_secs: cfg.worker_needs_input_grace_secs,
        notify_on_recovery: cfg.notify_on_recovery,
    };
    let (next_snapshot, events) =
        derive_transitions_with_options(&state.snapshot, &current, &now_utc, opts);
    if events.is_empty() {
        state.snapshot = next_snapshot;
        let _ = storage::save_state(state_dir, &mut state);
        return;
    }
    let channels = build_channels(&cfg, allow_local_http_env());
    let router = NotificationRouter {
        config: &cfg,
        channels,
    };
    let routed = router.process_events(
        &events,
        &mut state.cooldowns,
        &mut state.rate_windows,
        &now_utc,
        now_s,
    );
    let _ = storage::append_receipts(state_dir, &routed.receipts);
    state.snapshot = next_snapshot;
    state.updated_utc = now_utc;
    state.push_events(&events);
    let _ = storage::save_state(state_dir, &mut state);
}

/// Failure-isolated hook called after a Spec 35 local security scan.
pub fn notify_security_scan(config: Option<&Path>, report: &security::Report) {
    let crit_ids = report.critical_finding_titles();
    if crit_ids.is_empty() {
        return;
    }
    let Ok(fleet) = crate::load_fleet(config) else {
        return;
    };
    let cfg = effective_config(fleet.as_ref());
    if !cfg.enabled {
        return;
    }
    let Ok(state_dir) = jobs::state_dir() else {
        return;
    };
    let Ok((now_utc, now_s)) = now_utc_and_secs() else {
        return;
    };
    let mut state = storage::load_state(&state_dir).unwrap_or_default();
    let host = local_host_id(fleet.as_ref());
    let mut current = state.snapshot.clone();
    current.host_health.retain(|h| h.host != host);
    current.host_health.push(HostHealthSnapshot {
        host,
        governor_state: "green".into(),
        critical_security_ids: crit_ids,
    });
    let opts = DeriveOptions {
        worker_needs_input_grace_secs: cfg.worker_needs_input_grace_secs,
        notify_on_recovery: cfg.notify_on_recovery,
    };
    let (next_snapshot, events) =
        derive_transitions_with_options(&state.snapshot, &current, &now_utc, opts);
    if !events.is_empty() {
        let channels = build_channels(&cfg, allow_local_http_env());
        let router = NotificationRouter {
            config: &cfg,
            channels,
        };
        let routed = router.process_events(
            &events,
            &mut state.cooldowns,
            &mut state.rate_windows,
            &now_utc,
            now_s,
        );
        let _ = storage::append_receipts(&state_dir, &routed.receipts);
        state.push_events(&events);
    }
    state.snapshot = next_snapshot;
    state.updated_utc = now_utc;
    let _ = storage::save_state(&state_dir, &mut state);
}

#[allow(dead_code)]
fn _unused_hook_block_marker(_: HookBlockSnapshot) {}

pub fn run(command: Command, out: &mut impl Write) -> Result<ExitCode> {
    let state_dir = jobs::state_dir()?;
    match command {
        Command::Status { config, json } => {
            let fleet = crate::load_fleet(config.as_deref())?;
            let report = status_report(fleet.as_ref(), &state_dir)?;
            if json {
                crate::json(out, &report)?;
            } else {
                writeln!(
                    out,
                    "Notifications: {}  role={}  coverage={}  grace={}s",
                    if report["enabled"].as_bool() == Some(true) {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    report["role"].as_str().unwrap_or("auto"),
                    report["coverage"].as_str().unwrap_or("complete"),
                    report["worker_needs_input_grace_secs"]
                        .as_u64()
                        .unwrap_or(20),
                )?;
                if let Some(chans) = report["channels"].as_array() {
                    for ch in chans {
                        writeln!(
                            out,
                            "  - {} ({}) enabled={} status={}",
                            ch["id"].as_str().unwrap_or("?"),
                            ch["kind"].as_str().unwrap_or("?"),
                            ch["enabled"].as_bool().unwrap_or(false),
                            ch["availability"]["status"].as_str().unwrap_or("unknown"),
                        )?;
                    }
                }
            }
        }
        Command::List {
            config: _,
            limit,
            json,
        } => {
            let report = list_report(&state_dir, limit)?;
            if json {
                crate::json(out, &report)?;
            } else {
                if let Some(events) = report["events"].as_array() {
                    for ev in events {
                        writeln!(
                            out,
                            "{} [{}] {} {}",
                            ev["observed_utc"].as_str().unwrap_or(""),
                            ev["severity"].as_str().unwrap_or("info"),
                            ev["id"].as_str().unwrap_or(""),
                            ev["summary"].as_str().unwrap_or(""),
                        )?;
                    }
                }
                if let Some(receipts) = report["receipts"].as_array()
                    && !receipts.is_empty()
                {
                    writeln!(out, "Receipts ({}):", receipts.len())?;
                    for r in receipts {
                        writeln!(
                            out,
                            "  {} {} -> {} ({})",
                            r["recorded_utc"].as_str().unwrap_or(""),
                            r["event_id"].as_str().unwrap_or(""),
                            r["channel_id"].as_str().unwrap_or(""),
                            r["outcome"].as_str().unwrap_or(""),
                        )?;
                    }
                }
            }
        }
        Command::Test {
            config,
            channel,
            severity,
            dry_run,
            allow_local_http,
            json,
        } => {
            let fleet = crate::load_fleet(config.as_deref())?;
            let sev = parse_severity(&severity)?;
            let report = execute_test(
                fleet.as_ref(),
                &state_dir,
                channel.as_deref(),
                sev,
                dry_run,
                allow_local_http,
            )?;
            if json {
                crate::json(out, &report)?;
            } else {
                writeln!(
                    out,
                    "{} test event {} ({})",
                    if dry_run { "Preview" } else { "Sent" },
                    report["event"]["id"].as_str().unwrap_or(""),
                    sev.as_str()
                )?;
            }
        }
        Command::Eval { config, json } => {
            let fleet = crate::load_fleet(config.as_deref())?;
            let report = evaluate_headless_tick(fleet.as_ref(), None)?;
            if json {
                crate::json(out, &report)?;
            } else {
                writeln!(
                    out,
                    "eval enabled={} emitted={} coverage={}",
                    report["enabled"].as_bool().unwrap_or(false),
                    report["emitted"].as_u64().unwrap_or(0),
                    report["coverage"].as_str().unwrap_or("complete"),
                )?;
            }
        }
    }
    let _ = managed_fs::check_directory(&state_dir);
    Ok(ExitCode::SUCCESS)
}
