//! Pure launch placement, host-tag filtering, and repository identity normalization (Spec 54).
//!
//! This module performs no I/O, no probing, and no clock reads. Callers pass
//! Studio-side receipt timestamps and already-collected host evidence.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::schema::{self, GIB, MAX_REQUEST_TAGS, Resources, valid_host_tag};

/// Maximum age of cached preview evidence (15 seconds, matching the status cache).
pub const PREVIEW_MAX_AGE_MS: u64 = 15_000;

/// Inputs shared between `keel route` and placement for host health and slot admission.
#[derive(Clone, Copy, Debug)]
pub struct HostAdmissionInput<'a> {
    pub reachable: bool,
    pub governor_state: &'a str,
    pub active_workers: Option<u32>,
    pub max_concurrent_workers: Option<u32>,
    pub yellow_background_allowed: bool,
    pub yellow_max_background_workers: Option<u32>,
}

/// Pure host health and worker-slot rejections shared by `keel route` and placement.
pub fn host_hard_rejections(
    input: HostAdmissionInput<'_>,
    background: bool,
) -> impl Iterator<Item = &'static str> {
    let health = match input.governor_state {
        state if state.eq_ignore_ascii_case("red") => Some("governor_red"),
        "unavailable" => Some("host unavailable"),
        _ if !input.reachable => Some("host unavailable"),
        "yellow" if background => (!input.yellow_background_allowed).then_some("governor_yellow"),
        "green" | "yellow" => None,
        _ => Some("governor_unknown"),
    };
    let is_yellow_background = background && input.governor_state == "yellow";
    let capacity = if is_yellow_background && input.yellow_background_allowed {
        let effective_cap = match (
            input.yellow_max_background_workers,
            input.max_concurrent_workers,
        ) {
            (Some(y), Some(m)) => y.min(m),
            (Some(y), None) => y,
            (None, _) => 0,
        };
        match input.active_workers {
            None => Some("worker_count_unknown"),
            Some(_) if effective_cap == 0 => Some("governor_yellow"),
            Some(active) if active >= effective_cap => Some("worker_cap_reached"),
            _ => None,
        }
    } else {
        match (input.active_workers, input.max_concurrent_workers) {
            (Some(active), Some(cap)) if active >= cap => Some("worker_cap_reached"),
            (None, Some(_)) if background => Some("worker_count_unknown"),
            _ => None,
        }
    };
    [health, capacity].into_iter().flatten()
}

/// Canonical normalized repository identity (`host[:non-default-port]/path`).
///
/// Never holds credentials, schemes, queries, fragments, or local paths.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RepoIdentity {
    host: String,
    port: Option<u16>,
    path: String,
    canonical: String,
}

impl RepoIdentity {
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// Repository path with original case preserved and trailing slashes / one `.git` removed.
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    /// Last path component when it is a single safe directory name.
    pub fn safe_folder_name(&self) -> Option<&str> {
        let name = self.path.rsplit('/').next()?;
        (!name.is_empty()
            && name != "."
            && name != ".."
            && !name.contains(['/', '\\'])
            && !name.chars().any(|c| c.is_control() || c.is_whitespace()))
        .then_some(name)
    }
}

impl fmt::Display for RepoIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

/// Normalize a remote Git URL (`https`, `http`, `ssh`, `git`, or `user@host:path`) into
/// a canonical [`RepoIdentity`]. Returns `None` for local paths or invalid URLs.
pub fn normalize_remote_url(raw: &str) -> Option<RepoIdentity> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    if trimmed.starts_with('/')
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with('~')
    {
        return None;
    }

    if let Some((scheme_raw, rest)) = trimmed.split_once("://") {
        let scheme = scheme_raw.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "https" => 443_u16,
            "http" => 80_u16,
            "ssh" => 22_u16,
            "git" => 9418_u16,
            _ => return None,
        };
        let without_frag = rest.split('#').next().unwrap_or(rest);
        let without_query = without_frag.split('?').next().unwrap_or(without_frag);
        let (authority, path_raw) = without_query.split_once('/')?;
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
        let (host, port) = parse_host_port(host_port, default_port)?;
        build_identity(host, port, path_raw)
    } else {
        // SCP-like form: `user@host:path` (no scheme, no Windows drive letter).
        let (userinfo, after_at) = trimmed.split_once('@')?;
        if userinfo.is_empty() {
            return None;
        }
        let colon = after_at.find(':')?;
        let slash = after_at.find('/');
        if slash.is_some_and(|s| s < colon) {
            return None;
        }
        let host_raw = &after_at[..colon];
        let rest = &after_at[colon + 1..];
        let without_frag = rest.split('#').next().unwrap_or(rest);
        let without_query = without_frag.split('?').next().unwrap_or(without_frag);
        let (host, port) = parse_host_port(host_raw, 22_u16)?;
        build_identity(host, port, without_query)
    }
}

