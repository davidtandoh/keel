//! Generic outbound notifications (Spec 46 / ADR-0047).
//!
//! Event derivation is pure Sans-I/O over observed Keel state; delivery runs
//! out of band through bounded adapters with redacted receipts.

pub mod engine;
pub mod os_desktop;
pub mod queue;
pub mod storage;
pub mod webhook;

use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use crate::schema::{
    DEFAULT_WORKER_NEEDS_INPUT_GRACE_SECS, NotificationChannelConfig, NotificationChannelKind,
    NotificationKind, NotificationKindsConfig, NotificationRateLimitConfig,
    NotificationRetryConfig, NotificationRole, NotificationSeverity, Notifications,
    QuietHoursConfig, WebhookPreset, valid_notify_env_name,
};

pub const MAX_SUMMARY_CHARS: usize = 240;
pub const MAX_ID_CHARS: usize = 96;
pub const OS_DESKTOP_TIMEOUT: Duration = Duration::from_secs(3);
pub const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    WorkerProbe,
    JobReceipt,
    LoopLedger,
    HookRing,
    McpProposal,
    GovernorProbe,
    HostProbe,
    SecurityScan,
    CliTest,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationSubject {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationEvent {
    pub id: String,
    pub dedupe_key: String,
    pub kind: NotificationKind,
    pub severity: NotificationSeverity,
    pub source_host: String,
    pub subject: NotificationSubject,
    pub observed_utc: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep_link: Option<String>,
    pub evidence_source: EvidenceSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetCoverage {
    pub coverage: String,
    pub unreachable_hosts: Vec<String>,
}

impl Default for FleetCoverage {
    fn default() -> Self {
        Self {
            coverage: "complete".into(),
            unreachable_hosts: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationReceipt {
    pub event_id: String,
    pub dedupe_key: String,
    pub kind: NotificationKind,
    pub severity: NotificationSeverity,
    pub source_host: String,
    pub channel_id: String,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub attempts: u32,
    pub duration_ms: u64,
    pub recorded_utc: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ChannelAvailability {
    Available,
    Unavailable { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeliveryOutcome {
    Delivered {
        http_status: Option<u16>,
    },
    Skipped {
        reason: String,
    },
    Failed {
        retryable: bool,
        http_status: Option<u16>,
        reason: String,
    },
}

impl DeliveryOutcome {
    pub fn outcome_label(&self) -> String {
        match self {
            Self::Delivered { .. } => "delivered".into(),
            Self::Skipped { reason } => {
                if reason.is_empty() {
                    "skipped".into()
                } else {
                    format!("skipped_{}", sanitize_reason(reason))
                }
            }
            Self::Failed { reason, .. } => {
                if reason.is_empty() {
                    "failed".into()
                } else {
                    format!("failed_{}", sanitize_reason(reason))
                }
            }
        }
    }

    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Delivered { http_status } => *http_status,
            Self::Failed { http_status, .. } => *http_status,
            Self::Skipped { .. } => None,
        }
    }
}

fn sanitize_reason(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars().take(48) {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch.to_ascii_lowercase());
        } else if (ch.is_ascii_whitespace() || ch == ':') && !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_matches('_').to_owned()
}

pub trait NotificationChannel: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> NotificationChannelKind;
    fn availability(&self) -> ChannelAvailability;
    fn deliver(&self, event: &NotificationEvent, timeout: Duration) -> DeliveryOutcome;
}

/// Passive adapter for Studio UI notifications backed by `GET /api/notifications`.
pub struct StudioUiChannel {
    id: String,
}

impl StudioUiChannel {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }
}

impl NotificationChannel for StudioUiChannel {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> NotificationChannelKind {
        NotificationChannelKind::StudioUi
    }

    fn availability(&self) -> ChannelAvailability {
        ChannelAvailability::Available
    }

    fn deliver(&self, _event: &NotificationEvent, _timeout: Duration) -> DeliveryOutcome {
        DeliveryOutcome::Delivered { http_status: None }
    }
}

/// Deterministic lowercase hex SHA-256 prefix (16 chars) for deduplication and idempotency.
pub fn event_id(
    kind: NotificationKind,
    source_host: &str,
    subject_key: &str,
    transition_token: &str,
) -> String {
    let canonical = format!(
        "{}\0{}\0{}\0{}",
        kind.as_str(),
        source_host,
        subject_key,
        transition_token
    );
    let hex = crate::dispatch::sha256(canonical.as_bytes());
    hex.chars().take(16).collect()
}

pub fn redact_identifier(raw: &str) -> String {
    let cleaned = redact_text(raw);
    let mut out = String::new();
    for ch in cleaned.chars() {
        if ch.is_control() {
            continue;
        }
        out.push(ch);
        if out.chars().count() >= MAX_ID_CHARS {
            break;
        }
    }
    out.trim().to_owned()
}

pub fn redact_summary(raw: &str) -> String {
    let cleaned = redact_text(raw);
    let mut single_line = String::with_capacity(cleaned.len().min(MAX_SUMMARY_CHARS));
    let mut last_space = false;
    for ch in cleaned.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !last_space && !single_line.is_empty() {
                single_line.push(' ');
                last_space = true;
            }
        } else {
            single_line.push(ch);
            last_space = false;
        }
    }
    let trimmed = single_line.trim();
    if trimmed.chars().count() <= MAX_SUMMARY_CHARS {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(MAX_SUMMARY_CHARS - 3).collect();
        out.push_str("...");
        out
    }
}

pub fn redact_host_summary(source_host: &str, message: &str) -> String {
    let host = redact_identifier(source_host);
    let host = if host.is_empty() {
        "local".to_owned()
    } else {
        host
    };
    redact_summary(&format!("[{host}] {message}"))
}

fn redact_text(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut offset = 0;
    while offset < text.len() {
        let rest = &text[offset..];
        if rest.starts_with("-----BEGIN ") && rest.contains("PRIVATE KEY") {
            if let Some(end) = rest.find("-----END ")
                && let Some(close) = rest[end + "-----END ".len()..].find("-----")
            {
                offset += end + "-----END ".len() + close + 5;
            } else {
                offset = text.len();
            }
            output.push_str("[redacted]");
            continue;
        }
        // Redact http:// and https:// URLs completely so webhook URLs never leak.
        if rest.starts_with("https://") || rest.starts_with("http://") {
            let len = rest
                .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | ']' | '>'))
                .unwrap_or(rest.len());
            output.push_str("[url]");
            offset += len;
            continue;
        }
        // Redact common credential markers.
        let lower_prefix = [
            "sk-",
            concat!("gh", "p_"),
            concat!("gh", "o_"),
            concat!("gh", "s_"),
            concat!("gh", "u_"),
            concat!("gh", "r_"),
            "github_pat_",
            "tskey-",
            concat!("AK", "IA"),
            "AIza",
            "xoxb-",
            "Bearer ",
            "bearer ",
            "password=",
            "password:",
            "token=",
            "token:",
            "api_key=",
            "api-key=",
            "secret=",
            "secret:",
            "authorization:",
            "Authorization:",
        ]
        .into_iter()
        .find(|prefix| rest.starts_with(prefix));
        if let Some(prefix) = lower_prefix {
            let tail = &rest[prefix.len()..];
            let body = tail.trim_start_matches([' ', '\t']);
            let consumed = tail.len() - body.len();
            let len = body
                .find(|ch: char| {
                    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | '}' | ']' | '&')
                })
                .unwrap_or(body.len());
            output.push_str("[redacted]");
            offset += prefix.len() + consumed + len;
            continue;
        }
        // Redact JWTs (eyJ...<dot>...<dot>...).
        if rest.starts_with("eyJ") {
            let len = rest
                .find(|ch: char| {
                    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | '}' | ']')
                })
                .unwrap_or(rest.len());
            if rest[..len].matches('.').count() >= 2 {
                output.push_str("[redacted]");
                offset += len;
                continue;
            }
        }
        // Redact POSIX absolute filesystem paths (preserve Studio hash routes like /#/workers).
        let at_word_boundary = offset == 0
            || text[..offset]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_whitespace() || matches!(ch, '(' | '[' | '"' | '\'' | ':'));
        if at_word_boundary
            && [
                "/Users/",
                "/home/",
                "/var/",
                "/tmp/",
                "/etc/",
                "/opt/",
                "/private/",
                "/root/",
                "/usr/",
                "C:\\",
                "c:\\",
            ]
            .into_iter()
            .any(|prefix| rest.starts_with(prefix))
        {
            let len = rest
                .find(|ch: char| {
                    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | ']' | '}')
                })
                .unwrap_or(rest.len());
            output.push_str("[path]");
            offset += len;
            continue;
        }
        if let Some(ch) = rest.chars().next() {
            output.push(ch);
            offset += ch.len_utf8();
        } else {
            break;
        }
    }
    output
}

