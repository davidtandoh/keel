//! Project bounded local receipts into skill counters and review flags.
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Skill;
use crate::managed_fs::{absolute, bounded_entries, directory, open_regular, regular_file};
use crate::schema::{AgentHarness, Connection, Fleet};
use crate::utc::{DAY_SECONDS, format_timestamp, timestamp};

const TAIL_BYTES: usize = 2 * 1024 * 1024;
const TRACE_FILES: usize = 16;
const EVENT_BYTES: usize = 64 * 1024;
const SESSION_FILES: usize = 100;
pub(crate) const ANTIGRAVITY_SESSIONS: usize = 64;
const MAX_ALT_PROFILES: usize = 16;
const SSH_TELEMETRY_TIMEOUT_SECS: u64 = 4;
const MAX_REMOTE_TELEMETRY_HOSTS: usize = 9;
const LEGACY_TRANSCRIPT: &str = ".system_generated/logs/transcript.jsonl";
const SESSION_BYTES: usize = 512 * 1024;
const SESSION_HEAD_BYTES: usize = 256 * 1024;
const SESSION_ENTRIES: usize = 2048;
const SKILLS_PER_EVENT: usize = 8;

type EventTime = (i64, u32);

#[derive(Clone, Debug, Default, Serialize)]
pub struct TelemetryCoverage {
    pub hosts_sampled: usize,
    pub hosts_total: usize,
    pub hosts_missing: Vec<String>,
    pub stale_hosts: Vec<String>,
    pub incomplete_hosts: Vec<String>,
    pub window_days: u32,
    pub sessions_scanned: usize,
    pub antigravity_limit: usize,
    pub is_partial: bool,
    pub summary: String,
}

#[expect(
    clippy::too_many_arguments,
    reason = "pure coverage summary formatter keeps every dimension explicit without a one-off struct"
)]
pub(crate) fn format_coverage_summary(
    hosts_sampled: usize,
    hosts_total: usize,
    hosts_missing: &[String],
    stale_hosts: &[String],
    incomplete_hosts: &[String],
    sessions_scanned: usize,
    is_partial: bool,
    no_sources: bool,
) -> String {
    if !is_partial {
        return format!(
            "{hosts_sampled}/{hosts_total} hosts sampled; {sessions_scanned} sessions scanned (complete)"
        );
    }
    let mut reasons = Vec::new();
    if !hosts_missing.is_empty() {
        reasons.push(format!("missing: {}", hosts_missing.join(", ")));
    }
    if !stale_hosts.is_empty() {
        reasons.push(format!("stale: {}", stale_hosts.join(", ")));
    }
    if !incomplete_hosts.is_empty() {
        reasons.push(format!("incomplete: {}", incomplete_hosts.join(", ")));
    }
    if !reasons.is_empty() {
        format!(
            "{hosts_sampled}/{hosts_total} hosts sampled ({}); {sessions_scanned} sessions scanned (partial)",
            reasons.join("; ")
        )
    } else if no_sources {
        format!(
            "{hosts_sampled}/{hosts_total} hosts sampled; 0 sessions scanned (no telemetry sources)"
        )
    } else {
        format!(
            "{hosts_sampled}/{hosts_total} hosts sampled; {sessions_scanned} sessions scanned (capped sample, agy limit {ANTIGRAVITY_SESSIONS})"
        )
    }
}

pub(super) struct LocalCollectReport {
    pub sources: BTreeSet<&'static str>,
    pub sessions_scanned: usize,
    pub hit_cap: bool,
}

pub(super) struct RemoteCollection {
    pub snapshots: Vec<HostTelemetry>,
    pub hosts_total: usize,
    pub hosts_sampled: usize,
    pub hosts_missing: Vec<String>,
    pub any_truncated: bool,
}

#[derive(Serialize)]
pub(super) struct Metrics {
    pub(super) invocations_7d: u64,
    pub(super) invocations_30d: u64,
    pub(super) invocations_total: u64,
    last_invoked_utc: Option<String>,
    harnesses: BTreeSet<&'static str>,
    pub(super) friction_count: u64,
    pub(super) review_flags: BTreeSet<&'static str>,
    pub(super) health_status: &'static str,
    pub(super) coverage_status: &'static str,
    #[serde(skip)]
    latest: Option<(i64, u32)>,
    #[serde(skip)]
    events: Vec<TelemetryEvent>,
    pub(super) capture: bool,
    #[serde(skip)]
    pub(super) window_days: u32,
    #[serde(skip)]
    count_window: u64,
    truncated: bool,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            invocations_7d: 0,
            invocations_30d: 0,
            invocations_total: 0,
            last_invoked_utc: None,
            harnesses: BTreeSet::new(),
            friction_count: 0,
            review_flags: BTreeSet::new(),
            health_status: "unobserved",
            coverage_status: "not_seen_in_sample",
            latest: None,
            events: Vec::new(),
            capture: false,
            window_days: 0,
            count_window: 0,
            truncated: false,
        }
    }
}

impl Metrics {
    fn record(
        &mut self,
        time: (i64, u32),
        now: i64,
        harness: Option<&'static str>,
        friction: u64,
        session: &str,
    ) {
        if time.0 > now && !self.capture {
            return;
        }
        let age = now.saturating_sub(time.0.min(now));
        let observed_time = if time.0 > now { (now, 0) } else { time };
        if self.capture {
            self.count_window += u64::from(age <= i64::from(self.window_days) * DAY_SECONDS);
            let event = TelemetryEvent {
                session_id: session.to_owned(),
                skill: String::new(),
                timestamp_bucket: time.0,
                harness: harness.unwrap_or("unknown").into(),
                friction,
                review_needed: false,
            };
            if self.events.len() < 128 {
                self.events.push(event);
            } else {
                self.truncated = true;
                if let Some((index, oldest)) = self
                    .events
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, e)| e.timestamp_bucket)
                    && event.timestamp_bucket > oldest.timestamp_bucket
                {
                    self.events[index] = event;
                }
            }
        }
        self.invocations_total += 1;
        self.invocations_7d += u64::from(age <= 7 * DAY_SECONDS);
        self.invocations_30d += u64::from(age <= 30 * DAY_SECONDS);
        self.latest = self.latest.max(Some(observed_time));
        self.harnesses.extend(harness);
        self.friction_count = self.friction_count.saturating_add(friction);
    }

    fn finish(&mut self, observed: bool) {
        self.last_invoked_utc = self.latest.and_then(format_timestamp);
        self.health_status = if self.friction_count > 0 || !self.review_flags.is_empty() {
            "review_needed"
        } else if self.invocations_30d > 0 {
            "active"
        } else if observed {
            "dormant"
        } else {
            "unobserved"
        };
    }

    pub(super) fn update_coverage_status(&mut self, is_partial: bool) {
        self.coverage_status = skill_health_with_coverage(
            self.invocations_total,
            self.invocations_30d,
            self.friction_count,
            !self.review_flags.is_empty(),
            is_partial,
        );
    }

    pub(super) fn apply_merged(&mut self, usage: &SkillUsage, observed: bool) {
        self.invocations_7d = self.invocations_7d.max(usage.invocations_7d);
        self.invocations_30d = self.invocations_30d.max(usage.invocations_window);
        self.invocations_total = self.invocations_total.max(usage.invocations_total);
        if let Some(last) = &usage.last_utc {
            match &self.last_invoked_utc {
                Some(existing) if existing.as_str() >= last.as_str() => {}
                _ => self.last_invoked_utc = Some(last.clone()),
            }
        }
        self.friction_count = self.friction_count.max(usage.friction_count);
        for item in &usage.harnesses {
            if let Some(known) = harness(item) {
                self.harnesses.insert(known);
            }
        }
        if usage.review_needed {
            self.review_flags.insert("backpass_review");
        }
        self.finish(observed);
    }
}

