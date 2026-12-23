//! Pure offline-testable fleet peer discovery, SSH failure classification,
//! isolated known_hosts management, and fleet manifest authoring.

use std::collections::BTreeSet;
use std::fs::Permissions;
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// The UTC parser otherwise lives in the binary crate.
#[path = "utc.rs"]
#[expect(dead_code, reason = "discovery only needs timestamp parsing")]
mod utc;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;

use crate::managed_fs;
use crate::schema::{self, Capability, Connection, Profile, Rung};

const MAX_PEERS: usize = 256;
pub const MAX_SSH_CONFIG_BYTES: usize = 64 * 1024;
const MAX_KNOWN_HOSTS_BYTES: usize = 256 * 1024;
const MAX_KEY_LINE_BYTES: usize = 2048;
// Three current algorithms plus room for overlapping keys during rotation.
pub const MAX_HOST_KEYS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TailscalePeerHealth {
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_expiry: Option<String>,
    pub key_expiring_soon: bool,
    pub path_kind: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReachabilityState {
    #[default]
    Unknown,
    Discovered,
    Online,
    Offline,
}

pub const PROBE_RECORD_TTL_SECS: u64 = 300;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ProbeRecord {
    pub target: String,
    pub status: SshProbeStatus,
    pub probed_at_epoch_s: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct DiscoveredHost {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_health: Option<TailscalePeerHealth>,
    // Only a targeted probe may return a selected key to the operator.
    #[serde(skip)]
    pub ssh_host_keys: Vec<String>,
    pub id: String,
    pub label: String,
    pub source: String,
    pub host: String,
    pub dns_name: Option<String>,
    pub ip: Option<String>,
    pub os: String,
    pub online: bool,
    #[serde(default)]
    pub reachability: ReachabilityState,
    pub supported: bool,
    pub unsupported_reason: Option<String>,
    pub in_fleet: bool,
    pub suggested_profile: Profile,
    pub suggested_user: String,
    pub suggested_identity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_hosts_files: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct DiscoveryReport {
    pub tailscale_available: bool,
    pub ssh_config_checked: bool,
    pub candidates: Vec<DiscoveredHost>,
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SshProbeStatus {
    Ok,
    UnknownHostKey,
    HostKeyChanged,
    AuthDenied,
    Unreachable,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct HostKeyOffer {
    pub host: String,
    pub fingerprint: String,
    pub key_line: String,
    pub verify_command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub rotation_detected: bool,
    #[serde(default)]
    pub conflict_detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct AuthHelp {
    pub tailscale_ssh_command: String,
    pub authorized_keys_command: Option<String>,
    pub has_local_pubkey: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ProbeReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_health: Option<TailscalePeerHealth>,
    pub status: SshProbeStatus,
    pub summary: String,
    pub remote_os: Option<String>,
    pub remote_arch: Option<String>,
    pub remote_user: Option<String>,
    pub host_key: Option<HostKeyOffer>,
    pub auth_help: Option<AuthHelp>,
    pub diagnostic: String,
}

/// Return true if `ip` lies in Tailscale's CGNAT (IPv4) or ULA (IPv6) address range.
pub fn tailnet_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [first, second, ..] = ip.octets();
            first == 100 && (64..=127).contains(&second)
        }
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// Validate a Tailscale IP, `.ts.net` DNS name, or short tailnet hostname.
pub fn valid_tailnet_host(host: &str) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return tailnet_address(ip);
    }
    let host = host.to_ascii_lowercase();
    if host.contains('.') && !host.ends_with(".ts.net") {
        return false;
    }
    !host.is_empty() && host.len() <= 253 && host.split('.').all(schema::valid_id)
}

/// Normalize an arbitrary host label or MagicDNS name into a valid Keel host ID.
pub fn sanitize_id(raw: &str) -> String {
    let trimmed = raw.trim().strip_suffix('.').unwrap_or(raw.trim());
    let head = trimmed.split('.').next().unwrap_or(trimmed);
    let mut slug = String::with_capacity(head.len().min(63));
    let mut last_dash = false;
    for ch in head.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            slug.push(lower);
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() || !slug.as_bytes().first().is_some_and(u8::is_ascii_lowercase) {
        slug = if slug.is_empty() {
            "worker".to_owned()
        } else {
            format!("host-{slug}")
        };
    }
    slug.truncate(63);
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug == "all" || slug.is_empty() {
        "worker".to_owned()
    } else {
        slug
    }
}

fn suggest_profile(os: &str) -> Profile {
    let lower = os.trim().to_ascii_lowercase();
    if lower == "macos" || lower == "darwin" {
        Profile::Station
    } else {
        Profile::LinuxWorker
    }
}

fn clean_user(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty()
        && trimmed != "root"
        && trimmed.len() <= 32
        && trimmed
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        trimmed.to_owned()
    } else {
        "operator".to_owned()
    }
}

/// Parse `tailscale status --json` output into candidate fleet hosts without network calls.
pub fn parse_tailscale_status(bytes: &[u8], default_user: &str) -> Result<Vec<DiscoveredHost>> {
    parse_tailscale_status_at(bytes, default_user, SystemTime::now())
}

pub fn parse_tailscale_status_at(
    bytes: &[u8],
    default_user: &str,
    now: SystemTime,
) -> Result<Vec<DiscoveredHost>> {
    let status: serde_json::Value =
        serde_json::from_slice(bytes).context("invalid tailscale status JSON")?;
    tailscale_peers(&status, default_user, now)
}

pub fn tailscale_peers(
    status: &serde_json::Value,
    default_user: &str,
    now: SystemTime,
) -> Result<Vec<DiscoveredHost>> {
    let elapsed = now.duration_since(UNIX_EPOCH)?;
    let now = (i64::try_from(elapsed.as_secs())?, elapsed.subsec_nanos());
    let warning_end = (now.0.saturating_add(7 * utc::DAY_SECONDS), now.1);
    let user = clean_user(default_user);
    let Some(peers) = status.get("Peer").and_then(serde_json::Value::as_object) else {
        return Ok(Vec::new());
    };
    let mut hosts = Vec::new();
    for peer in peers.values().take(MAX_PEERS) {
        let host_name = peer
            .get("HostName")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let dns_name = peer
            .get("DNSName")
            .and_then(serde_json::Value::as_str)
            .map(|value| value.trim().trim_end_matches('.').to_owned())
            .filter(|value| !value.is_empty());
        let ips: Vec<String> = peer
            .get("TailscaleIPs")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect();
        let preferred_ip = ips
            .iter()
            .find(|ip| ip.contains('.'))
            .or_else(|| ips.first())
            .cloned();
        let host = dns_name
            .clone()
            .or_else(|| preferred_ip.clone())
            .or_else(|| (!host_name.is_empty()).then(|| host_name.to_owned()));
        let Some(host) = host else {
            continue;
        };
        let label = if !host_name.is_empty() {
            host_name.to_owned()
        } else {
            dns_name
                .as_deref()
                .and_then(|value| value.split('.').next())
                .unwrap_or(&host)
                .to_owned()
        };
        let os = peer
            .get("OS")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("linux")
            .to_owned();
        let os_lower = os.to_ascii_lowercase();
        let (supported, unsupported_reason) = if matches!(os_lower.as_str(), "ios" | "android") {
            (
                false,
                Some("mobile device — SSH is not supported".to_owned()),
            )
        } else if !schema::valid_ssh(&host) {
            (
                false,
                Some("peer address contains characters Keel cannot target over SSH".to_owned()),
            )
        } else {
            (true, None)
        };
        let online_opt = peer.get("Online").and_then(serde_json::Value::as_bool);
        let online = online_opt.unwrap_or(false);
        let reachability = match online_opt {
            Some(true) => ReachabilityState::Online,
            Some(false) => ReachabilityState::Offline,
            None => ReachabilityState::Unknown,
        };
        let id = sanitize_id(&label);
        let candidate_identity = format!("{user}@{host}");
        let suggested_identity = if schema::valid_ssh(&candidate_identity) {
            candidate_identity
        } else {
            host.clone()
        };
        let field = |name: &str| peer[name].as_str().map(str::trim).filter(|s| !s.is_empty());
        let path_kind = if field("CurAddr").is_some() {
            "direct"
        } else if field("PeerRelay").is_some() {
            "peer_relay"
        } else if field("Relay").is_some() {
            "derp"
        } else {
            "unknown"
        };
        let key_expiry = field("KeyExpiry");
        let key_expiring_soon = key_expiry
            .and_then(utc::timestamp)
            .is_some_and(|expiry| now <= expiry && expiry < warning_end);
        let health = TailscalePeerHealth {
            online,
            last_seen: field("LastSeen").map(str::to_owned),
            key_expiry: key_expiry.map(str::to_owned),
            key_expiring_soon,
            path_kind: path_kind.into(),
        };
        let ssh_host_keys = peer["sshHostKeys"]
            .as_array()
            .filter(|keys| keys.len() <= MAX_HOST_KEYS)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .filter(|key| key.len() <= MAX_KEY_LINE_BYTES)
            .map(str::to_owned)
            .collect();
        hosts.push(DiscoveredHost {
            tailscale_health: Some(health),
            ssh_host_keys,
            id,
            label,
            source: "tailscale".to_owned(),
            host,
            dns_name,
            ip: preferred_ip,
            os,
            online,
            reachability,
            supported,
            unsupported_reason,
            in_fleet: false,
            suggested_profile: suggest_profile(&os_lower),
            suggested_user: user.clone(),
            suggested_identity,
            host_key_alias: None,
            known_hosts_files: Vec::new(),
        });
    }
    Ok(hosts)
}

#[derive(Default)]
struct SshStanza {
    patterns: Vec<String>,
    host_name: Option<String>,
    user: Option<String>,
    host_key_alias: Option<String>,
    known_hosts_files: Vec<String>,
    unsupported_reason: Option<String>,
}

fn valid_known_hosts_file_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 512
        && !token.eq_ignore_ascii_case("none")
        && !token.contains("..")
        && !token
            .chars()
            .any(|ch| matches!(ch, '"' | '\n' | '\r' | '\0') || ch.is_control())
}

fn strip_ssh_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some(q) => {
                if ch == '\\' && q == '"' {
                    escaped = true;
                } else if ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '#' => return &line[..idx],
                '"' | '\'' => quote = Some(ch),
                '\\' => escaped = true,
                _ => {}
            },
        }
    }
    line
}

