//! Read sanitized quota evidence or check local credential-file metadata.
//!
//! Native probing is the default. KEEL_QUOTA_PROBE_MODE overrides fleet policy.
//! KEEL_KIRO_QUOTA_STATE and KEEL_GEMINI_QUOTA_STATE point to local provider
//! usage JSON. These optional lanes need configured evidence to report quota.
//! KEEL_QUOTA_CMD names an optional quota adapter: one executable name or path
//! that accepts `--json [--no-credential-refresh] [--provider ID]` and prints
//! `{"providers": [...]}`. Wrap a command that needs more arguments in a script.
#[path = "quota_native.rs"]
pub mod native;

use keel::schema::{Fleet, QuotaProbeMode};
use native::Window as WindowSummary;
use native::{CreditBalance, Failure, ProviderId, Snapshot, SnapshotCache};
use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

// Bound CLI fallback so the quota read stays interactive.
const TIMEOUT_SECONDS: u64 = 7;
// Keep the live Kiro refresh within the interactive quota probe budget.
const KIRO_TIMEOUT_SECONDS: u64 = 3;
// Providers run concurrently. Leave time for credential reads in the UI probe budget.
const USAGE_TIMEOUT_SECONDS: &str = "1.4";
// Keychain lookup is local. Stop before an interactive prompt can hold the probe.
#[cfg(target_os = "macos")]
const KEYCHAIN_TIMEOUT_SECONDS: u64 = 1;
const LOW_REMAINING_PERCENT: f64 = 10.0;
const QUOTA_COMMAND_ENV: &str = "KEEL_QUOTA_CMD";
// Label for rows that came from the adapter. Its name and path stay private.
const ADAPTER_SOURCE: &str = "quota_command";

#[derive(Serialize)]
pub struct Summary {
    pub status: &'static str,
    pub providers: Vec<Provider>,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Serialize)]
pub struct Provider {
    pub provider: &'static str,
    pub status: &'static str,
    detail: &'static str,
    recovery_hint: &'static str,
    pub remaining_percent: Option<u8>,
    pub window_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<WindowSummary>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub stale: bool,
    source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth_state: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    credits: Option<CreditBalance>,
}

#[derive(Deserialize)]
struct Report {
    providers: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    provider: String,
    status: Option<String>,
    state: Option<State>,
    #[serde(default, rename = "notSetUp")]
    not_set_up: bool,
    #[serde(default)]
    windows: Vec<Window>,
    credits: Option<Credits>,
}

#[derive(Deserialize)]
struct State {
    status: String,
    #[serde(default)]
    stale: bool,
    #[serde(rename = "authStatus")]
    auth_status: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    #[serde(default)]
    id: Option<String>,
    #[serde(default, alias = "resets_at")]
    resets_at: Option<String>,
    percent_remaining: Option<f64>,
    percent_used: Option<f64>,
    share_of: Option<String>,
}

#[derive(Deserialize)]
struct Credits {
    remaining: Option<f64>,
    #[serde(default)]
    unlimited: bool,
}

impl Window {
    fn remaining(&self) -> Option<f64> {
        self.percent_remaining
            .or_else(|| self.percent_used.map(|used| 100.0 - used))
            .filter(|value| (0.0..=100.0).contains(value))
    }

    fn summary(&self) -> Option<WindowSummary> {
        let (id, label) = crate::accounts::WINDOW_LABELS
            .into_iter()
            .find(|(id, _)| Some(*id) == self.id.as_deref())?;
        let resets_at = self.resets_at.as_ref().filter(|value| {
            !value.is_empty()
                && value.len() <= 40
                && value.bytes().all(|byte| {
                    byte.is_ascii_digit() || matches!(byte, b'T' | b'Z' | b':' | b'-' | b'.' | b'+')
                })
        });
        Some(WindowSummary {
            id,
            label,
            remaining_percent: self.remaining()?.round() as u8,
            resets_at: resets_at.cloned(),
        })
    }
}