#[derive(Deserialize)]
struct History<'a> {
    #[serde(alias = "ts")]
    timestamp: u64,
    #[serde(borrow, alias = "text")]
    display: Cow<'a, str>,
    #[serde(default, borrow, alias = "sessionId")]
    session_id: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct Receipt<'a> {
    #[serde(borrow)]
    timestamp: Cow<'a, str>,
    #[serde(default, borrow, alias = "sessionId")]
    session_id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    skills_loaded: Vec<Cow<'a, str>>,
    #[serde(default, borrow)]
    skill: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    harness: Option<Cow<'a, str>>,
    #[serde(default)]
    tool_retries: u32,
    #[serde(default)]
    hook_blocks: u32,
    #[serde(default)]
    friction_count: u32,
    #[serde(default)]
    review_needed: bool,
}

#[derive(Deserialize)]
struct BackpassReport<'a> {
    #[serde(borrow)]
    skill_proposals: Vec<ReviewFlag<'a>>,
}

#[derive(Deserialize)]
struct ReviewFlag<'a> {
    #[serde(borrow)]
    skill: Option<Cow<'a, str>>,
    #[serde(borrow)]
    kind: Cow<'a, str>,
}

fn harness(value: &str) -> Option<&'static str> {
    match value {
        "claude" => Some("claude"),
        "codex" => Some("codex"),
        "gemini" => Some("gemini"),
        "kiro" => Some("kiro"),
        "cursor" => Some("cursor"),
        "antigravity" => Some("antigravity"),
        _ => None,
    }
}

fn tail(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let path = absolute(path).ok()?;
    regular_file(&path).ok()??;
    let mut file = open_regular(&path).ok()?;
    let offset = file.metadata().ok()?.len().saturating_sub(limit as u64);
    file.seek(SeekFrom::Start(offset.saturating_sub(1))).ok()?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + u64::from(offset != 0))
        .read_to_end(&mut bytes)
        .ok()?;
    if offset != 0 {
        // Begin after a complete line delimiter. The extra byte preserves a
        // record that begins exactly at the tail boundary.
        let first = bytes.as_slice().skip_until(b'\n').ok()?;
        bytes.drain(..first);
    }
    Some(bytes)
}

fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty() && line.len() <= EVENT_BYTES)
}

fn read_history(
    path: &Path,
    harness: &'static str,
    skills: &mut BTreeMap<String, Skill>,
    now: i64,
) -> bool {
    let Some(bytes) = tail(path, TAIL_BYTES) else {
        return false;
    };
    for event in lines(&bytes).filter_map(|line| serde_json::from_slice::<History<'_>>(line).ok()) {
        let Some(command) = event
            .display
            .split_whitespace()
            .next()
            .and_then(|word| word.strip_prefix('/'))
        else {
            continue;
        };
        if let Some(skill) = skills.get_mut(command) {
            // Claude stores milliseconds. Codex history uses epoch seconds.
            let (seconds, nanos) = if harness == "codex" && event.timestamp < 10_000_000_000 {
                (event.timestamp as i64, 0)
            } else {
                (
                    (event.timestamp / 1000) as i64,
                    (event.timestamp % 1000) as u32 * 1_000_000,
                )
            };
            skill.metrics.record(
                (seconds, nanos),
                now,
                Some(harness),
                0,
                event.session_id.as_deref().unwrap_or(harness),
            );
        }
    }
    true
}

fn session_candidates(
    directory: &Path,
    depth: usize,
    transcripts: bool,
    entries_left: &mut usize,
    candidates: &mut Vec<(Reverse<SystemTime>, PathBuf)>,
) {
    if *entries_left == 0 {
        return;
    }
    let Ok(entries) = bounded_entries(directory, *entries_left) else {
        return;
    };
    *entries_left -= entries.len();
    for entry in entries {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if depth > 0 && kind.is_dir() {
            if transcripts {
                if let Some(candidate) = ["transcript.jsonl", LEGACY_TRANSCRIPT]
                    .into_iter()
                    .find_map(|transcript| {
                        let path = path.join(transcript);
                        let modified = regular_file(&path).ok()??.modified().ok()?;
                        Some((Reverse(modified), path))
                    })
                {
                    candidates.push(candidate);
                }
            } else {
                session_candidates(&path, depth - 1, false, entries_left, candidates);
            }
        } else if !transcripts
            && kind.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            && let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified())
        {
            candidates.push((Reverse(modified), path));
        }
    }
}

fn skill_path(path: &str) -> Option<&str> {
    let (directory, name) = path.strip_suffix("/SKILL.md")?.rsplit_once('/')?;
    (directory.rsplit('/').next() == Some("skills")).then_some(name)
}

fn display_argument(value: &str) -> Cow<'_, str> {
    // Antigravity serializes some transcript arguments as JSON string literals.
    if value.starts_with('"')
        && let Ok(decoded) = serde_json::from_str(value)
    {
        return Cow::Owned(decoded);
    }
    Cow::Borrowed(value)
}

fn shell_words(mut command: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        command = command.trim_start_matches([' ', '\t']);
        let mut quote = None;
        for (index, ch) in command.char_indices() {
            match quote {
                Some(mark) if ch == mark => quote = None,
                Some(_) => {}
                None if matches!(ch, '\'' | '"') => quote = Some(ch),
                None if matches!(ch, '\n' | '|' | '&' | ';' | '<' | '>' | '#') => {
                    let (word, _) = command.split_at(index);
                    command = "";
                    return (!word.is_empty()).then_some(word);
                }
                None if matches!(ch, ' ' | '\t') => {
                    let (word, rest) = command.split_at(index);
                    command = rest;
                    return Some(word);
                }
                None => {}
            }
        }
        let word = std::mem::take(&mut command);
        (quote.is_none() && !word.is_empty()).then_some(word)
    })
}

fn command_skill_paths(command: &str) -> impl Iterator<Item = &str> {
    let mut words = shell_words(command);
    let executable = words.next();
    let read = matches!(executable, Some("cat" | "head" | "tail" | "sed"));
    let mut sed_script = executable == Some("sed");
    words
        .take_while(move |word| read && !word.contains(['\\', '`']) && !word.contains("$("))
        .filter_map(move |word| {
            if word.starts_with('-') {
                return None;
            }
            if sed_script {
                sed_script = false;
                return None;
            }
            let path = ['"', '\'']
                .into_iter()
                .find_map(|mark| word.strip_prefix(mark)?.strip_suffix(mark))
                .map_or(word, |path| path);
            skill_path(path)
        })
}

