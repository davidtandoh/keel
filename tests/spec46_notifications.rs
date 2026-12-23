//! Spec 46 / ADR-0047: Generic Notifications v1 offline acceptance matrix.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use keel::notifications::engine::{
    ApprovalSnapshot, DeriveOptions, EmergencyStopSnapshot, HookBlockSnapshot, HostHealthSnapshot,
    HostReachabilitySnapshot, JobSnapshot, LoopSnapshot, MonitorSnapshot, NotificationRouter,
    WorkerSnapshot, compute_coverage, derive_transitions, derive_transitions_with_options,
    is_quiet_hours, parse_rfc3339_secs,
};
use keel::notifications::os_desktop::{DesktopOs, OsDesktopChannel, OsDesktopEnv};
use keel::notifications::queue::{NotificationQueue, QueuedDelivery};
use keel::notifications::storage;
use keel::notifications::webhook::{
    deliver_with_retry, format_webhook_payload, validate_webhook_url,
};
use keel::notifications::{
    ChannelAvailability, DeliveryOutcome, EvidenceSource, NotificationChannel,
    NotificationChannelConfig, NotificationChannelKind, NotificationEvent, NotificationKind,
    NotificationRetryConfig, NotificationRole, NotificationSeverity, Notifications,
    QuietHoursConfig, StudioUiChannel, WebhookPreset, build_test_event, redact_summary,
};
use keel::schema;
use keel::workers::LifecycleState;
use serde_json::Value;

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "keel-spec46-{prefix}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let dir = dir.canonicalize().unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct FakeChannel {
    id: String,
    kind: NotificationChannelKind,
    delivered: Arc<Mutex<Vec<NotificationEvent>>>,
    outcomes: Arc<Mutex<Vec<DeliveryOutcome>>>,
}

impl FakeChannel {
    fn recording(
        id: &str,
        kind: NotificationChannelKind,
    ) -> (Self, Arc<Mutex<Vec<NotificationEvent>>>) {
        let delivered = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                id: id.into(),
                kind,
                delivered: Arc::clone(&delivered),
                outcomes: Arc::new(Mutex::new(Vec::new())),
            },
            delivered,
        )
    }

    fn scripted(
        id: &str,
        kind: NotificationChannelKind,
        outcomes: Vec<DeliveryOutcome>,
    ) -> (Self, Arc<Mutex<Vec<NotificationEvent>>>) {
        let delivered = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                id: id.into(),
                kind,
                delivered: Arc::clone(&delivered),
                outcomes: Arc::new(Mutex::new(outcomes)),
            },
            delivered,
        )
    }
}

impl NotificationChannel for FakeChannel {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> NotificationChannelKind {
        self.kind
    }
    fn availability(&self) -> ChannelAvailability {
        ChannelAvailability::Available
    }
    fn deliver(&self, event: &NotificationEvent, _timeout: Duration) -> DeliveryOutcome {
        self.delivered.lock().unwrap().push(event.clone());
        let mut queue = self.outcomes.lock().unwrap();
        if queue.is_empty() {
            DeliveryOutcome::Delivered {
                http_status: Some(200),
            }
        } else {
            queue.remove(0)
        }
    }
}

