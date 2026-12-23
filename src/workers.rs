//! Bounded worker probes and their shared CLI and API report.

use std::collections::{BTreeMap, BTreeSet};
use std::thread;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::schema::{Connection, Fleet, SessionBackendKind};
use crate::session_backend::{RexDiscovery, discover_rex, discover_rex_sessions};

const MAX_WORKERS: usize = 32;
const MAX_REPORT_BYTES: usize = 32 * 1024;
const MAX_LABEL_BYTES: usize = 96;
const ACTIVE_CPU_PERCENT: f64 = 0.5;
const SECRET_MARKERS: &str = concat!(
    "api-key bearer sk- gh",
    "p_ gho_ ghu_ ghs_ ghr_ github_pat_ eyj tskey- xoxb- akia aiza"
);

/// Bound the SSH connection and the command together.
pub const PROBE_SECONDS: u64 = 4;
// Only a failed lookup emits this marker. A remote shell can itself exit 127.
pub const PROBE_SHELL: &str = r#"if command -v python3 >/dev/null
then
    exec python3 -IBS -c "$1" "$2"
else
    echo keel:missing_python3
fi"#;
const PROBE_SCRIPT: &str = concat!(
    include_str!("worker_activity_probe.py"),
    "\n",
    include_str!("session_adapters.py"),
    "\n",
    include_str!("workers_probe.py")
);
pub const PROBE_ARGS: &[&str] = &[PROBE_SCRIPT, SECRET_MARKERS];
const MAX_ACTIVITY_BYTES: usize = 48 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    Codex,
    Claude,
    Antigravity,
    Kiro,
    KeelLoop,
    Other,
}

impl Harness {
    fn summary(&self) -> &'static str {
        match self {
            Self::Codex => "Codex worker",
            Self::Claude => "Claude worker",
            Self::Antigravity => "Antigravity worker",
            Self::Kiro => "Kiro worker",
            Self::KeelLoop => "Keel loop",
            Self::Other => "Agent worker",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    Starting,
    Working,
    Waiting,
    NeedsCaptain,
    Recovering,
    Stopping,
    Stopped,
    #[default]
    Unknown,
}
impl LifecycleState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Working => "working",
            Self::Waiting => "waiting",
            Self::NeedsCaptain => "needs_captain",
            Self::Recovering => "recovering",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Unknown => "unknown",
        }
    }
    pub fn parse_fail_closed(raw: Option<&str>) -> Self {
        match raw {
            Some("starting") => Self::Starting,
            Some("working") => Self::Working,
            Some("waiting") => Self::Waiting,
            Some("needs_captain") => Self::NeedsCaptain,
            Some("recovering") => Self::Recovering,
            Some("stopping") => Self::Stopping,
            Some("stopped") => Self::Stopped,
            _ => Self::Unknown,
        }
    }
    pub fn is_dispatch_safe_known(self) -> bool {
        !matches!(self, Self::Unknown)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Working,
    Idle,
}

impl State {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Idle => "idle",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct LiveWorker {
    #[serde(default)]
    pub lifecycle: LifecycleState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub host: String,
    pub pid: u32,
    pub harness: Harness,
    pub state: State,
    pub elapsed: String,
    pub cpu_percent: f64,
    pub rss_mb: u64,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub summary: &'static str,
    pub current_action: Option<String>,
    pub last_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glass_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glass_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glass_session: Option<String>,
    #[serde(default)]
    pub has_loop_lease: bool,
}

#[derive(Deserialize)]
struct Sample {
    pid: u32,
    harness: Harness,
    elapsed: String,
    cpu_percent: f64,
    rss_mb: u64,
    worktree: Option<String>,
    branch: Option<String>,
    #[serde(default)]
    recently_active: Option<bool>,
    lifecycle: Option<String>,
    probe_complete: Option<bool>,
    project: Option<String>,
    current_action: Option<String>,
    last_tool: Option<String>,
    #[serde(default)]
    glass_kind: Option<String>,
    #[serde(default)]
    glass_url: Option<String>,
    #[serde(default)]
    glass_session: Option<String>,
    #[serde(default)]
    has_loop_lease: bool,
}

fn label(value: &str, allow_slash: bool) -> bool {
    !value.is_empty()
        && value.len() <= MAX_LABEL_BYTES
        && value
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('-') && part != "." && part != "..")
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'_' | b'-')
                || (allow_slash && byte == b'/')
        })
        && {
            let folded = value.to_ascii_lowercase();
            !SECRET_MARKERS.split_ascii_whitespace().any(|marker| {
                folded.match_indices(marker).any(|(index, _)| {
                    index == 0 || !folded.as_bytes()[index - 1].is_ascii_alphanumeric()
                })
            })
        }
}