fn wrapped_skill_paths(command: &str) -> impl Iterator<Item = &str> {
    command
        .match_indices("skills/")
        .filter_map(move |(start, _)| {
            let before = &command[..start];
            let window = &before[before.ceil_char_boundary(before.len().saturating_sub(160))..];
            let operand_context = window.rsplit([';', '\n', '#']).next().unwrap_or("");
            // This path must be an operand of a read inside a structured tool call.
            // A mention in an echo, comment, or user message is not an invocation.
            if ![
                "cat ",
                "sed ",
                "head ",
                "tail ",
                "read_file",
                "read_text",
                "readFile",
                "open(",
                "open_regular",
                "read_prefix",
            ]
            .iter()
            .any(|verb| operand_context.contains(verb))
                || operand_context.contains("printf ")
                || operand_context.contains("echo ")
            {
                return None;
            }
            let suffix = &command[start..];
            let end = suffix.find("/SKILL.md")? + "/SKILL.md".len();
            if !suffix[end..]
                .starts_with(|ch: char| !ch.is_ascii_alphanumeric() && ch != '.' && ch != '/')
            {
                return None;
            }
            let path = &suffix[..end];
            skill_path(path)
        })
}

fn tool_skills<'a>(
    call: &Value,
    skills: &'a BTreeMap<String, Skill>,
    names: &mut BTreeSet<&'a str>,
) {
    let arguments = ["input", "arguments", "args"]
        .into_iter()
        .find_map(|key| call.get(key))
        .map_or(call, |arguments| arguments);
    let decoded = arguments
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok());
    let arguments = decoded.as_ref().map_or(arguments, |decoded| decoded);
    let mut add = |name: &str| {
        if let Some((known, _)) = skills.get_key_value(name) {
            names.insert(known.as_str());
        }
    };
    match call["name"].as_str() {
        Some("Skill") => arguments["skill"].as_str().into_iter().for_each(add),
        Some("Read" | "read_file" | "view_file" | "readFile" | "fs_read") => {
            for field in ["file_path", "path", "Path", "AbsolutePath"] {
                if let Some(path) = arguments[field].as_str() {
                    let path = display_argument(path);
                    if let Some(name) = skill_path(&path) {
                        add(name);
                    }
                }
            }
        }
        Some("Bash" | "exec_command" | "shell_command" | "run_command" | "functions.exec") => {
            for field in ["command", "cmd", "CommandLine", "input"] {
                if let Some(command) = arguments[field].as_str() {
                    command_skill_paths(&display_argument(command)).for_each(&mut add);
                    wrapped_skill_paths(&display_argument(command)).for_each(&mut add);
                }
            }
        }
        _ => {}
    }
}

fn skill_references(line: &str) -> impl Iterator<Item = &str> {
    line.match_indices("skills/")
        .filter_map(move |(start, prefix)| {
            if line[..start].ends_with(|ch: char| ch.is_ascii_alphanumeric() || "_-.".contains(ch))
            {
                return None;
            }
            let (name, rest) = line[start + prefix.len()..].split_once('/')?;
            let rest = rest.strip_prefix("SKILL.md")?;
            (rest.is_empty()
                || rest
                    .starts_with(|ch: char| ch.is_whitespace() || r#"'"`\),;]}<>&|"#.contains(ch)))
            .then_some(name)
        })
}

fn referenced_skills<'a>(line: &str, skills: &'a BTreeMap<String, Skill>) -> BTreeSet<&'a str> {
    let mut names = BTreeSet::new();
    for name in skill_references(line) {
        if let Some((known, _)) = skills.get_key_value(name) {
            names.insert(known.as_str());
            if names.len() > SKILLS_PER_EVENT {
                break;
            }
        }
    }
    names
}

fn antigravity_event<'a>(
    line: &str,
    skills: &'a BTreeMap<String, Skill>,
) -> Option<(BTreeSet<&'a str>, Option<EventTime>)> {
    let names = referenced_skills(line, skills);
    if names.is_empty() || names.len() > SKILLS_PER_EVENT {
        return None;
    }
    let event: Value = serde_json::from_str(line).ok()?;
    Some((names, event_timestamp(&event)))
}

fn event_timestamp(event: &Value) -> Option<EventTime> {
    event["timestamp"]
        .as_str()
        .or_else(|| event["created_at"].as_str())
        .and_then(timestamp)
}