/// Resolve repository identity from `(remote_name, url)` pairs.
///
/// Prefers `origin`. When `origin` is absent and exactly one other remote
/// exists, uses that remote. Otherwise returns `None`.
pub fn resolve_remote_identity(remotes: &[(&str, &str)]) -> Option<RepoIdentity> {
    let mut origin_matches = remotes.iter().filter(|(name, _)| *name == "origin");
    if let Some((_, url)) = origin_matches.next() {
        if origin_matches.next().is_some() {
            return None;
        }
        return normalize_remote_url(url);
    }
    if remotes.len() == 1 {
        normalize_remote_url(remotes[0].1)
    } else {
        None
    }
}

fn parse_host_port(raw: &str, default_port: u16) -> Option<(String, Option<u16>)> {
    if raw.is_empty() || raw.contains(['/', '\\']) {
        return None;
    }
    let (host_raw, port_raw) = if let Some(rest) = raw.strip_prefix('[') {
        let (ipv6, suffix) = rest.split_once(']')?;
        if ipv6.is_empty() || ipv6.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        let port = if suffix.is_empty() {
            None
        } else {
            Some(suffix.strip_prefix(':')?)
        };
        (format!("[{}]", ipv6.to_ascii_lowercase()), port)
    } else if let Some((h, p)) = raw.rsplit_once(':') {
        if h.contains(':') {
            return None;
        }
        (h.to_ascii_lowercase(), Some(p))
    } else {
        (raw.to_ascii_lowercase(), None)
    };
    if host_raw.is_empty() {
        return None;
    }
    let port = match port_raw {
        None => None,
        Some(p) => {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let parsed = p.parse::<u16>().ok()?;
            if parsed == 0 {
                return None;
            }
            (parsed != default_port).then_some(parsed)
        }
    };
    Some((host_raw, port))
}

fn build_identity(host: String, port: Option<u16>, raw_path: &str) -> Option<RepoIdentity> {
    let trimmed = raw_path.trim_start_matches('/').trim_end_matches('/');
    let stripped = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let path = stripped.trim_end_matches('/');
    if path.is_empty() {
        return None;
    }
    if path
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return None;
    }
    let canonical = match port {
        Some(p) => format!("{host}:{p}/{path}"),
        None => format!("{host}/{path}"),
    };
    Some(RepoIdentity {
        host,
        port,
        path: path.to_owned(),
        canonical,
    })
}

/// Repository availability on a candidate host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RepoState {
    Present { path: String },
    Absent { clone_path: String },
    ClonePathTaken { path: String },
    CloneUnavailable,
    NotChecked,
}

/// Ordered exclusion reason codes from Spec 54.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExclusionReason {
    Unreachable,
    Stale,
    Stopped,
    StopUnknown,
    GovernorRed,
    GovernorYellow,
    GovernorUnknown,
    WorkerCapReached,
    WorkerCountUnknown,
    AgentMissing,
    AgentNotChecked,
    AccountNotReady,
    TagMismatch,
    RepoNotChecked,
    ClonePathTaken,
    CloneUnavailable,
}

impl ExclusionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::Stale => "stale",
            Self::Stopped => "stopped",
            Self::StopUnknown => "stop_unknown",
            Self::GovernorRed => "governor_red",
            Self::GovernorYellow => "governor_yellow",
            Self::GovernorUnknown => "governor_unknown",
            Self::WorkerCapReached => "worker_cap_reached",
            Self::WorkerCountUnknown => "worker_count_unknown",
            Self::AgentMissing => "agent_missing",
            Self::AgentNotChecked => "agent_not_checked",
            Self::AccountNotReady => "account_not_ready",
            Self::TagMismatch => "tag_mismatch",
            Self::RepoNotChecked => "repo_not_checked",
            Self::ClonePathTaken => "clone_path_taken",
            Self::CloneUnavailable => "clone_unavailable",
        }
    }
}