fn window_evidence(row: &Row) -> (Option<f64>, usize) {
    let mut count = 0;
    let mut minimum: Option<f64> = None;
    for window in row
        .windows
        .iter()
        .filter(|window| window.share_of.is_none())
    {
        count += 1;
        if let Some(percent) = window.remaining() {
            minimum = Some(minimum.map_or(percent, |current| current.min(percent)));
        }
    }
    (minimum, count)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Status {
    Unavailable,
    Stale,
    Ok,
    Low,
    AuthRequired,
}

fn classify(row: &Row, remaining: Option<f64>) -> Status {
    let state = row.state.as_ref();
    let status = state
        .map(|state| state.status.as_str())
        .or(row.status.as_deref());
    if status == Some("auth_required")
        || state.is_some_and(|state| state.auth_status.as_deref() == Some("unusable"))
    {
        return Status::AuthRequired;
    }
    if state.is_some_and(|state| state.stale) || status == Some("stale") {
        return if remaining.is_some() {
            Status::Stale
        } else {
            Status::Unavailable
        };
    }
    match status {
        Some("low") => Status::Low,
        Some("ok") => Status::Ok,
        Some("fresh")
            if remaining.is_some_and(|percent| percent <= LOW_REMAINING_PERCENT)
                || row.credits.as_ref().is_some_and(|credits| {
                    !credits.unlimited && credits.remaining == Some(0.0)
                }) =>
        {
            Status::Low
        }
        Some("fresh")
            if remaining.is_some()
                || row.credits.as_ref().is_some_and(|credits| {
                    credits.unlimited || credits.remaining.is_some_and(|amount| amount > 0.0)
                }) =>
        {
            Status::Ok
        }
        _ => Status::Unavailable,
    }
}

fn report(output: &[u8]) -> Option<Summary> {
    let Report { providers } = serde_json::from_slice(output).ok()?;
    let mut rows = BTreeMap::new();
    for row in providers.iter().filter(|row| !row.not_set_up) {
        if let Some(provider) = keel::schema::quota_provider_id(&row.provider) {
            let (percent, count) = window_evidence(row);
            let status = classify(row, percent);
            let percent = percent.map(|value| value.round() as u8);
            let current = rows
                .entry(provider)
                .or_insert_with(|| (Status::Unavailable, None, 0, Vec::new()));
            current.0 = current.0.max(status);
            current.1 = match (current.1, percent) {
                (Some(left), Some(right)) => Some(u8::min(left, right)),
                (left, right) => left.or(right),
            };
            current.2 += count;
            current.3.extend(
                row.windows
                    .iter()
                    .filter(|window| window.share_of.is_none())
                    .filter_map(Window::summary),
            );
        }
    }
    if rows.is_empty() {
        return None;
    }
    let providers = rows
        .into_iter()
        .map(|(provider, (state, percent, window_count, mut windows))| {
            let (status, detail, recovery_hint) = match state {
                Status::AuthRequired => (
                    "auth_required",
                    "Authentication required.",
                    "Sign in through the provider's CLI, then refresh.",
                ),
                Status::Low => (
                    "low",
                    "A quota window or credit balance is low.",
                    "Check available quota before starting work.",
                ),
                Status::Ok => ("ok", "Quota evidence is available.", ""),
                Status::Stale => ("stale", "Cached quota evidence (refresh recommended).", ""),
                Status::Unavailable => {
                    ("unavailable", "Current quota evidence is unavailable.", "")
                }
            };
            if state == Status::AuthRequired {
                windows.clear();
            }
            Provider {
                provider,
                status,
                detail,
                recovery_hint,
                remaining_percent: percent.filter(|_| has_evidence(status)),
                window_count,
                windows,
                stale: state == Status::Stale,
                source: ADAPTER_SOURCE,
                auth_state: None,
                credits: None,
            }
        })
        .collect();
    Some(Summary {
        status: "ok",
        providers,
    })
}

fn probe_report((status, bytes): (std::process::ExitStatus, Vec<u8>)) -> Option<Summary> {
    // The adapter exits 1 when every configured lane failed. Its structured
    // auth-required results remain useful in this case.
    matches!(status.code(), Some(0 | 1))
        .then(|| report(&bytes))
        .flatten()
}

fn has_evidence(status: &str) -> bool {
    matches!(status, "ok" | "low" | "stale")
}

fn needs_cache_retry(row: &Provider) -> bool {
    match row.provider {
        "claude" => matches!(row.status, "auth_required" | "unavailable"),
        "agy" => row.windows.is_empty(),
        "kiro" => row.status == "unavailable",
        _ => false,
    }
}

fn merge_provider(summary: &mut Summary, row: Provider) {
    match summary
        .providers
        .binary_search_by_key(&row.provider, |provider| provider.provider)
    {
        Ok(index) => {
            let current = &mut summary.providers[index];
            if (has_evidence(row.status) && !has_evidence(current.status))
                || (!row.windows.is_empty() && current.windows.is_empty())
            {
                *current = row;
            }
        }
        Err(index) => summary.providers.insert(index, row),
    }
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "exported for Wave 2A UI normalization")
)]
pub fn provider_display_name(provider: &str) -> &str {
    match provider {
        "agy" => "Antigravity",
        "claude" => "Claude",
        "codex" => "Codex",
        "cursor" => "Cursor",
        "kiro" => "Kiro",
        other => other,
    }
}