fn split_ssh_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            in_token = true;
            continue;
        }
        match quote {
            Some(q) => {
                if ch == '\\' && q == '"' {
                    escaped = true;
                } else if ch == q {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => {
                if ch.is_whitespace() {
                    if in_token {
                        tokens.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                } else if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    in_token = true;
                } else if ch == '\\' {
                    escaped = true;
                    in_token = true;
                } else {
                    cur.push(ch);
                    in_token = true;
                }
            }
        }
    }
    if quote.is_some() || escaped {
        return Vec::new();
    }
    if in_token {
        tokens.push(cur);
    }
    tokens
}

fn split_ssh_directive(line: &str) -> Option<(&str, &str)> {
    let trimmed = strip_ssh_comment(line).trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((key, val)) = trimmed.split_once('=')
        && !key.trim().contains(char::is_whitespace)
    {
        return Some((key.trim(), val.trim()));
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let key = parts.next()?.trim();
    let val = parts.next().unwrap_or("").trim();
    Some((key, val))
}

fn single_ssh_value(raw: &str) -> String {
    let tokens = split_ssh_tokens(raw);
    if tokens.len() == 1 {
        tokens.into_iter().next().unwrap_or_default()
    } else {
        raw.trim().trim_matches('"').to_owned()
    }
}

fn ssh_glob_matches(pattern: &str, candidate: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let s: Vec<char> = candidate.to_ascii_lowercase().chars().collect();
    let mut dp = vec![false; s.len() + 1];
    dp[0] = true;
    for pc in p {
        if pc == '*' {
            for i in 1..=s.len() {
                dp[i] = dp[i] || dp[i - 1];
            }
        } else {
            let mut next = vec![false; s.len() + 1];
            for i in 1..=s.len() {
                if dp[i - 1] && (pc == '?' || pc == s[i - 1]) {
                    next[i] = true;
                }
            }
            dp = next;
        }
    }
    dp[s.len()]
}

fn stanza_matches_target(patterns: &[String], targets: &[&str]) -> bool {
    let mut matched = false;
    for pat in patterns {
        if let Some(neg) = pat.strip_prefix('!') {
            if targets.iter().any(|target| ssh_glob_matches(neg, target)) {
                return false;
            }
        } else if targets.iter().any(|target| ssh_glob_matches(pat, target)) {
            matched = true;
        }
    }
    matched
}

fn parse_ssh_stanzas(text: &str) -> Vec<SshStanza> {
    let bounded = &text[..text.len().min(MAX_SSH_CONFIG_BYTES)];
    let mut stanzas = Vec::new();
    let mut current: Option<SshStanza> = None;

    for line in bounded.lines().take(4096) {
        let Some((key, raw_value)) = split_ssh_directive(line) else {
            continue;
        };
        if key.eq_ignore_ascii_case("host") {
            if let Some(stanza) = current.take() {
                stanzas.push(stanza);
            }
            let patterns = split_ssh_tokens(raw_value);
            current = (!patterns.is_empty()).then(|| SshStanza {
                patterns,
                ..SshStanza::default()
            });
            continue;
        }
        if key.eq_ignore_ascii_case("match") {
            if let Some(stanza) = current.take() {
                stanzas.push(stanza);
            }
            continue;
        }
        let Some(stanza) = current.as_mut() else {
            continue;
        };
        if key.eq_ignore_ascii_case("hostname") && stanza.host_name.is_none() {
            let value = single_ssh_value(raw_value);
            if !value.is_empty() {
                stanza.host_name = Some(value);
            }
        } else if key.eq_ignore_ascii_case("user") && stanza.user.is_none() {
            let value = single_ssh_value(raw_value);
            if !value.is_empty() {
                stanza.user = Some(value);
            }
        } else if key.eq_ignore_ascii_case("hostkeyalias") && stanza.host_key_alias.is_none() {
            let value = single_ssh_value(raw_value);
            if valid_known_host_token(&value) {
                stanza.host_key_alias = Some(value);
            }
        } else if key.eq_ignore_ascii_case("userknownhostsfile") {
            for cleaned in split_ssh_tokens(raw_value) {
                if valid_known_hosts_file_token(&cleaned)
                    && !stanza
                        .known_hosts_files
                        .iter()
                        .any(|existing| existing == &cleaned)
                {
                    stanza.known_hosts_files.push(cleaned);
                }
            }
        } else if ((key.eq_ignore_ascii_case("proxyjump")
            || key.eq_ignore_ascii_case("proxycommand")
            || key.eq_ignore_ascii_case("remotecommand"))
            && !single_ssh_value(raw_value).eq_ignore_ascii_case("none"))
            || key.eq_ignore_ascii_case("localcommand")
        {
            stanza.unsupported_reason =
                Some(format!("uses `{key}`, which Keel disables for direct SSH"));
        }
    }
    if let Some(stanza) = current.take() {
        stanzas.push(stanza);
    }
    stanzas
}

fn coalesce_ssh_candidate(target: &mut DiscoveredHost, duplicate: DiscoveredHost) {
    if !duplicate.supported && target.supported {
        target.supported = false;
        target.unsupported_reason = duplicate.unsupported_reason;
    }
    if target.host_key_alias.is_none() {
        target.host_key_alias = duplicate.host_key_alias;
    }
    for kh in duplicate.known_hosts_files {
        if !target.known_hosts_files.contains(&kh) {
            target.known_hosts_files.push(kh);
        }
    }
    // Never treat an unprobed SSH duplicate as online.
    if target.tailscale_health.is_none() {
        target.online = false;
        if target.reachability == ReachabilityState::Online {
            target.reachability = ReachabilityState::Discovered;
        }
    }
}

/// Parse `~/.ssh/config` lexically without invoking `ssh -G` (which executes `Match exec`).
pub fn parse_ssh_config(text: &str, default_user: &str) -> Vec<DiscoveredHost> {
    let user_fallback = clean_user(default_user);
    let mut results: Vec<DiscoveredHost> = Vec::new();
    for stanza in parse_ssh_stanzas(text) {
        let aliases: Vec<&str> = stanza
            .patterns
            .iter()
            .map(String::as_str)
            .filter(|pat| !pat.contains(['*', '?', '!']) && !pat.is_empty())
            .collect();
        for alias in aliases {
            let effective_host = stanza
                .host_name
                .as_deref()
                .filter(|value| !value.is_empty())
                .unwrap_or(alias)
                .to_owned();
            let user = stanza
                .user
                .as_deref()
                .map(clean_user)
                .unwrap_or_else(|| user_fallback.clone());
            let (supported, unsupported_reason) = if let Some(reason) = &stanza.unsupported_reason {
                (false, Some(reason.clone()))
            } else if !schema::valid_ssh(alias) {
                (
                    false,
                    Some("alias contains characters Keel rejects for SSH safety".to_owned()),
                )
            } else {
                (true, None)
            };
            let candidate = DiscoveredHost {
                tailscale_health: None,
                ssh_host_keys: Vec::new(),
                id: sanitize_id(alias),
                label: alias.to_owned(),
                source: "ssh_config".to_owned(),
                host: effective_host,
                dns_name: None,
                ip: None,
                os: "ssh".to_owned(),
                online: false,
                reachability: ReachabilityState::Discovered,
                supported,
                unsupported_reason,
                in_fleet: false,
                suggested_profile: Profile::LinuxWorker,
                suggested_user: user,
                suggested_identity: alias.to_owned(),
                host_key_alias: stanza.host_key_alias.clone(),
                known_hosts_files: stanza.known_hosts_files.clone(),
            };
            if let Some(existing) = results
                .iter_mut()
                .find(|entry| entry.label.eq_ignore_ascii_case(alias))
            {
                coalesce_ssh_candidate(existing, candidate);
                continue;
            }
            if results.len() >= MAX_PEERS {
                return results;
            }
            results.push(candidate);
        }
    }
    results
}

/// Apply bounded probe evidence to discovered candidates without network I/O.
pub fn apply_probe_records(
    candidates: &mut [DiscoveredHost],
    records: &[ProbeRecord],
    now_epoch_s: u64,
    ttl_secs: u64,
) {
    for candidate in candidates {
        let mut latest: Option<&ProbeRecord> = None;
        for record in records {
            if !identity_matches_candidate(&record.target, candidate) {
                continue;
            }
            latest = match latest {
                None => Some(record),
                Some(prev) if record.probed_at_epoch_s > prev.probed_at_epoch_s => Some(record),
                Some(prev)
                    if record.probed_at_epoch_s == prev.probed_at_epoch_s
                        && prev.status == SshProbeStatus::Ok
                        && record.status != SshProbeStatus::Ok =>
                {
                    Some(record)
                }
                Some(prev) => Some(prev),
            };
        }
        let Some(record) = latest else {
            continue;
        };
        let fresh = record.probed_at_epoch_s <= now_epoch_s
            && now_epoch_s.saturating_sub(record.probed_at_epoch_s) <= ttl_secs;
        if fresh {
            if record.status == SshProbeStatus::Ok {
                candidate.online = true;
                candidate.reachability = ReachabilityState::Online;
            } else {
                candidate.online = false;
                candidate.reachability = ReachabilityState::Offline;
            }
        } else if candidate.tailscale_health.is_none() {
            candidate.online = false;
            candidate.reachability = ReachabilityState::Unknown;
        }
    }
}

fn identity_matches_candidate(identity: &str, candidate: &DiscoveredHost) -> bool {
    let dest = identity.rsplit('@').next().unwrap_or(identity);
    identity == candidate.suggested_identity
        || identity == candidate.label
        || dest.eq_ignore_ascii_case(&candidate.label)
        || dest.eq_ignore_ascii_case(&candidate.host)
        || candidate
            .dns_name
            .as_deref()
            .is_some_and(|dns| dest.eq_ignore_ascii_case(dns))
        || candidate.ip.as_deref().is_some_and(|ip| dest == ip)
}

/// Only DNS names, their short names and Tailscale addresses establish
/// a peer match. A display label or sanitized fleet ID can collide.
pub fn matching_peer(peers: &[DiscoveredHost], host: &str) -> Option<usize> {
    let mut matches = peers.iter().enumerate().filter(|(_, peer)| {
        peer.tailscale_health.is_some()
            && (peer.host.eq_ignore_ascii_case(host)
                || peer.ip.as_deref() == Some(host)
                || peer
                    .dns_name
                    .as_deref()
                    .and_then(|dns| dns.split('.').next())
                    .is_some_and(|short| short.eq_ignore_ascii_case(host)))
    });
    let (index, peer) = matches.next()?;
    (peer.supported && matches.next().is_none()).then_some(index)
}

fn find_ssh_config_entry(text: &str, identity: &str) -> Option<DiscoveredHost> {
    let dest = identity.rsplit('@').next().unwrap_or(identity).trim();
    if dest.is_empty() {
        return None;
    }
    parse_ssh_config(text, "operator")
        .into_iter()
        .find(|entry| {
            entry.label.eq_ignore_ascii_case(identity)
                || entry.label.eq_ignore_ascii_case(dest)
                || entry.host.eq_ignore_ascii_case(dest)
        })
}

/// Resolve custom `UserKnownHostsFile` paths declared in `~/.ssh/config` for `identity`,
/// including wildcard `Host` stanzas (such as `Host *`).
pub fn ssh_config_known_hosts_files(text: &str, identity: &str) -> Vec<String> {
    let dest = identity.rsplit('@').next().unwrap_or(identity).trim();
    if dest.is_empty() {
        return Vec::new();
    }
    let resolved_host = find_ssh_config_entry(text, identity).map(|entry| entry.host);
    let mut targets = vec![identity, dest];
    if let Some(host) = resolved_host.as_deref() {
        targets.push(host);
    }
    let mut files = Vec::new();
    for stanza in parse_ssh_stanzas(text) {
        if stanza_matches_target(&stanza.patterns, &targets) {
            for path in stanza.known_hosts_files {
                if !files.iter().any(|existing| existing == &path) {
                    files.push(path);
                }
            }
        }
    }
    files
}

/// Resolve `HostKeyAlias` declared in `~/.ssh/config` for `identity`.
pub fn ssh_config_host_key_alias(text: &str, identity: &str) -> Option<String> {
    find_ssh_config_entry(text, identity).and_then(|entry| entry.host_key_alias)
}

/// Merge Tailscale peers and `~/.ssh/config` aliases, marking entries already declared in `fleet`.
pub fn merge_discovered(
    mut tailscale: Vec<DiscoveredHost>,
    ssh: Vec<DiscoveredHost>,
    fleet: Option<&schema::Fleet>,
) -> Vec<DiscoveredHost> {
    let mut extras = Vec::new();
    for ssh_entry in ssh {
        if let Some(peer) =
            matching_peer(&tailscale, &ssh_entry.host).map(|index| &mut tailscale[index])
        {
            peer.source = "both".to_owned();
            if !ssh_entry.supported {
                peer.supported = false;
                peer.unsupported_reason = ssh_entry.unsupported_reason;
            } else if peer.supported {
                peer.suggested_user = ssh_entry.suggested_user;
                peer.suggested_identity = ssh_entry.suggested_identity;
                if peer.host_key_alias.is_none() {
                    peer.host_key_alias = ssh_entry.host_key_alias;
                }
                for kh in ssh_entry.known_hosts_files {
                    if !peer.known_hosts_files.contains(&kh) {
                        peer.known_hosts_files.push(kh);
                    }
                }
            }
        } else if let Some(existing) = extras
            .iter_mut()
            .find(|entry: &&mut DiscoveredHost| entry.label.eq_ignore_ascii_case(&ssh_entry.label))
        {
            coalesce_ssh_candidate(existing, ssh_entry);
        } else {
            extras.push(ssh_entry);
        }
    }
    tailscale.extend(extras);
    if let Some(fleet) = fleet {
        for candidate in &mut tailscale {
            candidate.in_fleet = fleet.hosts.contains_key(&candidate.id)
                || fleet.hosts.values().any(|host| {
                    matches!(
                        &host.connection,
                        Connection::Ssh { identity } if identity_matches_candidate(identity, candidate)
                    )
                });
        }
    }
    tailscale.sort_by(|left, right| {
        right
            .supported
            .cmp(&left.supported)
            .then(left.in_fleet.cmp(&right.in_fleet))
            .then(right.online.cmp(&left.online))
            .then(left.id.cmp(&right.id))
    });
    tailscale
}

/// Classify bounded OpenSSH `stderr` into actionable onboarding states.
pub fn classify_ssh_failure(stderr: &str) -> SshProbeStatus {
    let upper = stderr.to_ascii_uppercase();
    if upper.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
        || upper.contains("OFFENDING")
        || upper.contains("HOST KEY FOR") && upper.contains("HAS CHANGED")
    {
        SshProbeStatus::HostKeyChanged
    } else if upper.contains("HOST KEY VERIFICATION FAILED")
        || upper.contains("ARE YOU SURE YOU WANT TO CONTINUE CONNECTING")
        || upper.contains("NO ED25519 HOST KEY")
        || upper.contains("NO ECDSA HOST KEY")
        || upper.contains("NO RSA HOST KEY")
    {
        SshProbeStatus::UnknownHostKey
    } else if upper.contains("PERMISSION DENIED") || upper.contains("AUTHENTICATION FAILED") {
        SshProbeStatus::AuthDenied
    } else {
        SshProbeStatus::Unreachable
    }
}

/// Only retain an OpenSSH SHA-256 fingerprint from diagnostic text.
pub fn extract_ssh_keygen_fingerprint(stdout: &str) -> Option<String> {
    stdout
        .split_whitespace()
        .map(|token| token.trim_end_matches('.'))
        .find(|token| {
            token.strip_prefix("SHA256:").is_some_and(|data| {
                data.len() == 43
                    && data
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
            })
        })
        .map(str::to_owned)
}

/// Render an updated (or freshly initialized) `fleet.yaml` adding `id` without writing disk.
pub fn render_fleet_addition(
    existing_yaml: Option<&str>,
    id: &str,
    profile: Profile,
    identity: &str,
    capabilities: &[Capability],
) -> Result<String> {
    ensure!(
        schema::valid_id(id) && id != "all",
        "invalid host ID '{id}'"
    );
    ensure!(schema::valid_ssh(identity), "invalid SSH identity");

    #[derive(Serialize)]
    struct NewHost<'a> {
        profile: Profile,
        connection: Connection,
        #[serde(skip_serializing_if = "BTreeSet::is_empty")]
        capabilities: BTreeSet<Capability>,
        #[serde(skip)]
        _marker: std::marker::PhantomData<&'a ()>,
    }

    let cap_set: BTreeSet<Capability> = capabilities.iter().copied().collect();

    if let Some(raw) = existing_yaml {
        let (fleet, mut document) = schema::parse_document(raw)?;
        ensure!(
            !fleet.hosts.contains_key(id),
            "host {id} already exists in fleet config"
        );
        let entry = NewHost {
            profile,
            connection: Connection::Ssh {
                identity: identity.to_owned(),
            },
            capabilities: cap_set,
            _marker: std::marker::PhantomData,
        };
        let hosts = document
            .get_mut("hosts")
            .and_then(Value::as_mapping_mut)
            .context("fleet config has no hosts mapping")?;
        hosts.insert(
            Value::String(id.to_owned()),
            serde_yaml_ng::to_value(&entry)?,
        );
        let station_count = fleet
            .hosts
            .values()
            .filter(|host| host.profile == Profile::Station)
            .count()
            + usize::from(profile == Profile::Station);
        let total_hosts = fleet.hosts.len() + 1;
        let next_rung = match fleet.rung {
            Rung::Three => 3,
            _ if profile == Profile::LinuxWorker
                || total_hosts > 2
                || station_count != 1
                || capabilities.iter().any(|cap| {
                    !matches!(
                        cap,
                        Capability::Core
                            | Capability::Hygiene
                            | Capability::Coordinator
                            | Capability::ControlPlane
                            | Capability::TailnetServe
                            | Capability::TraceStore
                            | Capability::MlflowGateway
                    )
                }) =>
            {
                3
            }
            _ => 2,
        };
        document["rung"] = Value::Number(next_rung.into());
        let yaml = serde_yaml_ng::to_string(&document)?;
        schema::parse(&yaml).context("updated fleet config failed schema validation")?;
        return Ok(yaml);
    }

    ensure!(
        id != "local",
        "host ID 'local' is reserved for this controller when initializing a new fleet config"
    );
    let local_profile = if cfg!(target_os = "macos") {
        Profile::Laptop
    } else {
        Profile::LinuxWorker
    };
    let rung =
        if profile == Profile::Station && local_profile == Profile::Laptop && cap_set.is_empty() {
            2
        } else {
            3
        };
    let mut hosts = serde_yaml_ng::Mapping::new();
    hosts.insert(
        Value::String("local".to_owned()),
        serde_yaml_ng::to_value(NewHost {
            profile: local_profile,
            connection: Connection::Local {},
            capabilities: BTreeSet::new(),
            _marker: std::marker::PhantomData,
        })?,
    );
    hosts.insert(
        Value::String(id.to_owned()),
        serde_yaml_ng::to_value(NewHost {
            profile,
            connection: Connection::Ssh {
                identity: identity.to_owned(),
            },
            capabilities: cap_set,
            _marker: std::marker::PhantomData,
        })?,
    );
    let mut root = serde_yaml_ng::Mapping::new();
    root.insert(
        Value::String("schema_version".to_owned()),
        Value::String("2".to_owned()),
    );
    root.insert(Value::String("rung".to_owned()), Value::Number(rung.into()));
    root.insert(Value::String("hosts".to_owned()), Value::Mapping(hosts));
    let mut quota = serde_yaml_ng::Mapping::new();
    quota.insert(
        Value::String("probe_mode".to_owned()),
        Value::String("cli_only".to_owned()),
    );
    root.insert(Value::String("quota".to_owned()), Value::Mapping(quota));
    let yaml = serde_yaml_ng::to_string(&Value::Mapping(root))?;
    schema::parse(&yaml).context("generated fleet config failed schema validation")?;
    Ok(yaml)
}

