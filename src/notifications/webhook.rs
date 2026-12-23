//! Generic HTTPS webhook adapter via bounded `curl --config -`.
//!
//! Zero HTTP/TLS crate dependencies. URLs, tokens, headers, and bodies travel
//! solely over stdin, never argv or stderr.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};

use super::{
    ChannelAvailability, DeliveryOutcome, NotificationChannel, NotificationChannelConfig,
    NotificationChannelKind, NotificationEvent, NotificationRetryConfig, NotificationSeverity,
    WebhookPreset, valid_notify_env_name,
};

const MAX_RESPONSE_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;

pub const ALLOW_LOCAL_HTTP_ENV: &str = "KEEL_NOTIFY_ALLOW_LOCAL_HTTP";

/// Validate webhook destination URL before invoking curl.
///
/// Rejects embedded credentials (`user:pass@`), link-local/cloud metadata ranges
/// (`169.254.0.0/16`, `fe80::/10`, `0.0.0.0`, `::`, `metadata.google.internal`),
/// control characters, and plaintext `http://` unless `allow_local_http` is set
/// for an explicit loopback endpoint (`127.0.0.1` or `[::1]`).
pub fn validate_webhook_url(url: &str, allow_local_http: bool) -> Result<bool> {
    ensure!(
        !url.is_empty() && url.len() <= 2048,
        "webhook URL must be 1 to 2048 bytes"
    );
    ensure!(
        !url.chars().any(|c| c.is_control() || c.is_whitespace()),
        "webhook URL must not contain whitespace or control characters"
    );
    let (is_http, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (false, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (true, rest)
    } else {
        bail!("webhook URL must use https://");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    ensure!(!authority.is_empty(), "webhook URL is missing host");
    ensure!(
        !authority.contains('@'),
        "webhook URL must not contain embedded credentials"
    );

    let host_raw = if let Some(after_open) = authority.strip_prefix('[') {
        let (addr, remainder) = after_open
            .split_once(']')
            .ok_or_else(|| anyhow::anyhow!("malformed IPv6 webhook host"))?;
        if let Some(port) = remainder.strip_prefix(':') {
            let p: u16 = port
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid webhook port"))?;
            ensure!(p > 0, "webhook port must be nonzero");
        } else {
            ensure!(remainder.is_empty(), "invalid webhook host suffix");
        }
        addr
    } else if let Some((h, port)) = authority.rsplit_once(':') {
        let p: u16 = port
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid webhook port"))?;
        ensure!(p > 0, "webhook port must be nonzero");
        h
    } else {
        authority
    };
    ensure!(!host_raw.is_empty(), "webhook URL is missing host");
    let host_lower = host_raw.to_ascii_lowercase();
    ensure!(
        !matches!(
            host_lower.as_str(),
            "metadata.google.internal" | "metadata.goog" | "metadata" | "0.0.0.0" | "::"
        ),
        "webhook URL targets blocked metadata or unspecified address"
    );

    if let Ok(ip) = host_raw.parse::<IpAddr>() {
        ensure!(
            !is_blocked_ip(ip),
            "webhook URL targets blocked link-local or metadata address"
        );
        if is_http {
            ensure!(
                allow_local_http && ip.is_loopback(),
                "plaintext http:// webhook is allowed only on loopback with explicit local test flag"
            );
        }
        return Ok(is_http);
    }

    if is_http {
        bail!(
            "plaintext http:// webhook is allowed only for 127.0.0.1 or [::1] with explicit local test flag"
        );
    }
    ensure!(
        !host_lower.starts_with('-')
            && host_lower
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')),
        "webhook URL contains invalid hostname characters"
    );
    Ok(false)
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_blocked_ipv4(v4: Ipv4Addr) -> bool {
    v4.is_link_local() || v4.is_unspecified() || v4.is_broadcast() || v4.is_multicast()
}

fn is_blocked_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    let seg0 = v6.segments()[0];
    // fe80::/10 link-local.
    (seg0 & 0xffc0) == 0xfe80 || v6.is_unspecified() || v6.is_multicast()
}

pub fn format_webhook_payload(event: &NotificationEvent, preset: WebhookPreset) -> Value {
    match preset {
        WebhookPreset::Generic => {
            serde_json::to_value(event).unwrap_or_else(|_| json!({"summary": event.summary}))
        }
        WebhookPreset::Slack => json!({
            "text": event.summary,
            "blocks": [
                {
                    "type": "section",
                    "text": {
                        "type": "mrkdwn",
                        "text": format!("*[{}]* {}", event.severity.as_str().to_uppercase(), event.summary)
                    }
                }
            ]
        }),
        WebhookPreset::Discord => json!({
            "content": event.summary
        }),
        WebhookPreset::Ntfy => {
            let priority = match event.severity {
                NotificationSeverity::Critical => 5,
                NotificationSeverity::Warn => 4,
                NotificationSeverity::Info => 3,
            };
            json!({
                "title": event.kind.as_str(),
                "message": event.summary,
                "priority": priority
            })
        }
    }
}

fn curl_escape(value: &str) -> Result<String> {
    ensure!(
        !value
            .chars()
            .any(|c| c == '\0' || (c.is_control() && c != '\n' && c != '\r' && c != '\t')),
        "invalid webhook header or body character"
    );
    Ok(format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t")
    ))
}

#[derive(Clone, Debug)]
pub struct WebhookChannel {
    id: String,
    preset: WebhookPreset,
    url_env: String,
    token_env: Option<String>,
    auth_header_env: Option<String>,
    allow_local_http: bool,
}

impl WebhookChannel {
    pub fn from_config(cfg: &NotificationChannelConfig, allow_local_http: bool) -> Result<Self> {
        let url_env = cfg
            .url_env
            .clone()
            .ok_or_else(|| anyhow::anyhow!("webhook channel missing url_env"))?;
        ensure!(
            valid_notify_env_name(&url_env),
            "url_env must be a KEEL_NOTIFY_* env var name"
        );
        if let Some(t) = cfg.token_env.as_deref() {
            ensure!(
                valid_notify_env_name(t),
                "token_env must be a KEEL_NOTIFY_* env var name"
            );
        }
        if let Some(h) = cfg.auth_header_env.as_deref() {
            ensure!(
                valid_notify_env_name(h),
                "auth_header_env must be a KEEL_NOTIFY_* env var name"
            );
        }
        let allow_http = allow_local_http
            || std::env::var(ALLOW_LOCAL_HTTP_ENV)
                .ok()
                .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        Ok(Self {
            id: cfg.id.clone(),
            preset: cfg.preset.unwrap_or_default(),
            url_env,
            token_env: cfg.token_env.clone(),
            auth_header_env: cfg.auth_header_env.clone(),
            allow_local_http: allow_http,
        })
    }

    pub fn url_env_set(&self) -> bool {
        std::env::var(&self.url_env)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
    }

    pub fn token_env_set(&self) -> bool {
        self.token_env.as_deref().is_some_and(|name| {
            std::env::var(name)
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
        })
    }

    pub fn auth_header_env_set(&self) -> bool {
        self.auth_header_env.as_deref().is_some_and(|name| {
            std::env::var(name)
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
        })
    }

    fn resolve_url(&self) -> Result<(String, bool)> {
        let url = std::env::var(&self.url_env)
            .map_err(|_| anyhow::anyhow!("webhook URL env var not set"))?;
        let trimmed = url.trim().to_owned();
        let is_local_http = validate_webhook_url(&trimmed, self.allow_local_http)?;
        Ok((trimmed, is_local_http))
    }

    fn send_once(&self, event: &NotificationEvent, timeout: Duration) -> DeliveryOutcome {
        let (url, is_local_http) = match self.resolve_url() {
            Ok(pair) => pair,
            Err(_) => {
                return DeliveryOutcome::Failed {
                    retryable: false,
                    http_status: None,
                    reason: "invalid_url_or_missing_env".into(),
                };
            }
        };
        let payload = format_webhook_payload(event, self.preset).to_string();
        if payload.len() > MAX_BODY_BYTES {
            return DeliveryOutcome::Failed {
                retryable: false,
                http_status: None,
                reason: "payload_too_large".into(),
            };
        }

        let mut config_buf = String::new();
        let mut push_line = |line: Result<String>| -> bool {
            match line {
                Ok(s) => {
                    config_buf.push_str(&s);
                    config_buf.push('\n');
                    true
                }
                Err(_) => false,
            }
        };

        if !push_line(curl_escape(&url).map(|v| format!("url = {v}")))
            || !push_line(Ok("request = \"POST\"".into()))
            || !push_line(Ok("header = \"Content-Type: application/json\"".into()))
            || !push_line(
                curl_escape(&format!("X-Keel-Event-Id: {}", event.id))
                    .map(|v| format!("header = {v}")),
            )
            || !push_line(
                curl_escape(&format!("Idempotency-Key: {}", event.id))
                    .map(|v| format!("header = {v}")),
            )
            || !push_line(curl_escape(&payload).map(|v| format!("data-raw = {v}")))
        {
            return DeliveryOutcome::Failed {
                retryable: false,
                http_status: None,
                reason: "invalid_request_field".into(),
            };
        }

        if let Some(token_env) = &self.token_env
            && let Ok(token) = std::env::var(token_env)
            && !token.trim().is_empty()
            && !push_line(
                curl_escape(&format!("Authorization: Bearer {}", token.trim()))
                    .map(|v| format!("header = {v}")),
            )
        {
            return DeliveryOutcome::Failed {
                retryable: false,
                http_status: None,
                reason: "invalid_token_header".into(),
            };
        }

        if let Some(header_env) = &self.auth_header_env
            && let Ok(header) = std::env::var(header_env)
            && !header.trim().is_empty()
            && !push_line(curl_escape(header.trim()).map(|v| format!("header = {v}")))
        {
            return DeliveryOutcome::Failed {
                retryable: false,
                http_status: None,
                reason: "invalid_auth_header".into(),
            };
        }

        let max_time = timeout.as_secs().max(1).to_string();
        let proto = if is_local_http {
            "=http,https"
        } else {
            "=https"
        };

        let mut child = match Command::new("curl")
            .args([
                "--silent",
                "--show-error",
                "--max-time",
                &max_time,
                "--max-redirs",
                "0",
                "--max-filesize",
                "16384",
                "--noproxy",
                "*",
                "--proto",
                proto,
                "--write-out",
                "\n%{http_code}",
                "--config",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
        {
            Ok(child) => child,
            Err(_) => {
                return DeliveryOutcome::Failed {
                    retryable: false,
                    http_status: None,
                    reason: "curl_unavailable".into(),
                };
            }
        };

        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return DeliveryOutcome::Failed {
                retryable: false,
                http_status: None,
                reason: "curl_stdio".into(),
            };
        };

        let pid = child.id();
        let (write_tx, write_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = write_tx.send(stdin.write_all(config_buf.as_bytes()));
        });
        let (read_tx, read_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let res = stdout
                .take(MAX_RESPONSE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map(|_| bytes);
            let _ = read_tx.send(res);
        });
        let (wait_tx, wait_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = wait_tx.send(child.wait());
        });

        let deadline = Instant::now() + timeout;
        let result = (|| -> Result<(bool, Option<u16>)> {
            let _ = write_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))?;
            let bytes =
                read_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
            let status =
                wait_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
            let text = String::from_utf8_lossy(&bytes);
            let code = text
                .lines()
                .last()
                .and_then(|line| line.trim().parse::<u16>().ok())
                .filter(|&c| c > 0);
            Ok((status.success(), code))
        })();

        match result {
            Ok((ok, Some(code))) if ok && (200..300).contains(&code) => {
                DeliveryOutcome::Delivered {
                    http_status: Some(code),
                }
            }
            Ok((_, Some(code))) => {
                let retryable = code == 429 || (500..600).contains(&code);
                let reason = if (300..400).contains(&code) {
                    "redirect_rejected"
                } else {
                    "http_error"
                };
                DeliveryOutcome::Failed {
                    retryable,
                    http_status: Some(code),
                    reason: reason.into(),
                }
            }
            Ok((_, None)) => DeliveryOutcome::Failed {
                retryable: true,
                http_status: None,
                reason: "network_error".into(),
            },
            Err(_) => {
                let _ = Command::new("/bin/kill")
                    .args(["-KILL", "--", &format!("-{pid}")])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                DeliveryOutcome::Failed {
                    retryable: true,
                    http_status: None,
                    reason: "timeout".into(),
                }
            }
        }
    }
}