fn session_event<'a>(
    line: &str,
    skills: &'a BTreeMap<String, Skill>,
) -> Option<(BTreeSet<&'a str>, Option<EventTime>)> {
    if !line.match_indices('S').any(|(start, _)| {
        line[start..].starts_with("SKILL.md") || line[start..].starts_with(r#"Skill""#)
    }) || ![r#""tool_use""#, r#""function_call""#, r#""tool_calls""#]
        .iter()
        .any(|signal| line.contains(signal))
    {
        return None;
    }
    let event: Value = serde_json::from_str(line).ok()?;
    let mut names = BTreeSet::new();
    match event["type"].as_str() {
        Some("assistant") => {
            if let Some(blocks) = event["message"]["content"].as_array() {
                for block in blocks {
                    if block["type"] == "tool_use" {
                        tool_skills(block, skills, &mut names);
                    }
                }
            }
        }
        Some("response_item") if event["payload"]["type"] == "function_call" => {
            tool_skills(&event["payload"], skills, &mut names);
        }
        Some("tool_use" | "function_call") => tool_skills(&event, skills, &mut names),
        _ => {}
    }
    if matches!(
        event["type"].as_str(),
        None | Some("PLANNER_RESPONSE" | "assistant" | "model" | "tool_call")
    ) && matches!(event["role"].as_str(), None | Some("assistant" | "model"))
        && let Some(calls) = event["tool_calls"].as_array()
    {
        for call in calls {
            tool_skills(call, skills, &mut names);
        }
    }
    if names.is_empty()
        || names.len() > SKILLS_PER_EVENT
        || referenced_skills(line, skills).len() > SKILLS_PER_EVENT
    {
        return None;
    }
    Some((names, event_timestamp(&event)))
}

fn read_session(
    path: &Path,
    modified: SystemTime,
    harness: &'static str,
    skills: &mut BTreeMap<String, Skill>,
    now: i64,
) -> bool {
    // Reserve one byte for the delimiter check in a truncated tail.
    let Some(bytes) = tail(path, SESSION_BYTES - 1) else {
        return false;
    };
    let direct_transcript = harness == "antigravity" && !path.ends_with(LEGACY_TRANSCRIPT);
    let head = (!direct_transcript)
        .then(|| regular_file(path).ok().flatten())
        .flatten()
        .filter(|metadata| metadata.len() > SESSION_BYTES as u64)
        .and_then(|_| crate::managed_fs::read_prefix(path, SESSION_HEAD_BYTES).ok());
    let fallback = modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| Some((i64::try_from(time.as_secs()).ok()?, time.subsec_nanos())))
        .filter(|time| now - time.0 <= 30 * DAY_SECONDS);
    let capture = skills.values().any(|skill| skill.metrics.capture);
    let session_id = head
        .as_deref()
        .into_iter()
        .chain(std::iter::once(bytes.as_slice()))
        .flat_map(lines)
        .take(32)
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find_map(|event| {
            event["session_id"]
                .as_str()
                .or_else(|| event["sessionId"].as_str())
                .or_else(|| {
                    (event["type"] == "session_meta")
                        .then(|| event["payload"]["id"].as_str())
                        .flatten()
                })
                .filter(|id| valid_label(id))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(harness)
                .to_owned()
        });
    let mut observations = BTreeMap::new();
    let mut latest = BTreeMap::new();
    let mut truncated = false;
    // String splitting searches for the delimiter in bulk. Keep valid JSONL
    // records from a tail with invalid UTF-8 by falling back to byte splitting.
    let mut record = |line: &str| {
        let event = if direct_transcript {
            antigravity_event(line, skills)
        } else {
            session_event(line, skills)
        };
        let Some((names, time)) = event else {
            return;
        };
        let Some(time) = time.or(fallback).filter(|time| capture || time.0 <= now) else {
            return;
        };
        for name in names {
            if capture {
                let key = (name, time.0);
                if observations.len() < MAX_HOST_EVENTS {
                    observations.insert(key, time);
                } else if !observations.contains_key(&key) {
                    truncated = true;
                }
            }
            latest
                .entry(name)
                .and_modify(|last: &mut EventTime| *last = (*last).max(time))
                .or_insert(time);
        }
    };
    if let Some(head) = head.as_deref() {
        for line in lines(head).filter_map(|line| std::str::from_utf8(line).ok()) {
            if line.contains("\"timestamp\"") || line.contains("\"created_at\"") {
                record(line);
            }
        }
    }
    if let Ok(text) = std::str::from_utf8(&bytes) {
        for line in text
            .split_terminator('\n')
            .filter(|line| line.len() <= EVENT_BYTES)
        {
            record(line);
        }
    } else {
        lines(&bytes)
            .filter_map(|line| std::str::from_utf8(line).ok())
            .for_each(record);
    }
    // Keep evidence of each skill when a single session exceeds its key cap.
    if truncated {
        for (&name, &time) in &latest {
            observations.entry((name, time.0)).or_insert(time);
        }
    }
    // Session keys come from the inventory. Release its borrow before recording.
    let records: Vec<_> = if capture {
        observations
            .into_iter()
            .map(|((name, _), time)| (name.to_owned(), time))
            .collect()
    } else {
        latest
            .into_iter()
            .map(|(name, time)| (name.to_owned(), time))
            .collect()
    };
    for (name, time) in records {
        if let Some(skill) = skills.get_mut(&name) {
            skill.metrics.truncated |= truncated;
            skill
                .metrics
                .record(time, now, Some(harness), 0, &session_id);
        }
    }
    true
}

fn read_receipts(
    bytes: &[u8],
    skills: &mut BTreeMap<String, Skill>,
    now: i64,
    sessions: &mut HashSet<u64>,
) {
    for event in lines(bytes).filter_map(|line| serde_json::from_slice::<Receipt<'_>>(line).ok()) {
        let Some(time) = timestamp(&event.timestamp) else {
            continue;
        };
        let names: BTreeSet<_> = event
            .skills_loaded
            .iter()
            .chain(event.skill.iter())
            .map(Cow::as_ref)
            .filter(|name| skills.contains_key(*name))
            .collect();
        let capture = names.iter().any(|name| skills[*name].metrics.capture);
        if names.is_empty() || (time.0 > now && !capture) {
            continue;
        }
        if let Some(id) = event.session_id.as_deref().filter(|id| !id.is_empty()) {
            let mut fingerprint = DefaultHasher::new();
            id.hash(&mut fingerprint);
            if !sessions.insert(fingerprint.finish()) && !capture {
                continue;
            }
        }
        let harness = event.harness.as_deref().and_then(harness);
        let friction = u64::from(event.tool_retries)
            + u64::from(event.hook_blocks)
            + u64::from(event.friction_count);
        for name in names {
            if let Some(skill) = skills.get_mut(name) {
                skill.metrics.record(
                    time,
                    now,
                    harness,
                    friction,
                    event.session_id.as_deref().unwrap_or("receipt"),
                );
                if event.review_needed {
                    skill.metrics.review_flags.insert("backpass_review");
                }
            }
        }
    }
}

fn read_report(bytes: &[u8], skills: &mut BTreeMap<String, Skill>) {
    let Ok(report) = serde_json::from_slice::<BackpassReport<'_>>(bytes) else {
        return;
    };
    for flag in report.skill_proposals {
        let kind = match flag.kind.as_ref() {
            "behavioral_note" => "behavioral_note",
            "friction_hotspot" => "friction_hotspot",
            "model_shift_drift" => "model_shift_drift",
            "dead_weight" => "dead_weight",
            _ => continue,
        };
        if let Some(skill) = flag.skill.as_deref().and_then(|name| skills.get_mut(name)) {
            skill.metrics.review_flags.insert(kind);
        }
    }
}

fn read_traces(path: &Path, skills: &mut BTreeMap<String, Skill>, now: i64) -> (bool, usize) {
    let paths = if path
        .extension()
        .is_some_and(|extension| extension == "jsonl" || extension == "json")
    {
        vec![path.to_owned()]
    } else {
        bounded_entries(path, super::CATALOG_ENTRIES).map_or_else(
            |_| Vec::new(),
            |entries| {
                entries
                    .into_iter()
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.extension().is_some_and(|extension| {
                            matches!(extension.to_str(), Some("jsonl" | "json"))
                        })
                    })
                    .take(TRACE_FILES)
                    .collect()
            },
        )
    };
    let mut sessions = HashSet::new();
    let mut observed = false;
    let mut files_read = 0usize;
    for path in paths {
        let Some(bytes) = tail(&path, TAIL_BYTES) else {
            continue;
        };
        observed = true;
        files_read += 1;
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            read_report(&bytes, skills);
        } else {
            read_receipts(&bytes, skills, now, &mut sessions);
        }
    }
    (observed, files_read)
}

fn discover_alternate_profiles(home: &Path) -> Vec<(AgentHarness, PathBuf)> {
    let Ok(entries) = bounded_entries(home, 512) else {
        return Vec::new();
    };
    let mut discovered = Vec::new();
    for entry in entries {
        if discovered.len() >= MAX_ALT_PROFILES {
            break;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() || kind.is_symlink() {
            continue;
        }
        let Some(name) = entry.file_name().into_string().ok() else {
            continue;
        };
        let harness = if name.starts_with(".claude-") || name.starts_with(".claude_") {
            Some(AgentHarness::Claude)
        } else if name.starts_with(".codex-") || name.starts_with(".codex_") {
            Some(AgentHarness::Codex)
        } else {
            None
        };
        if let Some(harness) = harness {
            let path = entry.path();
            if directory(&path).ok().flatten().is_some() {
                discovered.push((harness, path));
            }
        }
    }
    discovered
}

fn env_profile_dir(var: &str) -> Option<PathBuf> {
    let raw = std::env::var_os(var).filter(|value| !value.is_empty())?;
    let path = PathBuf::from(raw);
    if !path.is_absolute()
        || path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return None;
    }
    let abs = absolute(&path).ok()?;
    directory(&abs).ok().flatten().map(|_| abs)
}