pub fn build_test_event(
    source_host: &str,
    severity: NotificationSeverity,
    now_utc: &str,
) -> NotificationEvent {
    let host = if source_host.trim().is_empty() {
        "local"
    } else {
        source_host.trim()
    };
    let id = event_id(NotificationKind::Test, host, "synthetic", now_utc);
    NotificationEvent {
        id,
        dedupe_key: format!("test:{host}:synthetic"),
        kind: NotificationKind::Test,
        severity,
        source_host: redact_identifier(host),
        subject: NotificationSubject::default(),
        observed_utc: now_utc.to_owned(),
        summary: redact_host_summary(host, &format!("Test notification ({})", severity.as_str())),
        deep_link: Some("/#/decisions".into()),
        evidence_source: EvidenceSource::CliTest,
    }
}

pub fn build_receipt(
    event: &NotificationEvent,
    channel_id: &str,
    outcome: String,
    http_status: Option<u16>,
    attempts: u32,
    duration_ms: u64,
    recorded_utc: &str,
) -> NotificationReceipt {
    NotificationReceipt {
        event_id: redact_identifier(&event.id),
        dedupe_key: redact_identifier(&event.dedupe_key),
        kind: event.kind,
        severity: event.severity,
        source_host: redact_identifier(&event.source_host),
        channel_id: redact_identifier(channel_id),
        outcome: redact_identifier(&outcome),
        http_status,
        attempts,
        duration_ms,
        recorded_utc: recorded_utc.to_owned(),
    }
}