/// Per-host evidence supplied to [`evaluate_placement`].
#[derive(Clone, Debug)]
pub struct PlacementHost {
    pub id: String,
    pub reachable: bool,
    /// Studio-side receipt timestamp in milliseconds (never a remote host clock).
    pub received_at_ms: Option<u64>,
    /// Target host emergency-stop state (`None` when not reported).
    pub remote_stop: Option<bool>,
    /// Governor state string: `"green"`, `"yellow"`, `"red"`, `"unavailable"`, or unknown.
    pub governor_state: String,
    pub yellow_background_allowed: bool,
    pub yellow_max_background_workers: Option<u32>,
    pub active_workers: Option<u32>,
    pub max_concurrent_workers: Option<u32>,
    pub ram_used_bytes: Option<u64>,
    pub ram_total_bytes: Option<u64>,
    pub max_ram_used_percent: u8,
    pub free_disk_bytes: Option<u64>,
    pub min_free_disk_gb: u32,
    pub load_1m: Option<f64>,
    pub cpu_cores: Option<u32>,
    /// Whether the chosen agent is present on this host (`None` when not checked).
    pub agent_present: Option<bool>,
    /// Whether the account passes sign-in and quota checks (`None` when unknown).
    pub account_ready: Option<bool>,
    pub tags: Vec<String>,
    pub repo_state: Option<RepoState>,
}

impl PlacementHost {
    /// Populate resource threshold defaults from a host's [`Resources`] policy.
    pub fn apply_resources(&mut self, resources: &Resources) {
        self.max_concurrent_workers = Some(u32::from(resources.max_concurrent_workers));
        self.yellow_max_background_workers =
            Some(u32::from(resources.yellow_max_background_workers));
        self.max_ram_used_percent = resources.max_ram_used_percent;
        self.min_free_disk_gb = resources.min_free_disk_gb;
    }
}

/// Request parameters for pure placement evaluation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlacementRequest {
    /// Requested tags (empty list = Anywhere). All requested tags must match.
    pub tags: Vec<String>,
    /// Whether repository state must be checked (Present or Absent with safe clone path).
    pub require_repo: bool,
    /// Maximum acceptable age of Studio-received sample evidence in milliseconds.
    pub max_age_ms: u64,
}

impl Default for PlacementRequest {
    fn default() -> Self {
        Self {
            tags: Vec::new(),
            require_repo: false,
            max_age_ms: PREVIEW_MAX_AGE_MS,
        }
    }
}

/// Breakdown of headroom percentages (0..=100, rounded down) for one eligible host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Headroom {
    pub ram: u8,
    pub disk: u8,
    pub workers: u8,
    pub load: u8,
    pub min: u8,
    pub band: u8,
}

/// Selected host produced by [`evaluate_placement`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectedHost {
    pub host_id: String,
    pub governor_state: String,
    pub headroom: Headroom,
    pub repo_present: bool,
    pub repo_state: Option<RepoState>,
}

/// Ineligible host and all of its ordered failure reasons.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostExclusion {
    pub host_id: String,
    pub reasons: Vec<ExclusionReason>,
}

/// Full deterministic outcome of [`evaluate_placement`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacementDecision {
    pub selected: Option<SelectedHost>,
    pub exclusions: Vec<HostExclusion>,
    pub requested_tags: Vec<String>,
    /// Number of candidate hosts declaring every requested tag.
    pub tag_matches: usize,
}

/// Validation errors returned before placement runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlacementError {
    TooManyTags { count: usize, max: usize },
    InvalidTag(String),
    DuplicateTag(String),
    UnknownTag(String),
}

impl fmt::Display for PlacementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyTags { count, max } => {
                write!(f, "placement request has {count} tags (maximum is {max})")
            }
            Self::InvalidTag(tag) => {
                write!(
                    f,
                    "invalid placement tag '{tag}' (expected ^[a-z0-9][a-z0-9-]{{0,31}}$)"
                )
            }
            Self::DuplicateTag(tag) => write!(f, "duplicate placement tag '{tag}'"),
            Self::UnknownTag(tag) => write!(f, "no host declares tag '{tag}'"),
        }
    }
}

impl std::error::Error for PlacementError {}