pub(super) fn collect_with_report(
    home: Option<&Path>,
    profiles: &[(AgentHarness, PathBuf)],
    traces: Option<&Path>,
    skills: &mut BTreeMap<String, Skill>,
) -> LocalCollectReport {
    let mut sources = BTreeSet::new();
    let mut sessions_scanned = 0usize;
    let mut hit_cap = false;
    let alternates = home.map(discover_alternate_profiles).unwrap_or_default();
    let env_claude = env_profile_dir("CLAUDE_CONFIG_DIR");
    let env_codex = env_profile_dir("CODEX_HOME");
    if let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH)
        && let Ok(now) = i64::try_from(now.as_secs())
    {
        for (profile_harness, harness, default, history_source, session_source, directories) in [
            (
                AgentHarness::Claude,
                "claude",
                ".claude",
                "claude_history",
                "claude_sessions",
                &[("projects", 1), ("sessions", 3)][..],
            ),
            (
                AgentHarness::Codex,
                "codex",
                ".codex",
                "codex_history",
                "codex_sessions",
                &[("sessions", 3)][..],
            ),
        ] {
            let env_root = match profile_harness {
                AgentHarness::Claude => env_claude.as_ref(),
                AgentHarness::Codex => env_codex.as_ref(),
            };
            let roots: BTreeSet<_> = home
                .map(|home| home.join(default))
                .into_iter()
                .chain(env_root.cloned())
                .chain(
                    profiles
                        .iter()
                        .chain(alternates.iter())
                        .filter_map(|(kind, path)| {
                            (*kind == profile_harness).then_some(path.clone())
                        }),
                )
                .collect();
            let mut candidates = Vec::new();
            for root in roots {
                if read_history(&root.join("history.jsonl"), harness, skills, now) {
                    sources.insert(history_source);
                    sessions_scanned += 1;
                }
                for &(directory_name, depth) in directories {
                    let mut entries_left = SESSION_ENTRIES;
                    session_candidates(
                        &root.join(directory_name),
                        depth,
                        false,
                        &mut entries_left,
                        &mut candidates,
                    );
                    if entries_left == 0 {
                        hit_cap = true;
                    }
                }
            }
            candidates.sort_unstable();
            if candidates.len() > SESSION_FILES {
                hit_cap = true;
                candidates.truncate(SESSION_FILES);
            }
            for (Reverse(modified), path) in candidates {
                if read_session(&path, modified, harness, skills, now) {
                    sources.insert(session_source);
                    sessions_scanned += 1;
                }
            }
        }
        if let Some(home) = home {
            let mut candidates = Vec::new();
            let mut entries_left = SESSION_ENTRIES;
            session_candidates(
                &home.join(".gemini/antigravity-cli/brain"),
                1,
                true,
                &mut entries_left,
                &mut candidates,
            );
            if entries_left == 0 {
                hit_cap = true;
            }
            candidates.sort_unstable();
            if candidates.len() > ANTIGRAVITY_SESSIONS {
                hit_cap = true;
            }
            for (Reverse(modified), path) in candidates.into_iter().take(ANTIGRAVITY_SESSIONS) {
                if read_session(&path, modified, "antigravity", skills, now) {
                    sources.insert("antigravity_sessions");
                    sessions_scanned += 1;
                }
            }
            for (harness_name, history_source, session_source, dirs) in [
                (
                    "kiro",
                    "kiro_history",
                    "kiro_sessions",
                    &[".kiro/sessions", ".kiro/spec-sessions", ".kiro/logs"][..],
                ),
                (
                    "cursor",
                    "cursor_history",
                    "cursor_sessions",
                    &[".cursor/projects"][..],
                ),
            ] {
                let root_dir = match harness_name {
                    "kiro" => ".kiro",
                    _ => ".cursor",
                };
                if read_history(
                    &home.join(root_dir).join("history.jsonl"),
                    harness_name,
                    skills,
                    now,
                ) {
                    sources.insert(history_source);
                    sessions_scanned += 1;
                }
                let mut extra_candidates = Vec::new();
                for rel in dirs {
                    let mut entries_left = SESSION_ENTRIES;
                    session_candidates(
                        &home.join(rel),
                        3,
                        false,
                        &mut entries_left,
                        &mut extra_candidates,
                    );
                    if entries_left == 0 {
                        hit_cap = true;
                    }
                }
                extra_candidates.sort_unstable();
                if extra_candidates.len() > SESSION_FILES {
                    hit_cap = true;
                    extra_candidates.truncate(SESSION_FILES);
                }
                for (Reverse(modified), path) in extra_candidates {
                    if read_session(&path, modified, harness_name, skills, now) {
                        sources.insert(session_source);
                        sessions_scanned += 1;
                    }
                }
            }
        }
        if let Some(traces) = traces {
            let (observed, trace_files) = read_traces(traces, skills, now);
            if observed {
                sources.insert("backpass");
                sessions_scanned += trace_files;
            }
        }
    }
    for skill in skills.values_mut() {
        skill.metrics.finish(!sources.is_empty());
    }
    LocalCollectReport {
        sources,
        sessions_scanned,
        hit_cap,
    }
}

