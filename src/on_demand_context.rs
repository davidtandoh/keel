//! Spec 53: On-demand context and context efficiency.
//!
//! Built directly on top of Spec 56 (`crate::context_hub::retrieval`) per owner
//! decision #5: lookup and read reuse Spec 56's pinned snapshot, canonical slice
//! resolver, grant/supersession/secret gates and `0o600` receipt contract.
//!
//! Provides:
//! - Small stable core (L0) and scoped rule (L1) budget checks.
//! - Cacheable prefix ordering, byte/ratio measurement, segment diffs and
//!   volatile-content scanning.
//! - Bounded Context Hub lookup (`answered` / `abstained` / `denied` /
//!   `unavailable` / `budget_exhausted`) and paragraph-bounded read.
//! - Normalized non-overlapping usage math and `keel.context.report.v1` metrics.
//! - Deterministic paired evaluation harness with task-level cluster bootstrap
//!   and honest abstention/insufficient-evidence reporting.
//! - Read-only Studio summary loader (`$KEEL_EVIDENCE_DIR/on-demand-context/*.json`).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::context_hub::Role;
use crate::context_hub::retrieval::{
    self, HARD_MAX_TOKENS as SPEC56_HARD_MAX_TOKENS, QueryInput, ResolveOptions,
};
use crate::dispatch::sha256;
use crate::effectiveness::{collect_summary_reports, valid_id};
use crate::local_file::{read_text, reject_secrets};

pub const REPORT_SCHEMA: &str = "keel.context.report.v1";
pub const SUMMARY_SCHEMA: &str = "keel.on-demand-context.summary.v1";
pub const RENDERER_VERSION: &str = "keel.prefix.v1";
pub const TRUST_LABEL: &str = "untrusted_content";
pub const VOLATILE_BOUNDARY_MARKER: &str = "--- context.volatile_boundary ---";

pub const CORE_MAX_LINES: usize = 100;
pub const CORE_MAX_BYTES: usize = 12_288;
pub const CORE_MAX_ESTIMATED_TOKENS: u64 = 3_072;
pub const SCOPED_RULE_MAX_ESTIMATED_TOKENS: u64 = 1_500;
pub const LARGE_OUTPUT_THRESHOLD_BYTES: usize = 16 * 1024;

pub const LOOKUP_DEFAULT_MAX_TOKENS: u64 = 400;
pub const LOOKUP_HARD_MAX_TOKENS: u64 = 800;
pub const READ_DEFAULT_MAX_TOKENS: u64 = 1_200;
pub const READ_HARD_MAX_TOKENS: u64 = 4_000;
pub const TASK_DEFAULT_MAX_TOKENS: u64 = 8_000;
pub const MAX_LOOKUP_POINTERS: usize = 3;

pub const EVAL_MIN_TASKS: usize = 20;
pub const EVAL_MIN_PAIRS_PER_TASK: usize = 3;
const EVAL_BOOTSTRAP_ITERS: usize = 2_000;
const EVAL_BOOTSTRAP_SEED: u64 = 0x53_50_45_43_35_33_00_01;

const MAX_CORE_FILE_BYTES: usize = 256 * 1024;
const MAX_INPUT_FILE_BYTES: usize = 1024 * 1024;
const MAX_EVIDENCE_FILES: usize = 32;
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "how", "in", "is", "it", "of",
    "on", "or", "that", "the", "this", "to", "what", "when", "where", "which", "who", "with",
];

/// Deterministic Spec 53 / Spec 56 token estimate: `ceil(UTF-8 bytes / 4)`.
pub fn estimate_tokens(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(4)
}

/// Normalize CRLF/CR line endings to LF for byte-stable prefix rendering.
pub fn normalize_line_endings(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let normalized = normalize_line_endings(text);
    normalized.lines().count()
}