/// The configured adapter, or `None` when the operator has not chosen one.
fn configured_command() -> Option<OsString> {
    std::env::var_os(QUOTA_COMMAND_ENV).filter(|program| !program.is_empty())
}

fn probe_configured(program: Option<&OsStr>) -> Summary {
    match program {
        Some(program) => probe(program),
        None => Summary {
            status: "not_configured",
            providers: Vec::new(),
        },
    }
}

fn probe(program: &OsStr) -> Summary {
    probe_with_refresh(program, std::env::var_os("KEEL_TEST_HOME").is_none())
}

/// Build one adapter call. Drop its `<NAME>_MAX_AGE` override so an inherited
/// cache setting cannot present old evidence as current.
fn adapter_command(program: &OsStr) -> Command {
    let mut command = Command::new(program);
    if let Some(name) = Path::new(program).file_name().and_then(OsStr::to_str) {
        let prefix: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        command.env_remove(format!("{prefix}_MAX_AGE"));
    }
    command
}

fn probe_with_refresh(program: &OsStr, allow_provider_refresh: bool) -> Summary {
    let mut command = adapter_command(program);
    command
        .args(["--json", "--no-credential-refresh"])
        // Keep cache writes disabled on the cold pass while leaving TMPDIR
        // and the operator's credential/configuration paths intact.
        .env("XDG_CACHE_HOME", "/dev/null");
    let output = crate::process::bounded_output_status(&mut command, TIMEOUT_SECONDS);
    let Some(mut result) = output.ok().and_then(probe_report) else {
        return Summary {
            status: "unavailable",
            providers: Vec::new(),
        };
    };
    let cache_root = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")));
    if result.providers.iter().any(needs_cache_retry)
        && Path::new(program)
            .file_name()
            .zip(cache_root)
            .is_some_and(|(name, root)| root.join(name).is_dir())
    {
        let mut retry = adapter_command(program);
        retry.args(["--json", "--no-credential-refresh"]);
        if let Some(retry) = crate::process::bounded_output_status(&mut retry, TIMEOUT_SECONDS)
            .ok()
            .and_then(probe_report)
        {
            for row in retry.providers {
                merge_provider(&mut result, row);
            }
        }
    }
    if allow_provider_refresh
        && result
            .providers
            .iter()
            .any(|row| row.provider == "kiro" && row.status == "unavailable")
    {
        let mut refresh = adapter_command(program);
        refresh.args(["--provider", "kiro", "--json"]);
        if let Some(row) = crate::process::bounded_output_status(&mut refresh, KIRO_TIMEOUT_SECONDS)
            .ok()
            .and_then(probe_report)
            .and_then(|summary| {
                summary
                    .providers
                    .into_iter()
                    .find(|row| row.provider == "kiro" && has_evidence(row.status))
            })
        {
            merge_provider(&mut result, row);
        }
    }
    if allow_provider_refresh
        && result
            .providers
            .iter()
            .any(|row| row.provider == "agy" && row.windows.is_empty())
    {
        let mut refresh = adapter_command(program);
        refresh.args(["--provider", "agy", "--json"]);
        if let Some(row) = crate::process::bounded_output_status(&mut refresh, TIMEOUT_SECONDS)
            .ok()
            .and_then(probe_report)
            .and_then(|summary| {
                summary.providers.into_iter().find(|row| {
                    row.provider == "agy" && (has_evidence(row.status) || !row.windows.is_empty())
                })
            })
        {
            merge_provider(&mut result, row);
        }
    }
    result
}

