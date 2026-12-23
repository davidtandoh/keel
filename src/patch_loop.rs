//! Deterministic patch-loop and churn-hotspot detector (Spec 52 / ADR-0053).
//!
//! Pure classification operates exclusively on caller-supplied events, coverage
//! metadata, configuration, and `as_of_ms`. It never reads the system clock,
//! invokes a model, or mutates repositories or worker state.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{dispatch, managed_fs};

pub const REPORT_SCHEMA: &str = "keel.patch-loops.report.v1";
pub const ADVISORY_SCHEMA: &str = "keel.patch-loops.advisory.v1";
pub const PIN_PREVIEW_SCHEMA: &str = "keel.patch-loops.pin-preview.v1";

pub const DEFAULT_SEGMENT_HOURS: u64 = 24;
pub const DEFAULT_ACTIVE_GAP_MS: i64 = 5 * 60 * 1_000;
pub const DEFAULT_NUDGE_COOLDOWN_MS: i64 = 30 * 60 * 1_000;
pub const DEFAULT_ASK_AFTER_TURNS: u64 = 5;
pub const DEFAULT_ASK_AFTER_ACTIVE_MINUTES: u64 = 15;
pub const MAX_SCAN_EVENTS: usize = 10_000;
pub const MAX_REPLAY_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_HOTSPOT_COMMITS: usize = 5_000;
pub const MAX_HOTSPOT_FILES_PER_COMMIT: usize = 100;
pub const MAX_HOTSPOT_DURATION_MS: u64 = 2_000;
pub const MAX_FAILURE_TEXT_CHARS: usize = 240;
pub const MAX_LABEL_LEN: usize = 128;
pub const MAX_RELATIVE_PATH_LEN: usize = 512;

/// Opt-in ladder ceiling for worker contact. Defaults to `Observe`.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InterventionStep {
    #[default]
    Observe,
    Nudge,
    Ask,
    Pause,
}