fn valid_known_host_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 253
        && !token.starts_with(['|', '-', '!', '*'])
        && token.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'[' | b']')
        })
}

/// Validate and normalize a known_hosts line, discarding any trailing comment.
pub fn parse_ssh_host_key_line(line: &str) -> Result<(Vec<String>, String)> {
    let (hosts, normalized, _) = parse_host_key(line)?;
    Ok((hosts, normalized))
}

fn parse_host_key(line: &str) -> Result<(Vec<String>, String, String)> {
    let trimmed = line.trim();
    ensure!(
        !trimmed.is_empty()
            && line.len() <= MAX_KEY_LINE_BYTES
            && !line.chars().any(char::is_control),
        "invalid SSH host key line"
    );
    let mut parts = trimmed.split_whitespace();
    let hosts_raw = parts
        .next()
        .context("missing host field in host key line")?;
    let key_type = parts.next().context("missing key type in host key line")?;
    let key_data = parts.next().context("missing key data in host key line")?;
    let fingerprint = crate::ssh::host_key_fingerprint(key_type, key_data)?;
    let host_tokens: Vec<String> = hosts_raw
        .split(',')
        .map(str::trim)
        .map(str::to_owned)
        .collect();
    ensure!(
        !host_tokens.is_empty() && host_tokens.iter().all(|tok| valid_known_host_token(tok)),
        "invalid host token in SSH host key line"
    );
    Ok((
        host_tokens,
        format!("{hosts_raw} {key_type} {key_data}"),
        fingerprint,
    ))
}