// Curl is the crate's existing TLS transport. The independent pipe cap also
// covers chunked bodies on older curl versions. Credentials travel on stdin.
fn usage_request(
    url: &'static str,
    token: &str,
    extra_header: Option<(&'static str, &str)>,
) -> Result<Vec<u8>, Failure> {
    let valid = |text: &str| {
        !text.is_empty()
            && text.len() <= 8192
            && text
                .bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b'\\' | b'"'))
    };
    if !valid(token) || extra_header.is_some_and(|(_, value)| !valid(value)) {
        return Err(Failure::Unavailable);
    }
    let headers = format!("header = \"Authorization: Bearer {token}\"\n");
    let extra_header = extra_header.map_or_else(String::new, |(name, value)| {
        format!("header = \"{name}: {value}\"\n")
    });
    let mut child = Command::new("curl")
        .args([
            "-q",
            "--silent",
            "--proto",
            "=https",
            "--noproxy",
            "*",
            "--max-time",
            USAGE_TIMEOUT_SECONDS,
            "--max-filesize",
            "262144",
            "--write-out",
            "%{http_code}",
            "--config",
            "-",
            "--url",
            url,
        ])
        .env_remove("SSLKEYLOGFILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Failure::Unavailable)?;
    let mut body = Vec::new();
    let transfer = (|| {
        let mut input = child.stdin.take()?;
        input.write_all(headers.as_bytes()).ok()?;
        input.write_all(extra_header.as_bytes()).ok()?;
        drop(input);
        child
            .stdout
            .take()?
            .take((native::MAX_RESPONSE + 4) as u64)
            .read_to_end(&mut body)
            .ok()?;
        (body.len() <= native::MAX_RESPONSE + 3).then_some(())
    })();
    if transfer.is_none() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|_| Failure::Unavailable)?;
    if transfer.is_none() || !status.success() {
        return Err(Failure::Unavailable);
    }
    let end = body.len().checked_sub(3).ok_or(Failure::Unavailable)?;
    match &body[end..] {
        b"200" => {
            body.truncate(end);
            Ok(body)
        }
        b"401" => Err(Failure::SignInRequired),
        _ => Err(Failure::Unavailable),
    }
}

fn read_profile(path: &Path) -> Result<Vec<u8>, Failure> {
    let path = crate::managed_fs::absolute(path).map_err(|_| Failure::Unavailable)?;
    if crate::managed_fs::regular_file_without_links(&path)
        .map_err(|_| Failure::Unavailable)?
        .is_none()
    {
        return Err(Failure::SignInRequired);
    }
    let bytes = crate::managed_fs::read_prefix(&path, native::MAX_RESPONSE + 1)
        .map_err(|_| Failure::Unavailable)?;
    if bytes.len() > native::MAX_RESPONSE {
        return Err(Failure::Unavailable);
    }
    Ok(bytes)
}

fn claude_credentials(path: &Path) -> Result<Vec<u8>, Failure> {
    match read_profile(path) {
        #[cfg(target_os = "macos")]
        Err(Failure::SignInRequired) if std::env::var_os("KEEL_TEST_HOME").is_none() => {
            let mut service = "Claude Code-credentials".to_owned();
            if std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|p| !p.is_empty()) {
                let directory = path.parent().ok_or(Failure::Unavailable)?;
                let digest = keel::dispatch::sha256(directory.as_os_str().as_encoded_bytes());
                service.push('-');
                service.push_str(digest.get(..8).ok_or(Failure::Unavailable)?);
            }
            let (status, bytes, diagnostic) = crate::process::bounded_output_with_diagnostic(
                Command::new("/usr/bin/security")
                    .args(["find-generic-password", "-s", &service, "-w"])
                    .env("LC_ALL", "C"),
                KEYCHAIN_TIMEOUT_SECONDS,
            )
            .map_err(|_| Failure::Unavailable)?;
            if status.success() {
                Ok(bytes)
            } else {
                Err(native::credential_failure(status.code(), &diagnostic))
            }
        }
        result => result,
    }
}

fn live_snapshot(id: ProviderId, path: &Path) -> Result<Snapshot, Failure> {
    let body = match id {
        ProviderId::Claude | ProviderId::Codex => {
            let credentials = if id == ProviderId::Claude {
                claude_credentials(path)?
            } else {
                read_profile(path)?
            };
            let auth: serde_json::Value =
                serde_json::from_slice(&credentials).map_err(|_| Failure::Unavailable)?;
            let (profile, token_key, url, extra_header) = if id == ProviderId::Claude {
                (
                    &auth["claudeAiOauth"],
                    "accessToken",
                    "https://api.anthropic.com/api/oauth/usage",
                    Some(("anthropic-beta", "oauth-2025-04-20")),
                )
            } else {
                (
                    &auth["tokens"],
                    "access_token",
                    "https://chatgpt.com/backend-api/wham/usage",
                    auth["tokens"]["account_id"]
                        .as_str()
                        .map(|value| ("ChatGPT-Account-ID", value)),
                )
            };
            let token = profile[token_key]
                .as_str()
                .filter(|token| !token.is_empty())
                .ok_or(Failure::SignInRequired)?;
            let expired = || {
                let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                else {
                    return false;
                };
                let Ok(now) = i64::try_from(now.as_secs()) else {
                    return false;
                };
                native::token_expired(&profile["expiresAt"], now)
                    || native::token_expired(&auth["expiresAt"], now)
            };
            if expired() {
                return Err(Failure::RefreshRequired);
            }
            match usage_request(url, token, extra_header) {
                Err(Failure::SignInRequired) if expired() => return Err(Failure::RefreshRequired),
                result => result?,
            }
        }
        ProviderId::Kiro | ProviderId::Gemini => {
            read_profile(path).map_err(|_| Failure::Unavailable)?
        }
    };
    native::parse(id, &body)
}