impl InterventionStep {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::Nudge => "nudge",
            Self::Ask => "ask",
            Self::Pause => "pause",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct BurnThresholds {
    pub turns: u64,
    pub tokens: u64,
    pub active_minutes: u64,
}

impl Default for BurnThresholds {
    fn default() -> Self {
        Self {
            turns: 20,
            tokens: 200_000,
            active_minutes: 30,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SignalThresholds {
    pub repeat_edit: u64,
    pub repeat_failure: u64,
    pub oscillation: u64,
    pub restart_same_module: u64,
    pub burn: BurnThresholds,
}

impl Default for SignalThresholds {
    fn default() -> Self {
        Self {
            repeat_edit: 4,
            repeat_failure: 3,
            oscillation: 2,
            restart_same_module: 3,
            burn: BurnThresholds::default(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HotspotConfig {
    pub window_days: u64,
    pub top: usize,
    pub min_commits: usize,
}

impl Default for HotspotConfig {
    fn default() -> Self {
        Self {
            window_days: 7,
            top: 5,
            min_commits: 4,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PatchLoopConfig {
    pub enabled: bool,
    pub max_intervention: InterventionStep,
    pub segment_hours: u64,
    pub thresholds: SignalThresholds,
    pub hotspots: HotspotConfig,
}

impl Default for PatchLoopConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_intervention: InterventionStep::Observe,
            segment_hours: DEFAULT_SEGMENT_HOURS,
            thresholds: SignalThresholds::default(),
            hotspots: HotspotConfig::default(),
        }
    }
}

impl PatchLoopConfig {
    /// Deterministic SHA-256 over the canonical JSON encoding of this config.
    pub fn digest(&self) -> String {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        dispatch::sha256(&bytes)
    }

    pub fn segment_window_ms(&self) -> i64 {
        let hours = i64::try_from(self.segment_hours.max(1)).unwrap_or(24);
        hours.saturating_mul(3_600 * 1_000)
    }
}

/// Source precedence order: receipt > span > transcript > worktree > lifecycle > git.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    Receipt,
    Span,
    Transcript,
    Worktree,
    Lifecycle,
    Git,
}

impl EventSource {
    pub const fn precedence(self) -> u8 {
        match self {
            Self::Receipt => 0,
            Self::Span => 1,
            Self::Transcript => 2,
            Self::Worktree => 3,
            Self::Lifecycle => 4,
            Self::Git => 5,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Receipt => "receipt",
            Self::Span => "span",
            Self::Transcript => "transcript",
            Self::Worktree => "worktree",
            Self::Lifecycle => "lifecycle",
            Self::Git => "git",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageStatus {
    Observed,
    Partial,
    #[default]
    Missing,
    Stale,
}

impl CoverageStatus {
    pub const fn is_complete(self) -> bool {
        matches!(self, Self::Observed)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::Partial => "partial",
            Self::Missing => "missing",
            Self::Stale => "stale",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct SourceCoverage {
    pub status: CoverageStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_start_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_end_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_reached: Option<usize>,
}

impl SourceCoverage {
    pub fn observed() -> Self {
        Self {
            status: CoverageStatus::Observed,
            ..Self::default()
        }
    }

    pub fn missing(reason: impl Into<String>) -> Self {
        Self {
            status: CoverageStatus::Missing,
            reason: Some(reason.into()),
            ..Self::default()
        }
    }

    pub fn partial(reason: impl Into<String>, limit: Option<usize>) -> Self {
        Self {
            status: CoverageStatus::Partial,
            reason: Some(reason.into()),
            limit_reached: limit,
            ..Self::default()
        }
    }

    pub fn stale(reason: impl Into<String>) -> Self {
        Self {
            status: CoverageStatus::Stale,
            reason: Some(reason.into()),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct CoverageInput {
    pub edits: SourceCoverage,
    pub checks: SourceCoverage,
    pub usage: SourceCoverage,
    #[serde(default = "default_observed")]
    pub lifecycle: SourceCoverage,
    #[serde(default)]
    pub hotspots: SourceCoverage,
}

fn default_observed() -> SourceCoverage {
    SourceCoverage::observed()
}

impl Default for CoverageInput {
    fn default() -> Self {
        Self {
            edits: SourceCoverage::missing("edits_not_observed"),
            checks: SourceCoverage::missing("checks_not_observed"),
            usage: SourceCoverage::missing("usage_missing"),
            lifecycle: SourceCoverage::missing("lifecycle_missing"),
            hotspots: SourceCoverage::missing("git_history_not_scanned"),
        }
    }
}

impl CoverageInput {
    pub fn all_observed() -> Self {
        Self {
            edits: SourceCoverage::observed(),
            checks: SourceCoverage::observed(),
            usage: SourceCoverage::observed(),
            lifecycle: SourceCoverage::observed(),
            hotspots: SourceCoverage::observed(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskLink {
    #[default]
    Explicit,
    SessionOnly,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct Event {
    pub event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_id: Option<String>,
    pub task_id: String,
    #[serde(default)]
    pub task_link: TaskLink,
    pub source: EventSource,
    /// UTC epoch milliseconds, caller supplied.
    pub observed_at_ms: i64,
    pub kind: EventKind,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    Edit {
        repo: String,
        path: String,
        region_anchor: String,
        content_digest: String,
        #[serde(default)]
        is_check_file: bool,
    },
    CheckResult {
        check_key: String,
        passed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure_signature: Option<String>,
        /// Read in memory only for Jaccard matching; never persisted in reports.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure_text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tree_state: Option<String>,
        #[serde(default)]
        skipped: bool,
    },
    ReviewRound {
        round_id: String,
        #[serde(default)]
        accepted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finding_id: Option<String>,
    },
    Restart {
        module: String,
    },
    Turn {
        #[serde(default = "one")]
        count: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens: Option<u64>,
    },
    WorkerState {
        state: String,
    },
    Corroboration {
        loop_fingerprint_kind: String,
    },
    AgentClaim {
        claim: String,
    },
    Commit {
        path: String,
    },
}

const fn one() -> u64 {
    1
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskClass {
    Iterating,
    Watch,
    SuspectedThrash,
    Unknown,
}

impl TaskClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Iterating => "iterating",
            Self::Watch => "watch",
            Self::SuspectedThrash => "suspected_thrash",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalId {
    RepeatEdit,
    RepeatFailure,
    Oscillation,
    RestartSameModule,
    Burn,
}

impl SignalId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RepeatEdit => "repeat_edit",
            Self::RepeatFailure => "repeat_failure",
            Self::Oscillation => "oscillation",
            Self::RestartSameModule => "restart_same_module",
            Self::Burn => "burn",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct SignalReport {
    pub id: SignalId,
    /// `null` when underlying evidence is missing; never coerced to `0`.
    pub count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold: Option<u64>,
    pub points: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct InterventionSummary {
    pub eligible: InterventionStep,
    pub taken: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudge_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct CheckFileEdit {
    pub path: String,
    pub event_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct TaskReport {
    pub task_id: String,
    pub task_link: TaskLink,
    #[serde(rename = "class")]
    pub class: TaskClass,
    pub points: u64,
    pub signals: Vec<SignalReport>,
    pub module: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub explanations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corroboration: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing_checks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub check_file_edits: Vec<CheckFileEdit>,
    pub active_turns: Option<u64>,
    pub active_minutes: Option<u64>,
    pub tokens: Option<u64>,
    pub intervention: InterventionSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_reason: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct Totals {
    pub iterating: usize,
    pub watch: usize,
    pub suspected_thrash: usize,
    pub unknown: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct HotspotCommit {
    pub commit_id: String,
    pub committed_at_ms: i64,
    #[serde(default)]
    pub is_merge: bool,
    pub files: Vec<HotspotFileChange>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct HotspotFileChange {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renamed_from: Option<String>,
    pub added: u64,
    pub deleted: u64,
    #[serde(default)]
    pub binary: bool,
    #[serde(default)]
    pub vendored: bool,
    #[serde(default)]
    pub generated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct HotspotHint {
    pub kind: String,
    pub label: String,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct HotspotReport {
    pub path: String,
    pub module: String,
    pub commits: usize,
    pub changed_lines: u64,
    pub architecture_candidate: bool,
    pub looping_task_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hypotheses: Vec<HotspotHint>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct HotspotsSummary {
    pub window_days: u64,
    pub skipped_bulk_commits: usize,
    pub skipped_commits_over_limit: bool,
    pub coverage: CoverageStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_reason: Option<String>,
    pub items: Vec<HotspotReport>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct Report {
    pub schema: String,
    pub as_of_ms: i64,
    pub config_sha256: String,
    pub input_sha256: String,
    pub coverage: BTreeMap<String, CoverageStatus>,
    pub coverage_details: BTreeMap<String, SourceCoverage>,
    pub totals: Totals,
    pub tasks: Vec<TaskReport>,
    pub hotspots: Vec<HotspotReport>,
    pub hotspots_meta: HotspotsSummary,
}

/// Separate advisory attached beside governor admission; never alters admission.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PatchLoopAdvisory {
    pub schema: String,
    pub suspected_thrash_count: usize,
    pub watch_count: usize,
    pub unknown_count: usize,
    pub architecture_candidates: usize,
    pub status: String,
}

impl PatchLoopAdvisory {
    pub fn from_report(report: &Report) -> Self {
        let status = if report.totals.suspected_thrash > 0 {
            "suspected_thrash"
        } else if report.totals.watch > 0 {
            "watch"
        } else if report.totals.unknown > 0 {
            "unknown"
        } else {
            "clear"
        };
        let architecture_candidates = report
            .hotspots
            .iter()
            .filter(|h| h.architecture_candidate)
            .count();
        Self {
            schema: ADVISORY_SCHEMA.to_owned(),
            suspected_thrash_count: report.totals.suspected_thrash,
            watch_count: report.totals.watch,
            unknown_count: report.totals.unknown,
            architecture_candidates,
            status: status.to_owned(),
        }
    }
}

/// Policy and runtime flags governing opt-in escalation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InterventionPolicy {
    pub max_intervention: InterventionStep,
    pub policy_preauthorized_pause: bool,
    pub global_emergency_stop: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InterventionContext {
    pub nudged_in_segment: bool,
    pub last_nudge_ms: Option<i64>,
    pub nudge_channel_available: bool,
    pub open_decision_item: bool,
    pub human_confirmed_pause: bool,
    pub harness_supports_safe_pause: bool,
    pub suppressed_by_operator: bool,
}

/// Keyed HMAC-SHA256 (RFC 2104) using the crate's existing SHA-256 implementation.
pub fn keyed_sha256(key: &[u8], data: &[u8]) -> String {
    let mut padded_key = [0u8; 64];
    if key.len() > 64 {
        let hashed = dispatch::sha256_bytes(key);
        padded_key[..32].copy_from_slice(&hashed);
    } else {
        padded_key[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= padded_key[i];
        opad[i] ^= padded_key[i];
    }
    let mut inner = Vec::with_capacity(64 + data.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(data);
    let inner_hash = dispatch::sha256_bytes(&inner);

    let mut outer = [0u8; 96];
    outer[..64].copy_from_slice(&opad);
    outer[64..].copy_from_slice(&inner_hash);
    dispatch::sha256(&outer)
}

/// Reuse `traces.rs` failure signature normalization: lowercase, no digits/whitespace, bounded.
pub fn normalize_failure_signature(raw_text: &str) -> String {
    let normalized: String = raw_text
        .chars()
        .take(MAX_FAILURE_TEXT_CHARS)
        .filter(|ch| !ch.is_ascii_digit() && !ch.is_whitespace())
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    dispatch::sha256(normalized.as_bytes())
}

fn normalized_words(raw_text: &str) -> BTreeSet<String> {
    let bounded: String = raw_text.chars().take(MAX_FAILURE_TEXT_CHARS).collect();
    let mut words = BTreeSet::new();
    for token in bounded.split(|ch: char| !ch.is_alphanumeric() && ch != '_') {
        let masked: String = token
            .chars()
            .map(|ch| {
                if ch.is_ascii_digit() {
                    '#'
                } else {
                    ch.to_ascii_lowercase()
                }
            })
            .collect();
        if !masked.is_empty() {
            words.insert(masked);
        }
    }
    words
}

/// Exact integer Jaccard >= 90%: `shared * 10 >= distinct * 9`.
pub fn jaccard_at_least_90_pct(a: &str, b: &str) -> bool {
    let wa = normalized_words(a);
    let wb = normalized_words(b);
    if wa.is_empty() && wb.is_empty() {
        return true;
    }
    let shared = wa.intersection(&wb).count() as u128;
    let union = wa.union(&wb).count() as u128;
    union > 0 && shared * 10 >= union * 9
}

fn looks_like_secret(text: &str) -> bool {
    if crate::local_file::reject_secrets(text).is_err() {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    [
        "sk-",
        "gho_",
        "xoxb-",
        "xoxp-",
        "tskey-",
        "akia",
        "bearer ",
        "password=",
        "secret=",
        "token=",
        "private key",
        "authorization:",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// Reject absolute paths, traversal segments, control chars, and secret-like tokens.
pub fn sanitize_relative_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_RELATIVE_PATH_LEN
        || trimmed.starts_with('/')
        || trimmed.starts_with('~')
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
        || trimmed.split('/').any(|seg| seg == "..")
        || looks_like_secret(trimmed)
        || trimmed.contains("://")
        || trimmed.contains("/Users/")
        || trimmed.contains("/home/")
    {
        return "redacted-path".to_owned();
    }
    trimmed.to_owned()
}

pub fn sanitize_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || looks_like_secret(trimmed)
        || trimmed.starts_with('/')
        || trimmed.starts_with('~')
        || trimmed.contains("/Users/")
        || trimmed.contains("/home/")
        || trimmed.contains("://")
    {
        return "redacted".to_owned();
    }
    trimmed.chars().take(MAX_LABEL_LEN).collect()
}

/// Module label: parent directory of a repository-relative path, or `"."` at root.
pub fn module_of(rel_path: &str) -> String {
    let safe = sanitize_relative_path(rel_path);
    if safe == "redacted-path" {
        return "redacted".to_owned();
    }
    match safe.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() => parent.to_owned(),
        _ => ".".to_owned(),
    }
}

/// Check if a repository-relative path is a lock, vendored, or generated artifact.
pub fn is_skipped_hotspot_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    if matches!(
        file,
        "cargo.lock"
            | "pnpm-lock.yaml"
            | "package-lock.json"
            | "yarn.lock"
            | "bun.lockb"
            | "uv.lock"
            | "poetry.lock"
            | "pipfile.lock"
            | "go.sum"
            | "gemfile.lock"
            | "composer.lock"
            | "flake.lock"
    ) {
        return true;
    }
    if lower.ends_with(".lock")
        || lower.ends_with(".min.js")
        || lower.ends_with(".min.css")
        || lower.ends_with(".pb.go")
        || lower.ends_with(".pb.rs")
        || lower.ends_with(".generated.ts")
        || lower.ends_with(".g.dart")
        || lower.ends_with(".snap")
    {
        return true;
    }
    lower.split('/').any(|seg| {
        matches!(
            seg,
            "vendor" | "third_party" | "node_modules" | "generated" | "dist" | "ui-dist"
        )
    })
}

/// Deduplicate and deterministically sort events by `(observed_at_ms, source, event_id)`.
pub fn normalize_events(events: &[Event]) -> Vec<Event> {
    let mut by_dedup: BTreeMap<String, &Event> = BTreeMap::new();
    let mut no_dedup: Vec<&Event> = Vec::new();
    // Deduplicate check results lacking a shared `dedup_id` by `(task, check_key, timestamp)`.
    let mut check_by_slot: BTreeMap<(String, String, i64), &Event> = BTreeMap::new();

    for ev in events {
        if let Some(id) = ev.dedup_id.as_deref().filter(|s| !s.is_empty()) {
            let key = format!("d:{}:{id}", ev.task_id);
            match by_dedup.get(&key) {
                Some(existing)
                    if (existing.source.precedence(), existing.event_id.as_str())
                        <= (ev.source.precedence(), ev.event_id.as_str()) => {}
                _ => {
                    by_dedup.insert(key, ev);
                }
            }
        } else if let EventKind::CheckResult { check_key, .. } = &ev.kind {
            let slot = (ev.task_id.clone(), check_key.clone(), ev.observed_at_ms);
            match check_by_slot.get(&slot) {
                Some(existing)
                    if (existing.source.precedence(), existing.event_id.as_str())
                        <= (ev.source.precedence(), ev.event_id.as_str()) => {}
                _ => {
                    check_by_slot.insert(slot, ev);
                }
            }
        } else {
            no_dedup.push(ev);
        }
    }

    let mut out: Vec<Event> = by_dedup
        .into_values()
        .chain(check_by_slot.into_values())
        .chain(no_dedup)
        .cloned()
        .collect();

    out.sort_by(|a, b| {
        a.observed_at_ms
            .cmp(&b.observed_at_ms)
            .then_with(|| a.source.precedence().cmp(&b.source.precedence()))
            .then_with(|| a.event_id.cmp(&b.event_id))
    });
    // Collapse exact duplicate `event_id` entries if any slipped through.
    let mut seen_ids = BTreeSet::new();
    out.retain(|ev| seen_ids.insert(ev.event_id.clone()));
    out
}

#[derive(Default)]
struct FailureBaseline {
    signature: String,
    first_text: Option<String>,
    events: Vec<String>,
    count: u64,
}

#[derive(Default)]
struct RegionState {
    module: String,
    episodes: BTreeSet<u64>,
    episode_events: Vec<String>,
    last_content: Option<String>,
    seen_contents: BTreeSet<String>,
    returns: u64,
    return_events: Vec<String>,
}

fn active_minutes_for_segment(events: &[&Event], window_start_ms: i64, as_of_ms: i64) -> u64 {
    let mut paused = false;
    let mut prev_ts: Option<i64> = None;
    let mut active_ms: i64 = 0;

    for ev in events {
        let ts = ev.observed_at_ms.clamp(window_start_ms, as_of_ms);
        if let Some(prev) = prev_ts
            && !paused
        {
            let delta = ts.saturating_sub(prev);
            if delta > 0 && delta <= DEFAULT_ACTIVE_GAP_MS {
                active_ms = active_ms.saturating_add(delta);
            }
        }
        if let EventKind::WorkerState { state } = &ev.kind {
            let lower = state.to_ascii_lowercase();
            paused = matches!(lower.as_str(), "waiting" | "needs_captain" | "paused");
        }
        prev_ts = Some(ts);
    }
    if active_ms <= 0 {
        0
    } else {
        (active_ms as u64) / 60_000
    }
}

/// Evaluate opt-in escalation ladder. Never reverts, kills, or deletes work.
pub fn evaluate_intervention(
    class: TaskClass,
    signals: &[SignalReport],
    coverage: &CoverageInput,
    policy: &InterventionPolicy,
    ctx: &InterventionContext,
    active_turns: Option<u64>,
    active_minutes: Option<u64>,
) -> InterventionSummary {
    if class != TaskClass::SuspectedThrash {
        return InterventionSummary {
            eligible: InterventionStep::Observe,
            taken: "none".to_owned(),
            nudge_message: None,
            reason: None,
        };
    }
    if ctx.suppressed_by_operator {
        return InterventionSummary {
            eligible: InterventionStep::Observe,
            taken: "suppressed".to_owned(),
            nudge_message: None,
            reason: Some("suppressed_by_operator".to_owned()),
        };
    }
    if policy.global_emergency_stop {
        return InterventionSummary {
            eligible: InterventionStep::Observe,
            taken: "none".to_owned(),
            nudge_message: None,
            reason: Some("global_emergency_stop".to_owned()),
        };
    }

    let max_step = policy.max_intervention;
    let full_coverage = coverage.edits.status.is_complete() && coverage.checks.status.is_complete();
    let pause_allowed = max_step == InterventionStep::Pause
        && full_coverage
        && ctx.harness_supports_safe_pause
        && (ctx.human_confirmed_pause || policy.policy_preauthorized_pause);

    if pause_allowed {
        return InterventionSummary {
            eligible: InterventionStep::Pause,
            taken: "none".to_owned(),
            nudge_message: None,
            reason: Some(if ctx.human_confirmed_pause {
                "human_confirmed_pause".to_owned()
            } else {
                "policy_preauthorized_pause".to_owned()
            }),
        };
    }

    let persisted = active_turns.is_some_and(|t| t >= DEFAULT_ASK_AFTER_TURNS)
        || active_minutes.is_some_and(|m| m >= DEFAULT_ASK_AFTER_ACTIVE_MINUTES);

    if max_step >= InterventionStep::Ask
        && !ctx.open_decision_item
        && (persisted || !ctx.nudge_channel_available)
    {
        return InterventionSummary {
            eligible: InterventionStep::Ask,
            taken: "none".to_owned(),
            nudge_message: None,
            reason: Some(if !ctx.nudge_channel_available {
                "no_nudge_channel".to_owned()
            } else {
                "persisted_suspected_thrash".to_owned()
            }),
        };
    }

    if max_step >= InterventionStep::Nudge && !ctx.nudged_in_segment && ctx.nudge_channel_available
    {
        let facts = build_safe_nudge_message(signals);
        return InterventionSummary {
            eligible: InterventionStep::Nudge,
            taken: "none".to_owned(),
            nudge_message: Some(facts),
            reason: None,
        };
    }

    InterventionSummary {
        eligible: InterventionStep::Observe,
        taken: "none".to_owned(),
        nudge_message: None,
        reason: if max_step == InterventionStep::Pause && !pause_allowed {
            Some("pause_failed_closed".to_owned())
        } else {
            None
        },
    }
}

/// Build a factual nudge message quoting zero tool output or raw failure text.
pub fn build_safe_nudge_message(signals: &[SignalReport]) -> String {
    let mut parts = Vec::new();
    for sig in signals {
        if sig.points == 0 {
            continue;
        }
        let Some(count) = sig.count else { continue };
        match sig.id {
            SignalId::RepeatEdit => {
                parts.push(format!("This region changed in {count} edit episodes."));
            }
            SignalId::RepeatFailure => {
                parts.push(format!(
                    "The same check failed {count} times with a matching signature."
                ));
            }
            SignalId::Oscillation => {
                parts.push(format!(
                    "A region returned to an earlier content state {count} times."
                ));
            }
            SignalId::RestartSameModule => {
                parts.push(format!(
                    "This task restarted {count} times in the same module."
                ));
            }
            SignalId::Burn => {
                parts.push("Elapsed effort passed the configured burn limit.".to_owned());
            }
        }
    }
    if parts.is_empty() {
        return "State the assumption you are testing before the next edit.".to_owned();
    }
    parts.push("State the assumption you are testing before the next edit.".to_owned());
    parts.join(" ")
}

fn classify_task(
    task_id: &str,
    task_events: &[&Event],
    coverage: &CoverageInput,
    config: &PatchLoopConfig,
    as_of_ms: i64,
    hmac_key: &[u8],
    policy: &InterventionPolicy,
) -> TaskReport {
    let task_link = if task_events
        .iter()
        .any(|e| e.task_link == TaskLink::SessionOnly)
    {
        TaskLink::SessionOnly
    } else {
        TaskLink::Explicit
    };
    let safe_task_id = sanitize_label(task_id);
    let window_start = as_of_ms.saturating_sub(config.segment_window_ms());

    // Track task-level check progress & review finding carry-over across segments.
    let mut seen_checks: BTreeSet<String> = BTreeSet::new();
    let mut check_last_failed: BTreeMap<String, bool> = BTreeMap::new();
    let mut green_return_trees: BTreeSet<(String, String)> = BTreeSet::new();
    let mut smallest_failing_set: Option<usize> = None;
    let mut current_failing_set: BTreeSet<String> = BTreeSet::new();
    let mut current_executed_set: BTreeSet<String> = BTreeSet::new();
    let mut last_round_id: Option<String> = None;
    let mut seen_findings_across_rounds: BTreeMap<String, Vec<String>> = BTreeMap::new();

    let mut segment_start_idx: usize = 0;
    for (idx, ev) in task_events.iter().enumerate() {
        if ev.observed_at_ms > as_of_ms {
            break;
        }
        match &ev.kind {
            EventKind::CheckResult {
                check_key,
                passed,
                tree_state,
                skipped,
                ..
            } => {
                if *skipped {
                    continue;
                }
                let key = sanitize_label(check_key);
                current_executed_set.insert(key.clone());
                let prev_failed = check_last_failed.get(&key).copied().unwrap_or(false);
                if *passed {
                    let first_pass = seen_checks.insert(key.clone());
                    let tree_key = tree_state
                        .as_deref()
                        .map(|t| keyed_sha256(hmac_key, t.as_bytes()))
                        .unwrap_or_else(|| ev.event_id.clone());
                    let returned_green =
                        prev_failed && green_return_trees.insert((key.clone(), tree_key));
                    current_failing_set.remove(&key);
                    check_last_failed.insert(key.clone(), false);

                    let shrank_below_min = match smallest_failing_set {
                        Some(min_so_far) if !current_executed_set.is_empty() => {
                            current_failing_set.len() < min_so_far
                        }
                        _ => false,
                    };
                    if first_pass || returned_green || shrank_below_min {
                        segment_start_idx = idx + 1;
                        if current_failing_set.len() < smallest_failing_set.unwrap_or(usize::MAX) {
                            smallest_failing_set = Some(current_failing_set.len());
                        }
                    }
                } else {
                    seen_checks.insert(key.clone());
                    current_failing_set.insert(key.clone());
                    check_last_failed.insert(key, true);
                    let size = current_failing_set.len();
                    if smallest_failing_set.is_none_or(|min_so_far| size < min_so_far) {
                        smallest_failing_set = Some(size);
                    }
                }
            }
            EventKind::ReviewRound {
                round_id,
                accepted,
                finding_id,
            } => {
                let rid = sanitize_label(round_id);
                let is_new_round = last_round_id.as_deref() != Some(rid.as_str());
                let repeated_finding = if let Some(fid) = finding_id.as_deref() {
                    let key = keyed_sha256(hmac_key, fid.as_bytes());
                    let list = seen_findings_across_rounds.entry(key).or_default();
                    list.push(ev.event_id.clone());
                    list.len() > 1
                } else {
                    false
                };
                if *accepted || (is_new_round && !repeated_finding) {
                    segment_start_idx = idx + 1;
                }
                last_round_id = Some(rid);
            }
            EventKind::Commit { .. } | EventKind::AgentClaim { .. } => {
                // Explicitly never counts as progress.
            }
            _ => {}
        }
    }

    let segment: Vec<&Event> = task_events[segment_start_idx..]
        .iter()
        .copied()
        .filter(|ev| ev.observed_at_ms >= window_start && ev.observed_at_ms <= as_of_ms)
        .collect();

    let mut episode_index: u64 = 0;
    let mut regions: BTreeMap<String, RegionState> = BTreeMap::new();
    let mut failures: BTreeMap<String, Vec<FailureBaseline>> = BTreeMap::new();
    let mut restart_modules: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut edit_modules: BTreeSet<String> = BTreeSet::new();
    let mut check_file_edits: Vec<CheckFileEdit> = Vec::new();
    let mut corroboration: BTreeSet<String> = BTreeSet::new();
    let mut turns: u64 = 0;
    let mut tokens_sum: u64 = 0;
    let mut saw_tokens = false;
    let mut saw_edits_in_segment = false;
    let mut failing_checks_set: BTreeSet<String> = BTreeSet::new();

    for ev in &segment {
        match &ev.kind {
            EventKind::Edit {
                repo,
                path,
                region_anchor,
                content_digest,
                is_check_file,
            } => {
                saw_edits_in_segment = true;
                let safe_repo = sanitize_label(repo);
                let safe_path = sanitize_relative_path(path);
                let module = module_of(&safe_path);
                edit_modules.insert(module.clone());
                let region_key = keyed_sha256(
                    hmac_key,
                    format!("{safe_repo}:{safe_path}:{region_anchor}").as_bytes(),
                );
                let content_key = keyed_sha256(hmac_key, content_digest.as_bytes());
                let entry = regions.entry(region_key).or_insert_with(|| RegionState {
                    module,
                    ..RegionState::default()
                });
                if entry.episodes.insert(episode_index) {
                    entry.episode_events.push(ev.event_id.clone());
                }
                if entry.last_content.as_deref() != Some(content_key.as_str()) {
                    if entry.last_content.is_some() && entry.seen_contents.contains(&content_key) {
                        entry.returns += 1;
                        entry.return_events.push(ev.event_id.clone());
                    }
                    entry.seen_contents.insert(content_key.clone());
                    entry.last_content = Some(content_key);
                }
                if *is_check_file {
                    check_file_edits.push(CheckFileEdit {
                        path: safe_path,
                        event_id: ev.event_id.clone(),
                    });
                }
            }
            EventKind::CheckResult {
                check_key,
                passed,
                failure_signature,
                failure_text,
                skipped,
                ..
            } => {
                episode_index += 1;
                if *skipped || *passed {
                    continue;
                }
                let key = sanitize_label(check_key);
                failing_checks_set.insert(key.clone());
                let sig = failure_signature
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
                            s.to_ascii_lowercase()
                        } else {
                            normalize_failure_signature(s)
                        }
                    })
                    .or_else(|| failure_text.as_deref().map(normalize_failure_signature))
                    .unwrap_or_else(|| dispatch::sha256(b""));
                let buckets = failures.entry(key).or_default();
                let mut matched = false;
                for bucket in buckets.iter_mut() {
                    let sig_eq = bucket.signature == sig;
                    let jaccard_eq = match (bucket.first_text.as_deref(), failure_text.as_deref()) {
                        (Some(first), Some(curr)) => jaccard_at_least_90_pct(first, curr),
                        _ => false,
                    };
                    if sig_eq || jaccard_eq {
                        bucket.count += 1;
                        bucket.events.push(ev.event_id.clone());
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    buckets.push(FailureBaseline {
                        signature: sig,
                        first_text: failure_text.clone(),
                        events: vec![ev.event_id.clone()],
                        count: 1,
                    });
                }
            }
            EventKind::Restart { module } => {
                let safe_mod = sanitize_label(module);
                restart_modules
                    .entry(safe_mod)
                    .or_default()
                    .push(ev.event_id.clone());
            }
            EventKind::Turn { count, tokens } => {
                turns = turns.saturating_add(*count);
                if let Some(tok) = tokens {
                    saw_tokens = true;
                    tokens_sum = tokens_sum.saturating_add(*tok);
                }
            }
            EventKind::Corroboration {
                loop_fingerprint_kind,
            } => {
                corroboration.insert(sanitize_label(loop_fingerprint_kind));
            }
            EventKind::ReviewRound { .. }
            | EventKind::WorkerState { .. }
            | EventKind::AgentClaim { .. }
            | EventKind::Commit { .. } => {}
        }
    }

    let edits_complete = coverage.edits.status.is_complete();
    let checks_complete = coverage.checks.status.is_complete();
    let usage_complete = coverage.usage.status.is_complete();
    let lifecycle_complete = coverage.lifecycle.status.is_complete();

    // Signal 1: repeat_edit
    let best_edit = regions
        .values()
        .max_by_key(|r| (r.episodes.len(), r.module.as_str()));
    let repeat_edit_count = best_edit.map_or(0, |r| r.episodes.len() as u64);
    let repeat_edit_pts = if edits_complete && repeat_edit_count >= config.thresholds.repeat_edit {
        2 + u64::from(repeat_edit_count >= config.thresholds.repeat_edit.saturating_mul(2))
    } else {
        0
    };
    let repeat_edit_sig = SignalReport {
        id: SignalId::RepeatEdit,
        count: edits_complete.then_some(repeat_edit_count),
        threshold: Some(config.thresholds.repeat_edit),
        points: repeat_edit_pts,
        evidence: if repeat_edit_pts > 0 {
            best_edit.map_or_else(Vec::new, |r| r.episode_events.clone())
        } else {
            Vec::new()
        },
        reason: (!edits_complete).then(|| {
            coverage
                .edits
                .reason
                .clone()
                .unwrap_or_else(|| coverage.edits.status.as_str().to_owned())
        }),
    };

    // Signal 2: repeat_failure (includes repeated review finding IDs across rounds)
    let mut best_fail_count: u64 = 0;
    let mut best_fail_evidence: Vec<String> = Vec::new();
    for buckets in failures.values() {
        for b in buckets {
            if b.count > best_fail_count {
                best_fail_count = b.count;
                best_fail_evidence = b.events.clone();
            }
        }
    }
    for events in seen_findings_across_rounds.values() {
        let count = events.len() as u64;
        if count > best_fail_count {
            best_fail_count = count;
            best_fail_evidence = events.clone();
        }
    }
    let repeat_fail_pts = if checks_complete && best_fail_count >= config.thresholds.repeat_failure
    {
        3 + u64::from(best_fail_count >= config.thresholds.repeat_failure.saturating_mul(2))
    } else {
        0
    };
    let repeat_fail_sig = SignalReport {
        id: SignalId::RepeatFailure,
        count: checks_complete.then_some(best_fail_count),
        threshold: Some(config.thresholds.repeat_failure),
        points: repeat_fail_pts,
        evidence: if repeat_fail_pts > 0 {
            best_fail_evidence
        } else {
            Vec::new()
        },
        reason: (!checks_complete).then(|| {
            coverage
                .checks
                .reason
                .clone()
                .unwrap_or_else(|| coverage.checks.status.as_str().to_owned())
        }),
    };

    // Signal 3: oscillation
    let best_osc = regions.values().max_by_key(|r| r.returns);
    let osc_count = best_osc.map_or(0, |r| r.returns);
    let osc_pts = if edits_complete && osc_count >= config.thresholds.oscillation {
        3 + u64::from(osc_count >= config.thresholds.oscillation.saturating_mul(2))
    } else {
        0
    };
    let osc_sig = SignalReport {
        id: SignalId::Oscillation,
        count: edits_complete.then_some(osc_count),
        threshold: Some(config.thresholds.oscillation),
        points: osc_pts,
        evidence: if osc_pts > 0 {
            best_osc.map_or_else(Vec::new, |r| r.return_events.clone())
        } else {
            Vec::new()
        },
        reason: (!edits_complete).then(|| {
            coverage
                .edits
                .reason
                .clone()
                .unwrap_or_else(|| coverage.edits.status.as_str().to_owned())
        }),
    };

    // Signal 4: restart_same_module (only counts modules touched by edits in the segment/task)
    let all_task_modules: BTreeSet<String> = task_events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Edit { path, .. } => Some(module_of(path)),
            _ => None,
        })
        .collect();
    let best_restart = restart_modules
        .iter()
        .filter(|(m, _)| all_task_modules.is_empty() || all_task_modules.contains(*m))
        .max_by_key(|(_, evs)| evs.len());
    let restart_count = best_restart.map_or(0, |(_, evs)| evs.len() as u64);
    let restart_pts =
        if lifecycle_complete && restart_count >= config.thresholds.restart_same_module {
            2 + u64::from(restart_count >= config.thresholds.restart_same_module.saturating_mul(2))
        } else {
            0
        };
    let restart_sig = SignalReport {
        id: SignalId::RestartSameModule,
        count: lifecycle_complete.then_some(restart_count),
        threshold: Some(config.thresholds.restart_same_module),
        points: restart_pts,
        evidence: if restart_pts > 0 {
            best_restart.map_or_else(Vec::new, |(_, evs)| evs.clone())
        } else {
            Vec::new()
        },
        reason: (!lifecycle_complete).then(|| {
            coverage
                .lifecycle
                .reason
                .clone()
                .unwrap_or_else(|| coverage.lifecycle.status.as_str().to_owned())
        }),
    };

    // Signal 5: burn (turns, tokens, or active minutes; any one triggers 1 point, no double bonus)
    let active_minutes = active_minutes_for_segment(&segment, window_start, as_of_ms);
    let burn_triggered = usage_complete
        && (turns >= config.thresholds.burn.turns
            || (saw_tokens && tokens_sum >= config.thresholds.burn.tokens)
            || active_minutes >= config.thresholds.burn.active_minutes);
    let burn_pts = u64::from(burn_triggered);
    let burn_evidence: Vec<String> = if burn_triggered {
        segment
            .iter()
            .filter(|e| {
                matches!(
                    e.kind,
                    EventKind::Turn { .. } | EventKind::WorkerState { .. }
                )
            })
            .take(8)
            .map(|e| e.event_id.clone())
            .collect()
    } else {
        Vec::new()
    };
    let burn_sig = SignalReport {
        id: SignalId::Burn,
        count: usage_complete.then_some(turns),
        threshold: Some(config.thresholds.burn.turns),
        points: burn_pts,
        evidence: burn_evidence,
        reason: (!usage_complete).then(|| {
            coverage
                .usage
                .reason
                .clone()
                .unwrap_or_else(|| "usage_missing".to_owned())
        }),
    };

    let signals = vec![
        repeat_edit_sig,
        repeat_fail_sig,
        osc_sig,
        restart_sig,
        burn_sig,
    ];
    let total_points: u64 = signals.iter().map(|s| s.points).sum();
    let active_signals = signals.iter().filter(|s| s.points > 0).count();
    let has_non_burn = signals
        .iter()
        .any(|s| s.points > 0 && s.id != SignalId::Burn);

    // Spec 52 classification order:
    let (class, coverage_reason) = if !edits_complete || !checks_complete {
        let mut missing = Vec::new();
        if !edits_complete {
            missing.push(format!("edits:{}", coverage.edits.status.as_str()));
        }
        if !checks_complete {
            missing.push(format!("checks:{}", coverage.checks.status.as_str()));
        }
        let c = if total_points >= 3 {
            TaskClass::Watch
        } else {
            TaskClass::Unknown
        };
        (c, Some(missing.join(",")))
    } else if total_points >= 5 && active_signals >= 2 && has_non_burn {
        (TaskClass::SuspectedThrash, None)
    } else if total_points >= 3 {
        (TaskClass::Watch, None)
    } else {
        (TaskClass::Iterating, None)
    };

    let mut explanations = Vec::new();
    if repeat_fail_pts > 0 && !saw_edits_in_segment {
        explanations.push("no_edits".to_owned());
    }
    if let Some(reason) = &coverage_reason {
        explanations.push(format!("incomplete_coverage:{reason}"));
    }

    let module = best_edit
        .map(|r| r.module.clone())
        .or_else(|| best_restart.map(|(m, _)| m.clone()))
        .or_else(|| edit_modules.into_iter().next())
        .or_else(|| all_task_modules.into_iter().next())
        .unwrap_or_else(|| "unknown".to_owned());

    let active_turns = usage_complete.then_some(turns);
    let active_mins = usage_complete.then_some(active_minutes);
    let tok_opt = (usage_complete && saw_tokens).then_some(tokens_sum);

    let intervention = evaluate_intervention(
        class,
        &signals,
        coverage,
        policy,
        &InterventionContext::default(),
        active_turns,
        active_mins,
    );

    TaskReport {
        task_id: safe_task_id,
        task_link,
        class,
        points: total_points,
        signals,
        module,
        explanations,
        corroboration: corroboration.into_iter().collect(),
        failing_checks: failing_checks_set.into_iter().collect(),
        check_file_edits,
        active_turns,
        active_minutes: active_mins,
        tokens: tok_opt,
        intervention,
        coverage_reason,
    }
}

/// Compute 7-day churn hotspots and join with `suspected_thrash` tasks.
pub fn compute_hotspots(
    commits: &[HotspotCommit],
    tasks: &[TaskReport],
    worktree_conflicts: &[String],
    as_of_ms: i64,
    config: &PatchLoopConfig,
    coverage: &SourceCoverage,
) -> (Vec<HotspotReport>, HotspotsSummary) {
    let window_ms = i64::try_from(config.hotspots.window_days.max(1))
        .unwrap_or(7)
        .saturating_mul(86_400 * 1_000);
    let window_start = as_of_ms.saturating_sub(window_ms);

    // Build rename map from newest -> oldest so old paths fold into the latest name.
    let mut ordered: Vec<&HotspotCommit> = commits
        .iter()
        .filter(|c| {
            !c.is_merge && c.committed_at_ms > window_start && c.committed_at_ms <= as_of_ms
        })
        .collect();
    ordered.sort_by(|a, b| {
        b.committed_at_ms
            .cmp(&a.committed_at_ms)
            .then_with(|| a.commit_id.cmp(&b.commit_id))
    });

    let mut rename_to_latest: BTreeMap<String, String> = BTreeMap::new();
    let resolve = |path: &str, map: &BTreeMap<String, String>| -> String {
        let mut curr = sanitize_relative_path(path);
        for _ in 0..8 {
            if let Some(next) = map.get(&curr) {
                curr = next.clone();
            } else {
                break;
            }
        }
        curr
    };

    let mut skipped_bulk = 0usize;
    let mut file_commits: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut file_lines: BTreeMap<String, u64> = BTreeMap::new();
    let mut co_change: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut seen_commit_ids = BTreeSet::new();

    for commit in ordered {
        if !seen_commit_ids.insert(commit.commit_id.as_str()) {
            continue;
        }
        if commit.files.len() > MAX_HOTSPOT_FILES_PER_COMMIT {
            skipped_bulk += 1;
            continue;
        }
        // Record renames from this commit before resolving file entries.
        for f in &commit.files {
            if let Some(old) = f.renamed_from.as_deref() {
                let latest = resolve(&f.path, &rename_to_latest);
                let old_clean = sanitize_relative_path(old);
                if old_clean != latest && old_clean != "redacted-path" {
                    rename_to_latest.insert(old_clean, latest);
                }
            }
        }
        let mut touched_in_commit: BTreeSet<String> = BTreeSet::new();
        for f in &commit.files {
            if f.binary || f.vendored || f.generated {
                continue;
            }
            let resolved = resolve(&f.path, &rename_to_latest);
            if resolved == "redacted-path" || is_skipped_hotspot_path(&resolved) {
                continue;
            }
            file_commits
                .entry(resolved.clone())
                .or_default()
                .insert(commit.commit_id.clone());
            let delta = f.added.saturating_add(f.deleted);
            *file_lines.entry(resolved.clone()).or_default() += delta;
            touched_in_commit.insert(resolved);
        }
        let touched: Vec<String> = touched_in_commit.into_iter().collect();
        for i in 0..touched.len() {
            for j in (i + 1)..touched.len() {
                *co_change
                    .entry((touched[i].clone(), touched[j].clone()))
                    .or_default() += 1;
            }
        }
    }

    // Group suspected_thrash tasks by module.
    let mut thrash_by_module: BTreeMap<&str, Vec<&TaskReport>> = BTreeMap::new();
    for task in tasks {
        if task.class == TaskClass::SuspectedThrash {
            thrash_by_module
                .entry(task.module.as_str())
                .or_default()
                .push(task);
        }
    }

    let conflict_set: BTreeSet<String> = worktree_conflicts
        .iter()
        .map(|p| sanitize_relative_path(p))
        .collect();

    let mut ranked: Vec<HotspotReport> = file_commits
        .into_iter()
        .filter_map(|(path, cset)| {
            let count = cset.len();
            if count < config.hotspots.min_commits {
                return None;
            }
            let lines = file_lines.get(&path).copied().unwrap_or(0);
            let module = module_of(&path);
            let looping = thrash_by_module.get(module.as_str());
            let looping_count = looping.map_or(0, Vec::len);
            let architecture_candidate = looping_count >= 2;
            let mut hypotheses = Vec::new();
            if architecture_candidate {
                // Hypothesis 1: shared_contract (changes with one specific other file >= 50%)
                let mut best_partner: Option<(String, usize)> = None;
                for ((a, b), co_count) in &co_change {
                    let partner = if a == &path {
                        b
                    } else if b == &path {
                        a
                    } else {
                        continue;
                    };
                    if co_count.saturating_mul(2) >= count
                        && best_partner.as_ref().is_none_or(|(_, c)| *co_count > *c)
                    {
                        best_partner = Some((partner.clone(), *co_count));
                    }
                }
                if let Some((partner, co_count)) = best_partner {
                    hypotheses.push(HotspotHint {
                        kind: "shared_contract".to_owned(),
                        label: "hypothesis".to_owned(),
                        count: co_count,
                        detail: Some(format!("co-changed with {partner}")),
                    });
                }

                // Hypothesis 2: coupled_check (same check_key fails in >= 2 looping tasks)
                if let Some(loop_tasks) = looping {
                    let mut check_counts: BTreeMap<&str, usize> = BTreeMap::new();
                    for t in loop_tasks {
                        for ck in &t.failing_checks {
                            *check_counts.entry(ck.as_str()).or_default() += 1;
                        }
                    }
                    if let Some((ck, cc)) = check_counts
                        .into_iter()
                        .filter(|(_, c)| *c >= 2)
                        .max_by_key(|(k, c)| (*c, std::cmp::Reverse(*k)))
                    {
                        hypotheses.push(HotspotHint {
                            kind: "coupled_check".to_owned(),
                            label: "hypothesis".to_owned(),
                            count: cc,
                            detail: Some(format!("check {ck} failed in {cc} tasks")),
                        });
                    }
                }

                // Hypothesis 3: contention (predicted worktree conflicts name same file)
                if conflict_set.contains(&path) {
                    hypotheses.push(HotspotHint {
                        kind: "contention".to_owned(),
                        label: "hypothesis".to_owned(),
                        count: 1,
                        detail: Some("named in predicted worktree conflicts".to_owned()),
                    });
                }
            }
            Some(HotspotReport {
                path,
                module,
                commits: count,
                changed_lines: lines,
                architecture_candidate,
                looping_task_count: looping_count,
                hypotheses,
            })
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.commits
            .cmp(&a.commits)
            .then_with(|| b.changed_lines.cmp(&a.changed_lines))
            .then_with(|| a.path.cmp(&b.path))
    });
    ranked.truncate(config.hotspots.top);

    let meta = HotspotsSummary {
        window_days: config.hotspots.window_days,
        skipped_bulk_commits: skipped_bulk,
        skipped_commits_over_limit: coverage.limit_reached.is_some(),
        coverage: coverage.status,
        coverage_reason: coverage.reason.clone(),
        items: ranked.clone(),
    };
    (ranked, meta)
}

/// Pure, clock-free entrypoint producing `keel.patch-loops.report.v1`.
#[allow(clippy::too_many_arguments)]
pub fn classify_report(
    events: &[Event],
    coverage: &CoverageInput,
    commits: &[HotspotCommit],
    worktree_conflicts: &[String],
    as_of_ms: i64,
    config: &PatchLoopConfig,
    hmac_key: &[u8],
    policy: &InterventionPolicy,
) -> Report {
    let normalized = normalize_events(events);
    let mut by_task: BTreeMap<String, Vec<&Event>> = BTreeMap::new();
    for ev in &normalized {
        by_task.entry(ev.task_id.clone()).or_default().push(ev);
    }

    let mut totals = Totals::default();
    let mut tasks = Vec::with_capacity(by_task.len());
    for (task_id, task_events) in &by_task {
        let task = classify_task(
            task_id,
            task_events,
            coverage,
            config,
            as_of_ms,
            hmac_key,
            policy,
        );
        match task.class {
            TaskClass::Iterating => totals.iterating += 1,
            TaskClass::Watch => totals.watch += 1,
            TaskClass::SuspectedThrash => totals.suspected_thrash += 1,
            TaskClass::Unknown => totals.unknown += 1,
        }
        tasks.push(task);
    }

    let (hotspots, hotspots_meta) = compute_hotspots(
        commits,
        &tasks,
        worktree_conflicts,
        as_of_ms,
        config,
        &coverage.hotspots,
    );

    let mut cov_map = BTreeMap::new();
    cov_map.insert("edits".to_owned(), coverage.edits.status);
    cov_map.insert("checks".to_owned(), coverage.checks.status);
    cov_map.insert("usage".to_owned(), coverage.usage.status);
    cov_map.insert("lifecycle".to_owned(), coverage.lifecycle.status);
    cov_map.insert("hotspots".to_owned(), coverage.hotspots.status);

    let mut cov_details = BTreeMap::new();
    cov_details.insert("edits".to_owned(), coverage.edits.clone());
    cov_details.insert("checks".to_owned(), coverage.checks.clone());
    cov_details.insert("usage".to_owned(), coverage.usage.clone());
    cov_details.insert("lifecycle".to_owned(), coverage.lifecycle.clone());
    cov_details.insert("hotspots".to_owned(), coverage.hotspots.clone());

    let input_payload = json!({
        "events": normalized.iter().map(|e| {
            json!({
                "event_id": e.event_id,
                "task_id": e.task_id,
                "source": e.source,
                "observed_at_ms": e.observed_at_ms,
            })
        }).collect::<Vec<_>>(),
        "commits": commits.iter().map(|c| {
            json!({
                "commit_id": c.commit_id,
                "committed_at_ms": c.committed_at_ms,
            })
        }).collect::<Vec<_>>(),
        "as_of_ms": as_of_ms,
    });
    let input_sha256 = dispatch::sha256(&serde_json::to_vec(&input_payload).unwrap_or_default());

    Report {
        schema: REPORT_SCHEMA.to_owned(),
        as_of_ms,
        config_sha256: config.digest(),
        input_sha256,
        coverage: cov_map,
        coverage_details: cov_details,
        totals,
        tasks,
        hotspots,
        hotspots_meta,
    }
}

/// Redact a report for MCP output or external export (module labels or keyed digests, no paths).
pub fn redact_for_mcp(report: &Report, hmac_key: &[u8]) -> Value {
    let tasks: Vec<Value> = report
        .tasks
        .iter()
        .map(|t| {
            let safe_module = sanitize_label(&t.module);
            json!({
                "task_id_digest": keyed_sha256(hmac_key, t.task_id.as_bytes()),
                "task_link": t.task_link,
                "class": t.class,
                "points": t.points,
                "module": safe_module,
                "signals": t.signals.iter().map(|s| json!({
                    "id": s.id,
                    "count": s.count,
                    "threshold": s.threshold,
                    "points": s.points,
                    "evidence_count": s.evidence.len(),
                    "reason": s.reason,
                })).collect::<Vec<_>>(),
                "explanations": t.explanations,
                "corroboration": t.corroboration,
                "intervention": {
                    "eligible": t.intervention.eligible,
                    "taken": t.intervention.taken,
                    "reason": t.intervention.reason,
                },
                "coverage_reason": t.coverage_reason,
            })
        })
        .collect();
    let hotspots: Vec<Value> = report
        .hotspots
        .iter()
        .map(|h| {
            json!({
                "path_digest": keyed_sha256(hmac_key, h.path.as_bytes()),
                "module": sanitize_label(&h.module),
                "commits": h.commits,
                "changed_lines": h.changed_lines,
                "architecture_candidate": h.architecture_candidate,
                "looping_task_count": h.looping_task_count,
                "hypotheses": h.hypotheses.iter().map(|hint| json!({
                    "kind": hint.kind,
                    "label": hint.label,
                    "count": hint.count,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "schema": report.schema,
        "as_of_ms": report.as_of_ms,
        "config_sha256": report.config_sha256,
        "input_sha256": report.input_sha256,
        "coverage": report.coverage,
        "totals": report.totals,
        "tasks": tasks,
        "hotspots": hotspots,
        "hotspots_meta": {
            "window_days": report.hotspots_meta.window_days,
            "skipped_bulk_commits": report.hotspots_meta.skipped_bulk_commits,
            "skipped_commits_over_limit": report.hotspots_meta.skipped_commits_over_limit,
            "coverage": report.hotspots_meta.coverage,
            "coverage_reason": report.hotspots_meta.coverage_reason,
        },
        "redacted_for": "mcp",
    })
}

/// Proposal-only Pin-to-Eval regression preview compatible with Spec 33 `retro.pin_trace`.
/// Stores keyed digests and normalized labels only; never modifies any file or harness.
pub fn pin_to_eval_preview(
    task: &TaskReport,
    human_label: &str,
    cause: Option<&str>,
    hmac_key: &[u8],
) -> Result<Value> {
    ensure!(
        matches!(human_label, "confirmed_thrash" | "legitimate"),
        "human_label must be confirmed_thrash or legitimate"
    );
    let safe_cause = cause.map(sanitize_label);
    let task_digest = keyed_sha256(hmac_key, task.task_id.as_bytes());
    let signal_summary: Vec<Value> = task
        .signals
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "count": s.count,
                "points": s.points,
            })
        })
        .collect();
    Ok(json!({
        "schema": PIN_PREVIEW_SCHEMA,
        "action": "retro.pin_trace",
        "is_proposal": true,
        "dry_run": true,
        "applied": false,
        "id": task_digest,
        "human_label": human_label,
        "classifier_class": task.class,
        "module": sanitize_label(&task.module),
        "cause": safe_cause,
        "points": task.points,
        "signals": signal_summary,
        "failing_checks": task.failing_checks.iter().map(|c| sanitize_label(c)).collect::<Vec<_>>(),
    }))
}

/// Read `.gitattributes` entries marking `vendored` or `generated` or `binary`.
fn read_gitattribute_skips(repo_path: &Path) -> Vec<(String, bool, bool, bool)> {
    let attr_path = repo_path.join(".gitattributes");
    let Ok(bytes) = managed_fs::read_prefix(&attr_path, 64 * 1024) else {
        return Vec::new();
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(pattern) = parts.next() else {
            continue;
        };
        let mut binary = false;
        let mut vendored = false;
        let mut generated = false;
        for attr in parts {
            match attr {
                "binary" | "-diff" => binary = true,
                "linguist-vendored" | "linguist-vendored=true" | "vendored" => vendored = true,
                "linguist-generated" | "linguist-generated=true" | "generated" => generated = true,
                _ => {}
            }
        }
        if binary || vendored || generated {
            rules.push((pattern.to_owned(), binary, vendored, generated));
        }
    }
    rules
}

fn match_attr_pattern(pattern: &str, path: &str) -> bool {
    let pat = pattern.trim_start_matches('/');
    if let Some(suffix) = pat.strip_prefix('*') {
        path.ends_with(suffix)
    } else if let Some(prefix) = pat.strip_suffix("/**") {
        path.starts_with(prefix)
    } else if let Some(prefix) = pat.strip_suffix('*') {
        path.starts_with(prefix)
    } else {
        path == pat || path.ends_with(&format!("/{pat}"))
    }
}

/// Bounded read-only Git history scan for churn hotspots (stops at 5,000 commits or 2 s).
pub fn scan_git_hotspots(
    repo_path: &Path,
    as_of_ms: i64,
    config: &PatchLoopConfig,
) -> (Vec<HotspotCommit>, SourceCoverage) {
    let started = Instant::now();
    let deadline = Duration::from_millis(MAX_HOTSPOT_DURATION_MS);
    let window_secs = (config.hotspots.window_days.max(1)).saturating_mul(86_400);
    let as_of_secs = as_of_ms.div_euclid(1_000);
    let since_secs = as_of_secs.saturating_sub(window_secs as i64);

    let attrs = read_gitattribute_skips(repo_path);
    let mut cmd = ProcessCommand::new("git");
    cmd.arg("-C")
        .arg(repo_path)
        .args([
            "log",
            "--no-merges",
            "--find-renames",
            "--numstat",
            "--format=__KEEL_COMMIT__%H%x1f%ct",
            &format!("--since={since_secs}"),
            &format!("--until={as_of_secs}"),
            &format!("-n{}", MAX_HOTSPOT_COMMITS + 1),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let Ok(output) = cmd.output() else {
        return (Vec::new(), SourceCoverage::missing("git_unavailable"));
    };
    if !output.status.success() {
        return (Vec::new(), SourceCoverage::missing("git_log_failed"));
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut commits: Vec<HotspotCommit> = Vec::new();
    let mut current: Option<HotspotCommit> = None;
    let mut hit_limit = false;

    for line in text.lines() {
        if started.elapsed() >= deadline {
            hit_limit = true;
            break;
        }
        if let Some(rest) = line.strip_prefix("__KEEL_COMMIT__") {
            if let Some(done) = current.take() {
                commits.push(done);
            }
            if commits.len() >= MAX_HOTSPOT_COMMITS {
                hit_limit = true;
                break;
            }
            if let Some((hash, ts_str)) = rest.split_once('\x1f') {
                let ts_ms = ts_str.parse::<i64>().unwrap_or(0).saturating_mul(1_000);
                current = Some(HotspotCommit {
                    commit_id: hash.to_owned(),
                    committed_at_ms: ts_ms,
                    is_merge: false,
                    files: Vec::new(),
                });
            }
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let Some(commit) = current.as_mut() else {
            continue;
        };
        let mut fields = line.split('\t');
        let (Some(add_s), Some(del_s), Some(raw_path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let binary = add_s == "-" || del_s == "-";
        let added = add_s.parse::<u64>().unwrap_or(0);
        let deleted = del_s.parse::<u64>().unwrap_or(0);
        let (renamed_from, path) = parse_numstat_rename(raw_path);
        let mut attr_binary = binary;
        let mut attr_vendored = false;
        let mut attr_generated = false;
        for (pat, b, v, g) in &attrs {
            if match_attr_pattern(pat, &path) {
                attr_binary |= *b;
                attr_vendored |= *v;
                attr_generated |= *g;
            }
        }
        commit.files.push(HotspotFileChange {
            path,
            renamed_from,
            added,
            deleted,
            binary: attr_binary,
            vendored: attr_vendored,
            generated: attr_generated,
        });
    }
    if let Some(done) = current.take()
        && commits.len() < MAX_HOTSPOT_COMMITS
    {
        commits.push(done);
    }

    let coverage = if hit_limit {
        SourceCoverage::partial(
            if started.elapsed() >= deadline {
                "duration_limit_reached"
            } else {
                "commit_limit_reached"
            },
            Some(MAX_HOTSPOT_COMMITS),
        )
    } else {
        SourceCoverage {
            status: CoverageStatus::Observed,
            reason: None,
            range_start_ms: Some(since_secs.saturating_mul(1_000)),
            range_end_ms: Some(as_of_ms),
            limit_reached: None,
        }
    };
    (commits, coverage)
}

/// Parse git `--numstat` rename strings such as `a/{old.rs => new.rs}` or `old.rs => new.rs`.
fn parse_numstat_rename(raw: &str) -> (Option<String>, String) {
    if let (Some(open), Some(close)) = (raw.find('{'), raw.find('}'))
        && open < close
        && let Some((old_mid, new_mid)) = raw[open + 1..close].split_once(" => ")
    {
        let prefix = &raw[..open];
        let suffix = &raw[close + 1..];
        let old = format!("{prefix}{old_mid}{suffix}").replace("//", "/");
        let new = format!("{prefix}{new_mid}{suffix}").replace("//", "/");
        return (Some(old), new);
    }
    if let Some((old, new)) = raw.split_once(" => ") {
        return (Some(old.to_owned()), new.to_owned());
    }
    (None, raw.to_owned())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LabeledCase {
    pub id: String,
    pub group: String,
    pub expected_label: String,
    #[serde(default)]
    pub events: Vec<Event>,
    #[serde(default)]
    pub coverage: CoverageInput,
    #[serde(default)]
    pub as_of_ms: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct ReplaySummary {
    pub total: usize,
    pub true_positives: usize,
    pub false_positives: usize,
    pub false_negatives: usize,
    pub true_negatives: usize,
    pub watch_on_legitimate: usize,
    pub honesty_violations: usize,
    pub precision_pct: u64,
    pub recall_pct: u64,
    pub per_group_recall_pct: BTreeMap<String, u64>,
    pub per_case_class: BTreeMap<String, TaskClass>,
    pub config_sha256: String,
}

/// Replay labeled fixture/calibration cases offline against `config`.
pub fn replay_labeled(
    cases: &[LabeledCase],
    config: &PatchLoopConfig,
    hmac_key: &[u8],
) -> ReplaySummary {
    let policy = InterventionPolicy::default();
    let mut tp = 0usize;
    let mut fp = 0usize;
    let mut fn_count = 0usize;
    let mut tn = 0usize;
    let mut watch_on_legit = 0usize;
    let mut honesty_violations = 0usize;
    let mut group_pos: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut per_case_class = BTreeMap::new();

    for case in cases {
        let report = classify_report(
            &case.events,
            &case.coverage,
            &[],
            &[],
            case.as_of_ms,
            config,
            hmac_key,
            &policy,
        );
        let predicted = report.tasks.first().map_or(TaskClass::Unknown, |t| t.class);
        per_case_class.insert(case.id.clone(), predicted);

        let is_positive = case.expected_label == "suspected_thrash";
        let pred_positive = predicted == TaskClass::SuspectedThrash;
        match (is_positive, pred_positive) {
            (true, true) => tp += 1,
            (false, true) => fp += 1,
            (true, false) => fn_count += 1,
            (false, false) => tn += 1,
        }
        if is_positive {
            let entry = group_pos.entry(case.group.clone()).or_insert((0, 0));
            entry.1 += 1;
            if pred_positive {
                entry.0 += 1;
            }
        }
        if matches!(case.expected_label.as_str(), "iterating" | "legitimate")
            && predicted == TaskClass::Watch
        {
            watch_on_legit += 1;
        }
        if case.expected_label == "unknown_or_watch"
            && matches!(predicted, TaskClass::Iterating | TaskClass::SuspectedThrash)
        {
            honesty_violations += 1;
        }
    }

    let pct = |num: usize, den: usize| -> u64 {
        if den == 0 {
            100
        } else {
            ((num as u128 * 100) / den as u128) as u64
        }
    };
    let per_group_recall_pct = group_pos
        .into_iter()
        .map(|(g, (hit, total))| (g, pct(hit, total)))
        .collect();

    ReplaySummary {
        total: cases.len(),
        true_positives: tp,
        false_positives: fp,
        false_negatives: fn_count,
        true_negatives: tn,
        watch_on_legitimate: watch_on_legit,
        honesty_violations,
        precision_pct: pct(tp, tp + fp),
        recall_pct: pct(tp, tp + fn_count),
        per_group_recall_pct,
        per_case_class,
        config_sha256: config.digest(),
    }
}

/// Read-only local collector returning a valid `keel.patch-loops.report.v1` report.
pub fn collect_report(repo_path: Option<&Path>, as_of_ms: i64, config: &PatchLoopConfig) -> Report {
    let key = b"keel-local-patch-loop-key";
    let (commits, hotspot_cov) = match repo_path {
        Some(path) => scan_git_hotspots(path, as_of_ms, config),
        None => (
            Vec::new(),
            SourceCoverage::missing("no_repository_selected"),
        ),
    };
    let coverage = CoverageInput {
        edits: SourceCoverage::missing("local_edit_ledger_not_configured"),
        checks: SourceCoverage::missing("local_check_ledger_not_configured"),
        usage: SourceCoverage::missing("usage_missing"),
        lifecycle: SourceCoverage::missing("lifecycle_missing"),
        hotspots: hotspot_cov,
    };
    classify_report(
        &[],
        &coverage,
        &commits,
        &[],
        as_of_ms,
        config,
        key,
        &InterventionPolicy::default(),
    )
}

#[derive(Args)]
pub struct Options {
    #[command(subcommand)]
    pub command: Option<Command>,
    /// Filter report to one project label.
    #[arg(long)]
    pub project: Option<String>,
    /// Repository path to scan for 7-day churn hotspots.
    #[arg(long)]
    pub repo: Option<PathBuf>,
    /// Explicit evaluation time (RFC 3339 UTC timestamp or epoch milliseconds).
    #[arg(long)]
    pub as_of: Option<String>,
    /// Print structured JSON (`keel.patch-loops.report.v1`).
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum Command {
    /// Replay labeled event fixtures offline against the detector rules.
    Replay {
        /// Path to a JSON file containing an array of labeled cases.
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

impl Options {
    pub fn json_requested(&self) -> bool {
        self.json || matches!(self.command, Some(Command::Replay { json: true, .. }))
    }
}

fn parse_as_of_ms(raw: Option<&str>) -> Result<i64> {
    let Some(s) = raw else {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .context("system clock before unix epoch")?
            .as_secs();
        return Ok(i64::try_from(secs).unwrap_or(0).saturating_mul(1_000));
    };
    if let Ok(ms) = s.parse::<i64>() {
        return Ok(ms);
    }
    // Parse RFC 3339 `YYYY-MM-DDTHH:MM:SSZ` or offset via simple helper.
    parse_rfc3339_ms(s).context("invalid --as-of timestamp (use RFC 3339 or epoch ms)")
}

/// Parse a subset of RFC 3339 timestamps (date + time + Z or ±HH:MM) into UTC epoch ms.
pub fn parse_rfc3339_ms(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't') {
        return None;
    }
    let num = |s: usize, e: usize| text.get(s..e)?.parse::<i64>().ok();
    let year = num(0, 4)?;
    let month = num(5, 7)?;
    let day = num(8, 10)?;
    let hour = num(11, 13)?;
    let min = num(14, 16)?;
    let sec = num(17, 19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let mut rest = text.get(19..)?;
    let mut millis = 0i64;
    if let Some(frac) = rest.strip_prefix('.') {
        let digits = frac.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > 9 {
            return None;
        }
        let frac_str = &frac[..digits];
        let mut ms_chars = frac_str.chars().take(3).collect::<String>();
        while ms_chars.len() < 3 {
            ms_chars.push('0');
        }
        millis = ms_chars.parse::<i64>().ok()?;
        rest = &frac[digits..];
    }
    let offset_secs = if rest == "Z" || rest == "z" {
        0i64
    } else if rest.len() == 6 && rest.as_bytes()[3] == b':' {
        let sign = match rest.as_bytes()[0] {
            b'+' => 1i64,
            b'-' => -1i64,
            _ => return None,
        };
        let oh = rest.get(1..3)?.parse::<i64>().ok()?;
        let om = rest.get(4..6)?.parse::<i64>().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };

    // Days from civil date (Howard Hinnant's algorithm, pure integer arithmetic).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    let utc_secs = days * 86_400 + hour * 3_600 + min * 60 + sec - offset_secs;
    Some(utc_secs * 1_000 + millis)
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let config = PatchLoopConfig::default();
    match options.command {
        Some(Command::Replay { input, json }) => {
            let bytes = managed_fs::read_prefix(&input, MAX_REPLAY_BYTES + 1)?;
            ensure!(
                bytes.len() <= MAX_REPLAY_BYTES,
                "replay input exceeds {} bytes",
                MAX_REPLAY_BYTES
            );
            let cases: Vec<LabeledCase> =
                serde_json::from_slice(&bytes).context("invalid replay fixture JSON")?;
            let summary = replay_labeled(&cases, &config, b"keel-replay-fixture-key");
            if json || options.json {
                crate::json(out, &summary)?;
            } else {
                writeln!(
                    out,
                    "Replay: {} cases  TP={} FP={} FN={} TN={}  precision={}% recall={}%",
                    summary.total,
                    summary.true_positives,
                    summary.false_positives,
                    summary.false_negatives,
                    summary.true_negatives,
                    summary.precision_pct,
                    summary.recall_pct
                )?;
            }
            Ok(ExitCode::SUCCESS)
        }
        None => {
            let as_of_ms = parse_as_of_ms(options.as_of.as_deref())?;
            let report = collect_report(options.repo.as_deref(), as_of_ms, &config);
            if options.json {
                crate::json(out, &report)?;
            } else {
                writeln!(
                    out,
                    "Patch loops ({})  iterating={} watch={} suspected_thrash={} unknown={}",
                    report.schema,
                    report.totals.iterating,
                    report.totals.watch,
                    report.totals.suspected_thrash,
                    report.totals.unknown
                )?;
                if !report.hotspots.is_empty() {
                    writeln!(out, "Hotspots (top {}):", report.hotspots.len())?;
                    for h in &report.hotspots {
                        let tag = if h.architecture_candidate {
                            " [architecture_candidate]"
                        } else {
                            ""
                        };
                        writeln!(
                            out,
                            "  - {} ({} commits, {} lines){tag}",
                            h.path, h.commits, h.changed_lines
                        )?;
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}