pub(super) fn collect_remote_hosts(
    fleet: Option<&Fleet>,
    include_remote: bool,
) -> RemoteCollection {
    let Some(fleet) = fleet else {
        return RemoteCollection {
            snapshots: Vec::new(),
            hosts_total: 1,
            hosts_sampled: 1,
            hosts_missing: Vec::new(),
            any_truncated: false,
        };
    };
    let hosts_total = fleet.hosts.len().max(1);
    let ssh_hosts: Vec<(&str, &str)> = fleet
        .hosts
        .iter()
        .filter_map(|(id, host)| match &host.connection {
            Connection::Ssh { identity } => Some((id.as_str(), identity.as_str())),
            Connection::Local {} => None,
        })
        .collect();
    if !include_remote || ssh_hosts.is_empty() {
        return RemoteCollection {
            snapshots: Vec::new(),
            hosts_total,
            hosts_sampled: 1,
            hosts_missing: ssh_hosts.into_iter().map(|(id, _)| id.to_owned()).collect(),
            any_truncated: false,
        };
    }
    let sampled_targets = ssh_hosts.len().min(MAX_REMOTE_TELEMETRY_HOSTS);
    let mut hosts_missing: Vec<String> = ssh_hosts[sampled_targets..]
        .iter()
        .map(|(id, _)| (*id).to_owned())
        .collect();
    let results: Vec<(String, anyhow::Result<HostTelemetry>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = ssh_hosts[..sampled_targets]
            .iter()
            .map(|&(id, identity)| {
                scope.spawn(move || {
                    let result = (|| -> anyhow::Result<HostTelemetry> {
                        let mut command = keel::ssh::ssh_command(
                            identity,
                            SSH_TELEMETRY_TIMEOUT_SECS,
                            "keel method telemetry --json",
                        )?;
                        let bytes = crate::process::bounded_output(
                            &mut command,
                            SSH_TELEMETRY_TIMEOUT_SECS,
                        )?;
                        let mut snapshot = HostTelemetry::from_json(&bytes)?;
                        snapshot.host = id.to_owned();
                        Ok(snapshot)
                    })();
                    (id.to_owned(), result)
                })
            })
            .collect();
        let mut results = Vec::with_capacity(handles.len());
        for handle in handles {
            if let Ok(item) = handle.join() {
                results.push(item);
            }
        }
        results
    });
    let mut snapshots = Vec::new();
    let mut any_truncated = false;
    for (id, result) in results {
        match result {
            Ok(snapshot) => {
                any_truncated |= snapshot.truncated;
                snapshots.push(snapshot);
            }
            Err(_) => hosts_missing.push(id),
        }
    }
    hosts_missing.sort();
    let hosts_sampled = 1 + snapshots.len();
    RemoteCollection {
        snapshots,
        hosts_total,
        hosts_sampled,
        hosts_missing,
        any_truncated,
    }
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "Retained for existing telemetry unit tests and backward-compatible callers"
    )
)]
pub(super) fn collect(
    home: Option<&Path>,
    profiles: &[(AgentHarness, PathBuf)],
    traces: Option<&Path>,
    skills: &mut BTreeMap<String, Skill>,
) -> BTreeSet<&'static str> {
    collect_with_report(home, profiles, traces, skills).sources
}

/// Default policy for the new fleet-wide telemetry entrypoints.
pub const DEFAULT_DORMANT_AFTER_DAYS: u32 = 30;
pub const MAX_HOST_BYTES: usize = 2 * 1024 * 1024;
const MAX_HOST_EVENTS: usize = 4096;
const MAX_HOST_SKILLS: usize = 256;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryEvent {
    pub session_id: String,
    pub skill: String,
    /// Unix seconds; exporters use a one-second bucket on every source.
    pub timestamp_bucket: i64,
    pub harness: String,
    pub friction: u64,
    pub review_needed: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostTelemetry {
    /// Caller-supplied public host alias; never inferred from machine identity.
    pub host: String,
    pub collected_at: i64,
    pub stale: bool,
    pub skills: Vec<String>,
    pub events: Vec<TelemetryEvent>,
    #[serde(default)]
    pub counters: BTreeMap<String, SkillCounters>,
    #[serde(default)]
    pub counter_window_days: Option<u32>,
    #[serde(default)]
    pub reviews: Vec<String>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SkillCounters {
    pub count_total: u64,
    pub count_window: u64,
    pub last_utc: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct SkillUsage {
    pub invocations_7d: u64,
    pub invocations_window: u64,
    pub invocations_total: u64,
    pub last_utc: Option<String>,
    pub harnesses: BTreeSet<String>,
    pub friction_count: u64,
    pub review_needed: bool,
    pub health_status: &'static str,
    pub coverage_status: &'static str,
}

#[derive(Debug, Serialize)]
pub struct MergedTelemetry {
    pub skills: BTreeMap<String, SkillUsage>,
    pub stale_hosts: Vec<String>,
    pub incomplete_hosts: Vec<String>,
    pub dormant_after_days: u32,
    pub is_partial: bool,
}

pub fn skill_health(total: u64, window: u64, friction: u64, open_backpass: bool) -> &'static str {
    if friction > 0 || open_backpass {
        "review_needed"
    } else if window > 0 {
        "active"
    } else if total > 0 {
        "dormant"
    } else {
        "unused"
    }
}

pub fn skill_health_with_coverage(
    total: u64,
    window: u64,
    friction: u64,
    open_backpass: bool,
    is_partial: bool,
) -> &'static str {
    if friction > 0 || open_backpass {
        "review_needed"
    } else if window > 0 {
        "active"
    } else if total > 0 {
        "dormant"
    } else if is_partial {
        "not_seen_in_sample"
    } else {
        "unused"
    }
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 128
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        && crate::local_file::display_metadata(label, 128).is_some()
}

impl HostTelemetry {
    pub fn from_json(bytes: &[u8]) -> anyhow::Result<Self> {
        anyhow::ensure!(
            bytes.len() <= MAX_HOST_BYTES,
            "host telemetry exceeds byte limit"
        );
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Envelope { snapshot: HostTelemetry },
            Bare(HostTelemetry),
        }
        let snapshot = match serde_json::from_slice::<Wire>(bytes)
            .map_err(|_| anyhow::anyhow!("invalid host telemetry"))?
        {
            Wire::Envelope { snapshot } | Wire::Bare(snapshot) => snapshot,
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            valid_label(&self.host) && self.collected_at >= 0,
            "invalid host telemetry identity or clock"
        );
        anyhow::ensure!(
            self.skills.len() <= MAX_HOST_SKILLS
                && self.reviews.len() <= MAX_HOST_SKILLS
                && self.events.len() <= MAX_HOST_EVENTS
                && self.counters.len() <= MAX_HOST_SKILLS,
            "host telemetry exceeds item limit"
        );
        anyhow::ensure!(
            self.skills
                .iter()
                .chain(&self.reviews)
                .all(|s| valid_label(s)),
            "invalid telemetry skill"
        );
        anyhow::ensure!(
            self.counter_window_days
                .is_none_or(|days| (1..=3650).contains(&days))
                && self.counters.iter().all(|(skill, counters)| {
                    valid_label(skill)
                        && counters.count_window <= counters.count_total
                        && counters
                            .last_utc
                            .as_deref()
                            .is_none_or(|last| last.len() <= 40 && timestamp(last).is_some())
                }),
            "invalid telemetry skill counters"
        );
        for event in &self.events {
            validate_event(event)?;
        }
        Ok(())
    }

    /// Export counters and deduplication keys together; never export transcript text.
    pub fn to_json(&self, dormant_after_days: u32) -> anyhow::Result<Vec<u8>> {
        self.validate()?;
        let merged = merge_host_telemetry(std::slice::from_ref(self), &[], dormant_after_days)?;
        let value = serde_json::json!({"snapshot": self, "usage": merged.skills, "dormant_after_days": dormant_after_days});
        let bytes = serde_json::to_vec(&value)?;
        anyhow::ensure!(
            bytes.len() <= MAX_HOST_BYTES,
            "host telemetry exceeds byte limit"
        );
        Ok(bytes)
    }
}

fn validate_event(event: &TelemetryEvent) -> anyhow::Result<()> {
    anyhow::ensure!(
        valid_label(&event.session_id)
            && valid_label(&event.skill)
            && valid_label(&event.harness)
            && event.timestamp_bucket >= 0,
        "invalid telemetry event"
    );
    Ok(())
}