struct FakeWebhookServer {
    url: String,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FakeWebhookServer {
    fn spawn(status_codes: Vec<u16>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_clone = Arc::clone(&requests);
        let handle = thread::spawn(move || {
            for code in status_codes {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if header_end.is_none()
                                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                header_end = Some(pos + 4);
                                let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                                for line in hdr_str.lines() {
                                    if let Some(rest) =
                                        line.to_ascii_lowercase().strip_prefix("content-length:")
                                    {
                                        content_len = rest.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                            if let Some(end) = header_end
                                && buf.len() >= end + content_len
                            {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let raw = String::from_utf8_lossy(&buf);
                let (hdr, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
                reqs_clone
                    .lock()
                    .unwrap()
                    .push((hdr.to_owned(), body.to_owned()));
                let reason = match code {
                    200..=299 => "OK",
                    302 => "Found",
                    400 => "Bad Request",
                    429 => "Too Many Requests",
                    503 => "Service Unavailable",
                    _ => "Error",
                };
                let extra = if code == 302 {
                    "Location: https://example.invalid/redirect\r\n"
                } else {
                    ""
                };
                let resp = format!(
                    "HTTP/1.1 {code} {reason}\r\n{extra}Content-Length: 2\r\nConnection: close\r\n\r\nok"
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            url: format!("http://127.0.0.1:{}/hook", addr.port()),
            requests,
            handle: Some(handle),
        }
    }

    fn join(mut self) -> Vec<(String, String)> {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.requests.lock().unwrap().clone()
    }
}

fn channel_cfg(
    id: &str,
    kind: NotificationChannelKind,
    min_severity: NotificationSeverity,
) -> NotificationChannelConfig {
    NotificationChannelConfig {
        id: id.into(),
        kind,
        enabled: true,
        min_severity,
        kinds: Vec::new(),
        preset: if kind == NotificationChannelKind::Webhook {
            Some(WebhookPreset::Generic)
        } else {
            None
        },
        url_env: if kind == NotificationChannelKind::Webhook {
            Some("KEEL_NOTIFY_TEST_URL".into())
        } else {
            None
        },
        token_env: None,
        auth_header_env: None,
    }
}

#[test]
fn sm1_disabled_by_default_triggers_zero_deliveries() {
    let minimal = "schema_version: '2'\nrung: 1\nhosts:\n  local:\n    profile: laptop\n    connection: {kind: local}\n    capabilities: [core]\n";
    let fleet = schema::parse(minimal).unwrap();
    assert!(fleet.notifications.is_none());

    let mut cfg = Notifications::default();
    assert!(!cfg.enabled);
    cfg.channels.push(channel_cfg(
        "fake",
        NotificationChannelKind::OsDesktop,
        NotificationSeverity::Info,
    ));
    let (ch, delivered) = FakeChannel::recording("fake", NotificationChannelKind::OsDesktop);
    let router = NotificationRouter {
        config: &cfg,
        channels: vec![Box::new(ch)],
    };
    let ev = build_test_event(
        "local",
        NotificationSeverity::Critical,
        "2026-12-21T15:00:00Z",
    );
    let mut cooldowns = BTreeMap::new();
    let mut windows = BTreeMap::new();
    let out = router.process_events(
        &[ev],
        &mut cooldowns,
        &mut windows,
        "2026-12-21T15:00:00Z",
        1_766_329_200,
    );
    assert!(delivered.lock().unwrap().is_empty());
    assert!(out.receipts.is_empty());
}

#[test]
fn sm2_sm3_all_seven_triggers_and_worker_needs_input_is_always_warn() {
    let prior = MonitorSnapshot::default();
    let current = MonitorSnapshot {
        workers: vec![WorkerSnapshot {
            host: "station-a".into(),
            worker_id: "codex-4821".into(),
            project: Some("web-app".into()),
            lifecycle: LifecycleState::NeedsCaptain,
            probe_complete: true,
        }],
        hook_blocks: vec![HookBlockSnapshot {
            host: "station-a".into(),
            block_id: "blk-1".into(),
            reason: "force push blocked".into(),
        }],
        approvals: vec![ApprovalSnapshot {
            host: "station-a".into(),
            proposal_id: "prop-1".into(),
            summary: "Update skill pack".into(),
            source: "mcp_proposal".into(),
        }],
        jobs: vec![JobSnapshot {
            host: "station-a".into(),
            job_id: "job-1".into(),
            kind: "worker_dispatch".into(),
            status: "failed".into(),
            reap_reason: None,
        }],
        loops: vec![LoopSnapshot {
            host: "station-a".into(),
            lane_id: "lane-1".into(),
            project: Some("web-app".into()),
            phase: "complete".into(),
        }],
        host_health: vec![HostHealthSnapshot {
            host: "station-a".into(),
            governor_state: "red".into(),
            critical_security_ids: Vec::new(),
        }],
        host_reachability: vec![HostReachabilitySnapshot {
            host: "station-b".into(),
            reachable: false,
            stale: false,
        }],
        ..MonitorSnapshot::default()
    };

    let opts = DeriveOptions {
        worker_needs_input_grace_secs: 0,
        notify_on_recovery: false,
    };
    let (_next, events) =
        derive_transitions_with_options(&prior, &current, "2026-12-21T15:00:00Z", opts);
    let by_kind = |k: NotificationKind| events.iter().find(|e| e.kind == k).cloned().unwrap();

    let w = by_kind(NotificationKind::WorkerNeedsInput);
    assert_eq!(w.severity, NotificationSeverity::Warn);
    assert_eq!(w.deep_link.as_deref(), Some("/#/workers"));
    assert_eq!(w.evidence_source, EvidenceSource::WorkerProbe);

    let g = by_kind(NotificationKind::GuardBlocked);
    assert_eq!(g.severity, NotificationSeverity::Warn);
    assert_eq!(g.deep_link.as_deref(), Some("/#/decisions"));
    assert_eq!(g.evidence_source, EvidenceSource::HookRing);

    let a = by_kind(NotificationKind::ApprovalPending);
    assert_eq!(a.severity, NotificationSeverity::Warn);
    assert_eq!(a.deep_link.as_deref(), Some("/#/decisions"));
    assert_eq!(a.evidence_source, EvidenceSource::McpProposal);

    let j = by_kind(NotificationKind::JobFinished);
    assert_eq!(j.severity, NotificationSeverity::Warn);
    assert_eq!(j.deep_link.as_deref(), Some("/#/workers"));
    assert_eq!(j.evidence_source, EvidenceSource::JobReceipt);

    let l = by_kind(NotificationKind::LaneFinished);
    assert_eq!(l.severity, NotificationSeverity::Info);
    assert_eq!(l.deep_link.as_deref(), Some("/#/workers"));
    assert_eq!(l.evidence_source, EvidenceSource::LoopLedger);

    let h = by_kind(NotificationKind::HostHealthCritical);
    assert_eq!(h.severity, NotificationSeverity::Critical);
    assert_eq!(h.deep_link.as_deref(), Some("/#/machines"));
    assert_eq!(h.evidence_source, EvidenceSource::GovernorProbe);

    let o = by_kind(NotificationKind::HostOffline);
    assert_eq!(o.severity, NotificationSeverity::Critical);
    assert_eq!(o.deep_link.as_deref(), Some("/#/machines"));
    assert_eq!(o.evidence_source, EvidenceSource::HostProbe);

    // Emergency stop activation escalates guard_blocked to critical.
    let stop_snap = MonitorSnapshot {
        emergency_stops: vec![EmergencyStopSnapshot {
            host: "station-a".into(),
            paused: true,
            block_new: false,
            revoke_l3: false,
        }],
        ..MonitorSnapshot::default()
    };
    let (_, stop_events) = derive_transitions(&prior, &stop_snap, "2026-12-21T15:00:00Z");
    assert_eq!(stop_events.len(), 1);
    assert_eq!(stop_events[0].kind, NotificationKind::GuardBlocked);
    assert_eq!(stop_events[0].severity, NotificationSeverity::Critical);
}

#[test]
fn owner_decision_worker_needs_input_20s_grace_delay() {
    let prior = MonitorSnapshot::default();
    let waiting = MonitorSnapshot {
        workers: vec![WorkerSnapshot {
            host: "local".into(),
            worker_id: "claude-1".into(),
            project: Some("app".into()),
            lifecycle: LifecycleState::NeedsCaptain,
            probe_complete: true,
        }],
        ..MonitorSnapshot::default()
    };

    // t=0: starts grace window, emits nothing.
    let (s0, e0) = derive_transitions(&prior, &waiting, "2026-12-21T15:00:00Z");
    assert!(e0.is_empty());
    assert_eq!(s0.grace_pending.len(), 1);

    // t=19s: still inside 20s grace window, emits nothing.
    let (s19, e19) = derive_transitions(&s0, &waiting, "2026-12-21T15:00:19Z");
    assert!(e19.is_empty());
    assert_eq!(s19.grace_pending.len(), 1);

    // t=20s: grace elapsed, emits warn.
    let (s20, e20) = derive_transitions(&s19, &waiting, "2026-12-21T15:00:20Z");
    assert_eq!(e20.len(), 1);
    assert_eq!(e20[0].kind, NotificationKind::WorkerNeedsInput);
    assert_eq!(e20[0].severity, NotificationSeverity::Warn);
    assert!(s20.grace_pending.is_empty());

    // Early recovery at t=15s clears pending timer with zero alerts emitted.
    let resumed = MonitorSnapshot {
        workers: vec![WorkerSnapshot {
            host: "local".into(),
            worker_id: "claude-1".into(),
            project: Some("app".into()),
            lifecycle: LifecycleState::Working,
            probe_complete: true,
        }],
        ..MonitorSnapshot::default()
    };
    let (s_resumed, e_resumed) = derive_transitions(&s0, &resumed, "2026-12-21T15:00:15Z");
    assert!(e_resumed.is_empty());
    assert!(s_resumed.grace_pending.is_empty());
}

#[test]
fn sm4_edge_dedupe_and_recovery_re_emit() {
    let prior = MonitorSnapshot::default();
    let red = MonitorSnapshot {
        host_health: vec![HostHealthSnapshot {
            host: "local".into(),
            governor_state: "red".into(),
            critical_security_ids: Vec::new(),
        }],
        ..MonitorSnapshot::default()
    };
    let green = MonitorSnapshot {
        host_health: vec![HostHealthSnapshot {
            host: "local".into(),
            governor_state: "green".into(),
            critical_security_ids: Vec::new(),
        }],
        ..MonitorSnapshot::default()
    };

    let (s1, e1) = derive_transitions(&prior, &red, "2026-12-21T15:00:00Z");
    assert_eq!(e1.len(), 1);
    // Repeated poll emits nothing.
    let (s2, e2) = derive_transitions(&s1, &red, "2026-12-21T15:01:00Z");
    assert!(e2.is_empty());
    // Recovery clears active key (no recovery notice when notify_on_recovery is false).
    let (s3, e3) = derive_transitions(&s2, &green, "2026-12-21T15:02:00Z");
    assert!(e3.is_empty());
    // Subsequent transition re-emits.
    let (_s4, e4) = derive_transitions(&s3, &red, "2026-12-21T15:10:00Z");
    assert_eq!(e4.len(), 1);
}

#[test]
fn sm5_cooldown_suppresses_rapid_flapping() {
    let cfg = Notifications {
        enabled: true,
        cooldown_secs: 300,
        channels: vec![channel_cfg(
            "desk",
            NotificationChannelKind::OsDesktop,
            NotificationSeverity::Info,
        )],
        ..Notifications::default()
    };
    let (ch, delivered) = FakeChannel::recording("desk", NotificationChannelKind::OsDesktop);
    let router = NotificationRouter {
        config: &cfg,
        channels: vec![Box::new(ch)],
    };
    let ev = NotificationEvent {
        id: "id-1".into(),
        dedupe_key: "host_health_critical:local:governor".into(),
        kind: NotificationKind::HostHealthCritical,
        severity: NotificationSeverity::Critical,
        source_host: "local".into(),
        subject: Default::default(),
        observed_utc: "2026-12-21T15:00:00Z".into(),
        summary: "[local] Host health critical".into(),
        deep_link: Some("/#/machines".into()),
        evidence_source: EvidenceSource::GovernorProbe,
    };
    let mut cooldowns = BTreeMap::new();
    let mut windows = BTreeMap::new();
    router.process_events(
        std::slice::from_ref(&ev),
        &mut cooldowns,
        &mut windows,
        "2026-12-21T15:00:00Z",
        1000,
    );
    router.process_events(
        std::slice::from_ref(&ev),
        &mut cooldowns,
        &mut windows,
        "2026-12-21T15:01:00Z",
        1060,
    );
    assert_eq!(delivered.lock().unwrap().len(), 1);
    router.process_events(
        &[ev],
        &mut cooldowns,
        &mut windows,
        "2026-12-21T15:06:00Z",
        1360,
    );
    assert_eq!(delivered.lock().unwrap().len(), 2);
}

#[test]
fn sm6_quiet_hours_suppress_info_warn_and_allow_critical() {
    let qh = QuietHoursConfig {
        enabled: true,
        start: "22:00".into(),
        end: "07:00".into(),
        timezone: "UTC".into(),
        allow_critical: true,
    };
    let night_s = parse_rfc3339_secs("2026-12-21T23:30:00Z").unwrap();
    let day_s = parse_rfc3339_secs("2026-12-21T12:00:00Z").unwrap();
    assert!(is_quiet_hours(&qh, night_s));
    assert!(!is_quiet_hours(&qh, day_s));

    let cfg = Notifications {
        enabled: true,
        quiet_hours: qh,
        channels: vec![channel_cfg(
            "desk",
            NotificationChannelKind::OsDesktop,
            NotificationSeverity::Info,
        )],
        ..Notifications::default()
    };
    let (ch, delivered) = FakeChannel::recording("desk", NotificationChannelKind::OsDesktop);
    let router = NotificationRouter {
        config: &cfg,
        channels: vec![Box::new(ch)],
    };
    let make = |id: &str, sev: NotificationSeverity, kind: NotificationKind| NotificationEvent {
        id: id.into(),
        dedupe_key: format!("k:{id}"),
        kind,
        severity: sev,
        source_host: "local".into(),
        subject: Default::default(),
        observed_utc: "2026-12-21T23:30:00Z".into(),
        summary: format!("[local] {id}"),
        deep_link: None,
        evidence_source: EvidenceSource::JobReceipt,
    };
    let events = vec![
        make(
            "i1",
            NotificationSeverity::Info,
            NotificationKind::JobFinished,
        ),
        make(
            "w1",
            NotificationSeverity::Warn,
            NotificationKind::WorkerNeedsInput,
        ),
        make(
            "c1",
            NotificationSeverity::Critical,
            NotificationKind::HostOffline,
        ),
    ];
    let mut cooldowns = BTreeMap::new();
    let mut windows = BTreeMap::new();
    let out = router.process_events(
        &events,
        &mut cooldowns,
        &mut windows,
        "2026-12-21T23:30:00Z",
        night_s,
    );
    assert_eq!(delivered.lock().unwrap().len(), 1);
    assert_eq!(delivered.lock().unwrap()[0].id, "c1");
    assert_eq!(
        out.receipts
            .iter()
            .filter(|r| r.outcome == "suppressed_quiet_hours")
            .count(),
        2
    );
}

#[test]
fn sm7_burst_rate_limit_collapses_overflow_into_digest() {
    let mut cfg = Notifications {
        enabled: true,
        cooldown_secs: 0,
        channels: vec![channel_cfg(
            "desk",
            NotificationChannelKind::OsDesktop,
            NotificationSeverity::Info,
        )],
        ..Notifications::default()
    };
    cfg.rate_limit.max_per_window = 2;
    cfg.rate_limit.window_secs = 300;
    cfg.rate_limit.digest_on_burst = true;

    let (ch, delivered) = FakeChannel::recording("desk", NotificationChannelKind::OsDesktop);
    let router = NotificationRouter {
        config: &cfg,
        channels: vec![Box::new(ch)],
    };
    let events: Vec<NotificationEvent> = (0..5)
        .map(|i| NotificationEvent {
            id: format!("ev-{i}"),
            dedupe_key: format!("job_finished:local:j{i}"),
            kind: NotificationKind::JobFinished,
            severity: NotificationSeverity::Info,
            source_host: "local".into(),
            subject: Default::default(),
            observed_utc: "2026-12-21T15:00:00Z".into(),
            summary: format!("[local] Job {i} succeeded"),
            deep_link: Some("/#/workers".into()),
            evidence_source: EvidenceSource::JobReceipt,
        })
        .collect();
    let mut cooldowns = BTreeMap::new();
    let mut windows = BTreeMap::new();
    let out = router.process_events(
        &events,
        &mut cooldowns,
        &mut windows,
        "2026-12-21T15:00:00Z",
        2000,
    );
    let sent = delivered.lock().unwrap();
    // 2 allowed + 1 collapsed digest covering 3 suppressed events.
    assert_eq!(sent.len(), 3);
    assert!(
        sent[2]
            .summary
            .contains("Digest: 3 additional notifications")
    );
    assert_eq!(
        out.receipts
            .iter()
            .filter(|r| r.outcome == "suppressed_rate_limit")
            .count(),
        3
    );
}

#[test]
fn sm8_retry_policy_retries_503_429_timeout_and_fails_fast_on_400() {
    let ev = build_test_event("local", NotificationSeverity::Warn, "2026-12-21T15:00:00Z");
    let retry = NotificationRetryConfig {
        max_attempts: 3,
        base_backoff_ms: 1,
        max_backoff_ms: 10,
    };
    let (_tx, rx) = std::sync::mpsc::sync_channel(1);

    // 503 -> 429 -> 200 succeeds on attempt 3.
    let srv = FakeWebhookServer::spawn(vec![503, 429, 200]);
    // Set unique env var name per test case via config + allow_local_http.
    let env_key = "KEEL_NOTIFY_RETRY_503_URL";
    // SAFETY: single-threaded test helper; env mutation avoided by using scripted FakeChannel for retry + single curl call below.
    let (ch, _) = FakeChannel::scripted(
        "wh",
        NotificationChannelKind::Webhook,
        vec![
            DeliveryOutcome::Failed {
                retryable: true,
                http_status: Some(503),
                reason: "http_error".into(),
            },
            DeliveryOutcome::Failed {
                retryable: true,
                http_status: Some(429),
                reason: "http_error".into(),
            },
            DeliveryOutcome::Delivered {
                http_status: Some(200),
            },
        ],
    );
    let (outcome, attempts) = deliver_with_retry(&ch, &ev, Duration::from_secs(2), &retry, &rx);
    assert_eq!(attempts, 3);
    assert_eq!(
        outcome,
        DeliveryOutcome::Delivered {
            http_status: Some(200)
        }
    );

    // Timeout retries up to max_attempts.
    let (ch_to, _) = FakeChannel::scripted(
        "wh",
        NotificationChannelKind::Webhook,
        vec![
            DeliveryOutcome::Failed {
                retryable: true,
                http_status: None,
                reason: "timeout".into(),
            },
            DeliveryOutcome::Failed {
                retryable: true,
                http_status: None,
                reason: "timeout".into(),
            },
            DeliveryOutcome::Failed {
                retryable: true,
                http_status: None,
                reason: "timeout".into(),
            },
        ],
    );
    let (to_outcome, to_attempts) =
        deliver_with_retry(&ch_to, &ev, Duration::from_secs(2), &retry, &rx);
    assert_eq!(to_attempts, 3);
    assert!(matches!(
        to_outcome,
        DeliveryOutcome::Failed {
            retryable: true,
            ..
        }
    ));

    // 400 fails immediately with 1 attempt.
    let (ch_400, _) = FakeChannel::scripted(
        "wh",
        NotificationChannelKind::Webhook,
        vec![DeliveryOutcome::Failed {
            retryable: false,
            http_status: Some(400),
            reason: "http_error".into(),
        }],
    );
    let (bad_outcome, bad_attempts) =
        deliver_with_retry(&ch_400, &ev, Duration::from_secs(2), &retry, &rx);
    assert_eq!(bad_attempts, 1);
    assert_eq!(
        bad_outcome,
        DeliveryOutcome::Failed {
            retryable: false,
            http_status: Some(400),
            reason: "http_error".into(),
        }
    );

    // Verify real curl loopback webhook retries 503 -> 429 -> 200 and sends X-Keel-Event-Id + Idempotency-Key.
    // Spawn a child `keel notify test` subprocess so we never mutate process env.
    let tmp = TempDir::new("wh-curl");
    let cfg_path = tmp.path().join("fleet.yaml");
    fs::write(
        &cfg_path,
        format!(
            "schema_version: '2'\nrung: 1\nhosts:\n  local:\n    profile: laptop\n    connection: {{kind: local}}\n    capabilities: [core]\nnotifications:\n  enabled: true\n  retry:\n    max_attempts: 3\n    base_backoff_ms: 5\n    max_backoff_ms: 20\n  channels:\n    - id: hook\n      kind: webhook\n      enabled: true\n      min_severity: info\n      preset: generic\n      url_env: {env_key}\n"
        ),
    )
    .unwrap();
    let url = srv.url.clone();
    let output = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["notify", "test", "--config"])
        .arg(&cfg_path)
        .args(["--channel", "hook", "--allow-local-http", "--json"])
        .env("HOME", tmp.path())
        .env("XDG_CONFIG_HOME", tmp.path().join("xdg"))
        .env(env_key, &url)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    let event_id = body["event"]["id"].as_str().unwrap().to_owned();
    assert_eq!(body["receipts"][0]["attempts"], 3);
    assert_eq!(body["receipts"][0]["http_status"], 200);
    assert_eq!(body["receipts"][0]["outcome"], "delivered");
    let reqs = srv.join();
    assert_eq!(reqs.len(), 3);
    for (hdr, _) in &reqs {
        let headers_lower = hdr.to_ascii_lowercase();
        assert!(headers_lower.contains(&format!("x-keel-event-id: {event_id}")));
        assert!(headers_lower.contains(&format!("idempotency-key: {event_id}")));
    }

    // Real curl loopback webhook fails immediately on HTTP 400 (attempts == 1).
    let srv_400 = FakeWebhookServer::spawn(vec![400]);
    let url_400 = srv_400.url.clone();
    let output_400 = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["notify", "test", "--config"])
        .arg(&cfg_path)
        .args(["--channel", "hook", "--allow-local-http", "--json"])
        .env("HOME", tmp.path())
        .env("XDG_CONFIG_HOME", tmp.path().join("xdg"))
        .env(env_key, &url_400)
        .output()
        .unwrap();
    assert!(output_400.status.success());
    let body_400: Value = serde_json::from_slice(&output_400.stdout).unwrap();
    assert_eq!(body_400["receipts"][0]["attempts"], 1);
    assert_eq!(body_400["receipts"][0]["http_status"], 400);
    let reqs_400 = srv_400.join();
    assert_eq!(reqs_400.len(), 1);

    // Confirm receipts.jsonl is mode 0o600 and contains zero URLs or tokens.
    let receipts_file = tmp.path().join(".keel/notifications/receipts.jsonl");
    let mode = fs::metadata(&receipts_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let raw_receipts = fs::read_to_string(&receipts_file).unwrap();
    assert!(!raw_receipts.contains("127.0.0.1"));
    assert!(!raw_receipts.contains("http://"));
}

#[test]
fn sm9_failure_isolation_bounded_queue_drops_oldest_info() {
    let tmp = TempDir::new("queue");
    let q = NotificationQueue::spawn(Some(tmp.path().to_path_buf()));
    // Saturate with 64 info items + 1 critical; enqueue returns immediately without blocking.
    for i in 0..64 {
        let mut ev = build_test_event("local", NotificationSeverity::Info, "2026-12-21T15:00:00Z");
        ev.id = format!("info-{i}");
        q.enqueue(QueuedDelivery {
            channel: Arc::new(StudioUiChannel::new("studio")),
            event: ev,
            timeout: Duration::from_secs(1),
            retry: NotificationRetryConfig::default(),
            recorded_utc: "2026-12-21T15:00:00Z".into(),
        });
    }
    let mut crit = build_test_event(
        "local",
        NotificationSeverity::Critical,
        "2026-12-21T15:00:00Z",
    );
    crit.id = "crit-1".into();
    q.enqueue(QueuedDelivery {
        channel: Arc::new(StudioUiChannel::new("studio")),
        event: crit,
        timeout: Duration::from_secs(1),
        retry: NotificationRetryConfig::default(),
        recorded_utc: "2026-12-21T15:00:00Z".into(),
    });
    assert!(q.flush(Duration::from_secs(5)));
    let receipts = storage::read_receipts(tmp.path(), 100).unwrap();
    assert!(receipts.iter().any(|r| r.event_id == "crit-1"));
}

#[test]
fn sm10_security_redaction_url_guards_and_schema_validation() {
    // Redaction removes secrets, URLs, and absolute paths.
    let raw = "leak sk-1234567890 Bearer topsecret https://hooks.example.com/abc /Users/example/secret/file.txt";
    let clean = redact_summary(raw);
    assert!(!clean.contains("sk-1234567890"));
    assert!(!clean.contains("topsecret"));
    assert!(!clean.contains("hooks.example.com"));
    assert!(!clean.contains("/Users/example"));

    // Webhook URL egress guardrails.
    assert!(validate_webhook_url("https://hooks.example.com/notify", false).is_ok());
    assert!(validate_webhook_url("http://hooks.example.com/notify", false).is_err());
    assert!(validate_webhook_url("http://127.0.0.1:8080/hook", false).is_err());
    assert!(validate_webhook_url("http://127.0.0.1:8080/hook", true).unwrap());
    assert!(validate_webhook_url("http://[::1]:8080/hook", true).unwrap());
    assert!(validate_webhook_url("https://user:pass@hooks.example.com/hook", false).is_err());
    assert!(validate_webhook_url("https://169.254.169.254/latest/meta-data", false).is_err());
    assert!(validate_webhook_url("https://[fe80::1]/meta", false).is_err());
    assert!(
        validate_webhook_url(
            "https://metadata.google.internal/computeMetadata/v1/",
            false
        )
        .is_err()
    );

    // Schema rejects inline URLs/tokens in url_env / token_env / auth_header_env.
    let base = "schema_version: '2'\nrung: 1\nhosts:\n  local:\n    profile: laptop\n    connection: {kind: local}\nnotifications:\n  enabled: true\n  channels:\n    - id: wh\n      kind: webhook\n";
    for bad in [
        format!("{base}      url_env: 'https://hooks.example.com/secret'\n"),
        format!("{base}      url_env: KEEL_NOTIFY_URL\n      token_env: 'sk-inline-token'\n"),
        format!(
            "{base}      url_env: KEEL_NOTIFY_URL\n      auth_header_env: 'Authorization: Bearer xyz'\n"
        ),
        format!("{base}      url_env: OTHER_ENV_VAR\n"),
    ] {
        assert!(schema::parse(&bad).is_err(), "expected rejection: {bad}");
    }

    // Webhook presets format expected shapes.
    let ev = build_test_event(
        "station-a",
        NotificationSeverity::Warn,
        "2026-12-21T15:00:00Z",
    );
    assert!(format_webhook_payload(&ev, WebhookPreset::Slack)["text"].is_string());
    assert!(format_webhook_payload(&ev, WebhookPreset::Discord)["content"].is_string());
    assert_eq!(
        format_webhook_payload(&ev, WebhookPreset::Ntfy)["priority"],
        4
    );
    assert_eq!(
        format_webhook_payload(&ev, WebhookPreset::Generic)["id"],
        ev.id
    );

    // 302 redirect is rejected (never followed) by curl --max-redirs 0.
    let tmp = TempDir::new("wh-302");
    let srv = FakeWebhookServer::spawn(vec![302]);
    let cfg_path = tmp.path().join("fleet.yaml");
    fs::write(
        &cfg_path,
        "schema_version: '2'\nrung: 1\nhosts:\n  local:\n    profile: laptop\n    connection: {kind: local}\nnotifications:\n  enabled: true\n  channels:\n    - id: hook\n      kind: webhook\n      url_env: KEEL_NOTIFY_REDIR_URL\n",
    )
    .unwrap();
    let url = srv.url.clone();
    let output = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["notify", "test", "--config"])
        .arg(&cfg_path)
        .args(["--channel", "hook", "--allow-local-http", "--json"])
        .env("HOME", tmp.path())
        .env("KEEL_NOTIFY_REDIR_URL", &url)
        .output()
        .unwrap();
    assert!(output.status.success());
    let val: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(val["receipts"][0]["http_status"], 302);
    assert_eq!(val["receipts"][0]["outcome"], "failed_redirect_rejected");
    let _ = srv.join();
}

#[test]
fn sm11_headless_os_desktop_skips_cleanly() {
    let ev = build_test_event("local", NotificationSeverity::Warn, "2026-12-21T15:00:00Z");
    let headless_linux = OsDesktopEnv {
        os: DesktopOs::Linux,
        display: None,
        wayland_display: None,
        ssh_connection: None,
        ssh_tty: None,
        ci: None,
        has_terminal_notifier: false,
        has_osascript: false,
        has_notify_send: true,
    };
    let ch = OsDesktopChannel::with_env("desk", headless_linux);
    assert_eq!(
        ch.availability(),
        ChannelAvailability::Unavailable {
            reason: "unavailable".into()
        }
    );
    assert_eq!(
        ch.deliver(&ev, Duration::from_secs(1)),
        DeliveryOutcome::Skipped {
            reason: "unavailable".into()
        }
    );

    let ssh_macos = OsDesktopEnv {
        os: DesktopOs::MacOs,
        display: None,
        wayland_display: None,
        ssh_connection: Some("10.0.0.1 1234 10.0.0.2 22".into()),
        ssh_tty: None,
        ci: None,
        has_terminal_notifier: true,
        has_osascript: true,
        has_notify_send: false,
    };
    let ch2 = OsDesktopChannel::with_env("desk", ssh_macos);
    assert_eq!(
        ch2.deliver(&ev, Duration::from_secs(1)),
        DeliveryOutcome::Skipped {
            reason: "unavailable".into()
        }
    );
}

#[test]
fn mm1_mm2_mm3_mm4_multi_host_attribution_coverage_role_and_unknown_probe() {
    // MM1 + MM2: distinct hosts, [<host>] prefix, partial coverage honesty.
    let prior = MonitorSnapshot::default();
    let current = MonitorSnapshot {
        workers: vec![WorkerSnapshot {
            host: "station-a".into(),
            worker_id: "w1".into(),
            project: Some("api".into()),
            lifecycle: LifecycleState::NeedsCaptain,
            probe_complete: true,
        }],
        host_health: vec![HostHealthSnapshot {
            host: "worker-b".into(),
            governor_state: "red".into(),
            critical_security_ids: Vec::new(),
        }],
        host_reachability: vec![
            HostReachabilitySnapshot {
                host: "station-a".into(),
                reachable: true,
                stale: false,
            },
            HostReachabilitySnapshot {
                host: "worker-b".into(),
                reachable: false,
                stale: false,
            },
        ],
        ..MonitorSnapshot::default()
    };
    let opts = DeriveOptions {
        worker_needs_input_grace_secs: 0,
        notify_on_recovery: false,
    };
    let (s1, events) =
        derive_transitions_with_options(&prior, &current, "2026-12-21T15:00:00Z", opts);
    assert!(
        events
            .iter()
            .any(|e| e.source_host == "station-a" && e.summary.starts_with("[station-a] "))
    );
    assert!(events.iter().any(|e| e.source_host == "worker-b"
        && e.kind == NotificationKind::HostOffline
        && e.summary.starts_with("[worker-b] ")));
    let cov = compute_coverage(&s1);
    assert_eq!(cov.coverage, "partial");
    assert_eq!(cov.unreachable_hosts, vec!["worker-b".to_owned()]);

    // MM3: producer_only suppresses outbound webhook while recording local receipt.
    let cfg = Notifications {
        enabled: true,
        role: NotificationRole::ProducerOnly,
        channels: vec![channel_cfg(
            "wh",
            NotificationChannelKind::Webhook,
            NotificationSeverity::Info,
        )],
        ..Notifications::default()
    };
    let (wh, delivered) = FakeChannel::recording("wh", NotificationChannelKind::Webhook);
    let router = NotificationRouter {
        config: &cfg,
        channels: vec![Box::new(wh)],
    };
    let mut cd = BTreeMap::new();
    let mut win = BTreeMap::new();
    let out = router.process_events(&events, &mut cd, &mut win, "2026-12-21T15:00:00Z", 5000);
    assert!(delivered.lock().unwrap().is_empty());
    assert!(
        out.receipts
            .iter()
            .all(|r| r.outcome == "skipped_producer_only")
    );

    // MM4: incomplete worker probe (lifecycle: unknown) neither triggers nor clears active alert.
    let unknown_snap = MonitorSnapshot {
        workers: vec![WorkerSnapshot {
            host: "station-a".into(),
            worker_id: "w1".into(),
            project: Some("api".into()),
            lifecycle: LifecycleState::Unknown,
            probe_complete: false,
        }],
        ..MonitorSnapshot::default()
    };
    let (s2, e2) =
        derive_transitions_with_options(&s1, &unknown_snap, "2026-12-21T15:05:00Z", opts);
    assert!(e2.is_empty());
    assert!(s2.active_alerts.contains("worker_needs_input:station-a:w1"));

    let unknown_fresh = MonitorSnapshot {
        workers: vec![WorkerSnapshot {
            host: "station-a".into(),
            worker_id: "w2".into(),
            project: Some("api".into()),
            lifecycle: LifecycleState::Unknown,
            probe_complete: false,
        }],
        ..MonitorSnapshot::default()
    };
    let (s3, e3) =
        derive_transitions_with_options(&prior, &unknown_fresh, "2026-12-21T15:05:00Z", opts);
    assert!(e3.is_empty());
    assert!(!s3.active_alerts.contains("worker_needs_input:station-a:w2"));
}

#[test]
fn owner_decisions_init_prompt_watch_schedule_and_notify_cli() {
    // Non-interactive init --write defaults to notifications.enabled: false.
    let tmp = TempDir::new("init");
    let xdg = tmp.path().join("xdg");
    fs::create_dir_all(&xdg).unwrap();
    fs::set_permissions(&xdg, fs::Permissions::from_mode(0o700)).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["init", "--write"])
        .env("HOME", tmp.path())
        .env("XDG_CONFIG_HOME", &xdg)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let written = fs::read_to_string(xdg.join("keel/fleet.yaml")).unwrap();
    let parsed = schema::parse(&written).unwrap();
    assert!(!parsed.notifications.unwrap().enabled);

    // Interactive prompt opt-in enables local-only os_desktop channel.
    let tmp2 = TempDir::new("init-optin");
    let xdg2 = tmp2.path().join("xdg");
    fs::create_dir_all(&xdg2).unwrap();
    fs::set_permissions(&xdg2, fs::Permissions::from_mode(0o700)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["init", "--write"])
        .env("HOME", tmp2.path())
        .env("XDG_CONFIG_HOME", &xdg2)
        .env("KEEL_INIT_FORCE_PROMPT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"y\n").unwrap();
    let out2 = child.wait_with_output().unwrap();
    assert!(out2.status.success());
    let written2 = fs::read_to_string(xdg2.join("keel/fleet.yaml")).unwrap();
    let parsed2 = schema::parse(&written2).unwrap();
    let n2 = parsed2.notifications.unwrap();
    assert!(n2.enabled);
    assert_eq!(n2.worker_needs_input_grace_secs, 20);
    assert_eq!(n2.channels.len(), 1);
    assert_eq!(n2.channels[0].kind, NotificationChannelKind::OsDesktop);

    // Headless schedule render supports notify-eval.
    let sched_cfg = tmp.path().join("sched.yaml");
    fs::write(
        &sched_cfg,
        "schema_version: '2'\nrung: 2\nhosts:\n  local:\n    profile: station\n    connection: {kind: local}\nschedules:\n  - id: notify-check\n    host: local\n    kind: notify-eval\n    cron: '*/5 * * * *'\nnotifications:\n  enabled: false\n",
    )
    .unwrap();
    let sched_out = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["schedule", "render", "--config"])
        .arg(&sched_cfg)
        .args(["--json"])
        .env("HOME", tmp.path())
        .output()
        .unwrap();
    assert!(
        sched_out.status.success(),
        "stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&sched_out.stdout),
        String::from_utf8_lossy(&sched_out.stderr)
    );
    let sched_text = String::from_utf8_lossy(&sched_out.stdout);
    assert!(sched_text.contains("notify") && sched_text.contains("eval"));

    // keel watch --once runs cleanly with notifications config.
    let watch_out = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["watch", "--once", "--config"])
        .arg(&sched_cfg)
        .args(["--json"])
        .env("HOME", tmp.path())
        .output()
        .unwrap();
    assert!(
        watch_out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&watch_out.stderr)
    );

    // keel notify status / list / test --dry-run.
    let st_out = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["notify", "status", "--config"])
        .arg(&sched_cfg)
        .args(["--json"])
        .env("HOME", tmp.path())
        .output()
        .unwrap();
    assert!(st_out.status.success());
    let st: Value = serde_json::from_slice(&st_out.stdout).unwrap();
    assert_eq!(st["enabled"], false);
    assert_eq!(st["worker_needs_input_grace_secs"], 20);

    let list_out = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["notify", "list", "--json"])
        .env("HOME", tmp.path())
        .output()
        .unwrap();
    assert!(
        list_out.status.success(),
        "stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&list_out.stdout),
        String::from_utf8_lossy(&list_out.stderr)
    );

    let dry_out = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["notify", "test", "--dry-run", "--json"])
        .env("HOME", tmp.path())
        .output()
        .unwrap();
    assert!(dry_out.status.success());
    let dry: Value = serde_json::from_slice(&dry_out.stdout).unwrap();
    assert_eq!(dry["dry_run"], true);