fn native_row(id: ProviderId, result: Result<Snapshot, Failure>) -> Provider {
    let provider = match id {
        ProviderId::Claude => "claude",
        ProviderId::Codex => "codex",
        ProviderId::Kiro => "kiro",
        ProviderId::Gemini => "agy",
    };
    let (snapshot, failure) = match result {
        Ok(snapshot) => (snapshot, None),
        Err(failure) => (Snapshot::default(), Some(failure)),
    };
    let remaining_percent = snapshot
        .windows
        .iter()
        .map(|row| row.remaining_percent)
        .min();
    let (status, detail, recovery_hint, auth_state) = match failure {
        Some(Failure::SignInRequired) => (
            "auth_required",
            "Provider sign-in is required.",
            "Sign in through the provider CLI.",
            Some("sign_in_required"),
        ),
        Some(Failure::KeychainLocked) => (
            "auth_required",
            "The provider keychain is locked.",
            "Unlock the provider keychain.",
            Some("keychain_locked"),
        ),
        Some(Failure::NotConfigured) => (
            "not_configured",
            "Optional provider quota is not configured.",
            if id == ProviderId::Kiro {
                "Set KEEL_KIRO_QUOTA_STATE to a local Kiro usage JSON file."
            } else {
                "Set KEEL_GEMINI_QUOTA_STATE to a local Gemini usage JSON file."
            },
            None,
        ),
        Some(Failure::RefreshRequired) => (
            "stale",
            "The stored OAuth token has expired.",
            "Run CLI to refresh the provider token.",
            None,
        ),
        Some(Failure::Unavailable) => (
            "unavailable",
            "Current quota evidence is unavailable.",
            "",
            None,
        ),
        None if snapshot.stale => (
            "stale",
            "Cached quota evidence (refresh recommended).",
            if snapshot.refresh_required {
                "Run CLI to refresh the provider token."
            } else {
                ""
            },
            None,
        ),
        None if remaining_percent.is_some_and(|p| f64::from(p) <= LOW_REMAINING_PERCENT)
            || snapshot
                .credits
                .as_ref()
                .is_some_and(|c| !c.unlimited && c.remaining == Some(0.0)) =>
        {
            ("low", "A quota window or credit balance is low.", "", None)
        }
        None => ("ok", "Quota evidence is available.", "", None),
    };
    Provider {
        provider,
        status,
        detail,
        recovery_hint,
        remaining_percent,
        window_count: snapshot.windows.len(),
        windows: snapshot.windows,
        stale: snapshot.stale || failure == Some(Failure::RefreshRequired),
        source: "native",
        auth_state,
        credits: snapshot.credits,
    }
}