/// Compute integer headroom percentages (0..=100, rounded down) and band (multiple of 10).
pub fn compute_headroom(host: &PlacementHost, effective_cap: u32) -> Headroom {
    let ram = match host.ram_used_bytes.zip(host.ram_total_bytes) {
        Some((used, total)) if total > 0 && host.max_ram_used_percent > 0 => {
            let limit = u128::from(total) * u128::from(host.max_ram_used_percent) / 100;
            if limit == 0 || u128::from(used) >= limit {
                0
            } else {
                (((limit - u128::from(used)) * 100) / limit).min(100) as u8
            }
        }
        _ => 0,
    };
    let disk = match host.free_disk_bytes {
        Some(free) if free > 0 => {
            let floor = u128::from(host.min_free_disk_gb) * u128::from(GIB);
            if u128::from(free) <= floor {
                0
            } else {
                (((u128::from(free) - floor) * 100) / u128::from(free)).min(100) as u8
            }
        }
        _ => 0,
    };
    let workers = match host.active_workers {
        Some(active) if effective_cap > 0 && active < effective_cap => {
            (((u64::from(effective_cap) - u64::from(active)) * 100) / u64::from(effective_cap))
                .min(100) as u8
        }
        _ => 0,
    };
    let load = match host.load_1m.zip(host.cpu_cores) {
        Some((load_1m, cores))
            if cores > 0 && load_1m.is_finite() && load_1m >= 0.0 && load_1m < f64::from(cores) =>
        {
            let idle = (1.0 - load_1m / f64::from(cores)) * 100.0;
            idle.floor().clamp(0.0, 100.0) as u8
        }
        _ => 0,
    };
    let min = ram.min(disk).min(workers).min(load);
    let band = (min / 10) * 10;
    Headroom {
        ram,
        disk,
        workers,
        load,
        min,
        band,
    }
}