const KEY_TYPES: [(&str, &str); 3] = [
    ("ssh-ed25519", "ed25519"),
    ("ecdsa-sha2-nistp256", "ecdsa"),
    ("ssh-rsa", "rsa"),
];

/// Build a single-host offer. Never take the host column from the peer.
pub fn host_key_offer(host: &str, key: &str) -> Option<HostKeyOffer> {
    if !valid_known_host_token(host) || key.len() > MAX_KEY_LINE_BYTES || key.contains(['\r', '\n'])
    {
        return None;
    }
    let (_, key_line, fingerprint) = parse_host_key(&format!("{host} {key}")).ok()?;
    let kind = key.split_whitespace().next()?;
    let (_, file) = KEY_TYPES.iter().find(|(name, _)| *name == kind)?;
    Some(HostKeyOffer {
        host: host.to_owned(),
        fingerprint,
        key_line,
        verify_command: format!("ssh-keygen -lf /etc/ssh/ssh_host_{file}_key.pub"),
        source: None,
        rotation_detected: false,
        conflict_detected: false,
        previous_fingerprint: None,
        note: None,
    })
}

/// Select the strongest valid public key advertised by the matched peer.
pub fn parse_coordination_ssh_keys(host: &str, keys: &[impl AsRef<str>]) -> Option<HostKeyOffer> {
    let mut offer = KEY_TYPES.iter().find_map(|(kind, _)| {
        keys.iter()
            .map(AsRef::as_ref)
            .filter(|key| key.split_whitespace().next() == Some(*kind))
            .find_map(|key| host_key_offer(host, key))
    })?;
    offer.source = Some("tailscale_coordination".into());
    Some(offer)
}