/// Pure merge. A fresh host supplies the reference clock; cached offline hosts
/// retain their evidence and remain explicitly stale. MLflow tags must carry
/// the same session, skill and Unix-second bucket as their originating receipt.
pub fn merge_host_telemetry(
    host_snapshots: &[HostTelemetry],
    mlflow_skill_tags: &[TelemetryEvent],
    dormant_after_days: u32,
) -> anyhow::Result<MergedTelemetry> {
    anyhow::ensure!(
        (1..=3650).contains(&dormant_after_days),
        "invalid dormancy window"
    );
    anyhow::ensure!(
        host_snapshots.len() <= 10 && mlflow_skill_tags.len() <= MAX_HOST_EVENTS,
        "telemetry merge exceeds item limit"
    );
    let now = host_snapshots
        .iter()
        .filter(|h| !h.stale)
        .map(|h| h.collected_at)
        .max()
        .or_else(|| host_snapshots.iter().map(|h| h.collected_at).max())
        .ok_or_else(|| anyhow::anyhow!("telemetry merge requires a host clock"))?;
    let mut skills = BTreeMap::<String, SkillUsage>::new();
    let mut stale_hosts = BTreeSet::new();
    let mut incomplete_hosts = BTreeSet::new();
    let mut events = BTreeMap::<(&str, &str, i64), (u64, bool, BTreeSet<&str>)>::new();
    for host in host_snapshots {
        host.validate()?;
        if host.truncated {
            incomplete_hosts.insert(host.host.clone());
        }
        for skill in &host.reviews {
            skills.entry(skill.clone()).or_default().review_needed = true;
        }
        if host.stale || now.saturating_sub(host.collected_at) > 60 {
            stale_hosts.insert(host.host.clone());
        }
        for skill in &host.skills {
            skills.entry(skill.clone()).or_default();
        }
    }
    for event in host_snapshots
        .iter()
        .flat_map(|h| &h.events)
        .chain(mlflow_skill_tags)
    {
        validate_event(event)?;
        let entry = events
            .entry((&event.session_id, &event.skill, event.timestamp_bucket))
            .or_default();
        entry.0 = entry.0.max(event.friction);
        entry.1 |= event.review_needed;
        entry.2.insert(&event.harness);
    }
    for ((_, skill, time), (friction, review, harnesses)) in events {
        let time = time.min(now);
        let usage = skills.entry(skill.to_owned()).or_default();
        usage.invocations_total += 1;
        let age = now.saturating_sub(time);
        usage.invocations_7d += u64::from(age <= 7 * DAY_SECONDS);
        usage.invocations_window += u64::from(age <= i64::from(dormant_after_days) * DAY_SECONDS);
        let last = format_timestamp((time, 0));
        usage.last_utc = usage.last_utc.take().max(last);
        usage.friction_count = usage.friction_count.saturating_add(friction);
        usage.review_needed |= review;
        usage
            .harnesses
            .extend(harnesses.into_iter().map(str::to_owned));
    }
    // Hosts can report the same observations. Use counters only for skills
    // with missing keys, and never add counts across hosts.
    for host in host_snapshots.iter().filter(|host| host.truncated) {
        let mut retained = BTreeMap::<&str, u64>::new();
        for event in &host.events {
            *retained.entry(&event.skill).or_default() += 1;
        }
        for (skill, counters) in &host.counters {
            if counters.count_total <= retained.get(skill.as_str()).copied().unwrap_or_default() {
                continue;
            }
            let usage = skills.entry(skill.clone()).or_default();
            usage.invocations_total = usage.invocations_total.max(counters.count_total);
            let last = counters
                .last_utc
                .as_deref()
                .and_then(timestamp)
                .map(|(time, nanos)| if time > now { (now, 0) } else { (time, nanos) });
            if host.counter_window_days.is_some_and(|days| {
                now.saturating_sub(host.collected_at)
                    .saturating_add(i64::from(days) * DAY_SECONDS)
                    <= i64::from(dormant_after_days) * DAY_SECONDS
            }) {
                usage.invocations_window = usage.invocations_window.max(counters.count_window);
            }
            if let Some(last) = last {
                let age = now.saturating_sub(last.0);
                usage.invocations_window = usage.invocations_window.max(u64::from(
                    age <= i64::from(dormant_after_days) * DAY_SECONDS,
                ));
                usage.invocations_7d = usage.invocations_7d.max(u64::from(age <= 7 * DAY_SECONDS));
                usage.last_utc = usage.last_utc.take().max(format_timestamp(last));
            }
        }
    }
    let is_partial = !stale_hosts.is_empty() || !incomplete_hosts.is_empty();
    for usage in skills.values_mut() {
        usage.health_status = skill_health(
            usage.invocations_total,
            usage.invocations_window,
            usage.friction_count,
            usage.review_needed,
        );
        usage.coverage_status = skill_health_with_coverage(
            usage.invocations_total,
            usage.invocations_window,
            usage.friction_count,
            usage.review_needed,
            is_partial,
        );
    }
    Ok(MergedTelemetry {
        skills,
        stale_hosts: stale_hosts.into_iter().collect(),
        incomplete_hosts: incomplete_hosts.into_iter().collect(),
        dormant_after_days,
        is_partial,
    })
}

pub(super) fn snapshot_skills<'a>(
    skills: impl IntoIterator<Item = &'a Skill>,
    dormant_after_days: u32,
) -> anyhow::Result<HostTelemetry> {
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    let mut result = HostTelemetry {
        host: "local".into(),
        collected_at: now,
        stale: false,
        skills: Vec::new(),
        events: Vec::new(),
        counters: BTreeMap::new(),
        counter_window_days: Some(dormant_after_days),
        reviews: Vec::new(),
        truncated: false,
    };
    for skill in skills {
        if !valid_label(&skill.name) || result.skills.len() == MAX_HOST_SKILLS {
            result.truncated = true;
            continue;
        }
        result.skills.push(skill.name.clone());
        result.truncated |= skill.metrics.truncated;
        result.counters.insert(
            skill.name.clone(),
            SkillCounters {
                count_total: skill.metrics.invocations_total,
                count_window: skill.metrics.count_window,
                last_utc: skill.metrics.last_invoked_utc.clone(),
            },
        );
        if !skill.metrics.review_flags.is_empty() || skill.metrics.friction_count > 0 {
            result.reviews.push(skill.name.clone());
        }
        for event in &skill.metrics.events {
            let mut event = event.clone();
            event.skill = skill.name.clone();
            event.review_needed |= !skill.metrics.review_flags.is_empty();
            if validate_event(&event).is_ok() {
                result.events.push(event);
            } else {
                result.truncated = true;
            }
        }
    }
    result
        .events
        .sort_by_key(|event| Reverse(event.timestamp_bucket));
    result.truncated |= result.events.len() > MAX_HOST_EVENTS;
    result.events.truncate(MAX_HOST_EVENTS);
    result.validate()?;
    Ok(result)
}

