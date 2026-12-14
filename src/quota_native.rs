//! Parse bounded provider payloads and retain sanitized, per-profile snapshots.
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

pub const MAX_RESPONSE: usize = 256 * 1024;
const TTL: Duration = Duration::from_secs(90);
const MAX_PROFILES: usize = 32;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ProviderId {
    Claude,
    Codex,
    Kiro,
    Gemini,
}

impl ProviderId {
    pub const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::Kiro, Self::Gemini];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    SignInRequired,
    RefreshRequired,
    NotConfigured,
    #[cfg_attr(
        not(any(test, target_os = "macos")),
        expect(dead_code, reason = "macOS Keychain result")
    )]
    KeychainLocked,
    Unavailable,
}

#[cfg_attr(
    not(any(test, target_os = "macos")),
    expect(dead_code, reason = "macOS Keychain result")
)]
pub fn credential_failure(code: Option<i32>, diagnostic: &[u8]) -> Failure {
    if code == Some(44)
        || diagnostic
            .windows(b"could not be found in".len())
            .any(|part| part == b"could not be found in")
    {
        Failure::SignInRequired
    } else if [
        b"User interaction is not allowed".as_slice(),
        b"keychain is locked",
    ]
    .iter()
    .any(|marker| diagnostic.windows(marker.len()).any(|part| part == *marker))
    {
        Failure::KeychainLocked
    } else {
        Failure::Unavailable
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Window {
    pub id: &'static str,
    pub label: &'static str,
    pub remaining_percent: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CreditBalance {
    pub remaining: Option<f64>,
    pub unlimited: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Snapshot {
    pub windows: Vec<Window>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credits: Option<CreditBalance>,
    pub stale: bool,
    #[serde(skip)]
    pub refresh_required: bool,
}

fn window(id: &'static str, label: &'static str, used: f64, reset: &Value) -> Option<Window> {
    if !(0.0..=100.0).contains(&used) {
        return None;
    }
    let time = reset
        .as_str()
        .filter(|text| text.len() <= 40)
        .and_then(crate::utc::timestamp)
        .or_else(|| {
            reset
                .as_i64()
                .filter(|seconds| (0..253_402_300_800).contains(seconds))
                .map(|seconds| (seconds, 0))
        });
    Some(Window {
        id,
        label,
        remaining_percent: (100.0 - used).round() as u8,
        resets_at: time.and_then(crate::utc::format_timestamp),
    })
}

fn claude(body: &Value) -> Snapshot {
    Snapshot {
        windows: [
            ("five_hour", "five_hour", "5h"),
            ("seven_day", "seven_day", "7d"),
            ("seven_day_opus", "seven_day_opus", "Opus"),
        ]
        .into_iter()
        .filter_map(|(key, id, label)| {
            let row = &body[key];
            window(id, label, row["utilization"].as_f64()?, &row["resets_at"])
        })
        .collect(),
        ..Snapshot::default()
    }
}

fn codex(body: &Value) -> Snapshot {
    let credits = &body["credits"];
    let remaining = credits["balance"]
        .as_f64()
        .or_else(|| credits["balance"].as_str()?.parse().ok())
        .filter(|amount| amount.is_finite() && *amount >= 0.0)
        .or_else(|| (credits["has_credits"].as_bool() == Some(false)).then_some(0.0));
    let unlimited = credits["unlimited"].as_bool() == Some(true);
    Snapshot {
        windows: ["primary_window", "secondary_window"]
            .into_iter()
            .filter_map(|key| {
                let row = &body["rate_limit"][key];
                let (id, label) = match row["limit_window_seconds"].as_u64()? {
                    18_000 => ("five_hour", "5h"),
                    604_800 => ("seven_day", "7d"),
                    _ if key == "primary_window" => ("primary", "Primary"),
                    _ => ("secondary", "Secondary"),
                };
                window(id, label, row["used_percent"].as_f64()?, &row["reset_at"])
            })
            .collect(),
        credits: (remaining.is_some() || unlimited).then_some(CreditBalance {
            remaining,
            unlimited,
        }),
        ..Snapshot::default()
    }
}

fn kiro(body: &Value) -> Snapshot {
    let windows = body["usageBreakdownList"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["resourceType"] == "CREDIT"))
        .and_then(|row| {
            let used = row["currentUsageWithPrecision"]
                .as_f64()
                .or_else(|| row["currentUsage"].as_f64())?;
            let limit = row["usageLimitWithPrecision"]
                .as_f64()
                .or_else(|| row["usageLimit"].as_f64())?;
            window(
                "usage:1",
                "Pro",
                used / limit * 100.0,
                &body["nextDateReset"],
            )
        });
    Snapshot {
        windows: windows.into_iter().collect(),
        ..Snapshot::default()
    }
}

fn gemini(body: &Value) -> Snapshot {
    let mut tightest: Option<Window> = None;
    for bucket in body["buckets"].as_array().into_iter().flatten() {
        let model = bucket["modelId"].as_str().unwrap_or_default();
        if !model.starts_with("gemini-") {
            continue;
        }
        let Some(remaining) = bucket["remainingFraction"].as_f64() else {
            continue;
        };
        if let Some(candidate) = window(
            "gemini_quota",
            "Gemini",
            (1.0 - remaining) * 100.0,
            &bucket["resetTime"],
        ) && tightest
            .as_ref()
            .is_none_or(|current| candidate.remaining_percent < current.remaining_percent)
        {
            tightest = Some(candidate);
        }
    }
    Snapshot {
        windows: tightest.into_iter().collect(),
        ..Snapshot::default()
    }
}

/// Provider OAuth files may carry Unix milliseconds, Unix seconds or RFC 3339.
pub fn token_expired(expires_at: &Value, now_seconds: i64) -> bool {
    expires_at
        .as_i64()
        .map(|value| {
            if value >= 100_000_000_000 {
                value / 1000
            } else {
                value
            }
        })
        .or_else(|| {
            let text = expires_at.as_str().filter(|text| text.len() <= 40)?;
            crate::utc::timestamp(text).map(|(seconds, _)| seconds)
        })
        .is_some_and(|expires| expires <= now_seconds)
}

pub fn parse(provider: ProviderId, body: &[u8]) -> Result<Snapshot, Failure> {
    if body.len() > MAX_RESPONSE {
        return Err(Failure::Unavailable);
    }
    let value = serde_json::from_slice(body).map_err(|_| Failure::Unavailable)?;
    let parser = match provider {
        ProviderId::Claude => claude,
        ProviderId::Codex => codex,
        ProviderId::Kiro => kiro,
        ProviderId::Gemini => gemini,
    };
    let snapshot = parser(&value);
    if snapshot.windows.is_empty() && snapshot.credits.is_none() {
        return Err(Failure::Unavailable);
    }
    Ok(snapshot)
}

#[derive(Default)]
pub struct SnapshotCache {
    entries: BTreeMap<(ProviderId, std::path::PathBuf), (Instant, Snapshot)>,
}

impl SnapshotCache {
    pub fn fresh(
        &self,
        provider: ProviderId,
        profile: &std::path::Path,
        now: Instant,
    ) -> Option<Snapshot> {
        let (at, snapshot) = self.entries.get(&(provider, profile.to_owned()))?;
        (now.saturating_duration_since(*at) < TTL).then(|| snapshot.clone())
    }

    pub fn record(
        &mut self,
        provider: ProviderId,
        profile: &std::path::Path,
        now: Instant,
        result: Result<Snapshot, Failure>,
    ) -> Result<Snapshot, Failure> {
        let key = (provider, profile.to_owned());
        match result {
            Ok(snapshot) => {
                if !self.entries.contains_key(&key) && self.entries.len() >= MAX_PROFILES {
                    let oldest = self
                        .entries
                        .iter()
                        .min_by_key(|(_, (at, _))| at)
                        .map(|(key, _)| key.clone());
                    if let Some(oldest) = oldest {
                        self.entries.remove(&oldest);
                    }
                }
                self.entries.insert(key, (now, snapshot.clone()));
                Ok(snapshot)
            }
            Err(Failure::NotConfigured) => result,
            Err(failure @ (Failure::Unavailable | Failure::RefreshRequired)) => self
                .entries
                .get(&key)
                .map_or(Err(failure), |(_, snapshot)| {
                    let mut snapshot = snapshot.clone();
                    snapshot.stale = true;
                    snapshot.refresh_required = failure == Failure::RefreshRequired;
                    Ok(snapshot)
                }),
            Err(_) => {
                self.entries.remove(&key);
                result
            }
        }
    }
}