impl NotificationChannel for WebhookChannel {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> NotificationChannelKind {
        NotificationChannelKind::Webhook
    }

    fn availability(&self) -> ChannelAvailability {
        match self.resolve_url() {
            Ok(_) => ChannelAvailability::Available,
            Err(_) if !self.url_env_set() => ChannelAvailability::Unavailable {
                reason: "url_env_unset".into(),
            },
            Err(_) => ChannelAvailability::Unavailable {
                reason: "invalid_url".into(),
            },
        }
    }

    fn deliver(&self, event: &NotificationEvent, timeout: Duration) -> DeliveryOutcome {
        self.send_once(event, timeout)
    }
}

/// Retry retryable delivery outcomes (`5xx`, `429`, timeouts) up to `max_attempts`
/// with capped exponential backoff (`base * 4^(attempt - 1)` capped at `max`).
/// Waits via `cancel_rx.recv_timeout(backoff)` rather than blind `thread::sleep`.
pub fn deliver_with_retry(
    channel: &dyn NotificationChannel,
    event: &NotificationEvent,
    timeout: Duration,
    retry: &NotificationRetryConfig,
    cancel_rx: &Receiver<()>,
) -> (DeliveryOutcome, u32) {
    let max_attempts = retry.max_attempts.max(1);
    let mut last_outcome = DeliveryOutcome::Failed {
        retryable: false,
        http_status: None,
        reason: "no_attempts".into(),
    };
    for attempt in 1..=max_attempts {
        let outcome = channel.deliver(event, timeout);
        match &outcome {
            DeliveryOutcome::Delivered { .. } | DeliveryOutcome::Skipped { .. } => {
                return (outcome, attempt);
            }
            DeliveryOutcome::Failed {
                retryable: false, ..
            } => {
                return (outcome, attempt);
            }
            DeliveryOutcome::Failed {
                retryable: true, ..
            } => {
                last_outcome = outcome;
                if attempt == max_attempts {
                    return (last_outcome, attempt);
                }
                let backoff_ms = retry_backoff_ms(attempt, retry);
                if cancel_rx
                    .recv_timeout(Duration::from_millis(backoff_ms))
                    .is_ok()
                {
                    return (last_outcome, attempt);
                }
            }
        }
    }
    (last_outcome, max_attempts)
}

pub fn retry_backoff_ms(attempt: u32, retry: &NotificationRetryConfig) -> u64 {
    let exp = attempt.saturating_sub(1).min(6);
    let factor = 1_u64 << (exp * 2); // 1, 4, 16, 64, ...
    retry
        .base_backoff_ms
        .saturating_mul(factor)
        .min(retry.max_backoff_ms)
}