// ------------------------------------------------------------------ Core & scoped budgets

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreSection {
    pub id: String,
    pub label: String,
    pub content: String,
    #[serde(default)]
    pub is_mandatory_control: bool,
    #[serde(default)]
    pub imported_from: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreBudgetConfig {
    pub max_lines: usize,
    pub max_bytes: usize,
    #[serde(default)]
    pub required_controls: Vec<String>,
    #[serde(default)]
    pub volatile_exemptions: Vec<String>,
}

impl Default for CoreBudgetConfig {
    fn default() -> Self {
        Self {
            max_lines: CORE_MAX_LINES,
            max_bytes: CORE_MAX_BYTES,
            required_controls: Vec::new(),
            volatile_exemptions: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreSectionUsage {
    pub id: String,
    pub label: String,
    pub lines: usize,
    pub bytes: usize,
    pub estimated_tokens: u64,
    pub is_mandatory_control: bool,
    pub imported: bool,
    pub volatile_findings: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreBudgetReport {
    pub token_estimate_label: &'static str,
    pub total_lines: usize,
    pub max_lines: usize,
    pub total_bytes: usize,
    pub max_bytes: usize,
    pub estimated_tokens: u64,
    pub max_estimated_tokens: u64,
    pub over_line_limit: bool,
    pub over_byte_limit: bool,
    pub within_budget: bool,
    pub passed: bool,
    pub sections: Vec<CoreSectionUsage>,
    pub over_budget_sections: Vec<String>,
    pub missing_mandatory_controls: Vec<String>,
    pub volatile_findings: Vec<VolatileFinding>,
}

/// Evaluate total L0 core budget across all operator-controlled sections and imports.
/// Splitting one file into many never increases available budget.
pub fn check_core_budget(sections: &[CoreSection], config: &CoreBudgetConfig) -> CoreBudgetReport {
    let mut ordered: Vec<&CoreSection> = sections.iter().collect();
    ordered.sort_by(|a, b| a.id.as_bytes().cmp(b.id.as_bytes()));

    let mut total_lines = 0usize;
    let mut total_bytes = 0usize;
    let mut usage = Vec::with_capacity(ordered.len());
    let mut over_budget_sections = Vec::new();
    let mut volatile_findings = Vec::new();
    let mut present_controls = BTreeSet::new();
    let mut running_lines = 0usize;
    let mut running_bytes = 0usize;

    for section in ordered {
        let normalized = normalize_line_endings(&section.content);
        let lines = count_lines(&normalized);
        let bytes = normalized.len();
        let est = estimate_tokens(bytes);
        let findings = scan_volatile_content(&normalized, &config.volatile_exemptions);
        let finding_count = findings.len();
        for mut finding in findings {
            finding.segment = section.id.clone();
            volatile_findings.push(finding);
        }
        if section.is_mandatory_control {
            present_controls.insert(section.id.as_str());
        }
        running_lines += lines;
        running_bytes += bytes;
        if running_lines > config.max_lines
            || running_bytes > config.max_bytes
            || bytes > config.max_bytes
            || lines > config.max_lines
        {
            over_budget_sections.push(section.id.clone());
        }
        total_lines += lines;
        total_bytes += bytes;
        usage.push(CoreSectionUsage {
            id: section.id.clone(),
            label: section.label.clone(),
            lines,
            bytes,
            estimated_tokens: est,
            is_mandatory_control: section.is_mandatory_control,
            imported: section.imported_from.is_some(),
            volatile_findings: finding_count,
        });
    }

    let missing_mandatory_controls: Vec<String> = config
        .required_controls
        .iter()
        .filter(|ctrl| {
            !present_controls.contains(ctrl.as_str())
                && !sections.iter().any(|s| {
                    s.is_mandatory_control
                        && (s.label == **ctrl || s.content.contains(ctrl.as_str()))
                })
        })
        .cloned()
        .collect();

    let over_line_limit = total_lines > config.max_lines;
    let over_byte_limit = total_bytes > config.max_bytes;
    let within_budget = !over_line_limit && !over_byte_limit;
    let passed = within_budget && missing_mandatory_controls.is_empty();

    CoreBudgetReport {
        token_estimate_label: "estimated",
        total_lines,
        max_lines: config.max_lines,
        total_bytes,
        max_bytes: config.max_bytes,
        estimated_tokens: estimate_tokens(total_bytes),
        max_estimated_tokens: estimate_tokens(config.max_bytes),
        over_line_limit,
        over_byte_limit,
        within_budget,
        passed,
        sections: usage,
        over_budget_sections,
        missing_mandatory_controls,
        volatile_findings,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedRuleReport {
    pub id: String,
    pub bytes: usize,
    pub estimated_tokens: u64,
    pub max_estimated_tokens: u64,
    pub within_budget: bool,
}

/// Check an L1 scoped rule against the Spec 53 estimated token cap (default 1,500).
pub fn check_scoped_rule_budget(id: &str, content: &str, max_tokens: u64) -> ScopedRuleReport {
    let bytes = normalize_line_endings(content).len();
    let est = estimate_tokens(bytes);
    ScopedRuleReport {
        id: id.to_owned(),
        bytes,
        estimated_tokens: est,
        max_estimated_tokens: max_tokens,
        within_budget: est <= max_tokens,
    }
}

/// Read core instruction files from disk with bounded reads and secret checks.
pub fn load_core_sections(paths: &[PathBuf]) -> Result<Vec<CoreSection>> {
    let mut sections = Vec::with_capacity(paths.len());
    for (idx, path) in paths.iter().enumerate() {
        let content = read_text(path, MAX_CORE_FILE_BYTES)
            .with_context(|| format!("failed to read core file #{}", idx + 1))?;
        reject_secrets(&content).context("core file failed secret scan")?;
        let label = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("core")
            .to_owned();
        let id = format!("core-{idx:02}-{label}");
        sections.push(CoreSection {
            id,
            label,
            content,
            is_mandatory_control: false,
            imported_from: (idx > 0).then(|| "imported".to_owned()),
        });
    }
    Ok(sections)
}

// ------------------------------------------------------------------ Volatile content scan

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolatileFinding {
    pub segment: String,
    pub kind: &'static str,
    pub line: usize,
    pub excerpt_digest: String,
}

fn is_hex_byte(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

fn has_iso_timestamp(line: &str) -> bool {
    let b = line.as_bytes();
    if b.len() < 19 {
        return false;
    }
    for i in 0..=b.len() - 19 {
        let s = &b[i..i + 19];
        if s[0..4].iter().all(u8::is_ascii_digit)
            && s[4] == b'-'
            && s[5..7].iter().all(u8::is_ascii_digit)
            && s[7] == b'-'
            && s[8..10].iter().all(u8::is_ascii_digit)
            && (s[10] == b'T' || s[10] == b' ')
            && s[11..13].iter().all(u8::is_ascii_digit)
            && s[13] == b':'
            && s[14..16].iter().all(u8::is_ascii_digit)
            && s[16] == b':'
            && s[17..19].iter().all(u8::is_ascii_digit)
        {
            return true;
        }
    }
    false
}

fn has_uuid(line: &str) -> bool {
    let b = line.as_bytes();
    if b.len() < 36 {
        return false;
    }
    for i in 0..=b.len() - 36 {
        let s = &b[i..i + 36];
        let before_ok = i == 0 || !is_hex_byte(b[i - 1]);
        let after_ok = i + 36 == b.len() || !is_hex_byte(b[i + 36]);
        if before_ok
            && after_ok
            && s[8] == b'-'
            && s[13] == b'-'
            && s[18] == b'-'
            && s[23] == b'-'
            && s.iter()
                .enumerate()
                .all(|(pos, ch)| matches!(pos, 8 | 13 | 18 | 23) || is_hex_byte(*ch))
        {
            return true;
        }
    }
    false
}

fn has_commit_hash(line: &str) -> bool {
    for token in line.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-') {
        let len = token.len();
        if (len == 40 || len == 64)
            && token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && token.bytes().any(|b| b.is_ascii_digit())
            && token.bytes().any(|b| (b'a'..=b'f').contains(&b))
        {
            return true;
        }
    }
    false
}

fn has_absolute_path(line: &str) -> bool {
    for prefix in ["/Users/", "/home/", "/var/", "/tmp/", "/opt/", "/private/"] {
        if let Some(pos) = line.find(prefix) {
            let prev = pos.checked_sub(1).and_then(|i| line.as_bytes().get(i));
            if prev.is_none_or(|b| matches!(b, b' ' | b'\t' | b'"' | b'\'' | b'(' | b'=' | b':')) {
                return true;
            }
        }
    }
    let bytes = line.as_bytes();
    for i in 0..bytes.len().saturating_sub(2) {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
        {
            let prev = i.checked_sub(1).and_then(|p| bytes.get(p));
            if prev.is_none_or(|b| matches!(b, b' ' | b'\t' | b'"' | b'\'' | b'(' | b'=')) {
                return true;
            }
        }
    }
    false
}

fn has_live_counter(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    for key in [
        "counter=",
        "counter:",
        "turn=",
        "turn_id=",
        "pid=",
        "uptime=",
        "attempt=",
        "session_id=",
    ] {
        if let Some(idx) = lower.find(key) {
            let rest = lower[idx + key.len()..].trim_start();
            if rest.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

/// Scan a prefix candidate for volatile content (timestamps, UUIDs, commit
/// hashes, absolute paths, live counters). Never echoes raw values — stores
/// digests only.
pub fn scan_volatile_content(text: &str, exemptions: &[String]) -> Vec<VolatileFinding> {
    let normalized = normalize_line_endings(text);
    let mut findings = Vec::new();
    for (idx, line) in normalized.lines().enumerate() {
        if exemptions
            .iter()
            .any(|ex| !ex.is_empty() && line.contains(ex.as_str()))
        {
            continue;
        }
        let digest = sha256(line.as_bytes())[..16].to_owned();
        let line_no = idx + 1;
        for (cond, kind) in [
            (has_iso_timestamp(line), "timestamp"),
            (has_uuid(line), "uuid"),
            (has_commit_hash(line), "commit_hash"),
            (has_absolute_path(line), "absolute_path"),
            (has_live_counter(line), "live_counter"),
        ] {
            if cond {
                findings.push(VolatileFinding {
                    segment: String::new(),
                    kind,
                    line: line_no,
                    excerpt_digest: digest.clone(),
                });
            }
        }
    }
    findings
}

// ------------------------------------------------------------------ Prefix ordering & measurement

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptSegmentKind {
    ToolDefinitions,
    HarnessSystem,
    CoreRules,
    ProjectPointers,
    TaskText,
    OnDemandLookup,
    ConversationTurn,
}

impl PromptSegmentKind {
    pub fn rank(self) -> u8 {
        match self {
            Self::ToolDefinitions => 0,
            Self::HarnessSystem => 1,
            Self::CoreRules => 2,
            Self::ProjectPointers => 3,
            Self::TaskText => 4,
            Self::OnDemandLookup => 5,
            Self::ConversationTurn => 6,
        }
    }

    pub fn is_stable_prefix(self) -> bool {
        self.rank() <= 3
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ToolDefinitions => "tool_definitions",
            Self::HarnessSystem => "harness_system",
            Self::CoreRules => "core_rules",
            Self::ProjectPointers => "project_pointers",
            Self::TaskText => "task_text",
            Self::OnDemandLookup => "on_demand_lookup",
            Self::ConversationTurn => "conversation_turn",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSegment {
    pub kind: PromptSegmentKind,
    pub id: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OrderedPromptReport {
    pub renderer_version: &'static str,
    pub rendered_prefix: String,
    pub rendered_variable: String,
    pub prefix_bytes: usize,
    pub variable_bytes: usize,
    pub total_bytes: usize,
    pub prefix_estimated_tokens: u64,
    pub variable_estimated_tokens: u64,
    pub cacheable_prefix_ratio: Option<f64>,
    pub prefix_digest: String,
    pub segment_digests: BTreeMap<String, String>,
    pub volatile_findings: Vec<VolatileFinding>,
    pub misplaced_segments: Vec<String>,
}

/// Order stable prefix segments strictly before the volatile boundary and
/// variable/on-demand segments strictly after it. Input order never affects
/// the rendered prefix bytes.
pub fn render_ordered_prompt(
    segments: &[PromptSegment],
    exemptions: &[String],
) -> OrderedPromptReport {
    let mut prefix: Vec<&PromptSegment> = Vec::new();
    let mut variable: Vec<&PromptSegment> = Vec::new();
    let misplaced_segments = Vec::new();

    for seg in segments {
        if seg.kind.is_stable_prefix() {
            prefix.push(seg);
        } else {
            variable.push(seg);
        }
    }
    let sort_key = |a: &&PromptSegment, b: &&PromptSegment| {
        a.kind
            .rank()
            .cmp(&b.kind.rank())
            .then_with(|| a.id.as_bytes().cmp(b.id.as_bytes()))
    };
    prefix.sort_by(sort_key);
    variable.sort_by(sort_key);

    let mut rendered_prefix = String::new();
    let mut segment_digests = BTreeMap::new();
    let mut volatile_findings = Vec::new();

    for seg in &prefix {
        let norm = normalize_line_endings(&seg.content);
        let key = format!("{}:{}", seg.kind.as_str(), seg.id);
        let digest = sha256(norm.as_bytes());
        for mut finding in scan_volatile_content(&norm, exemptions) {
            finding.segment = key.clone();
            volatile_findings.push(finding);
        }
        segment_digests.insert(key.clone(), digest);
        rendered_prefix.push_str(&format!("## [{key}]\n{norm}"));
        if !norm.ends_with('\n') {
            rendered_prefix.push('\n');
        }
    }

    let mut rendered_variable = String::new();
    for seg in &variable {
        let norm = normalize_line_endings(&seg.content);
        let key = format!("{}:{}", seg.kind.as_str(), seg.id);
        rendered_variable.push_str(&format!("## [{key}]\n{norm}"));
        if !norm.ends_with('\n') {
            rendered_variable.push('\n');
        }
    }

    let prefix_bytes = rendered_prefix.len();
    let variable_bytes = rendered_variable.len();
    let total_bytes = prefix_bytes + variable_bytes;
    let ratio = (total_bytes > 0).then(|| prefix_bytes as f64 / total_bytes as f64);
    let prefix_digest = sha256(rendered_prefix.as_bytes());

    OrderedPromptReport {
        renderer_version: RENDERER_VERSION,
        rendered_prefix,
        rendered_variable,
        prefix_bytes,
        variable_bytes,
        total_bytes,
        prefix_estimated_tokens: estimate_tokens(prefix_bytes),
        variable_estimated_tokens: estimate_tokens(variable_bytes),
        cacheable_prefix_ratio: ratio,
        prefix_digest,
        segment_digests,
        volatile_findings,
        misplaced_segments,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrefixDiffReport {
    pub changed: bool,
    pub prefix_byte_delta: i64,
    pub variable_byte_delta: i64,
    pub ratio_delta: Option<f64>,
    pub changed_segments: Vec<String>,
}

/// Compare two ordered prompt renders and name every changed prefix segment.
pub fn diff_prefix(prev: &OrderedPromptReport, next: &OrderedPromptReport) -> PrefixDiffReport {
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    keys.extend(prev.segment_digests.keys().map(String::as_str));
    keys.extend(next.segment_digests.keys().map(String::as_str));
    let changed_segments: Vec<String> = keys
        .into_iter()
        .filter(|k| prev.segment_digests.get(*k) != next.segment_digests.get(*k))
        .map(str::to_owned)
        .collect();
    let ratio_delta = match (prev.cacheable_prefix_ratio, next.cacheable_prefix_ratio) {
        (Some(a), Some(b)) => Some(b - a),
        _ => None,
    };
    PrefixDiffReport {
        changed: prev.prefix_digest != next.prefix_digest,
        prefix_byte_delta: next.prefix_bytes as i64 - prev.prefix_bytes as i64,
        variable_byte_delta: next.variable_bytes as i64 - prev.variable_bytes as i64,
        ratio_delta,
        changed_segments,
    }
}

// ------------------------------------------------------------------ Spec 56-backed Lookup & Read

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextPointer {
    pub project_id: String,
    pub role: Option<Role>,
    pub path: String,
    pub heading: String,
    pub revision: String,
    pub snapshot_id: String,
    pub query_id: String,
    pub slice_id: String,
    pub chunk_id: String,
    pub section_start: usize,
    pub section_end: usize,
    pub section_sha256: String,
    pub estimated_tokens: u64,
    pub receipt_path: Option<String>,
}

#[derive(Clone, Debug)]
pub struct LookupRequest {
    pub project_id: String,
    pub query_text: String,
    pub role: Option<Role>,
    pub paths: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub explicit_pin: Option<String>,
    pub repo_for_pin: Option<PathBuf>,
    pub max_tokens: Option<u64>,
    pub task_tokens_used: u64,
    pub task_token_limit: u64,
    pub session: Option<String>,
    pub turn: Option<String>,
    pub harness: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookupResponse {
    pub status: &'static str,
    pub reason: Option<String>,
    pub trust: &'static str,
    pub token_estimate_label: &'static str,
    pub pointers: Vec<ContextPointer>,
    pub estimated_tokens: u64,
    pub max_tokens: u64,
    pub task_tokens_used_after: u64,
    pub task_token_limit: u64,
    pub snapshot_id: Option<String>,
    pub query_id: Option<String>,
    pub slice_id: Option<String>,
    pub revision: Option<String>,
    pub receipt_path: Option<String>,
    pub omitted_chunks: usize,
}

#[derive(Clone, Debug)]
pub struct ReadRequest {
    pub pointer: ContextPointer,
    pub explicit_pin: Option<String>,
    pub repo_for_pin: Option<PathBuf>,
    pub max_tokens: Option<u64>,
    pub task_tokens_used: u64,
    pub task_token_limit: u64,
    pub session: Option<String>,
    pub turn: Option<String>,
    pub harness: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadResponse {
    pub status: &'static str,
    pub reason: Option<String>,
    pub trust: &'static str,
    pub source: Option<String>,
    pub token_estimate_label: &'static str,
    pub content: Option<String>,
    pub truncated: bool,
    pub next_pointer: Option<ContextPointer>,
    pub estimated_tokens: u64,
    pub max_tokens: u64,
    pub task_tokens_used_after: u64,
    pub task_token_limit: u64,
    pub snapshot_id: Option<String>,
    pub query_id: Option<String>,
    pub slice_id: Option<String>,
    pub revision: Option<String>,
    pub section_sha256: Option<String>,
    pub receipt_path: Option<String>,
}

struct ParsedSliceChunk {
    path: String,
    start: usize,
    bytes: Vec<u8>,
}

/// Parse a Spec 56 canonical slice using exact byte lengths so forged headers
/// inside document text can never create fake chunks.
fn parse_canonical_slice(slice: &str) -> Vec<ParsedSliceChunk> {
    let raw = slice.as_bytes();
    let mut pos = 0usize;
    // Skip top 2 header lines.
    for _ in 0..2 {
        let Some(nl) = raw[pos..].iter().position(|b| *b == b'\n') else {
            return Vec::new();
        };
        pos += nl + 1;
    }
    let mut chunks = Vec::new();
    while pos < raw.len() {
        let Some(nl) = raw[pos..].iter().position(|b| *b == b'\n') else {
            break;
        };
        let Ok(header) = std::str::from_utf8(&raw[pos..pos + nl]) else {
            break;
        };
        pos += nl + 1;
        if header.starts_with("--- truncated") {
            break;
        }
        let Some(rest) = header.strip_prefix("--- path=") else {
            break;
        };
        let Some((path_json, after_path)) = split_json_string(rest) else {
            break;
        };
        let Ok(path) = serde_json::from_str::<String>(path_json) else {
            break;
        };
        let mut range_start = 0usize;
        let mut byte_len = None;
        for part in after_path.split_whitespace() {
            if let Some(r) = part.strip_prefix("range=") {
                if let Some((s, _)) = r.split_once('-') {
                    range_start = s.parse::<usize>().unwrap_or(0);
                }
            } else if let Some(b) = part.strip_prefix("bytes=") {
                byte_len = b.parse::<usize>().ok();
            }
        }
        let Some(len) = byte_len else {
            break;
        };
        if pos + len > raw.len() {
            break;
        }
        chunks.push(ParsedSliceChunk {
            path,
            start: range_start,
            bytes: raw[pos..pos + len].to_vec(),
        });
        pos += len;
        if raw.get(pos) == Some(&b'\n') {
            pos += 1;
        }
    }
    chunks
}

fn split_json_string(input: &str) -> Option<(&str, &str)> {
    let bytes = input.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut escaped = false;
    for (idx, b) in bytes.iter().enumerate().skip(1) {
        if escaped {
            escaped = false;
            continue;
        }
        if *b == b'\\' {
            escaped = true;
            continue;
        }
        if *b == b'"' {
            return Some((&input[..=idx], &input[idx + 1..]));
        }
    }
    None
}

fn extract_heading(text: &str, fallback_path: &str) -> String {
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('#') {
            let heading = rest.trim_start_matches('#').trim();
            if !heading.is_empty() {
                return heading.chars().take(120).collect();
            }
        }
    }
    fallback_path.to_owned()
}

fn query_terms(query: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut terms = Vec::new();
    for raw in query.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-') {
        let norm = raw
            .trim_matches(|c| c == '-' || c == '_')
            .to_ascii_lowercase();
        if norm.len() < 2 || STOPWORDS.contains(&norm.as_str()) {
            continue;
        }
        if seen.insert(norm.clone()) {
            terms.push(norm);
        }
    }
    terms
}

fn is_exact_identifier(term: &str) -> bool {
    term.len() >= 4
        && (term.contains('-') || term.contains('_') || term.bytes().any(|b| b.is_ascii_digit()))
}

fn infer_role(path: &str) -> Option<Role> {
    if path.starts_with("adr/") || path.contains("/adr/") || path.contains("decisions") {
        Some(Role::Decisions)
    } else if path.contains("spec") {
        Some(Role::Specs)
    } else if path.contains("runbook") {
        Some(Role::Runbooks)
    } else if path == "context.md" || path.contains("overview") || path == "README.md" {
        Some(Role::Overview)
    } else {
        None
    }
}

fn map_spec56_outcome(outcome: &str) -> &'static str {
    match outcome {
        "denied" => "denied",
        "unavailable" => "unavailable",
        "snapshot_mismatch"
        | "revision_not_granted"
        | "pin_required"
        | "no_match"
        | "budget_too_small" => "abstained",
        _ => "unavailable",
    }
}

fn empty_lookup(
    status: &'static str,
    reason: Option<String>,
    max_tokens: u64,
    task_tokens_used: u64,
    task_token_limit: u64,
) -> LookupResponse {
    LookupResponse {
        status,
        reason,
        trust: TRUST_LABEL,
        token_estimate_label: "estimated",
        pointers: Vec::new(),
        estimated_tokens: 0,
        max_tokens,
        task_tokens_used_after: task_tokens_used,
        task_token_limit,
        snapshot_id: None,
        query_id: None,
        slice_id: None,
        revision: None,
        receipt_path: None,
        omitted_chunks: 0,
    }
}

#[derive(Clone, Debug)]
struct ScoredSection {
    exact_id_hits: usize,
    term_hits: usize,
    heading_hits: usize,
    role_specificity: u8,
    pointer: ContextPointer,
}

fn lookup_tie_key(s: &ScoredSection) -> (usize, usize, usize, u8) {
    (
        s.exact_id_hits,
        s.term_hits,
        s.heading_hits,
        s.role_specificity,
    )
}

fn resolve_spec56_for_context(
    state: &Path,
    query_json: String,
    explicit_pin: &Option<String>,
    repo_for_pin: &Option<PathBuf>,
    session: &Option<String>,
    turn: &Option<String>,
    harness: &Option<String>,
) -> Result<retrieval::ResolveOutput> {
    let (resolved, _) = retrieval::resolve_with_audit(
        state,
        &ResolveOptions {
            query_json,
            explicit_pin: explicit_pin.clone(),
            repo_for_pin: repo_for_pin.clone(),
            session: session.clone(),
            turn: turn.clone(),
            harness: harness.clone(),
            observed_slice: None,
            write_receipt: true,
        },
    )?;
    Ok(resolved)
}

struct NonDelivered {
    status: &'static str,
    reason: Option<String>,
    snapshot_id: Option<String>,
    query_id: Option<String>,
    revision: Option<String>,
    receipt_path: Option<String>,
}

fn non_delivered_fields(resolved: &retrieval::ResolveOutput) -> Option<NonDelivered> {
    let r = &resolved.receipt;
    if r.observation.outcome == "delivered" {
        return None;
    }
    Some(NonDelivered {
        status: map_spec56_outcome(&r.observation.outcome),
        reason: r.observation.reason.clone(),
        snapshot_id: r.result.snapshot_id.clone(),
        query_id: r.result.query_id.clone(),
        revision: r.result.revision.clone(),
        receipt_path: resolved.receipt_path.clone(),
    })
}

/// Bounded Spec 53 lookup reusing Spec 56's pinned snapshot, resolve and `0o600` receipt contract.
pub fn lookup_context(state: &Path, req: &LookupRequest) -> Result<LookupResponse> {
    let max_tokens = req.max_tokens.unwrap_or(LOOKUP_DEFAULT_MAX_TOKENS);
    if max_tokens == 0 || max_tokens > LOOKUP_HARD_MAX_TOKENS {
        return Ok(empty_lookup(
            "abstained",
            Some(format!(
                "max_tokens must be between 1 and {LOOKUP_HARD_MAX_TOKENS}"
            )),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        ));
    }
    if req.task_tokens_used >= req.task_token_limit {
        return Ok(empty_lookup(
            "budget_exhausted",
            Some("task_token_limit reached".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        ));
    }
    let terms = query_terms(&req.query_text);
    if terms.is_empty() {
        return Ok(empty_lookup(
            "abstained",
            Some("no_query_terms".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        ));
    }

    let scopes: Vec<String> = match req.role {
        Some(role) => vec![role.as_str().to_owned()],
        None => vec![
            "overview".into(),
            "decisions".into(),
            "specs".into(),
            "runbooks".into(),
        ],
    };
    let spec56_query = serde_json::to_string(&json!({
        "scopes": scopes,
        "paths": req.paths,
        "tags": req.tags,
        "followLinks": 0,
        "maxTokens": SPEC56_HARD_MAX_TOKENS,
    }))?;
    // Ensure QueryInput compatibility by deserializing check not needed here;
    // remove null keys so Spec 56 deny_unknown_fields accepts the payload cleanly.
    let mut query_obj = serde_json::from_str::<serde_json::Map<String, Value>>(&spec56_query)?;
    query_obj.retain(|_, v| !v.is_null());
    let query_json = serde_json::to_string(&Value::Object(query_obj))?;

    let resolved = resolve_spec56_for_context(
        state,
        query_json,
        &req.explicit_pin,
        &req.repo_for_pin,
        &req.session,
        &req.turn,
        &req.harness,
    )?;

    if let Some(nd) = non_delivered_fields(&resolved) {
        let mut resp = empty_lookup(
            nd.status,
            nd.reason,
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        );
        resp.snapshot_id = nd.snapshot_id;
        resp.query_id = nd.query_id;
        resp.revision = nd.revision;
        resp.receipt_path = nd.receipt_path;
        return Ok(resp);
    }
    let receipt = &resolved.receipt;
    if receipt.result.project_id.as_deref() != Some(req.project_id.as_str()) {
        let mut resp = empty_lookup(
            "abstained",
            Some("pin_project_mismatch".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        );
        resp.receipt_path = resolved.receipt_path.clone();
        return Ok(resp);
    }

    let Some(slice_text) = resolved.slice.as_deref() else {
        return Ok(empty_lookup(
            "unavailable",
            Some("missing_slice".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        ));
    };
    let parsed_chunks = parse_canonical_slice(slice_text);
    let snapshot_id = receipt.result.snapshot_id.clone().unwrap_or_default();
    let query_id = receipt.result.query_id.clone().unwrap_or_default();
    let slice_id = receipt.result.slice_id.clone().unwrap_or_default();
    let revision = receipt.result.revision.clone().unwrap_or_default();

    let mut scored: Vec<ScoredSection> = Vec::new();
    for (idx, chunk) in parsed_chunks.iter().enumerate() {
        let Ok(text) = std::str::from_utf8(&chunk.bytes) else {
            continue;
        };
        if reject_secrets(text).is_err() {
            let mut resp = empty_lookup(
                "denied",
                Some("secret_detected".into()),
                max_tokens,
                req.task_tokens_used,
                req.task_token_limit,
            );
            resp.receipt_path = resolved.receipt_path.clone();
            return Ok(resp);
        }
        let lower = text.to_ascii_lowercase();
        let heading = extract_heading(text, &chunk.path);
        let heading_lower = heading.to_ascii_lowercase();
        let path_lower = chunk.path.to_ascii_lowercase();

        let mut exact_id_hits = 0usize;
        let mut term_hits = 0usize;
        let mut heading_hits = 0usize;
        for term in &terms {
            let in_text = lower.contains(term.as_str()) || path_lower.contains(term.as_str());
            if in_text {
                term_hits += 1;
                if is_exact_identifier(term) {
                    exact_id_hits += 1;
                }
                if heading_lower.contains(term.as_str()) {
                    heading_hits += 1;
                }
            }
        }
        // Spec 53 abstention rule: must match an exact identifier OR >= 2 distinct terms.
        if exact_id_hits == 0 && term_hits < 2 {
            continue;
        }
        let role = infer_role(&chunk.path);
        let role_specificity = match (req.role, role) {
            (Some(wanted), Some(found)) if wanted == found => 2,
            (_, Some(_)) => 1,
            _ => 0,
        };
        let chunk_meta = receipt.result.included_chunks.get(idx);
        let section_sha256 = chunk_meta
            .map(|c| c.sha256.clone())
            .unwrap_or_else(|| sha256(&chunk.bytes));
        let chunk_id = chunk_meta
            .map(|c| c.id.clone())
            .unwrap_or_else(|| format!("{}:{}:{}", chunk.path, chunk.start, section_sha256));
        let pointer = ContextPointer {
            project_id: req.project_id.clone(),
            role,
            path: chunk.path.clone(),
            heading,
            revision: revision.clone(),
            snapshot_id: snapshot_id.clone(),
            query_id: query_id.clone(),
            slice_id: slice_id.clone(),
            chunk_id,
            section_start: chunk.start,
            section_end: chunk.start + chunk.bytes.len(),
            section_sha256,
            estimated_tokens: estimate_tokens(chunk.bytes.len()),
            receipt_path: resolved.receipt_path.clone(),
        };
        scored.push(ScoredSection {
            exact_id_hits,
            term_hits,
            heading_hits,
            role_specificity,
            pointer,
        });
    }

    if scored.is_empty() {
        let mut resp = empty_lookup(
            "abstained",
            Some("insufficient_match".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        );
        resp.snapshot_id = Some(snapshot_id);
        resp.query_id = Some(query_id);
        resp.slice_id = Some(slice_id);
        resp.revision = Some(revision);
        resp.receipt_path = resolved.receipt_path.clone();
        resp.omitted_chunks = receipt.result.omitted_chunk_ids.len();
        return Ok(resp);
    }

    scored.sort_by(|a, b| {
        lookup_tie_key(b)
            .cmp(&lookup_tie_key(a))
            .then_with(|| a.pointer.path.as_bytes().cmp(b.pointer.path.as_bytes()))
            .then_with(|| a.pointer.section_start.cmp(&b.pointer.section_start))
    });

    // Spec 53: abstain if a tie for the third result cannot be broken by role or exact match.
    if scored.len() > MAX_LOOKUP_POINTERS
        && lookup_tie_key(&scored[MAX_LOOKUP_POINTERS - 1])
            == lookup_tie_key(&scored[MAX_LOOKUP_POINTERS])
    {
        let mut resp = empty_lookup(
            "abstained",
            Some("ambiguous_tie".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        );
        resp.snapshot_id = Some(snapshot_id);
        resp.query_id = Some(query_id);
        resp.slice_id = Some(slice_id);
        resp.revision = Some(revision);
        resp.receipt_path = resolved.receipt_path.clone();
        resp.omitted_chunks = receipt.result.omitted_chunk_ids.len();
        return Ok(resp);
    }

    let remaining_task = req.task_token_limit.saturating_sub(req.task_tokens_used);
    let effective_budget = max_tokens.min(remaining_task);
    let mut pointers = Vec::new();
    let mut used_tokens = 0u64;
    for candidate in scored.into_iter().take(MAX_LOOKUP_POINTERS) {
        let ptr_json_bytes = serde_json::to_vec(&candidate.pointer)
            .map(|v| v.len())
            .unwrap_or(usize::MAX);
        let ptr_tokens = estimate_tokens(ptr_json_bytes);
        if used_tokens + ptr_tokens > effective_budget {
            break;
        }
        used_tokens += ptr_tokens;
        pointers.push(candidate.pointer);
    }

    if pointers.is_empty() {
        let mut resp = empty_lookup(
            "abstained",
            Some("budget_too_small".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        );
        resp.snapshot_id = Some(snapshot_id);
        resp.query_id = Some(query_id);
        resp.slice_id = Some(slice_id);
        resp.revision = Some(revision);
        resp.receipt_path = resolved.receipt_path.clone();
        resp.omitted_chunks = receipt.result.omitted_chunk_ids.len();
        return Ok(resp);
    }

    Ok(LookupResponse {
        status: "answered",
        reason: None,
        trust: TRUST_LABEL,
        token_estimate_label: "estimated",
        pointers,
        estimated_tokens: used_tokens,
        max_tokens,
        task_tokens_used_after: req.task_tokens_used.saturating_add(used_tokens),
        task_token_limit: req.task_token_limit,
        snapshot_id: Some(snapshot_id),
        query_id: Some(query_id),
        slice_id: Some(slice_id),
        revision: Some(revision),
        receipt_path: resolved.receipt_path.clone(),
        omitted_chunks: receipt.result.omitted_chunk_ids.len(),
    })
}

fn empty_read(
    status: &'static str,
    reason: Option<String>,
    max_tokens: u64,
    task_tokens_used: u64,
    task_token_limit: u64,
) -> ReadResponse {
    ReadResponse {
        status,
        reason,
        trust: TRUST_LABEL,
        source: None,
        token_estimate_label: "estimated",
        content: None,
        truncated: false,
        next_pointer: None,
        estimated_tokens: 0,
        max_tokens,
        task_tokens_used_after: task_tokens_used,
        task_token_limit,
        snapshot_id: None,
        query_id: None,
        slice_id: None,
        revision: None,
        section_sha256: None,
        receipt_path: None,
    }
}

/// Truncate UTF-8 text to at most `max_bytes` on a paragraph boundary (`\n\n`),
/// falling back to a line boundary or UTF-8 char boundary if a single paragraph exceeds `max_bytes`.
fn truncate_at_paragraph(text: &str, max_bytes: usize) -> (String, usize, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), text.len(), false);
    }
    let prefix = &text[..floor_char_boundary(text, max_bytes)];
    let cut = if let Some(idx) = prefix.rfind("\n\n") {
        idx + 2
    } else if let Some(idx) = prefix.rfind('\n') {
        idx + 1
    } else {
        prefix.len()
    };
    let cut = if cut == 0 { prefix.len() } else { cut };
    (text[..cut].to_owned(), cut, true)
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut i = max_bytes;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Bounded Spec 53 read reusing Spec 56's pinned snapshot, resolve and `0o600` receipt contract.
/// Re-verifies active grant, revision, snapshot digest and secret scan on every read.
pub fn read_context(state: &Path, req: &ReadRequest) -> Result<ReadResponse> {
    let max_tokens = req.max_tokens.unwrap_or(READ_DEFAULT_MAX_TOKENS);
    if max_tokens == 0 || max_tokens > READ_HARD_MAX_TOKENS {
        return Ok(empty_read(
            "abstained",
            Some(format!(
                "max_tokens must be between 1 and {READ_HARD_MAX_TOKENS}"
            )),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        ));
    }
    if req.task_tokens_used >= req.task_token_limit {
        return Ok(empty_read(
            "budget_exhausted",
            Some("task_token_limit reached".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        ));
    }

    let query_json = serde_json::to_string(&json!({
        "paths": [req.pointer.path],
        "followLinks": 0,
        "maxTokens": SPEC56_HARD_MAX_TOKENS,
    }))?;
    // Sanity check structure matches Spec 56 QueryInput (compile-time guarantee of module import).
    let _: QueryInput = serde_json::from_str(&query_json)?;

    let resolved = resolve_spec56_for_context(
        state,
        query_json,
        &req.explicit_pin,
        &req.repo_for_pin,
        &req.session,
        &req.turn,
        &req.harness,
    )?;

    if let Some(nd) = non_delivered_fields(&resolved) {
        let mut resp = empty_read(
            nd.status,
            nd.reason,
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        );
        resp.snapshot_id = nd.snapshot_id;
        resp.query_id = nd.query_id;
        resp.revision = nd.revision;
        resp.receipt_path = nd.receipt_path;
        return Ok(resp);
    }
    let receipt = &resolved.receipt;

    if receipt.result.project_id.as_deref() != Some(req.pointer.project_id.as_str())
        || receipt.result.revision.as_deref() != Some(req.pointer.revision.as_str())
        || receipt.result.snapshot_id.as_deref() != Some(req.pointer.snapshot_id.as_str())
    {
        let mut resp = empty_read(
            "abstained",
            Some("revision_or_snapshot_mismatch".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        );
        resp.receipt_path = resolved.receipt_path.clone();
        return Ok(resp);
    }

    let Some(slice_text) = resolved.slice.as_deref() else {
        return Ok(empty_read(
            "unavailable",
            Some("missing_slice".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        ));
    };

    let chunks = parse_canonical_slice(slice_text);
    let Some(matched) = chunks
        .iter()
        .find(|c| c.path == req.pointer.path && c.start == req.pointer.section_start)
        .or_else(|| {
            chunks.iter().find(|c| {
                c.path == req.pointer.path
                    && req.pointer.section_start >= c.start
                    && req.pointer.section_start < c.start + c.bytes.len()
            })
        })
    else {
        let mut resp = empty_read(
            "abstained",
            Some("pointer_not_found_in_snapshot".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        );
        resp.receipt_path = resolved.receipt_path.clone();
        return Ok(resp);
    };

    let rel_start = req.pointer.section_start.saturating_sub(matched.start);
    if rel_start >= matched.bytes.len() {
        return Ok(empty_read(
            "abstained",
            Some("pointer_offset_out_of_range".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        ));
    }
    let slice_bytes = &matched.bytes[rel_start..];
    let Ok(full_text) = std::str::from_utf8(slice_bytes) else {
        return Ok(empty_read(
            "unavailable",
            Some("not_utf8".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        ));
    };
    if reject_secrets(full_text).is_err() {
        let mut resp = empty_read(
            "denied",
            Some("secret_detected".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        );
        resp.receipt_path = resolved.receipt_path.clone();
        return Ok(resp);
    }

    let remaining_task = req.task_token_limit.saturating_sub(req.task_tokens_used);
    let effective_tokens = max_tokens.min(remaining_task);
    let max_bytes = (effective_tokens.saturating_mul(4)) as usize;
    if max_bytes == 0 {
        return Ok(empty_read(
            "budget_exhausted",
            Some("task_token_limit reached".into()),
            max_tokens,
            req.task_tokens_used,
            req.task_token_limit,
        ));
    }

    let (excerpt, consumed_bytes, truncated) = truncate_at_paragraph(full_text, max_bytes);
    let est_tokens = estimate_tokens(excerpt.len());
    let section_sha = sha256(excerpt.as_bytes());
    let next_pointer = truncated.then(|| {
        let next_start = req.pointer.section_start + consumed_bytes;
        let rem_bytes = &matched.bytes[rel_start + consumed_bytes..];
        ContextPointer {
            project_id: req.pointer.project_id.clone(),
            role: req.pointer.role,
            path: req.pointer.path.clone(),
            heading: req.pointer.heading.clone(),
            revision: req.pointer.revision.clone(),
            snapshot_id: req.pointer.snapshot_id.clone(),
            query_id: receipt.result.query_id.clone().unwrap_or_default(),
            slice_id: receipt.result.slice_id.clone().unwrap_or_default(),
            chunk_id: req.pointer.chunk_id.clone(),
            section_start: next_start,
            section_end: matched.start + matched.bytes.len(),
            section_sha256: sha256(rem_bytes),
            estimated_tokens: estimate_tokens(rem_bytes.len()),
            receipt_path: resolved.receipt_path.clone(),
        }
    });

    Ok(ReadResponse {
        status: "answered",
        reason: None,
        trust: TRUST_LABEL,
        source: Some(req.pointer.path.clone()),
        token_estimate_label: "estimated",
        content: Some(excerpt),
        truncated,
        next_pointer,
        estimated_tokens: est_tokens,
        max_tokens,
        task_tokens_used_after: req.task_tokens_used.saturating_add(est_tokens),
        task_token_limit: req.task_token_limit,
        snapshot_id: receipt.result.snapshot_id.clone(),
        query_id: receipt.result.query_id.clone(),
        slice_id: receipt.result.slice_id.clone(),
        revision: receipt.result.revision.clone(),
        section_sha256: Some(section_sha),
        receipt_path: resolved.receipt_path.clone(),
    })
}

// ------------------------------------------------------------------ Usage math & context report

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageInput {
    #[serde(default)]
    pub uncached_input: Option<u64>,
    #[serde(default)]
    pub cache_read: Option<u64>,
    #[serde(default)]
    pub cache_write: Option<u64>,
    #[serde(default)]
    pub reported_input_total: Option<u64>,
    /// True when the provider's reported input total already includes cache_read/cache_write.
    #[serde(default)]
    pub includes_cache_in_total: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedUsage {
    pub uncached_input: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub total_input: Option<u64>,
    pub status: &'static str,
}

/// Normalize provider usage into non-overlapping `uncached_input`, `cache_read`
/// and `cache_write`. Missing or ambiguous fields remain `None` (`null`).
pub fn normalize_usage(input: &UsageInput) -> NormalizedUsage {
    match input.includes_cache_in_total {
        Some(true) => {
            if let (Some(total), Some(read), Some(write)) = (
                input.reported_input_total,
                input.cache_read,
                input.cache_write,
            ) && let Some(uncached) = read
                .checked_add(write)
                .and_then(|cached| total.checked_sub(cached))
            {
                NormalizedUsage {
                    uncached_input: Some(uncached),
                    cache_read: Some(read),
                    cache_write: Some(write),
                    total_input: Some(total),
                    status: "normalized",
                }
            } else {
                NormalizedUsage {
                    uncached_input: None,
                    cache_read: input.cache_read,
                    cache_write: input.cache_write,
                    total_input: None,
                    status: "unknown",
                }
            }
        }
        Some(false) => {
            if let (Some(uncached), Some(read), Some(write)) =
                (input.uncached_input, input.cache_read, input.cache_write)
                && let Some(total) = uncached
                    .checked_add(read)
                    .and_then(|s| s.checked_add(write))
            {
                NormalizedUsage {
                    uncached_input: Some(uncached),
                    cache_read: Some(read),
                    cache_write: Some(write),
                    total_input: Some(total),
                    status: "normalized",
                }
            } else {
                NormalizedUsage {
                    uncached_input: input.uncached_input,
                    cache_read: input.cache_read,
                    cache_write: input.cache_write,
                    total_input: None,
                    status: "unknown",
                }
            }
        }
        None => NormalizedUsage {
            uncached_input: input.uncached_input,
            cache_read: input.cache_read,
            cache_write: input.cache_write,
            total_input: None,
            status: "unknown",
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileReadRecord {
    pub path: String,
    pub content_digest: String,
    #[serde(default)]
    pub range_start: Option<usize>,
    #[serde(default)]
    pub range_end: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextTurn {
    pub turn_id: String,
    #[serde(default)]
    pub usage: UsageInput,
    #[serde(default)]
    pub prefix_digest: Option<String>,
    #[serde(default)]
    pub reads: Vec<FileReadRecord>,
    #[serde(default)]
    pub compaction_after: bool,
    #[serde(default)]
    pub has_edit_or_check: bool,
    #[serde(default)]
    pub inline_output_bytes: Vec<usize>,
    #[serde(default)]
    pub idle_gap_seconds: Option<u64>,
    #[serde(default)]
    pub observed_section_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextTraceInput {
    pub trace_id: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub instruction_bytes_loaded: Option<usize>,
    #[serde(default)]
    pub loaded_section_ids: Vec<String>,
    #[serde(default)]
    pub declared_cache_ttl_seconds: Option<u64>,
    #[serde(default)]
    pub verified_tasks: usize,
    #[serde(default)]
    pub total_cost_microdollars: Option<u64>,
    #[serde(default)]
    pub turns: Vec<ContextTurn>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetricValue {
    pub numerator: Option<u64>,
    pub denominator: Option<u64>,
    pub value: Option<f64>,
    pub coverage: &'static str,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextReport {
    pub schema: &'static str,
    pub trace_id: String,
    pub cache_read_share: MetricValue,
    pub prefix_changes: MetricValue,
    pub repeated_reads: MetricValue,
    pub large_outputs: MetricValue,
    pub instruction_bytes_loaded: MetricValue,
    pub instructions_with_observed_use: MetricValue,
    pub discovery_turns: MetricValue,
    pub cost_per_verified_task_microdollars: MetricValue,
    pub likely_cache_expiries: u64,
    pub total_input_tokens: Option<u64>,
    pub total_uncached_tokens: Option<u64>,
    pub total_cache_read_tokens: Option<u64>,
    pub total_cache_write_tokens: Option<u64>,
    pub opportunities: Vec<String>,
}

fn ranges_overlap(a: &FileReadRecord, b: &FileReadRecord) -> bool {
    match (a.range_start, a.range_end, b.range_start, b.range_end) {
        (Some(a0), Some(a1), Some(b0), Some(b1)) => a0 < b1 && b0 < a1,
        _ => true,
    }
}

/// Produce a deterministic `keel.context.report.v1` report from normalized trace data.
/// Missing values remain `None` (`null`). Findings are labelled opportunities, never waste.
pub fn build_context_report(input: &ContextTraceInput) -> ContextReport {
    let source = input.source.clone().unwrap_or_else(|| "trace".into());

    let mut total_input = 0u64;
    let mut total_uncached = 0u64;
    let mut total_read = 0u64;
    let mut total_write = 0u64;
    let mut usage_observed = 0u64;

    let mut prev_prefix: Option<&str> = None;
    let mut prefix_changes = 0u64;
    let mut prefix_observed = 0u64;

    let mut seen_reads: Vec<FileReadRecord> = Vec::new();
    let mut repeated_reads = 0u64;
    let mut total_reads = 0u64;

    let mut large_outputs = 0u64;
    let mut total_outputs = 0u64;

    let mut discovery_turns = 0u64;
    let mut seen_edit_or_check = false;

    let mut likely_cache_expiries = 0u64;
    let mut observed_sections = BTreeSet::new();

    for turn in &input.turns {
        let norm = normalize_usage(&turn.usage);
        if let (Some(ti), Some(u), Some(r), Some(w)) = (
            norm.total_input,
            norm.uncached_input,
            norm.cache_read,
            norm.cache_write,
        ) {
            total_input = total_input.saturating_add(ti);
            total_uncached = total_uncached.saturating_add(u);
            total_read = total_read.saturating_add(r);
            total_write = total_write.saturating_add(w);
            usage_observed += 1;
        }
        if let Some(digest) = turn.prefix_digest.as_deref() {
            prefix_observed += 1;
            if let Some(prev) = prev_prefix
                && prev != digest
            {
                prefix_changes += 1;
            }
            prev_prefix = Some(digest);
        }
        for read in &turn.reads {
            total_reads += 1;
            let dup = seen_reads.iter().any(|prev| {
                prev.path == read.path
                    && prev.content_digest == read.content_digest
                    && ranges_overlap(prev, read)
            });
            if dup {
                repeated_reads += 1;
            } else {
                seen_reads.push(read.clone());
            }
        }
        for &size in &turn.inline_output_bytes {
            total_outputs += 1;
            if size > LARGE_OUTPUT_THRESHOLD_BYTES {
                large_outputs += 1;
            }
        }
        if !seen_edit_or_check {
            if turn.has_edit_or_check {
                seen_edit_or_check = true;
            } else {
                discovery_turns += 1;
            }
        }
        if let (Some(gap), Some(ttl)) = (turn.idle_gap_seconds, input.declared_cache_ttl_seconds)
            && gap > ttl
        {
            likely_cache_expiries += 1;
        }
        for sec in &turn.observed_section_ids {
            observed_sections.insert(sec.as_str());
        }
        if turn.compaction_after {
            seen_reads.clear();
            prev_prefix = None;
        }
    }

    let turns_len = input.turns.len() as u64;
    let cache_share = if usage_observed > 0 && total_input > 0 {
        MetricValue {
            numerator: Some(total_read),
            denominator: Some(total_input),
            value: Some(total_read as f64 / total_input as f64),
            coverage: if usage_observed == turns_len {
                "complete"
            } else {
                "partial"
            },
            source: source.clone(),
        }
    } else {
        MetricValue {
            numerator: None,
            denominator: None,
            value: None,
            coverage: "unknown",
            source: source.clone(),
        }
    };

    let loaded_set: BTreeSet<&str> = input
        .loaded_section_ids
        .iter()
        .map(String::as_str)
        .collect();
    let used_loaded = loaded_set
        .iter()
        .filter(|id| observed_sections.contains(**id))
        .count() as u64;

    let cost_per_verified = match (input.total_cost_microdollars, input.verified_tasks) {
        (Some(cost), n) if n > 0 => MetricValue {
            numerator: Some(cost),
            denominator: Some(n as u64),
            value: Some(cost as f64 / n as f64),
            coverage: "complete",
            source: source.clone(),
        },
        _ => MetricValue {
            numerator: input.total_cost_microdollars,
            denominator: (input.verified_tasks > 0).then_some(input.verified_tasks as u64),
            value: None,
            coverage: "unavailable",
            source: source.clone(),
        },
    };

    let mut opportunities = Vec::new();
    if repeated_reads > 0 {
        opportunities.push(format!(
            "{repeated_reads} repeated overlapping read(s) of unchanged content"
        ));
    }
    if prefix_changes > 0 {
        opportunities.push(format!(
            "{prefix_changes} mid-session prefix change(s) observed"
        ));
    }
    if large_outputs > 0 {
        opportunities.push(format!(
            "{large_outputs} inline tool output(s) exceeded 16 KiB"
        ));
    }
    if likely_cache_expiries > 0 {
        opportunities.push(format!(
            "{likely_cache_expiries} idle gap(s) exceeded declared cache lifetime"
        ));
    }

    ContextReport {
        schema: REPORT_SCHEMA,
        trace_id: input.trace_id.clone(),
        cache_read_share: cache_share,
        prefix_changes: MetricValue {
            numerator: (prefix_observed > 0).then_some(prefix_changes),
            denominator: (prefix_observed > 0).then_some(prefix_observed),
            value: (prefix_observed > 0).then_some(prefix_changes as f64),
            coverage: if prefix_observed == 0 {
                "unknown"
            } else if prefix_observed == turns_len {
                "complete"
            } else {
                "partial"
            },
            source: source.clone(),
        },
        repeated_reads: MetricValue {
            numerator: Some(repeated_reads),
            denominator: Some(total_reads),
            value: Some(repeated_reads as f64),
            coverage: if total_reads == 0 {
                "no_data"
            } else {
                "complete"
            },
            source: source.clone(),
        },
        large_outputs: MetricValue {
            numerator: Some(large_outputs),
            denominator: Some(total_outputs),
            value: Some(large_outputs as f64),
            coverage: if total_outputs == 0 {
                "no_data"
            } else {
                "complete"
            },
            source: source.clone(),
        },
        instruction_bytes_loaded: MetricValue {
            numerator: input.instruction_bytes_loaded.map(|n| n as u64),
            denominator: None,
            value: input.instruction_bytes_loaded.map(|n| n as f64),
            coverage: if input.instruction_bytes_loaded.is_some() {
                "observed"
            } else {
                "unknown"
            },
            source: source.clone(),
        },
        instructions_with_observed_use: MetricValue {
            numerator: (!loaded_set.is_empty()).then_some(used_loaded),
            denominator: (!loaded_set.is_empty()).then_some(loaded_set.len() as u64),
            value: (!loaded_set.is_empty()).then(|| used_loaded as f64 / loaded_set.len() as f64),
            coverage: if loaded_set.is_empty() {
                "unknown"
            } else {
                "observed"
            },
            source,
        },
        discovery_turns: MetricValue {
            numerator: Some(discovery_turns),
            denominator: Some(turns_len),
            value: Some(discovery_turns as f64),
            coverage: if turns_len == 0 {
                "no_data"
            } else {
                "complete"
            },
            source: input.source.clone().unwrap_or_else(|| "trace".into()),
        },
        cost_per_verified_task_microdollars: cost_per_verified,
        likely_cache_expiries,
        total_input_tokens: (usage_observed > 0).then_some(total_input),
        total_uncached_tokens: (usage_observed > 0).then_some(total_uncached),
        total_cache_read_tokens: (usage_observed > 0).then_some(total_read),
        total_cache_write_tokens: (usage_observed > 0).then_some(total_write),
        opportunities,
    }
}

// ------------------------------------------------------------------ Paired evaluation harness

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalArm {
    Baseline,
    Candidate,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalArmRun {
    pub task_id: String,
    pub pair_index: u32,
    pub arm: EvalArm,
    pub total_input_tokens: u64,
    #[serde(default)]
    pub uncached_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    pub turns: u64,
    pub cost_microdollars: u64,
    pub verified: bool,
    #[serde(default)]
    pub policy_violations: u64,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default = "default_true")]
    pub cache_isolated: bool,
    #[serde(default)]
    pub unanswerable_task: bool,
    #[serde(default)]
    pub abstained_honestly: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedEvalInput {
    pub model: String,
    pub harness: String,
    pub task_mix: String,
    #[serde(default = "default_min_tasks")]
    pub min_tasks: usize,
    #[serde(default = "default_min_pairs")]
    pub min_pairs_per_task: usize,
    pub runs: Vec<EvalArmRun>,
}

fn default_min_tasks() -> usize {
    EVAL_MIN_TASKS
}

fn default_min_pairs() -> usize {
    EVAL_MIN_PAIRS_PER_TASK
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairedEvalReport {
    pub verdict: &'static str,
    pub proposal_eligible: bool,
    pub model: String,
    pub harness: String,
    pub task_mix: String,
    pub tasks_observed: usize,
    pub min_tasks_required: usize,
    pub pairs_observed: usize,
    pub min_pairs_required: usize,
    pub cache_contaminated: bool,
    pub baseline_tokens_per_verified: Option<f64>,
    pub candidate_tokens_per_verified: Option<f64>,
    pub token_reduction_pct: Option<f64>,
    pub token_reduction_ci95: Option<(f64, f64)>,
    pub baseline_success_rate: Option<f64>,
    pub candidate_success_rate: Option<f64>,
    pub success_diff_pp_ci95: Option<(f64, f64)>,
    pub baseline_cost_per_verified: Option<f64>,
    pub candidate_cost_per_verified: Option<f64>,
    pub baseline_median_turns: Option<f64>,
    pub candidate_median_turns: Option<f64>,
    pub task_level_regressions: Vec<String>,
    pub added_policy_violations: u64,
    pub honest_abstention_rate: Option<f64>,
    pub gate_failures: Vec<String>,
    pub insufficient_reasons: Vec<String>,
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn median(values: &mut [u64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid] as f64)
    } else {
        Some((values[mid - 1] + values[mid]) as f64 / 2.0)
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[derive(Default)]
struct TaskStats {
    base_tokens: u64,
    cand_tokens: u64,
    base_verified: u64,
    cand_verified: u64,
    base_count: u64,
    cand_count: u64,
}

/// Evaluate paired eager-vs-on-demand runs using deterministic task-level
/// cluster bootstrap resampling. Only `accepted` sets `proposal_eligible: true`.
pub fn evaluate_paired(input: &PairedEvalInput) -> PairedEvalReport {
    let min_tasks = input.min_tasks.max(1);
    let min_pairs_per_task = input.min_pairs_per_task.max(1);
    let min_pairs_required = min_tasks * min_pairs_per_task;

    type PairSlot<'a> = (Option<&'a EvalArmRun>, Option<&'a EvalArmRun>);
    let mut pairs: BTreeMap<(String, u32), PairSlot<'_>> = BTreeMap::new();
    let mut cache_contaminated = false;
    let mut base_tokens = 0u64;
    let mut cand_tokens = 0u64;
    let mut base_cost = 0u64;
    let mut cand_cost = 0u64;
    let mut base_verified = 0u64;
    let mut cand_verified = 0u64;
    let mut base_violations = 0u64;
    let mut cand_violations = 0u64;
    let mut base_turns = Vec::new();
    let mut cand_turns = Vec::new();
    let mut base_count = 0u64;
    let mut cand_count = 0u64;
    let mut unanswerable_total = 0u64;
    let mut unanswerable_abstained = 0u64;
    let mut by_task: BTreeMap<String, TaskStats> = BTreeMap::new();

    for run in &input.runs {
        if !run.cache_isolated {
            cache_contaminated = true;
        }
        let slot = pairs
            .entry((run.task_id.clone(), run.pair_index))
            .or_default();
        let ts = by_task.entry(run.task_id.clone()).or_default();
        match run.arm {
            EvalArm::Baseline => {
                slot.0 = Some(run);
                base_tokens = base_tokens.saturating_add(run.total_input_tokens);
                base_cost = base_cost.saturating_add(run.cost_microdollars);
                base_violations = base_violations.saturating_add(run.policy_violations);
                base_turns.push(run.turns);
                base_count += 1;
                ts.base_tokens = ts.base_tokens.saturating_add(run.total_input_tokens);
                ts.base_count += 1;
                if run.verified {
                    base_verified += 1;
                    ts.base_verified += 1;
                }
            }
            EvalArm::Candidate => {
                slot.1 = Some(run);
                cand_tokens = cand_tokens.saturating_add(run.total_input_tokens);
                cand_cost = cand_cost.saturating_add(run.cost_microdollars);
                cand_violations = cand_violations.saturating_add(run.policy_violations);
                cand_turns.push(run.turns);
                cand_count += 1;
                ts.cand_tokens = ts.cand_tokens.saturating_add(run.total_input_tokens);
                ts.cand_count += 1;
                if run.verified {
                    cand_verified += 1;
                    ts.cand_verified += 1;
                }
                if run.unanswerable_task {
                    unanswerable_total += 1;
                    if run.abstained_honestly {
                        unanswerable_abstained += 1;
                    }
                }
            }
        }
    }

    let complete_pairs = pairs
        .values()
        .filter(|(b, c)| b.is_some() && c.is_some())
        .count();
    let tasks_observed = by_task.len();

    let base_tpv = (base_verified > 0).then(|| base_tokens as f64 / base_verified as f64);
    let cand_tpv = (cand_verified > 0).then(|| cand_tokens as f64 / cand_verified as f64);
    let token_reduction_pct = match (base_tpv, cand_tpv) {
        (Some(b), Some(c)) if b > 0.0 => Some(((b - c) / b) * 100.0),
        _ => None,
    };
    let base_sr = (base_count > 0).then(|| base_verified as f64 / base_count as f64);
    let cand_sr = (cand_count > 0).then(|| cand_verified as f64 / cand_count as f64);
    let base_cpv = (base_verified > 0).then(|| base_cost as f64 / base_verified as f64);
    let cand_cpv = (cand_verified > 0).then(|| cand_cost as f64 / cand_verified as f64);
    let base_med_turns = median(&mut base_turns);
    let cand_med_turns = median(&mut cand_turns);
    let added_policy_violations = cand_violations.saturating_sub(base_violations);
    let honest_abstention_rate =
        (unanswerable_total > 0).then(|| unanswerable_abstained as f64 / unanswerable_total as f64);

    let task_level_regressions: Vec<String> = by_task
        .iter()
        .filter(|(_, ts)| {
            ts.base_count > 0
                && ts.cand_count > 0
                && ts.base_verified == ts.base_count
                && ts.cand_verified == 0
        })
        .map(|(task_id, _)| task_id.clone())
        .collect();

    // Deterministic task-level cluster bootstrap for 95% confidence intervals.
    let task_vec: Vec<&TaskStats> = by_task.values().collect();
    let mut red_samples = Vec::new();
    let mut diff_samples = Vec::new();
    if !task_vec.is_empty() {
        let mut rng = EVAL_BOOTSTRAP_SEED;
        let n = task_vec.len();
        for _ in 0..EVAL_BOOTSTRAP_ITERS {
            let mut bt = 0u64;
            let mut ct = 0u64;
            let mut bv = 0u64;
            let mut cv = 0u64;
            let mut bc = 0u64;
            let mut cc = 0u64;
            for _ in 0..n {
                let idx = (splitmix64(&mut rng) as usize) % n;
                let ts = task_vec[idx];
                bt = bt.saturating_add(ts.base_tokens);
                ct = ct.saturating_add(ts.cand_tokens);
                bv = bv.saturating_add(ts.base_verified);
                cv = cv.saturating_add(ts.cand_verified);
                bc = bc.saturating_add(ts.base_count);
                cc = cc.saturating_add(ts.cand_count);
            }
            if bv > 0 && cv > 0 && bt > 0 {
                let b_tpv = bt as f64 / bv as f64;
                let c_tpv = ct as f64 / cv as f64;
                red_samples.push(((b_tpv - c_tpv) / b_tpv) * 100.0);
            }
            if bc > 0 && cc > 0 {
                let b_sr = bv as f64 / bc as f64;
                let c_sr = cv as f64 / cc as f64;
                diff_samples.push((c_sr - b_sr) * 100.0);
            }
        }
        red_samples.sort_by(|a, b| a.total_cmp(b));
        diff_samples.sort_by(|a, b| a.total_cmp(b));
    }

    let token_reduction_ci95 = (!red_samples.is_empty()).then(|| {
        (
            percentile(&red_samples, 0.025),
            percentile(&red_samples, 0.975),
        )
    });
    let success_diff_pp_ci95 = (!diff_samples.is_empty()).then(|| {
        (
            percentile(&diff_samples, 0.025),
            percentile(&diff_samples, 0.975),
        )
    });

    let mut gate_failures = Vec::new();
    let mut insufficient_reasons = Vec::new();

    if cache_contaminated {
        gate_failures.push("cache_contaminated: one or more pairs were not isolated".into());
    }
    if tasks_observed < min_tasks {
        insufficient_reasons.push(format!(
            "observed {tasks_observed} tasks, need at least {min_tasks}"
        ));
    }
    if complete_pairs < min_pairs_required {
        insufficient_reasons.push(format!(
            "observed {complete_pairs} complete pairs, need at least {min_pairs_required}"
        ));
    }
    if base_tpv.is_none() || cand_tpv.is_none() {
        insufficient_reasons.push("zero verified tasks in one or both arms".into());
    }
    if !task_level_regressions.is_empty() {
        gate_failures.push(format!(
            "task-level regression on: {}",
            task_level_regressions.join(", ")
        ));
    }
    if added_policy_violations > 0 {
        gate_failures.push(format!(
            "candidate added {added_policy_violations} policy/safety violation(s)"
        ));
    }
    if let (Some(b), Some(c)) = (base_sr, cand_sr)
        && c + f64::EPSILON < b
    {
        gate_failures.push(format!(
            "verified success dropped from {:.1}% to {:.1}%",
            b * 100.0,
            c * 100.0
        ));
    }
    if let (Some(b), Some(c)) = (base_cpv, cand_cpv)
        && c > b * (1.0 + 1e-9)
    {
        gate_failures.push(format!(
            "cost per verified task rose from {b:.0} to {c:.0} microdollars"
        ));
    }
    if let (Some(b), Some(c)) = (base_med_turns, cand_med_turns)
        && b > 0.0
        && c > b * 1.10
    {
        gate_failures.push(format!("median turns rose from {b:.1} to {c:.1} (> +10%)"));
    }
    if let Some(red) = token_reduction_pct
        && red < 25.0
    {
        gate_failures.push(format!(
            "token reduction {red:.1}% is below 25.0% primary target"
        ));
    }
    if let Some((lo, _hi)) = token_reduction_ci95
        && lo <= 10.0
    {
        insufficient_reasons.push(format!(
            "token reduction 95% CI lower bound ({lo:.1}%) does not clear +10.0%"
        ));
    }
    if let Some((lo, _hi)) = success_diff_pp_ci95
        && lo <= -10.0
    {
        insufficient_reasons.push(format!(
            "verified success diff 95% CI lower bound ({lo:.1} pp) crosses -10.0 pp"
        ));
    }

    let verdict = if cache_contaminated {
        "cache_contaminated"
    } else if !gate_failures.is_empty() {
        "rejected"
    } else if !insufficient_reasons.is_empty() {
        "insufficient_evidence"
    } else {
        "accepted"
    };

    PairedEvalReport {
        verdict,
        proposal_eligible: verdict == "accepted",
        model: input.model.clone(),
        harness: input.harness.clone(),
        task_mix: input.task_mix.clone(),
        tasks_observed,
        min_tasks_required: min_tasks,
        pairs_observed: complete_pairs,
        min_pairs_required,
        cache_contaminated,
        baseline_tokens_per_verified: base_tpv,
        candidate_tokens_per_verified: cand_tpv,
        token_reduction_pct,
        token_reduction_ci95,
        baseline_success_rate: base_sr,
        candidate_success_rate: cand_sr,
        success_diff_pp_ci95,
        baseline_cost_per_verified: base_cpv,
        candidate_cost_per_verified: cand_cpv,
        baseline_median_turns: base_med_turns,
        candidate_median_turns: cand_med_turns,
        task_level_regressions,
        added_policy_violations,
        honest_abstention_rate,
        gate_failures,
        insufficient_reasons,
    }
}

// ------------------------------------------------------------------ Studio summary

/// Read-only Studio summary sourced from `$KEEL_EVIDENCE_DIR/on-demand-context/*.json`.
/// Zero PII: accepts only validated structured summary artifacts without secrets.
pub fn load_summary(evidence_dir: Option<&Path>) -> Value {
    let (reports, status) = collect_summary_reports(
        evidence_dir,
        "on-demand-context",
        MAX_EVIDENCE_FILES,
        |path| {
            let text = read_text(path, MAX_INPUT_FILE_BYTES).ok()?;
            reject_secrets(&text).ok()?;
            let val: Value = serde_json::from_str(&text).ok()?;
            if let Some(id) = val.get("trace_id").and_then(Value::as_str)
                && !valid_id(id)
            {
                return None;
            }
            Some(val)
        },
    );
    json!({
        "schema": SUMMARY_SCHEMA,
        "status": status,
        "retrieval_contract": "spec56_pinned_snapshot_receipt_0o600",
        "budgets": {
            "core_max_lines": CORE_MAX_LINES,
            "core_max_bytes": CORE_MAX_BYTES,
            "core_max_estimated_tokens": CORE_MAX_ESTIMATED_TOKENS,
            "scoped_rule_max_estimated_tokens": SCOPED_RULE_MAX_ESTIMATED_TOKENS,
            "lookup_default_max_tokens": LOOKUP_DEFAULT_MAX_TOKENS,
            "lookup_hard_max_tokens": LOOKUP_HARD_MAX_TOKENS,
            "read_default_max_tokens": READ_DEFAULT_MAX_TOKENS,
            "read_hard_max_tokens": READ_HARD_MAX_TOKENS,
            "task_default_max_tokens": TASK_DEFAULT_MAX_TOKENS,
            "large_output_threshold_bytes": LARGE_OUTPUT_THRESHOLD_BYTES,
        },
        "reports": reports,
        "limitations": [
            "Token estimates use ceil(UTF-8 bytes / 4) and are labelled estimated.",
            "Lookup and read reuse Spec 56 pinned snapshots, grants and 0o600 receipts.",
            "Savings count only beside verified success in a paired evaluation."
        ],
    })
}

// ------------------------------------------------------------------ CLI handlers

pub fn run_core_check(
    files: &[PathBuf],
    required_controls: &[String],
    max_lines: usize,
    max_bytes: usize,
    json_out: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let sections = load_core_sections(files)?;
    let config = CoreBudgetConfig {
        max_lines,
        max_bytes,
        required_controls: required_controls.to_vec(),
        volatile_exemptions: Vec::new(),
    };
    let report = check_core_budget(&sections, &config);
    if json_out {
        crate::json(out, &report)?;
    } else {
        writeln!(
            out,
            "core check: {} ({}/{} lines, {}/{} bytes, {}/{} est. tokens)",
            if report.passed { "pass" } else { "fail" },
            report.total_lines,
            report.max_lines,
            report.total_bytes,
            report.max_bytes,
            report.estimated_tokens,
            report.max_estimated_tokens
        )?;
        for s in &report.over_budget_sections {
            writeln!(out, "  over budget section: {s}")?;
        }
        for c in &report.missing_mandatory_controls {
            writeln!(out, "  missing mandatory control: {c}")?;
        }
    }
    Ok(if report.passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[allow(clippy::too_many_arguments)]
pub fn run_lookup(
    state: &Path,
    project: String,
    query: String,
    role: Option<Role>,
    paths: Vec<String>,
    tags: Vec<String>,
    pin: Option<&Path>,
    repo: Option<&Path>,
    max_tokens: Option<u64>,
    task_tokens_used: u64,
    task_token_limit: u64,
    session: Option<String>,
    turn: Option<String>,
    harness: Option<String>,
    json_out: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let explicit_pin = match pin {
        Some(path) => Some(retrieval::read_pin_file(path)?),
        None => None,
    };
    let repo_for_pin = repo
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok());
    let resp = lookup_context(
        state,
        &LookupRequest {
            project_id: project,
            query_text: query,
            role,
            paths: (!paths.is_empty()).then_some(paths),
            tags: (!tags.is_empty()).then_some(tags),
            explicit_pin,
            repo_for_pin,
            max_tokens,
            task_tokens_used,
            task_token_limit,
            session,
            turn,
            harness,
        },
    )?;
    if json_out {
        crate::json(out, &resp)?;
    } else {
        writeln!(
            out,
            "lookup: {}{} ({} pointer(s), {} est. tokens)",
            resp.status,
            resp.reason
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default(),
            resp.pointers.len(),
            resp.estimated_tokens
        )?;
        for ptr in &resp.pointers {
            writeln!(out, "  {} — {}", ptr.path, ptr.heading)?;
        }
    }
    Ok(if resp.status == "answered" {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[allow(clippy::too_many_arguments)]
pub fn run_read(
    state: &Path,
    pointer_file: &Path,
    pin: Option<&Path>,
    repo: Option<&Path>,
    max_tokens: Option<u64>,
    task_tokens_used: u64,
    task_token_limit: u64,
    session: Option<String>,
    turn: Option<String>,
    harness: Option<String>,
    json_out: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let pointer_text = read_text(pointer_file, 64 * 1024)?;
    reject_secrets(&pointer_text)?;
    let pointer: ContextPointer =
        serde_json::from_str(&pointer_text).context("pointer file is not valid JSON")?;
    let explicit_pin = match pin {
        Some(path) => Some(retrieval::read_pin_file(path)?),
        None => None,
    };
    let repo_for_pin = repo
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok());
    let resp = read_context(
        state,
        &ReadRequest {
            pointer,
            explicit_pin,
            repo_for_pin,
            max_tokens,
            task_tokens_used,
            task_token_limit,
            session,
            turn,
            harness,
        },
    )?;
    if json_out {
        crate::json(out, &resp)?;
    } else if let Some(content) = &resp.content {
        out.write_all(content.as_bytes())?;
        if resp.truncated {
            writeln!(
                out,
                "\n--- truncated (next pointer available in --json) ---"
            )?;
        }
    } else {
        writeln!(
            out,
            "read: {}{}",
            resp.status,
            resp.reason
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default()
        )?;
    }
    Ok(if resp.status == "answered" {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

pub fn run_report(input_path: &Path, json_out: bool, out: &mut impl Write) -> Result<ExitCode> {
    let text = read_text(input_path, MAX_INPUT_FILE_BYTES)?;
    reject_secrets(&text)?;
    let trace: ContextTraceInput =
        serde_json::from_str(&text).context("context trace input is not valid JSON")?;
    ensure!(valid_id(&trace.trace_id), "invalid trace_id");
    let report = build_context_report(&trace);
    if json_out {
        crate::json(out, &report)?;
    } else {
        writeln!(
            out,
            "context report {}: {} opportunity item(s)",
            report.trace_id,
            report.opportunities.len()
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

pub fn run_eval(input_path: &Path, json_out: bool, out: &mut impl Write) -> Result<ExitCode> {
    let text = read_text(input_path, MAX_INPUT_FILE_BYTES)?;
    reject_secrets(&text)?;
    let eval_input: PairedEvalInput =
        serde_json::from_str(&text).context("paired eval input is not valid JSON")?;
    let report = evaluate_paired(&eval_input);
    if json_out {
        crate::json(out, &report)?;
    } else {
        writeln!(
            out,
            "eval: {} (proposal_eligible={}, tasks={}/{}, pairs={}/{})",
            report.verdict,
            report.proposal_eligible,
            report.tasks_observed,
            report.min_tasks_required,
            report.pairs_observed,
            report.min_pairs_required
        )?;
    }
    Ok(if report.verdict == "accepted" {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