/// Include an optional `HostKeyAlias` in a validated known_hosts key line.
pub fn with_host_key_alias(key_line: &str, alias: Option<&str>) -> Result<String> {
    let (mut hosts, normalized) = parse_ssh_host_key_line(key_line)?;
    let Some(alias) = alias.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(normalized);
    };
    ensure!(valid_known_host_token(alias), "invalid HostKeyAlias token");
    if hosts
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(alias))
    {
        return Ok(normalized);
    }
    hosts.push(alias.to_owned());
    let (_, rest) = normalized
        .split_once(' ')
        .context("malformed normalized host key")?;
    Ok(format!("{} {rest}", hosts.join(",")))
}

fn read_known_hosts(path: &Path) -> Result<String> {
    if managed_fs::regular_file(path)?.is_none() {
        return Ok(String::new());
    }
    let bytes = managed_fs::read_prefix(path, MAX_KNOWN_HOSTS_BYTES + 1)?;
    ensure!(
        bytes.len() <= MAX_KNOWN_HOSTS_BYTES,
        "known_hosts file exceeds size limit"
    );
    String::from_utf8(bytes).context("known_hosts must be UTF-8")
}

// Review every overlapping entry, even if an earlier line already matches.
// Preserve unrelated names on a shared line, along with comments and spacing.
fn update_known_hosts(existing: &str, key_line: &str) -> Result<(String, Option<String>)> {
    let (hosts, normalized, fingerprint) = parse_host_key(key_line)?;
    let matches = |name: &str| hosts.iter().any(|h| h.eq_ignore_ascii_case(name));
    let mut updated = String::new();
    let mut previous = None;
    let mut present = false;
    for line in existing.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let mut fields = trimmed.split_whitespace();
        let names = fields.next().unwrap_or_default();
        if names.starts_with('#') || !names.split(',').any(matches) {
            updated.push_str(line);
            continue;
        }
        let kind = fields.next().context("missing pinned key type")?;
        let data = fields.next().context("missing pinned key data")?;
        let pinned = crate::ssh::host_key_fingerprint(kind, data)?;
        if pinned == fingerprint {
            present |= hosts
                .iter()
                .all(|host| names.split(',').any(|name| host.eq_ignore_ascii_case(name)));
            updated.push_str(line);
            continue;
        }
        previous.get_or_insert(pinned);
        let other = names
            .split(',')
            .filter(|name| !matches(name))
            .collect::<Vec<_>>()
            .join(",");
        if !other.is_empty() {
            updated.push_str(&line.replacen(names, &other, 1));
        }
    }
    if !present {
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(&normalized);
        updated.push('\n');
    }
    ensure!(
        updated.len() <= MAX_KNOWN_HOSTS_BYTES,
        "known_hosts file exceeds size limit"
    );
    Ok((updated, previous))
}