/// Evaluate placement deterministically with zero I/O or clock reads.
///
/// Order of ranking for eligible hosts:
/// 1. Green before Yellow
/// 2. Higher headroom band (multiples of 10)
/// 3. Existing checkout before a clone
/// 4. Lower host ID in byte order
///
/// Exclusions are sorted by host ID in byte order; each host's failure reasons
/// are recorded in the canonical Spec 54 order. No fallback or tag relaxation occurs.
pub fn evaluate_placement(
    hosts: &[PlacementHost],
    request: &PlacementRequest,
    local_stop: Option<bool>,
    now_ms: u64,
) -> Result<PlacementDecision, PlacementError> {
    if request.tags.len() > MAX_REQUEST_TAGS {
        return Err(PlacementError::TooManyTags {
            count: request.tags.len(),
            max: MAX_REQUEST_TAGS,
        });
    }
    let mut requested = BTreeSet::new();
    for tag in &request.tags {
        if !valid_host_tag(tag) {
            return Err(PlacementError::InvalidTag(tag.clone()));
        }
        if !requested.insert(tag.as_str()) {
            return Err(PlacementError::DuplicateTag(tag.clone()));
        }
    }
    let known_tags: BTreeSet<&str> = hosts
        .iter()
        .flat_map(|h| h.tags.iter().map(String::as_str))
        .collect();
    for tag in &request.tags {
        if !known_tags.contains(tag.as_str()) {
            return Err(PlacementError::UnknownTag(tag.clone()));
        }
    }

    type RankKey<'a> = (u8, Reverse<u8>, bool, &'a [u8]);
    let mut exclusions = Vec::new();
    let mut best: Option<(RankKey<'_>, SelectedHost)> = None;
    let mut tag_matches = 0_usize;

    for host in hosts {
        let mut reasons = Vec::new();

        // 1. Reachable
        let unreachable = !host.reachable || host.governor_state == "unavailable";
        if unreachable {
            reasons.push(ExclusionReason::Unreachable);
        }

        // 2. Freshness (Studio receipt time only)
        let fresh = host.received_at_ms.is_some_and(|ts| {
            now_ms
                .checked_sub(ts)
                .is_some_and(|age| age <= request.max_age_ms)
        });
        if !fresh {
            reasons.push(ExclusionReason::Stale);
        }

        // 3. Stop state (Studio and target)
        if local_stop == Some(true) || host.remote_stop == Some(true) {
            reasons.push(ExclusionReason::Stopped);
        }
        if local_stop.is_none() || host.remote_stop.is_none() {
            reasons.push(ExclusionReason::StopUnknown);
        }

        // 4 & 5. Health and worker slot (reuse shared router rejection rules)
        let mut saw_worker_count_unknown = false;
        let mut saw_worker_cap_reached = false;
        let mut saw_governor_yellow = false;
        for code in host_hard_rejections(
            HostAdmissionInput {
                reachable: host.reachable,
                governor_state: host.governor_state.as_str(),
                active_workers: host.active_workers,
                max_concurrent_workers: host.max_concurrent_workers,
                yellow_background_allowed: host.yellow_background_allowed,
                yellow_max_background_workers: host.yellow_max_background_workers,
            },
            true,
        ) {
            match code {
                "host unavailable" => {
                    if !unreachable {
                        reasons.push(ExclusionReason::Unreachable);
                    }
                }
                "governor_red" => reasons.push(ExclusionReason::GovernorRed),
                "governor_yellow" => {
                    if !saw_governor_yellow {
                        reasons.push(ExclusionReason::GovernorYellow);
                        saw_governor_yellow = true;
                    }
                }
                "governor_unknown" => reasons.push(ExclusionReason::GovernorUnknown),
                "worker_cap_reached" => {
                    if !saw_worker_cap_reached {
                        reasons.push(ExclusionReason::WorkerCapReached);
                        saw_worker_cap_reached = true;
                    }
                }
                "worker_count_unknown" => {
                    if !saw_worker_count_unknown {
                        reasons.push(ExclusionReason::WorkerCountUnknown);
                        saw_worker_count_unknown = true;
                    }
                }
                _ => reasons.push(ExclusionReason::GovernorUnknown),
            }
        }

        // Placement treats unknown cap or count strictly as ineligible.
        let is_yellow = host.governor_state == "yellow";
        let effective_cap = if is_yellow {
            host.yellow_max_background_workers
                .zip(host.max_concurrent_workers)
                .map(|(y, m)| y.min(m))
        } else {
            host.max_concurrent_workers
        };
        if (effective_cap.is_none() || host.active_workers.is_none())
            && !saw_worker_count_unknown
            && !saw_worker_cap_reached
        {
            reasons.push(ExclusionReason::WorkerCountUnknown);
        }

        // 6. Agent presence
        match host.agent_present {
            Some(true) => {}
            Some(false) => reasons.push(ExclusionReason::AgentMissing),
            None => reasons.push(ExclusionReason::AgentNotChecked),
        }

        // 7. Account sign-in & quota
        if host.account_ready != Some(true) {
            reasons.push(ExclusionReason::AccountNotReady);
        }

        // 8. Tags (all requested tags must match)
        let matches_tags = request
            .tags
            .iter()
            .all(|req_tag| host.tags.iter().any(|t| t == req_tag));
        if matches_tags {
            tag_matches += 1;
        } else {
            reasons.push(ExclusionReason::TagMismatch);
        }

        // 9. Repository state
        let mut repo_present = false;
        if request.require_repo || host.repo_state.is_some() {
            match &host.repo_state {
                Some(RepoState::Present { .. }) => repo_present = true,
                Some(RepoState::Absent { .. }) => {}
                Some(RepoState::ClonePathTaken { .. }) => {
                    reasons.push(ExclusionReason::ClonePathTaken);
                }
                Some(RepoState::CloneUnavailable) => {
                    reasons.push(ExclusionReason::CloneUnavailable);
                }
                Some(RepoState::NotChecked) | None => {
                    reasons.push(ExclusionReason::RepoNotChecked);
                }
            }
        }

        if !reasons.is_empty() {
            reasons.sort_unstable();
            reasons.dedup();
            exclusions.push(HostExclusion {
                host_id: host.id.clone(),
                reasons,
            });
            continue;
        }

        let cap = effective_cap.unwrap_or(0);
        let headroom = compute_headroom(host, cap);
        let state_rank = if host.governor_state == "green" {
            0_u8
        } else {
            1_u8
        };
        let key = (
            state_rank,
            Reverse(headroom.band),
            !repo_present,
            host.id.as_bytes(),
        );
        let replace = best.as_ref().is_none_or(|(best_key, _)| key < *best_key);
        if replace {
            best = Some((
                key,
                SelectedHost {
                    host_id: host.id.clone(),
                    governor_state: host.governor_state.clone(),
                    headroom,
                    repo_present,
                    repo_state: host.repo_state.clone(),
                },
            ));
        }
    }

    exclusions.sort_unstable_by(|a, b| a.host_id.as_bytes().cmp(b.host_id.as_bytes()));

    let mut requested_tags = request.tags.clone();
    requested_tags.sort_unstable();

    Ok(PlacementDecision {
        selected: best.map(|(_, selected)| selected),
        exclusions,
        requested_tags,
        tag_matches,
    })
}

/// Convenience helper returning all declared host tags and their machine counts in lexical order.
pub fn fleet_tag_counts(fleet: &schema::Fleet) -> Vec<(String, usize)> {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for host in fleet.hosts.values() {
        for tag in &host.tags {
            *counts.entry(tag.clone()).or_insert(0) += 1;
        }
    }
    counts.into_iter().collect()
}