pub(super) fn snapshot(
    summary: &super::MethodSummary,
    dormant_after_days: u32,
) -> anyhow::Result<HostTelemetry> {
    let mut snap = snapshot_skills(&summary.skills, dormant_after_days)?;
    snap.truncated |= summary.telemetry_coverage.is_partial;
    Ok(snap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternate_profile_history_and_antigravity_transcript_mark_skills_active()
    -> anyhow::Result<()> {
        let home = std::env::temp_dir().join(crate::jobs::new_id()?);
        let profile = home.join("alternate");
        let brain = home.join(".gemini/antigravity-cli/brain/session");
        std::fs::create_dir_all(&profile)?;
        std::fs::create_dir_all(&brain)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        std::fs::write(
            profile.join("history.jsonl"),
            serde_json::json!({"timestamp": now * 1000, "display": "/review"}).to_string(),
        )?;
        std::fs::write(
            brain.join("transcript.jsonl"),
            serde_json::json!({"message": "Read /workspace/skills/deploy/SKILL.md"}).to_string(),
        )?;
        let mut skills: BTreeMap<_, _> = ["review", "deploy", "unused"]
            .into_iter()
            .map(|name| {
                (
                    name.to_owned(),
                    Skill {
                        name: name.to_owned(),
                        description: None,
                        sources: BTreeSet::new(),
                        triggers: BTreeSet::new(),
                        scope: "global",
                        origin: "custom",
                        project: None,
                        metrics: Metrics::default(),
                    },
                )
            })
            .collect();
        let profiles = [(AgentHarness::Claude, profile)];
        let sources = collect(Some(&home), &profiles, None, &mut skills);
        assert_eq!(
            sources,
            BTreeSet::from(["antigravity_sessions", "claude_history"])
        );
        assert_eq!(skills["review"].metrics.health_status, "active");
        assert_eq!(skills["deploy"].metrics.health_status, "active");
        assert_eq!(skills["unused"].metrics.health_status, "dormant");
        std::fs::remove_dir_all(home)?;
        Ok(())
    }

    #[test]
    fn accepts_exact_shell_read_operands() {
        for command in [
            "cat skills/ship/SKILL.md",
            "sed -n '1,40p' '/local checkout/skills/ship/SKILL.md'",
            "head -n 40 /local/skills/ship/SKILL.md",
        ] {
            assert_eq!(command_skill_paths(command).collect::<Vec<_>>(), ["ship"]);
        }
        for command in [
            "ls skills/ship/SKILL.md",
            "printf 'cat skills/ship/SKILL.md'",
            "cat other >skills/ship/SKILL.md",
            "cat other # skills/ship/SKILL.md",
            "cat otherskills/ship/SKILL.md skills/ship/SKILL.md.bak",
            "cat 'skills/ship/SKILL.md'\".bak\"",
        ] {
            assert_eq!(command_skill_paths(command).next(), None);
        }
    }

    #[test]
    fn uses_the_envelope_timestamp_and_exact_inventory_name() {
        let skills = BTreeMap::from([(
            "ship".to_owned(),
            Skill {
                name: "ship".to_owned(),
                description: None,
                sources: BTreeSet::new(),
                triggers: BTreeSet::new(),
                scope: "global",
                origin: "custom",
                project: None,
                metrics: Metrics::default(),
            },
        )]);
        let line = r#"{"timestamp":"2026-01-01T01:00:00.5+01:00","type":"assistant","message":{"content":[{"type":"tool_use","name":"Skill","input":{"skill":"ship"}},{"type":"tool_use","name":"Skill","input":{"skill":"ship-other"}}]}}"#;
        assert_eq!(
            session_event(line, &skills),
            Some((
                BTreeSet::from(["ship"]),
                timestamp("2026-01-01T00:00:00.5Z")
            ))
        );
    }

    #[test]
    fn codex_structured_reads_credit_only_the_named_skill() {
        let skills = BTreeMap::from([(
            "ship".to_owned(),
            Skill {
                name: "ship".to_owned(),
                description: None,
                sources: BTreeSet::new(),
                triggers: BTreeSet::new(),
                scope: "global",
                origin: "custom",
                project: None,
                metrics: Metrics::default(),
            },
        )]);
        let calls = [
            serde_json::json!({"timestamp":"2026-01-01T00:00:00Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cat /tmp/skills/ship/SKILL.md\"}"}}),
            serde_json::json!({"timestamp":"2026-01-01T00:00:00Z","type":"response_item","payload":{"type":"function_call","name":"functions.exec","arguments":"{\"input\":\"const r = await tools.exec_command({cmd: 'sed -n 1,40p /tmp/skills/ship/SKILL.md'})\"}"}}),
        ];
        for call in calls {
            assert_eq!(
                session_event(&call.to_string(), &skills).map(|item| item.0),
                Some(BTreeSet::from(["ship"]))
            );
        }
        let prose = serde_json::json!({"timestamp":"2026-01-01T00:00:00Z","type":"user","message":{"content":"Please read ship SKILL.md next"}});
        assert_eq!(session_event(&prose.to_string(), &skills), None);
    }

    #[test]
    fn coverage_summary_formats_human_readable_prose_without_debug_syntax() {
        let missing = vec!["beta".to_owned(), "gamma".to_owned()];
        let stale = vec!["delta".to_owned()];
        let incomplete = vec!["epsilon".to_owned()];
        let summary = format_coverage_summary(1, 4, &missing, &stale, &incomplete, 42, true, false);
        assert!(!summary.contains('['));
        assert!(!summary.contains(']'));
        assert!(!summary.contains('"'));
        assert!(summary.contains("missing: beta, gamma"));
        assert!(summary.contains("stale: delta"));
        assert!(summary.contains("incomplete: epsilon"));
        assert!(summary.contains("1/4 hosts sampled"));
        assert!(summary.contains("42 sessions scanned (partial)"));

        let complete = format_coverage_summary(3, 3, &[], &[], &[], 120, false, false);
        assert_eq!(
            complete,
            "3/3 hosts sampled; 120 sessions scanned (complete)"
        );

        let no_sources = format_coverage_summary(1, 1, &[], &[], &[], 0, true, true);
        assert_eq!(
            no_sources,
            "1/1 hosts sampled; 0 sessions scanned (no telemetry sources)"
        );

        let serialized = serde_json::to_value(TelemetryCoverage {
            hosts_sampled: 1,
            hosts_total: 2,
            hosts_missing: vec!["beta".to_owned()],
            stale_hosts: vec!["alpha".to_owned()],
            incomplete_hosts: vec!["alpha".to_owned()],
            window_days: 30,
            sessions_scanned: 10,
            antigravity_limit: ANTIGRAVITY_SESSIONS,
            is_partial: true,
            summary,
        })
        .unwrap();
        assert_eq!(serialized["stale_hosts"], serde_json::json!(["alpha"]));
        assert_eq!(serialized["incomplete_hosts"], serde_json::json!(["alpha"]));
        assert_eq!(serialized["window_days"], 30);
    }
}