/// Bind the review to the full file, including additional matching aliases.
pub fn review_known_host(path: &Path, offer: &mut HostKeyOffer) -> Result<String> {
    let existing = read_known_hosts(&managed_fs::absolute(path)?)?;
    let (_, previous) = update_known_hosts(&existing, &offer.key_line)?;
    if let Some(previous) = previous {
        offer.previous_fingerprint = Some(previous);
        offer.rotation_detected = true;
    }
    Ok(crate::dispatch::sha256(existing.as_bytes()))
}

/// Existing direct callers never authorize a rotation.
pub fn pin_known_host(path: &Path, key_line: &str) -> Result<PathBuf> {
    pin_reviewed_host(path, key_line, false, None)
}

pub fn pin_reviewed_host(
    path: &Path,
    key_line: &str,
    confirm_key_rotation: bool,
    expected_digest: Option<&str>,
) -> Result<PathBuf> {
    let path = managed_fs::absolute(path)?;
    let parent = path
        .parent()
        .context("known_hosts path has no parent directory")?;
    managed_fs::create_private_directory(parent)?;
    let _lock = managed_fs::lock_directory(parent, false)?;
    let existing = read_known_hosts(&path)?;
    if let Some(digest) = expected_digest {
        ensure!(
            crate::dispatch::sha256(existing.as_bytes()) == digest,
            "known_hosts changed since plan"
        );
    }
    let (updated, previous) = update_known_hosts(&existing, key_line)?;
    ensure!(
        previous.is_none() || (confirm_key_rotation && expected_digest.is_some()),
        "conflicting host key requires explicit rotation confirmation"
    );
    if existing != updated {
        let private = || Some(Permissions::from_mode(0o600));
        if !existing.is_empty() {
            managed_fs::atomic_write(
                &managed_fs::backup_path(&path)?,
                existing.as_bytes(),
                private(),
            )?;
        }
        managed_fs::atomic_write(&path, updated.as_bytes(), private())?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn k09_unprobed_ssh_alias_is_not_online() {
        let cfg = "Host fixture.invalid\n    HostName 192.0.2.10\n    User alice\n";
        let aliases = parse_ssh_config(cfg, "operator");
        assert_eq!(aliases.len(), 1);
        assert!(!aliases[0].online);
        assert_eq!(aliases[0].reachability, ReachabilityState::Discovered);

        let mut merged = merge_discovered(vec![], aliases, None);
        assert_eq!(merged.len(), 1);
        assert!(!merged[0].online);
        assert_eq!(merged[0].reachability, ReachabilityState::Discovered);

        apply_probe_records(&mut merged, &[], 1_000, PROBE_RECORD_TTL_SECS);
        assert!(!merged[0].online);
        assert_eq!(merged[0].reachability, ReachabilityState::Discovered);
    }

    #[test]
    fn k09_failed_probe_marks_offline() {
        let cfg = "Host fixture.invalid\n    HostName 192.0.2.10\n";
        for status in [
            SshProbeStatus::Unreachable,
            SshProbeStatus::AuthDenied,
            SshProbeStatus::UnknownHostKey,
            SshProbeStatus::HostKeyChanged,
        ] {
            let mut candidates = parse_ssh_config(cfg, "operator");
            apply_probe_records(
                &mut candidates,
                &[ProbeRecord {
                    target: "fixture.invalid".into(),
                    status,
                    probed_at_epoch_s: 950,
                }],
                1_000,
                PROBE_RECORD_TTL_SECS,
            );
            assert!(!candidates[0].online, "{status:?}");
            assert_eq!(
                candidates[0].reachability,
                ReachabilityState::Offline,
                "{status:?}"
            );
        }
    }

    #[test]
    fn k09_fresh_successful_probe_marks_online() {
        let mut candidates = parse_ssh_config(
            "Host fixture.invalid\n    HostName 192.0.2.10\n",
            "operator",
        );
        apply_probe_records(
            &mut candidates,
            &[ProbeRecord {
                target: "fixture.invalid".into(),
                status: SshProbeStatus::Ok,
                probed_at_epoch_s: 1_000 - PROBE_RECORD_TTL_SECS,
            }],
            1_000,
            PROBE_RECORD_TTL_SECS,
        );
        assert!(candidates[0].online);
        assert_eq!(candidates[0].reachability, ReachabilityState::Online);
    }

    #[test]
    fn k09_expired_and_future_probe_records_revert_to_unknown() {
        let cfg = "Host fixture.invalid\n    HostName 192.0.2.10\n";
        for ts in [1_000 - PROBE_RECORD_TTL_SECS - 1, 1_001] {
            let mut candidates = parse_ssh_config(cfg, "operator");
            apply_probe_records(
                &mut candidates,
                &[ProbeRecord {
                    target: "fixture.invalid".into(),
                    status: SshProbeStatus::Ok,
                    probed_at_epoch_s: ts,
                }],
                1_000,
                PROBE_RECORD_TTL_SECS,
            );
            assert!(!candidates[0].online, "ts={ts}");
            assert_eq!(
                candidates[0].reachability,
                ReachabilityState::Unknown,
                "ts={ts}"
            );
        }
    }

    #[test]
    fn k09_duplicate_aliases_and_probe_ties_coalesce_safely() {
        let cfg = "\
Host fixture.invalid
    HostName 192.0.2.10
    User first
    UserKnownHostsFile ~/.ssh/kh_one

Host FIXTURE.INVALID
    HostName 192.0.2.99
    User second
    UserKnownHostsFile ~/.ssh/kh_two
    ProxyJump bastion.invalid
";
        let aliases = parse_ssh_config(cfg, "operator");
        assert_eq!(aliases.len(), 1);
        assert_eq!(aliases[0].host, "192.0.2.10");
        assert_eq!(aliases[0].suggested_user, "first");
        assert_eq!(
            aliases[0].known_hosts_files,
            vec!["~/.ssh/kh_one", "~/.ssh/kh_two"]
        );
        assert!(!aliases[0].supported);
        assert!(!aliases[0].online);
        assert_eq!(aliases[0].reachability, ReachabilityState::Discovered);

        // Duplicate SSH DiscoveredHost inputs into merge_discovered coalesce into one.
        let mut dup = aliases[0].clone();
        dup.label = "FIXTURE.INVALID".into();
        dup.online = true; // even if caller supplied stale online=true
        let mut merged = merge_discovered(vec![], vec![aliases[0].clone(), dup], None);
        assert_eq!(merged.len(), 1);
        assert!(!merged[0].online);

        // Duplicate probe records: latest timestamp wins; same-timestamp tie fails closed.
        apply_probe_records(
            &mut merged,
            &[
                ProbeRecord {
                    target: "fixture.invalid".into(),
                    status: SshProbeStatus::Unreachable,
                    probed_at_epoch_s: 900,
                },
                ProbeRecord {
                    target: "fixture.invalid".into(),
                    status: SshProbeStatus::Ok,
                    probed_at_epoch_s: 950,
                },
            ],
            1_000,
            PROBE_RECORD_TTL_SECS,
        );
        assert!(merged[0].online);
        assert_eq!(merged[0].reachability, ReachabilityState::Online);

        apply_probe_records(
            &mut merged,
            &[
                ProbeRecord {
                    target: "fixture.invalid".into(),
                    status: SshProbeStatus::Ok,
                    probed_at_epoch_s: 980,
                },
                ProbeRecord {
                    target: "fixture.invalid".into(),
                    status: SshProbeStatus::AuthDenied,
                    probed_at_epoch_s: 980,
                },
            ],
            1_000,
            PROBE_RECORD_TTL_SECS,
        );
        assert!(!merged[0].online);
        assert_eq!(merged[0].reachability, ReachabilityState::Offline);
    }
}