fn native_summary() -> Summary {
    static CACHE: OnceLock<Mutex<SnapshotCache>> = OnceLock::new();
    static FAN_OUT: Mutex<()> = Mutex::new(());
    let _fan_out = FAN_OUT.lock();
    let cache = CACHE.get_or_init(Mutex::default);
    let home = crate::sessions::home().ok();
    let location = |key, relative: &str| {
        std::env::var_os(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(relative)))
    };
    let profiles = [
        location("CLAUDE_CONFIG_DIR", ".claude").map(|dir| dir.join(".credentials.json")),
        location("CODEX_HOME", ".codex").map(|dir| dir.join("auth.json")),
        std::env::var_os("KEEL_KIRO_QUOTA_STATE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from),
        std::env::var_os("KEEL_GEMINI_QUOTA_STATE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from),
    ];
    // One task per provider, with the cache lock released during I/O.
    let mut providers = std::thread::scope(|scope| {
        let mut workers = Vec::with_capacity(ProviderId::ALL.len());
        for (id, profile) in ProviderId::ALL.into_iter().zip(profiles) {
            workers.push(scope.spawn(move || {
                let Some(profile) = profile else {
                    return native_row(
                        id,
                        Err(match id {
                            ProviderId::Kiro | ProviderId::Gemini => Failure::NotConfigured,
                            _ => Failure::Unavailable,
                        }),
                    );
                };
                let profile = crate::managed_fs::absolute(&profile).unwrap_or(profile);
                if let Some(snapshot) = cache
                    .lock()
                    .ok()
                    .and_then(|state| state.fresh(id, &profile, Instant::now()))
                {
                    return native_row(id, Ok(snapshot));
                }
                let result = live_snapshot(id, &profile);
                let result = match cache.lock() {
                    Ok(mut state) => state.record(id, &profile, Instant::now(), result),
                    Err(_) => result,
                };
                native_row(id, result)
            }));
        }
        workers
            .into_iter()
            .filter_map(|worker| worker.join().ok())
            .collect::<Vec<_>>()
    });
    providers.sort_unstable_by_key(|row| row.provider);
    let status = if providers.iter().any(|row| has_evidence(row.status)) {
        "ok"
    } else {
        "unavailable"
    };
    Summary { status, providers }
}

fn discover_quota_with_mode(mode: QuotaProbeMode, cli: impl FnOnce() -> Summary) -> Summary {
    if mode == QuotaProbeMode::CliOnly {
        return cli();
    }
    fallback_cli(mode, native_summary(), cli)
}

fn fallback_cli(
    mode: QuotaProbeMode,
    mut summary: Summary,
    cli: impl FnOnce() -> Summary,
) -> Summary {
    if mode == QuotaProbeMode::FallbackCli
        && summary
            .providers
            .iter()
            .any(|row| row.status == "unavailable")
    {
        for row in cli().providers {
            let unavailable = summary
                .providers
                .iter()
                .any(|current| current.provider == row.provider && current.status == "unavailable");
            if unavailable && has_evidence(row.status) {
                merge_provider(&mut summary, row);
            }
        }
        if summary.providers.iter().any(|row| has_evidence(row.status)) {
            summary.status = "ok";
        }
    }
    summary
}

pub fn discover_quota(fleet: Option<&Fleet>) -> Summary {
    let mode = match std::env::var("KEEL_QUOTA_PROBE_MODE").as_deref() {
        Ok("native") => QuotaProbeMode::Native,
        Ok("fallback_cli") => QuotaProbeMode::FallbackCli,
        Ok("cli_only") => QuotaProbeMode::CliOnly,
        _ => fleet
            .and_then(|fleet| fleet.quota.as_ref())
            .map_or_else(QuotaProbeMode::default, |quota| quota.probe_mode),
    };
    discover_quota_with_mode(mode, || probe_configured(configured_command().as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_summary_drops_provider_supplied_identifiers() {
        let raw = br#"{
            "email":"fixture-secret@example.test",
            "accessToken":"fixture-secret",
            "five_hour":{"utilization":25,"resets_at":"fixture-secret"}
        }"#;
        let summary = Summary {
            status: "ok",
            providers: vec![native_row(
                ProviderId::Claude,
                native::parse(ProviderId::Claude, raw),
            )],
        };
        let emitted = serde_json::to_string(&summary).unwrap();
        assert!(!emitted.contains("fixture-secret"));
        assert!(!emitted.contains("accessToken"));
        assert_eq!(summary.providers[0].remaining_percent, Some(75));
    }

    #[test]
    fn rejects_curl_config_header_injection() {
        for value in ["bad\"value", "bad\\value", "bad\nvalue"] {
            let url = "https://example.test/";
            assert_eq!(usage_request(url, value, None), Err(Failure::Unavailable));
            assert_eq!(
                usage_request(url, "valid", Some(("ChatGPT-Account-ID", value))),
                Err(Failure::Unavailable)
            );
        }
    }

    #[test]
    fn fallback_only_replaces_unavailable_providers() {
        let native = |codex_failure| Summary {
            status: "unavailable",
            providers: vec![
                native_row(ProviderId::Gemini, Err(Failure::NotConfigured)),
                native_row(ProviderId::Claude, Err(Failure::SignInRequired)),
                native_row(ProviderId::Codex, Err(codex_failure)),
            ],
        };
        let no_fallback = fallback_cli(
            QuotaProbeMode::FallbackCli,
            native(Failure::RefreshRequired),
            || {
                panic!("optional or auth state should not trigger CLI");
            },
        );
        assert_eq!(no_fallback.providers[2].status, "stale");
        let result = fallback_cli(
            QuotaProbeMode::FallbackCli,
            native(Failure::Unavailable),
            || {
                report(
                    br#"{"providers":[
                {"provider":"agy","status":"ok"},
                {"provider":"claude","status":"ok"},
                {"provider":"codex","status":"ok"}
            ]}"#,
                )
                .unwrap()
            },
        );
        assert_eq!(result.providers[0].status, "not_configured");
        assert_eq!(result.providers[1].auth_state, Some("sign_in_required"));
        assert_eq!(result.providers[2].status, "ok");
    }

    #[test]
    fn keychain_diagnostics_distinguish_auth_failures() {
        assert_eq!(
            native::credential_failure(Some(44), b""),
            Failure::SignInRequired
        );
        assert_eq!(
            native::credential_failure(Some(1), b"keychain is locked"),
            Failure::KeychainLocked
        );
    }

    #[test]
    fn maps_structured_quota_windows_and_auth_without_forwarding_untrusted_text() {
        let result = report(br#"{"providers":[
            {"provider":"codex","state":{"status":"fresh"},"windows":[{"percentRemaining":54}]},
            {"provider":"zai","state":{"status":"fresh"},"windows":[{"percentUsed":95}]},
            {"provider":"claude","state":{"status":"auth_required","error":"PRIVATE_VALUE","remedyCommand":"PRIVATE_VALUE"}},
            {"provider":"cursor","state":{"status":"unavailable"}},
            {"provider":"kiro","status":"auth_required","notSetUp":true},
            {"provider":"PRIVATE_VALUE","status":"ok"}
        ]}"#);
        assert_eq!(result.as_ref().map(|result| result.status), Some("ok"));
        let states: Vec<_> = result
            .iter()
            .flat_map(|result| &result.providers)
            .map(|row| (row.provider, row.status))
            .collect();
        assert_eq!(
            states,
            [
                ("claude", "auth_required"),
                ("codex", "ok"),
                ("cursor", "unavailable"),
                ("zai", "low")
            ]
        );
        assert!(
            serde_json::to_string(&result).is_ok_and(|output| !output.contains("PRIVATE_VALUE"))
        );
        assert!(report(b"unexpected output").is_none());
    }

    #[test]
    fn reports_allowlisted_windows_and_rejects_untrusted_text() {
        let summary = report(br#"{"providers":[{"provider":"claude","status":"ok","windows":[
            {"id":"five_hour","percentRemaining":54,"resetsAt":"2026-12-05T10:00:00Z"},
            {"id":"seven_day","percentUsed":20,"resetsAt":"PRIVATE_VALUE"},
            {"id":"gemini_5h","percentRemaining":60,"resetsAt":"11111111111111111111111111111111111111111"},
            {"id":"PRIVATE_VALUE","percentRemaining":90}
        ]}]}"#).unwrap();
        let output = serde_json::to_value(summary).unwrap();
        assert_eq!(
            output["providers"][0]["windows"],
            serde_json::json!([
                {"id":"five_hour","label":"5h","remaining_percent":54,"resets_at":"2026-12-05T10:00:00Z"},
                {"id":"seven_day","label":"7d","remaining_percent":80},
                {"id":"gemini_5h","label":"Gem 5h","remaining_percent":60}
            ])
        );
        assert!(!output.to_string().contains("PRIVATE_VALUE"));
    }

    #[test]
    fn preserves_stale_quota_evidence() {
        let summary = report(
            br#"{"providers":[
            {"provider":"claude","state":{"status":"unavailable","stale":true},
             "windows":[{"id":"five_hour","percentRemaining":9}]},
            {"provider":"codex","state":{"status":"unavailable","stale":true}}
        ]}"#,
        )
        .unwrap();
        let output = serde_json::to_value(summary).unwrap();
        let claude = &output["providers"][0];
        assert_eq!(claude["status"], "stale");
        assert_eq!(claude["stale"], true);
        assert_eq!(claude["remaining_percent"], 9);
        assert_eq!(claude["windows"][0]["remaining_percent"], 9);
        assert_eq!(
            claude["detail"],
            "Cached quota evidence (refresh recommended)."
        );
        assert_eq!(output["providers"][1]["status"], "unavailable");
    }

    #[test]
    fn omits_placeholder_windows() {
        let summary = report(
            br#"{"providers":[{"provider":"agy","status":"ok","windows":[
            {"id":"model_placeholder_1","percentRemaining":100}
        ]}]}"#,
        )
        .unwrap();
        assert!(needs_cache_retry(&summary.providers[0]));
        let mut summary = summary;
        let retry = report(
            br#"{"providers":[{"provider":"agy","status":"ok","windows":[
            {"id":"gemini_5h","percentRemaining":48}
        ]}]}"#,
        )
        .unwrap();
        for row in retry.providers {
            merge_provider(&mut summary, row);
        }
        assert!(!needs_cache_retry(&summary.providers[0]));
        assert_eq!(summary.providers[0].windows[0].remaining_percent, 48);
    }

    #[test]
    fn missing_binary_is_unavailable() {
        let result = probe(OsStr::new("/dev/null/quota-adapter"));
        assert_eq!(result.status, "unavailable");
        assert!(result.providers.is_empty());
    }

    #[test]
    fn unset_adapter_is_not_configured() {
        let result = discover_quota_with_mode(QuotaProbeMode::CliOnly, || probe_configured(None));
        assert_eq!(result.status, "not_configured");
        assert!(result.providers.is_empty());
    }

    #[test]
    fn adapter_calls_drop_the_adapter_cache_age_override() {
        let command = adapter_command(OsStr::new("/opt/tools/usage-probe"));
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == "USAGE_PROBE_MAX_AGE" && value.is_none())
        );
    }

    #[test]
    fn percentages_count_only_independent_windows_and_reject_invalid_values() {
        let result = report(br#"{"providers":[
            {"provider":"codex","state":{"status":"fresh"},"windows":[
                {"percentRemaining":99.6},{"percentUsed":87.6},
                {"percentRemaining":-1},{"percentRemaining":101},
                {"percentRemaining":0,"shareOf":"other"}]},
            {"provider":"claude","state":{"status":"auth_required"},"windows":[{"percentRemaining":40}]},
            {"provider":"cursor","state":{"status":"fresh"},"windows":[{"percentUsed":-1},{"percentRemaining":101}]}
        ]}"#).unwrap();
        let providers = serde_json::to_value(result).unwrap();
        assert_eq!(
            providers["providers"][0]["remaining_percent"],
            serde_json::Value::Null
        );
        assert_eq!(providers["providers"][0]["window_count"], 1);
        assert_eq!(providers["providers"][1]["remaining_percent"], 12);
        assert_eq!(providers["providers"][1]["window_count"], 4);
        assert_eq!(
            providers["providers"][2]["remaining_percent"],
            serde_json::Value::Null
        );
        assert_eq!(providers["providers"][2]["window_count"], 2);
        let row = Row {
            provider: "codex".into(),
            status: None,
            state: None,
            not_set_up: false,
            windows: vec![Window {
                id: None,
                resets_at: None,
                percent_remaining: Some(f64::NAN),
                percent_used: None,
                share_of: None,
            }],
            credits: None,
        };
        assert_eq!(window_evidence(&row), (None, 1));
    }

    #[test]
    fn probe_does_not_poison_tmpdir_and_parses_agy_windows_via_provider_fallback() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static SEQ: AtomicUsize = AtomicUsize::new(0);
        assert_eq!(TIMEOUT_SECONDS, 7);
        assert_eq!(provider_display_name("agy"), "Antigravity");
        assert_eq!(provider_display_name("cursor"), "Cursor");

        let dir = std::env::temp_dir().join(format!(
            "keel-quota-unit-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let tmp_log = dir.join("tmpdir.log");
        let script = dir.join("quota-adapter");
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"${{TMPDIR:-unset}}\" >> {}\nif [ \"${{TMPDIR:-}}\" = \"/dev/null\" ]; then exit 2; fi\ncase \"$*\" in\n  *\"--provider agy\"*)\n    printf '%s\\n' '{{\"providers\":[{{\"provider\":\"agy\",\"status\":\"ok\",\"windows\":[{{\"id\":\"gemini_5h\",\"percentRemaining\":82}},{{\"id\":\"gemini_weekly\",\"percentRemaining\":64}},{{\"id\":\"claude_gpt_5h\",\"percentRemaining\":91}},{{\"id\":\"claude_gpt_weekly\",\"percentRemaining\":55}}]}}]}}'\n    ;;\n  *)\n    printf '%s\\n' '{{\"providers\":[{{\"provider\":\"agy\",\"status\":\"ok\",\"windows\":[{{\"id\":\"model_placeholder_1\",\"percentRemaining\":100}}]}}]}}'\n    ;;\nesac\n",
            tmp_log.display()
        );
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let summary = probe_with_refresh(script.as_os_str(), true);
        let logged = std::fs::read_to_string(&tmp_log).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(!logged.lines().any(|line| line == "/dev/null"), "{logged}");
        assert_eq!(summary.status, "ok");
        assert_eq!(summary.providers.len(), 1);
        let agy = &summary.providers[0];
        assert_eq!(agy.provider, "agy");
        assert_eq!(agy.status, "ok");
        assert_eq!(agy.remaining_percent, Some(55));
        let ids: Vec<(&str, u8)> = agy
            .windows
            .iter()
            .map(|w| (w.id, w.remaining_percent))
            .collect();
        assert_eq!(
            ids,
            vec![
                ("gemini_5h", 82),
                ("gemini_weekly", 64),
                ("claude_gpt_5h", 91),
                ("claude_gpt_weekly", 55),
            ]
        );
    }
}