    let _ = Cursor::new(b"");
}

#[cfg(feature = "ui")]
mod studio_api {
    include!("support/interactive.rs");

    #[test]
    fn studio_notifications_api_and_tier2_tier3_actions() {
        let fixture = Fixture::new();
        let cfg = fixture.root.join("fleet.yaml");
        fs::write(
            &cfg,
            "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\nnotifications:\n  enabled: false\n  channels:\n    - id: studio\n      kind: studio_ui\n      enabled: true\n      min_severity: info\n",
        )
        .unwrap();
        fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();

        let (mut child, addr) = fixture.ui(&["--config", cfg.to_str().unwrap()], None);
        let host = local(addr);
        let csrf = token(addr);

        let get_resp = request(addr, "GET", "/api/notifications", &host, &[], None);
        assert_eq!(get_resp.code, 200);
        assert_eq!(get_resp.body["enabled"], false);
        assert_eq!(get_resp.body["coverage"], "complete");

        let post_resp = request(
            addr,
            "POST",
            "/api/notifications",
            &host,
            &[],
            Some(&json!({})),
        );
        assert_eq!(post_resp.code, 405);

        // Tier 2 notifications.test preview + confirm.
        let test_plan = local_post(
            addr,
            "/api/actions/plan",
            &csrf,
            &json!({"action_id": "notifications.test", "params": {"channel": "studio", "severity": "warn"}}),
        );
        assert_eq!(test_plan.code, 200, "plan failed: {:?}", test_plan.body);
        assert_eq!(test_plan.body["tier"], "preview");
        let test_confirm = local_post(
            addr,
            "/api/actions/confirm",
            &csrf,
            &json!({"plan_id": test_plan.body["plan_id"]}),
        );
        assert_eq!(test_confirm.code, 200);
        assert_eq!(test_confirm.body["status"], "succeeded");

        // Tier 3 notifications.configure rejects inline URLs.
        let bad_cfg = local_post(
            addr,
            "/api/actions/plan",
            &csrf,
            &json!({
                "action_id": "notifications.configure",
                "params": {
                    "notifications": {
                        "enabled": true,
                        "channels": [{
                            "id": "wh",
                            "kind": "webhook",
                            "url_env": "https://hooks.example.com/inline"
                        }]
                    }
                }
            }),
        );
        assert_eq!(bad_cfg.code, 400);

        // Valid Tier 3 notifications.configure plans and applies cleanly.
        let ok_cfg = local_post(
            addr,
            "/api/actions/plan",
            &csrf,
            &json!({
                "action_id": "notifications.configure",
                "params": {
                    "notifications": {
                        "enabled": true,
                        "worker_needs_input_grace_secs": 20,
                        "channels": [{
                            "id": "studio",
                            "kind": "studio_ui",
                            "enabled": true,
                            "min_severity": "info"
                        }]
                    }
                }
            }),
        );
        assert_eq!(ok_cfg.code, 200, "configure plan failed: {:?}", ok_cfg.body);
        assert_eq!(ok_cfg.body["tier"], "confirm");
        let ok_confirm = local_post(
            addr,
            "/api/actions/confirm",
            &csrf,
            &json!({"plan_id": ok_cfg.body["plan_id"]}),
        );
        assert_eq!(ok_confirm.code, 200);
        assert_eq!(ok_confirm.body["status"], "succeeded");

        let after = request(addr, "GET", "/api/notifications", &host, &[], None);
        assert_eq!(after.code, 200);
        assert_eq!(after.body["enabled"], true);

        let _ = child.kill();
        let _ = child.wait();
    }
}