fn elapsed_valid(value: &str) -> bool {
    if value.len() > 20 {
        return false;
    }
    let clock = if let Some((days, clock)) = value.split_once('-') {
        if days.is_empty() || !days.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        clock
    } else {
        value
    };
    matches!(clock.len(), 5 | 8)
        && clock
            .split(':')
            .all(|part| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn contains_secret_marker(value: &str) -> bool {
    let folded = value.to_ascii_lowercase();
    SECRET_MARKERS.split_ascii_whitespace().any(|marker| {
        folded
            .match_indices(marker)
            .any(|(index, _)| index == 0 || !folded.as_bytes()[index - 1].is_ascii_alphanumeric())
    })
}

fn clean_glass_kind(value: Option<String>) -> Option<String> {
    // Accept any short adapter slug so an unknown session manager still shows up.
    value.filter(|kind| {
        (1..=32).contains(&kind.len())
            && kind.starts_with(|c: char| c.is_ascii_lowercase())
            && kind
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !contains_secret_marker(kind)
    })
}

fn clean_glass_session(value: Option<String>) -> Option<String> {
    value.filter(|id| {
        (1..=128).contains(&id.len())
            && id.starts_with(|c: char| c.is_ascii_alphanumeric())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
            && !contains_secret_marker(id)
    })
}

fn clean_glass_url(value: Option<String>) -> Option<String> {
    value.filter(|url| {
        (url.starts_with("https://") || url.starts_with("http://"))
            && url.len() <= 512
            && !url.contains('@')
            && !url.chars().any(|c| c.is_whitespace() || c.is_control())
            && !contains_secret_marker(url)
    })
}

fn decode(host_id: &str, raw_json: &[u8]) -> Result<Vec<LiveWorker>> {
    ensure!(
        raw_json.len() <= MAX_REPORT_BYTES,
        "worker probe output is oversized"
    );
    let samples: Vec<Sample> = serde_json::from_slice(raw_json)?;
    let mut seen = BTreeSet::new();
    Ok(samples
        .into_iter()
        .filter(|sample| {
            sample.pid != 0
                && elapsed_valid(&sample.elapsed)
                && sample.cpu_percent.is_finite()
                && sample.cpu_percent >= 0.0
                && seen.insert(sample.pid)
        })
        .take(MAX_WORKERS)
        .map(|sample| {
            let has_loop_lease =
                sample.has_loop_lease || matches!(sample.harness, Harness::KeelLoop);
            let lifecycle = if sample.probe_complete == Some(false)
                || (matches!(sample.harness, Harness::Other) && sample.probe_complete != Some(true))
            {
                LifecycleState::Unknown
            } else if sample.lifecycle.is_some() {
                LifecycleState::parse_fail_closed(sample.lifecycle.as_deref())
            } else if matches!(sample.harness, Harness::Other) {
                LifecycleState::Unknown
            } else if sample.recently_active == Some(true)
                || sample.cpu_percent > ACTIVE_CPU_PERCENT
            {
                LifecycleState::Working
            } else if sample.recently_active == Some(false) {
                LifecycleState::Waiting
            } else {
                LifecycleState::Unknown
            };
            LiveWorker {
                lifecycle,
                project: sample.project.filter(|value| label(value, false)),
                host: host_id.to_owned(),
                pid: sample.pid,
                summary: sample.harness.summary(),
                harness: sample.harness,
                state: if sample.cpu_percent > ACTIVE_CPU_PERCENT
                    || sample.recently_active == Some(true)
                {
                    State::Working
                } else {
                    State::Idle
                },
                elapsed: sample.elapsed,
                cpu_percent: sample.cpu_percent,
                rss_mb: sample.rss_mb,
                worktree: sample.worktree.filter(|value| label(value, false)),
                branch: sample.branch.filter(|value| label(value, true)),
                current_action: clean_optional(sample.current_action, 120),
                last_tool: clean_optional(sample.last_tool, 48),
                glass_kind: clean_glass_kind(sample.glass_kind),
                glass_url: clean_glass_url(sample.glass_url),
                glass_session: clean_glass_session(sample.glass_session),
                has_loop_lease,
            }
        })
        .collect())
}

/// Merge manifest URLs, session backend configuration, and discovered REx metadata into one worker.
pub fn enrich_worker_glass(
    worker: &mut LiveWorker,
    fleet: Option<&Fleet>,
    rex: Option<&RexDiscovery>,
) {
    if matches!(worker.harness, Harness::KeelLoop) {
        worker.has_loop_lease = true;
    }
    let host_cfg = fleet
        .and_then(|f| f.hosts.get(&worker.host))
        .and_then(|h| h.session_backend.as_ref());
    let fleet_cfg = fleet.and_then(|f| f.session_backend.as_ref());
    let configured_backend = host_cfg
        .map(|c| c.default)
        .or_else(|| fleet_cfg.map(|c| c.default))
        .unwrap_or(SessionBackendKind::Auto);
    let configured_rex_url = host_cfg
        .and_then(|c| c.rex_url.as_deref())
        .or_else(|| fleet_cfg.and_then(|c| c.rex_url.as_deref()));
    let control_url = fleet
        .and_then(|f| f.topology.control_plane.as_ref())
        .and_then(|cp| cp.url.as_deref());

    if worker.glass_kind.is_none()
        && configured_backend == SessionBackendKind::Rex
        && (rex.is_some() || configured_rex_url.is_some())
    {
        worker.glass_kind = Some("rex".to_owned());
    }

    match worker.glass_kind.as_deref() {
        Some("rex") => {
            if worker.glass_url.is_none() {
                let candidate = rex
                    .and_then(|r| r.https_url.as_deref())
                    .or(configured_rex_url)
                    .or_else(|| {
                        rex.and_then(|r| r.endpoint.as_deref())
                            .filter(|ep| ep.starts_with("http://") || ep.starts_with("https://"))
                    });
                worker.glass_url = clean_glass_url(candidate.map(str::to_owned));
            }
            if worker.glass_session.is_none() {
                let candidate = rex
                    .and_then(|r| r.session_id.as_deref())
                    .or_else(|| rex.and_then(|r| r.block_id.as_deref()));
                worker.glass_session = clean_glass_session(candidate.map(str::to_owned));
            }
        }
        Some("omnigent") if worker.glass_url.is_none() => {
            worker.glass_url = clean_glass_url(control_url.map(str::to_owned));
        }
        _ => {}
    }
}

fn host_needs_rex_discovery(
    workers: &[LiveWorker],
    host_id: &str,
    connection: &Connection,
    fleet: Option<&Fleet>,
) -> bool {
    if workers.is_empty() {
        return false;
    }
    let host_cfg = fleet
        .and_then(|f| f.hosts.get(host_id))
        .and_then(|h| h.session_backend.as_ref());
    let fleet_cfg = fleet.and_then(|f| f.session_backend.as_ref());
    let configured = host_cfg
        .map(|c| c.default)
        .or_else(|| fleet_cfg.map(|c| c.default))
        .unwrap_or(SessionBackendKind::Auto);
    if configured == SessionBackendKind::None {
        return false;
    }
    configured == SessionBackendKind::Rex
        || workers
            .iter()
            .any(|w| w.glass_kind.as_deref() == Some("rex"))
        || (configured == SessionBackendKind::Auto
            && matches!(connection, Connection::Local {})
            && workers.iter().any(|w| w.glass_kind.is_none()))
}

/// Decode a single host's sample without access to the host or the filesystem.
pub fn parse_host_workers(host_id: &str, raw_json: &str) -> Vec<LiveWorker> {
    decode(host_id, raw_json.as_bytes()).unwrap_or_default()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeFailure {
    Unreachable,
    MissingPython3,
    Timeout,
    DecodeError,
}

fn probe_sample(id: &str, result: Result<Vec<u8>>) -> Result<Vec<LiveWorker>, ProbeFailure> {
    let output = result.map_err(|error| {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
        {
            ProbeFailure::Timeout
        } else {
            ProbeFailure::Unreachable
        }
    })?;
    if output == b"keel:missing_python3\n" {
        return Err(ProbeFailure::MissingPython3);
    }
    decode(id, &output).map_err(|_| ProbeFailure::DecodeError)
}

#[derive(Default, Serialize)]
pub struct Roster {
    pub as_of: u64,
    pub stale: bool,
    pub partial: bool,
    pub last_seen: BTreeMap<String, u64>,
    pub host_failures: BTreeMap<String, ProbeFailure>,
    #[serde(default)]
    pub lifecycle_counts: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declared_hosts: Vec<String>,
    pub total_workers: usize,
    pub working: usize,
    pub idle: usize,
    pub hosts_probed: usize,
    pub hosts_unavailable: Vec<String>,
    pub workers: Vec<LiveWorker>,
}

/// The caller scopes the previous observation to the same manifest.
pub fn studio_roster(refresh: Result<Roster>, previous: Option<&Value>) -> Value {
    let previous = previous.filter(|value| {
        value["last_seen"]
            .as_object()
            .is_some_and(|hosts| !hosts.is_empty())
    });
    let mut value = match (refresh, previous) {
        (Ok(roster), Some(previous)) if roster.last_seen.is_empty() => {
            let mut carried = previous.clone();
            carried["hosts_unavailable"] = json!(roster.hosts_unavailable);
            carried["host_failures"] = json!(roster.host_failures);
            carried
        }
        (Ok(mut roster), previous) => {
            if let Some(previous) = previous {
                for id in &roster.hosts_unavailable {
                    if let Some(seen) = previous["last_seen"][id].as_u64() {
                        roster.last_seen.insert(id.clone(), seen);
                    }
                }
            }
            return json!(roster);
        }
        (Err(_), Some(value)) => value.clone(),
        (Err(_), None) => return json!({"status":"unavailable"}),
    };
    value["stale"] = json!(true);
    value["partial"] = json!(true);
    value
}

fn observation_seconds(now: std::time::SystemTime) -> u64 {
    // Clamp pre-1970 clocks to zero so a clock error preserves probe results.
    now.duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn collect(
    fleet: Option<&Fleet>,
    host_filter: Option<&str>,
    probe: impl Fn(&Connection) -> Result<Vec<u8>> + Sync,
) -> Result<Roster> {
    let matches_host = |id| host_filter.is_none_or(|filter| filter == id);
    let local = Connection::Local {};
    let hosts: Vec<_> = match fleet {
        None => [("local", &local)]
            .into_iter()
            .filter(|(id, _)| matches_host(*id))
            .collect(),
        Some(fleet) => fleet
            .hosts
            .iter()
            .filter(|(id, _)| matches_host(id.as_str()))
            .map(|(id, host)| (id.as_str(), &host.connection))
            .collect(),
    };
    ensure!(!hosts.is_empty(), "unknown worker host");

    let declared_hosts: Vec<String> = match fleet {
        None => vec!["local".to_owned()],
        Some(fleet) => fleet.hosts.keys().cloned().collect(),
    };
    let mut roster = thread::scope(|scope| {
        let probe = &probe;
        let tasks: Vec<_> = hosts
            .iter()
            .copied()
            .map(|(id, connection)| {
                let task = thread::Builder::new()
                    .spawn_scoped(scope, move || probe_sample(id, probe(connection)));
                (id, connection, task)
            })
            .collect();
        let mut per_host: Vec<(&str, &Connection, Vec<LiveWorker>)> = Vec::new();
        let mut roster = Roster {
            declared_hosts,
            hosts_probed: tasks.len(),
            ..Roster::default()
        };
        for (id, connection, task) in tasks {
            match task
                .ok()
                .and_then(|task| task.join().ok())
                .unwrap_or(Err(ProbeFailure::Unreachable))
            {
                Ok(workers) => per_host.push((id, connection, workers)),
                Err(reason) => {
                    roster.hosts_unavailable.push(id.to_owned());
                    roster.host_failures.insert(id.to_owned(), reason);
                }
            }
        }
        // One collector clock for the scan, before optional glass discovery.
        roster.as_of = observation_seconds(std::time::SystemTime::now());
        roster.partial = !roster.hosts_unavailable.is_empty();
        for (id, _, _) in &per_host {
            roster.last_seen.insert((*id).to_owned(), roster.as_of);
        }
        let rex_tasks: Vec<_> = per_host
            .iter()
            .filter(|(id, connection, workers)| {
                host_needs_rex_discovery(workers, id, connection, fleet)
            })
            .map(|(id, connection, workers)| {
                let id = *id;
                let connection = *connection;
                let need_session = workers.iter().any(|w| w.glass_session.is_none());
                let task = thread::Builder::new().spawn_scoped(scope, move || {
                    let mut discovery = discover_rex(connection);
                    if need_session
                        && let Some(ref mut disc) = discovery
                        && disc.session_id.is_none()
                    {
                        let sessions = discover_rex_sessions(connection);
                        if sessions.len() == 1 {
                            disc.session_id = Some(sessions[0].id.clone());
                        }
                    }
                    discovery
                });
                (id, task)
            })
            .collect();
        let mut rex_by_host: BTreeMap<&str, RexDiscovery> = BTreeMap::new();
        for (id, task) in rex_tasks {
            if let Ok(Some(discovery)) = task.ok().map(|t| t.join()).transpose()
                && let Some(disc) = discovery
            {
                rex_by_host.insert(id, disc);
            }
        }
        for (id, _, mut workers) in per_host {
            let rex = rex_by_host.get(id);
            for worker in &mut workers {
                enrich_worker_glass(worker, fleet, rex);
            }
            roster.workers.extend(workers);
        }
        roster
    });
    roster.total_workers = roster.workers.len();
    roster.working = roster
        .workers
        .iter()
        .filter(|worker| worker.state == State::Working)
        .count();
    roster.idle = roster.total_workers - roster.working;
    for worker in &roster.workers {
        *roster
            .lifecycle_counts
            .entry(worker.lifecycle.as_str().to_owned())
            .or_default() += 1;
    }
    Ok(roster)
}

// The sessions redactor belongs to the binary, while workers is a library module.
// Keep this boundary sanitizer here until a shared library redactor is available.
// Shared secret scrubbing helper preserving optional newlines for git diffs.
fn scrub_words(value: &str, preserve_newlines: bool, limit: usize) -> String {
    let mut out = Vec::new();
    let lines: Vec<&str> = if preserve_newlines {
        value.split('\n').collect()
    } else {
        vec![value]
    };
    let mut truncated_on_pem = false;
    for line in lines {
        if truncated_on_pem {
            break;
        }
        let cleaned_line: String = line
            .chars()
            .filter(|c| !matches!(*c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
            .filter(|c| !c.is_control() || c.is_whitespace())
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect();
        let mut words = Vec::new();
        let mut hide_next = false;
        for word in cleaned_line.split_whitespace() {
            let folded = word.to_ascii_lowercase();
            if folded.contains("-----begin") {
                words.push("[REDACTED]");
                truncated_on_pem = true;
                break;
            }
            if hide_next {
                hide_next = false;
                continue;
            }
            if SECRET_MARKERS
                .split_ascii_whitespace()
                .chain(["password=", "token="])
                .any(|marker| folded.contains(marker))
            {
                words.push("[REDACTED]");
                let tail = folded.trim_end_matches(['\'', '"', ':', '=']);
                hide_next = ["bearer", "api-key", "password", "token"]
                    .iter()
                    .any(|marker| tail.ends_with(marker));
            } else {
                words.push(word);
            }
        }
        out.push(words.join(" "));
    }
    let joined = if preserve_newlines {
        out.join("\n")
    } else {
        out.join(" ")
    };
    joined.chars().take(limit).collect()
}

fn clean_text(value: &str, limit: usize) -> String {
    scrub_words(value, false, limit)
}

fn clean_multiline(value: &str, limit: usize) -> Option<String> {
    let cleaned = scrub_words(value, true, limit);
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn clean_optional(value: Option<String>, limit: usize) -> Option<String> {
    value
        .map(|text| clean_text(&text, limit))
        .filter(|text| !text.is_empty())
}

#[derive(Debug, Serialize)]
pub struct WorkerActivityEvent {
    pub timestamp: Option<String>,
    pub kind: &'static str,
    pub label: String,
    pub preview: String,
}

#[derive(Debug, Serialize)]
pub struct WorkerActivity {
    #[serde(default)]
    pub lifecycle: LifecycleState,
    pub host: String,
    pub pid: u32,
    pub harness: String,
    pub state: String,
    pub current_action: Option<String>,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub events: Vec<WorkerActivityEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    pub source: &'static str,
}

#[derive(Deserialize)]
struct ActivitySample {
    lifecycle: Option<String>,
    probe_complete: Option<bool>,
    pid: u32,
    harness: Harness,
    state: String,
    current_action: Option<String>,
    worktree: Option<String>,
    branch: Option<String>,
    events: Vec<EventSample>,
    #[serde(default)]
    diff: Option<String>,
    source: String,
}

#[derive(Deserialize)]
struct EventSample {
    timestamp: Option<String>,
    kind: String,
    label: String,
    preview: String,
}

/// Decode untrusted probe output without filesystem or network access.
pub fn parse_worker_activity(host_id: &str, pid: u32, raw_json: &str) -> Result<WorkerActivity> {
    ensure!(
        raw_json.len() <= MAX_ACTIVITY_BYTES,
        "activity probe output is oversized"
    );
    let sample: ActivitySample = serde_json::from_str(raw_json)?;
    ensure!(pid > 0 && sample.pid == pid, "activity PID mismatch");
    ensure!(
        matches!(sample.state.as_str(), "working" | "idle"),
        "invalid activity state"
    );
    let source = match sample.source.as_str() {
        "transcript" => "transcript",
        "process" => "process",
        _ => anyhow::bail!("invalid activity source"),
    };
    let skip = sample.events.len().saturating_sub(40);
    let mut events = Vec::new();
    for event in sample.events.into_iter().skip(skip) {
        let kind = match event.kind.as_str() {
            "user" => "user",
            "tool" => "tool",
            "thought" => "thought",
            "output" => "output",
            "error" => "error",
            "status" => "status",
            _ => anyhow::bail!("invalid activity event kind"),
        };
        let max_len = match kind {
            "user" | "output" => 600,
            "thought" => 400,
            _ => 220,
        };
        events.push(WorkerActivityEvent {
            timestamp: clean_optional(event.timestamp, 48),
            kind,
            label: clean_text(&event.label, 48),
            preview: clean_text(&event.preview, max_len),
        });
    }
    let harness = match sample.harness {
        Harness::Codex => "codex",
        Harness::Claude => "claude",
        Harness::Antigravity => "antigravity",
        Harness::Kiro => "kiro",
        Harness::KeelLoop => "keel-loop",
        Harness::Other => "other",
    };
    let diff = sample
        .diff
        .as_deref()
        .and_then(|raw| clean_multiline(raw, 8192));
    Ok(WorkerActivity {
        lifecycle: if sample.probe_complete == Some(false) {
            LifecycleState::Unknown
        } else {
            LifecycleState::parse_fail_closed(sample.lifecycle.as_deref())
        },
        host: host_id.to_owned(),
        pid,
        harness: harness.to_owned(),
        state: sample.state,
        current_action: clean_optional(sample.current_action, 120),
        worktree: sample.worktree.filter(|value| label(value, false)),
        branch: sample.branch.filter(|value| label(value, true)),
        events,
        diff,
        source,
    })
}

/// A read-only, uncached four-second probe; request threads do not hold UI locks.
pub fn activity(fleet: Option<&Fleet>, host_id: &str, pid: u32) -> Result<WorkerActivity> {
    ensure!(pid > 0, "invalid worker PID");
    let local = Connection::Local {};
    let connection = match fleet {
        Some(fleet) => {
            &fleet
                .hosts
                .get(host_id)
                .ok_or_else(|| anyhow::anyhow!("unknown worker host"))?
                .connection
        }
        None => {
            ensure!(host_id == "local", "unknown worker host");
            &local
        }
    };
    let output = probe_activity(connection, pid)?;
    parse_worker_activity(host_id, pid, std::str::from_utf8(&output)?)
}

// process::Target is binary-private and has a fixed 4 MiB cap. This library
// boundary needs a 48 KiB cap. Consolidate with Target when its configurable
// runner moves into the library; process.rs is outside this change's ownership.
fn probe_activity(connection: &Connection, pid: u32) -> Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let pid_arg = pid.to_string();
    let argv = [
        "python3",
        "-IBS",
        "-c",
        PROBE_SCRIPT,
        SECRET_MARKERS,
        &pid_arg,
    ];
    let mut command = match connection {
        Connection::Local {} => {
            let mut command = Command::new(argv[0]);
            command.args(&argv[1..]);
            command
        }
        Connection::Ssh { identity } => {
            let remote = argv
                .iter()
                .map(|arg| format!("'{}'", arg.replace('\'', "'\"'\"'")))
                .collect::<Vec<_>>()
                .join(" ");
            crate::ssh::ssh_command(identity, 3, &format!("LC_ALL=C {remote}"))?
        }
    };
    let deadline = Instant::now() + Duration::from_secs(PROBE_SECONDS);
    let mut child = command
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let pgid = child.id();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing probe stdout"))?;
    let (output_tx, output_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(MAX_ACTIVITY_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = output_tx.send(result);
    });
    let (exit_tx, exit_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = exit_tx.send(child.wait());
    });
    let result = (|| -> Result<Vec<u8>> {
        let output =
            output_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        ensure!(
            output.len() <= MAX_ACTIVITY_BYTES,
            "activity probe output is oversized"
        );
        let status = exit_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        ensure!(status.success(), "activity probe failed");
        Ok(output)
    })();
    if result.is_err() {
        let _ = crate::job_wait::signal_group(pgid, "-KILL");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_failures_require_specific_evidence() {
        let reason = |result| json!(probe_sample("local", result).err());
        assert_eq!(reason(Ok(b"bad json".to_vec())), "decode_error");
        assert_eq!(
            reason(Ok(b"keel:missing_python3\n".to_vec())),
            "missing_python3"
        );
        assert_eq!(reason(Err(anyhow::anyhow!("exit 127"))), "unreachable");
        assert_eq!(
            reason(Err(
                std::io::Error::from(std::io::ErrorKind::TimedOut).into()
            )),
            "timeout"
        );
    }

    #[test]
    fn pre_epoch_observation_uses_zero() {
        let before = std::time::UNIX_EPOCH - std::time::Duration::from_secs(1);
        assert_eq!(observation_seconds(before), 0);
    }

    #[test]
    fn failed_refresh_preserves_the_last_observation_until_recovery() -> Result<()> {
        let previous =
            json!({"workers":[{"pid":42}], "as_of":12,"last_seen":{"local":11},"working":1});
        let failed = collect(None, None, |_| anyhow::bail!("offline"))?;
        assert_eq!(
            studio_roster(collect(None, None, |_| anyhow::bail!("offline")), None)["stale"],
            false
        );
        let error = studio_roster(Err(anyhow::anyhow!("failed")), Some(&previous));
        assert_eq!(error["stale"], true);
        assert_eq!(error["partial"], true);
        assert_eq!(error["workers"], previous["workers"]);
        let stale = studio_roster(Ok(failed), Some(&previous));
        assert_eq!(stale["partial"], true);
        assert_eq!(stale["stale"], true);
        assert_eq!(stale["as_of"], 12);
        assert_eq!(stale["last_seen"]["local"], 11);
        assert_eq!(stale["workers"], previous["workers"]);
        assert_eq!(stale["working"], 1);
        assert_eq!(stale["host_failures"]["local"], "unreachable");
        let recovered = collect(None, None, |_| Ok(b"[]".to_vec()))?;
        let fresh = studio_roster(Ok(recovered), Some(&stale));
        assert_eq!(fresh["stale"], false);
        assert_eq!(fresh["workers"], json!([]));
        Ok(())
    }

    #[test]
    fn transcript_probe_uses_bounded_correlated_files() -> Result<()> {
        let fixture = r#"
import tempfile
with tempfile.TemporaryDirectory() as directory:
    home = Path(directory).resolve()
    os.environ['HOME'] = str(home)
    cwd = home / 'project'
    cwd.mkdir()
    DEADLINE = time.monotonic() + 30
    codex = home / '.codex/sessions/2026/01/01'
    codex.mkdir(parents=True)
    def write_session(path, project, name):
        rows = [dict(type='turn_context', payload=dict(cwd=str(project)))]
        rows.extend(dict(type='response_item', timestamp=str(i), payload=dict(type='function_call', name=name,
                    arguments=json.dumps(dict(command='cargo check sk-fixture')))) for i in range(45))
        path.write_text('\n'.join(json.dumps(row) for row in rows))
    write_session(codex / 'match.jsonl', cwd, 'shell_command')
    write_session(codex / 'wrong.jsonl', home / 'other', 'wrong_tool')
    budget = [8]
    events = find_activity('codex', cwd, 16384, budget)
    assert len(events) == 40 and events[0]['timestamp'] == '5', events
    assert all(row['label'] == 'shell_command' for row in events)
    assert all('sk-fixture' not in row['preview'] for row in events)
    assert current_activity(events)[0].startswith('Running cargo check'), events
    default = home / '.keel'
    for env, expected in [
        ({}, [default]),
        ({'KEEL_HOME': '/srv/home'}, [Path('/srv/home'), default]),
        ({'KEEL_STATE_DIR': '/srv/state', 'KEEL_HOME': '/srv/home'}, [Path('/srv/state'), default]),
        ({'KEEL_STATE_DIR': 'relative'}, [default]),
    ]:
        for name in ('KEEL_STATE_DIR', 'KEEL_HOME'):
            os.environ.pop(name, None)
        os.environ.update(env)
        assert keel_state_dirs(home) == expected, env
    for name in ('KEEL_STATE_DIR', 'KEEL_HOME'):
        os.environ.pop(name, None)
    assert not find_activity('codex', home / 'missing', 16384, [8])
    assert not find_activity('codex', cwd, 16384, [0])
    encoded = str(cwd).replace(os.sep, '-')
    claude = home / '.claude-alternate/projects' / encoded
    claude.mkdir(parents=True)
    (claude / 'session.jsonl').write_text('\n'.join([
        json.dumps(dict(message=dict(role='user', content=[dict(type='text', text='Fix the login bug')]))),
        json.dumps(dict(message=dict(role='assistant', content=[
            dict(type='thinking', thinking='private reasoning'),
            dict(type='tool_use', name='Edit', input=dict(file_path='src/module.rs')),
            dict(type='text', text='Bearer fixture')]))),
    ]))
    events = find_activity('claude', cwd, 16384, [8])
    assert [e['kind'] for e in events] == ['user', 'thought', 'tool', 'output'], events
    assert events[0]['preview'] == 'Fix the login bug', events
    assert events[1]['preview'] == 'private reasoning' and events[-1]['preview'] == '[REDACTED]', events
    agy = home / '.gemini/antigravity-cli/brain/session/.system_generated/logs'
    agy.mkdir(parents=True)
    write_session(agy / 'transcript.jsonl', cwd, 'run_command')
    assert find_activity('antigravity', cwd, 16384, [8])[-1]['label'] == 'run_command'
    jobs = cwd / '.keel/jobs'
    jobs.mkdir(parents=True)
    (jobs / 'job.log').write_text('building\n-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----\ndone\n')
    events = find_activity('keel-loop', cwd, 16384, [8])
    assert 'secret' not in json.dumps(events) and events[-1]['preview'] == 'done', events
    (jobs / 'link.log').symlink_to(jobs / 'job.log')
    assert all(p.name != 'link.log' for p in transcript_candidates('keel-loop', cwd))
    big = jobs / 'big.log'
    big.write_text('x' * 70000 + '\nlast line\n')
    assert transcript_tail(big, 16384) == 'last line\n'
    for i in range(12):
        write_session(codex / (str(i) + '.jsonl'), cwd, 'Bash')
    assert len(transcript_candidates('codex', cwd)) == 8
    pat_token = 'ghp' + '_fixture'
    for secret in ['sk-fixture', pat_token, 'Bearer fixture', 'tskey-fixture', 'token=fixture', 'sk\u200b-fixture']:
        assert 'fixture' not in scrub(secret, 220), secret
    assert len(scrub('a' * 500, 220)) == 220
    assert event_rows(json.dumps(dict(role='assistant', content='Completed work')))[0]['preview'] == 'Completed work'
    assert event_rows(json.dumps(dict(speaker='assistant', message='Completed work')))[0]['preview'] == 'Completed work'
    assert event_rows('{broken\n' + json.dumps(dict(type='error', text='failed')))[0]['kind'] == 'error'
"#;
        let output = std::process::Command::new("python3")
            .args(["-IBS", "-c", "import sys; scope = {'__name__': 'fixture'}; exec(sys.argv[2], scope); exec(sys.argv[3], scope)", SECRET_MARKERS, PROBE_SCRIPT, fixture])
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    #[test]
    fn activity_limits_and_unknown_hosts_fail_closed() -> Result<()> {
        let events: Vec<_> = (0..45).map(|i| serde_json::json!({"kind":"output", "timestamp":i.to_string(), "label":"Assistant", "preview":"x".repeat(700)})).collect();
        let mut raw = serde_json::json!({"pid":1,"harness":"codex","state":"idle","source":"process","events":events,"diff":"diff --git a/a b/a\n+Bearer secret\n+ok line"});
        let parsed = parse_worker_activity("local", 1, &raw.to_string())?;
        assert_eq!(parsed.events.len(), 40);
        assert_eq!(parsed.events[0].timestamp.as_deref(), Some("5"));
        assert!(parsed.events.iter().all(|event| event.preview.len() == 600));
        let diff_text = parsed.diff.as_deref().unwrap_or_default();
        assert!(diff_text.contains("[REDACTED]"));
        assert!(diff_text.contains("+ok line"));
        assert!(!diff_text.contains("secret"));
        raw["events"][44]["kind"] = serde_json::json!("unknown");
        assert!(parse_worker_activity("local", 1, &raw.to_string()).is_err());
        assert!(parse_worker_activity("local", 1, &"x".repeat(MAX_ACTIVITY_BYTES + 1)).is_err());
        assert!(activity(None, "unknown", 1).is_err());
        assert!(activity(None, "local", 0).is_err());
        assert_eq!(clean_text("sk\u{200b}-fixture", 120), "[REDACTED]");
        assert_eq!(clean_text("'Bearer fixture'", 120), "[REDACTED]");
        assert_eq!(clean_text("sk-\0fixture", 120), "[REDACTED]");
        Ok(())
    }

    #[test]
    fn current_activity_is_bounded_and_redacted() {
        let raw = serde_json::json!([{"pid":42,"harness":"codex","elapsed":"00:02",
            "cpu_percent":1,"rss_mb":10,"current_action":format!("Running sk-secret\n{}", "x".repeat(200)),
            "last_tool":format!("Bash{}", "x".repeat(70))}]);
        let workers = parse_host_workers("local", &raw.to_string());
        assert_eq!(workers.len(), 1);
        let action = workers[0].current_action.as_deref().unwrap_or_default();
        assert!(action.contains("[REDACTED]"));
        assert!(!action.contains("sk-secret"));
        assert!(!action.contains('\n'));
        assert_eq!(action.chars().count(), 120);
        assert_eq!(
            workers[0]
                .last_tool
                .as_deref()
                .unwrap_or_default()
                .chars()
                .count(),
            48
        );
    }

    #[test]
    fn activity_decodes_only_supported_events_and_scrubs_all_text() -> Result<()> {
        let raw = serde_json::json!({"pid":42,"harness":"claude","state":"working",
        "current_action":"Bearer secret", "worktree":"project", "branch":"main", "source":"transcript",
        "events":[
            {"kind":"user","label":"User","preview":"sk-secret"},
            {"kind":"tool","label":"Bash","preview":"sk-secret"},
            {"kind":"thought","label":"Thinking","preview": concat!("ghp", "_secret")},
            {"kind":"output","label":"Assistant","preview":"Bearer secret"},
            {"kind":"error","label":"Error","preview":"tskey-secret"},
            {"kind":"status","label":"Status","preview":"-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----"}
        ]});
        let activity = parse_worker_activity("local", 42, &raw.to_string())?;
        assert_eq!(activity.events.len(), 6);
        for event in activity.events {
            assert_eq!(event.preview, "[REDACTED]");
        }
        assert!(parse_worker_activity("local", 43, &raw.to_string()).is_err());
        Ok(())
    }
}
