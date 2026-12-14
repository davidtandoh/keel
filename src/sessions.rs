//! Bounded, read-only search over local harness transcripts.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::{Value, json};

use crate::managed_fs::{bounded_entries, open_regular, read_prefix, regular_file};
use crate::utc;

const FILE_BYTES: usize = 1024 * 1024;
const FILES_PER_HARNESS: usize = 64;
const DIRECTORY_ENTRIES: usize = 4096;
const DEFAULT_READ_BYTES: usize = 32 * 1024;
const MAX_READ_BYTES: usize = 64 * 1024;
const MAX_READ_TURNS: usize = 128;

#[derive(Subcommand)]
pub enum Command {
    List(ListOptions),
    Search(SearchOptions),
    Read(ReadOptions),
}

#[derive(Args)]
pub struct ListOptions {
    #[arg(long)]
    pub harness: Option<String>,
    #[arg(long)]
    pub since: Option<String>,
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct SearchOptions {
    pub query: String,
    #[arg(long)]
    pub harness: Option<String>,
    #[arg(long, default_value_t = 10)]
    pub limit: usize,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct ReadOptions {
    pub session_id: String,
    #[arg(long, default_value_t = 0)]
    pub from: usize,
    #[arg(long)]
    pub to: Option<usize>,
    #[arg(long, default_value_t = DEFAULT_READ_BYTES)]
    pub max_bytes: usize,
    #[arg(long)]
    pub json: bool,
}

impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::List(options) => options.json,
            Self::Search(options) => options.json,
            Self::Read(options) => options.json,
        }
    }

    pub fn run(self, out: &mut impl Write) -> Result<()> {
        let home = home()?;
        match self {
            Self::List(options) => {
                let rows = list(
                    &home,
                    options.harness.as_deref(),
                    options.since.as_deref(),
                    options.limit,
                )?;
                if options.json {
                    json(out, &rows)?;
                } else {
                    for row in rows {
                        writeln!(
                            out,
                            "{}\t{}\t{}\t{}",
                            row.session_id,
                            row.updated_utc.unwrap_or_default(),
                            row.turn_count,
                            row.preview
                        )?;
                    }
                }
            }
            Self::Search(options) => {
                let rows = search(
                    &home,
                    &options.query,
                    options.harness.as_deref(),
                    options.limit,
                )?;
                if options.json {
                    json(out, &rows)?;
                } else {
                    for row in rows {
                        writeln!(
                            out,
                            "{}\t{}\t{:.3}\t{}",
                            row.session_id, row.turn_index, row.score, row.snippet
                        )?;
                    }
                }
            }
            Self::Read(options) => {
                let result = read(
                    &home,
                    &options.session_id,
                    options.from,
                    options.to,
                    options.max_bytes,
                )?;
                if options.json {
                    json(out, &result)?;
                } else {
                    for turn in result.turns {
                        writeln!(out, "{}\t{}\t{}", turn.index, turn.role, turn.text)?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn json(out: &mut impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}

pub fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("KEEL_TEST_HOME")
            .or_else(|| std::env::var_os("HOME"))
            .context("HOME is unset")?,
    ))
}

fn harnesses(selected: Option<&str>) -> Result<Vec<&'static str>> {
    match selected {
        None => Ok(vec!["claude", "codex", "antigravity"]),
        Some("claude") => Ok(vec!["claude"]),
        Some("codex") => Ok(vec!["codex"]),
        Some("antigravity") => Ok(vec!["antigravity"]),
        _ => bail!("harness must be claude, codex, or antigravity"),
    }
}

#[derive(Clone)]
struct Candidate {
    harness: &'static str,
    path: PathBuf,
    modified: SystemTime,
}

fn walk(
    path: &Path,
    depth: usize,
    entries_left: &mut usize,
    found: &mut Vec<(PathBuf, SystemTime)>,
    transcript: bool,
) {
    if *entries_left == 0 {
        return;
    }
    let Ok(entries) = bounded_entries(path, *entries_left) else {
        return;
    };
    *entries_left -= entries.len();
    for entry in entries {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() && depth > 0 {
            if transcript && depth == 1 {
                let target = path.join(".system_generated/logs/transcript.jsonl");
                if let Ok(Some(meta)) = regular_file(&target)
                    && let Ok(modified) = meta.modified()
                {
                    found.push((target, modified));
                }
            } else {
                walk(&path, depth - 1, entries_left, found, transcript);
            }
        } else if kind.is_file()
            && !transcript
            && path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            && let Ok(Some(meta)) = regular_file(&path)
            && let Ok(modified) = meta.modified()
        {
            found.push((path, modified));
        }
    }
}

fn candidates(home: &Path, selected: Option<&str>) -> Result<Vec<Candidate>> {
    let mut all = Vec::new();
    for harness in harnesses(selected)? {
        let (root, depth, transcript) = match harness {
            "claude" => (home.join(".claude/projects"), 5, false),
            "codex" => (home.join(".codex/sessions"), 5, false),
            _ => (home.join(".gemini/antigravity-cli/brain"), 1, true),
        };
        let mut found = Vec::new();
        let mut entries_left = DIRECTORY_ENTRIES;
        walk(&root, depth, &mut entries_left, &mut found, transcript);
        found.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        all.extend(
            found
                .into_iter()
                .take(FILES_PER_HARNESS)
                .map(|(path, modified)| Candidate {
                    harness,
                    path,
                    modified,
                }),
        );
    }
    all.sort_unstable_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(all)
}

#[derive(Clone, Serialize)]
pub struct Turn {
    pub index: usize,
    pub role: String,
    pub timestamp_utc: Option<String>,
    pub text: String,
}

struct Session {
    id: String,
    harness: &'static str,
    turns: Vec<Turn>,
}

fn candidate_id(candidate: &Candidate) -> Option<String> {
    let stem = if candidate.harness == "antigravity" {
        candidate.path.ancestors().nth(3)?.file_name()?.to_str()?
    } else {
        candidate.path.file_stem()?.to_str()?
    };
    (stem.len() <= 160
        && !stem.is_empty()
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    .then(|| format!("{}:{stem}", candidate.harness))
}

fn content(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => {
            let text = items
                .iter()
                .filter_map(|item| {
                    item.get("text")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| {
                            (item.get("type").and_then(Value::as_str) == Some("tool_use")).then(
                                || {
                                    format!(
                                        "{} {}",
                                        item.get("name").and_then(Value::as_str).unwrap_or("tool"),
                                        item.get("input").unwrap_or(&Value::Null)
                                    )
                                },
                            )
                        })
                })
                .collect::<Vec<_>>()
                .join("\n");
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

fn extract(event: &Value, harness: &str) -> Option<(String, String, Option<String>)> {
    let timestamp = event
        .get("timestamp")
        .and_then(Value::as_str)
        .or_else(|| event.get("created_at").and_then(Value::as_str))
        .filter(|text| utc::timestamp(text).is_some())
        .map(str::to_owned);
    if harness == "codex" {
        let payload = event.get("payload")?;
        let kind = event.get("type")?.as_str()?;
        if kind == "response_item" {
            let item_type = payload.get("type")?.as_str()?;
            return match item_type {
                "message" => Some((
                    payload.get("role")?.as_str()?.to_owned(),
                    content(payload.get("content")?)?,
                    timestamp,
                )),
                "function_call" => Some((
                    "tool".into(),
                    format!(
                        "{} {}",
                        payload.get("name")?.as_str()?,
                        payload.get("arguments")?.as_str()?
                    ),
                    timestamp,
                )),
                "function_call_output" => {
                    Some(("tool".into(), content(payload.get("output")?)?, timestamp))
                }
                _ => None,
            };
        }
        if kind == "event_msg" && payload.get("type")?.as_str()? == "user_message" {
            return Some((
                "user".into(),
                payload.get("message")?.as_str()?.to_owned(),
                timestamp,
            ));
        }
        return None;
    }
    let kind = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if harness == "claude" {
        if !matches!(kind, "user" | "assistant") {
            return None;
        }
        let message = event.get("message")?;
        let role = message.get("role").and_then(Value::as_str).unwrap_or(kind);
        return Some((
            role.to_owned(),
            content(message.get("content")?)?,
            timestamp,
        ));
    }
    let role = event
        .get("role")
        .and_then(Value::as_str)
        .or_else(|| event.get("speaker").and_then(Value::as_str))
        .unwrap_or(kind);
    let body = event
        .get("content")
        .or_else(|| event.get("text"))
        .or_else(|| event.get("message"))
        .or_else(|| event.get("input"))?;
    Some((role.to_owned(), content(body)?, timestamp))
}

fn load(candidate: &Candidate) -> Option<Session> {
    let id = candidate_id(candidate)?;
    regular_file(&candidate.path).ok()??;
    let bytes = read_prefix(&candidate.path, FILE_BYTES + 1).ok()?;
    let bytes = if bytes.len() > FILE_BYTES {
        &bytes[..bytes[..FILE_BYTES]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .unwrap_or(0)]
    } else {
        &bytes
    };
    let mut turns = Vec::new();
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if let Some((role, text, timestamp_utc)) = extract(&event, candidate.harness) {
            let role = match role.as_str() {
                "user" | "assistant" | "tool" | "system" => role,
                _ => "other".into(),
            };
            turns.push(Turn {
                index: turns.len(),
                role,
                timestamp_utc,
                text,
            });
        }
    }
    Some(Session {
        id,
        harness: candidate.harness,
        turns,
    })
}

fn safe_text(text: &str, max_chars: usize) -> String {
    let redacted = redact(text);
    redacted.chars().take(max_chars).collect()
}

fn latest_tail_timestamp(candidate: &Candidate) -> Option<String> {
    let size = regular_file(&candidate.path).ok()??.len();
    if size <= FILE_BYTES as u64 {
        return None;
    }
    let mut file = open_regular(&candidate.path).ok()?;
    let start = size.saturating_sub(MAX_READ_BYTES as u64 + 1);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_READ_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let bytes = if start > 0 {
        let first = bytes.iter().position(|byte| *byte == b'\n')?;
        &bytes[first + 1..]
    } else {
        &bytes[..]
    };
    bytes
        .split(|byte| *byte == b'\n')
        .rev()
        .filter_map(|line| {
            let event = serde_json::from_slice::<Value>(line).ok()?;
            extract(&event, candidate.harness)?.2
        })
        .next()
}

fn search_snippet(text: &str, query_terms: &BTreeSet<String>) -> String {
    let redacted = redact(text);
    let lowered = redacted.to_lowercase();
    let first = query_terms
        .iter()
        .filter_map(|term| lowered.find(term))
        .min()
        .unwrap_or(0);
    let start = lowered
        .get(..first)
        .map_or(0, |prefix| prefix.chars().count().saturating_sub(48));
    let snippet: String = redacted.chars().skip(start).take(320).collect();
    if start == 0 {
        snippet
    } else {
        format!("…{snippet}")
    }
}

fn redact(text: &str) -> String {
    let mut output = String::new();
    let mut offset = 0;
    while offset < text.len() {
        let rest = &text[offset..];
        if rest.starts_with("-----BEGIN ") && rest.contains("PRIVATE KEY-----") {
            if let Some(end) = rest.find("-----END ")
                && let Some(close) = rest[end + "-----END ".len()..].find("-----")
            {
                offset += end + "-----END ".len() + close + 5;
                output.push_str("[REDACTED]");
                continue;
            }
            output.push_str("[REDACTED]");
            break;
        }
        let prefix = [
            "sk-",
            concat!("gh", "p_"),
            "gho_",
            "tskey-",
            concat!("AK", "IA"),
            "AIza",
            "xoxb-",
            "Bearer ",
            "password=",
            "token=",
        ]
        .into_iter()
        .find(|prefix| rest.starts_with(prefix));
        if let Some(prefix) = prefix {
            let value = &rest[prefix.len()..];
            let len = value
                .find(|ch: char| {
                    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | '}' | ']' | '&')
                })
                .unwrap_or(value.len());
            if len > 0 {
                output.push_str("[REDACTED]");
                offset += prefix.len() + len;
                continue;
            }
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

#[derive(Serialize)]
pub struct Summary {
    pub session_id: String,
    pub harness: String,
    pub started_utc: Option<String>,
    pub updated_utc: Option<String>,
    pub turn_count: usize,
    pub preview: String,
}

pub fn list(
    home: &Path,
    harness: Option<&str>,
    since: Option<&str>,
    limit: usize,
) -> Result<Vec<Summary>> {
    ensure!(limit <= 100, "limit exceeds 100");
    let since_day = since
        .map(|date| utc::date_days(date).context("invalid since date"))
        .transpose()?;
    let mut result = Vec::new();
    for candidate in candidates(home, harness)? {
        let Some(session) = load(&candidate) else {
            continue;
        };
        let started = session
            .turns
            .iter()
            .find_map(|turn| turn.timestamp_utc.clone());
        let updated = latest_tail_timestamp(&candidate).or_else(|| {
            session
                .turns
                .iter()
                .rev()
                .find_map(|turn| turn.timestamp_utc.clone())
        });
        if since_day.is_some_and(|day| {
            updated
                .as_deref()
                .and_then(|time| utc::timestamp(time).map(|stamp| stamp.0 / utc::DAY_SECONDS))
                .is_none_or(|updated| updated < day)
        }) {
            continue;
        }
        let preview = session
            .turns
            .iter()
            .find(|turn| {
                turn.role == "user"
                    && ![
                        "# AGENTS.md",
                        "<INSTRUCTIONS>",
                        "<environment_context>",
                        "<user_instructions>",
                    ]
                    .iter()
                    .any(|prefix| turn.text.trim_start().starts_with(prefix))
            })
            .map_or(String::new(), |turn| safe_text(&turn.text, 160));
        result.push(Summary {
            session_id: session.id,
            harness: session.harness.into(),
            started_utc: started,
            updated_utc: updated,
            turn_count: session.turns.len(),
            preview,
        });
    }
    result.sort_unstable_by(|a, b| {
        b.updated_utc
            .cmp(&a.updated_utc)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    result.truncate(limit);
    Ok(result)
}

/// Return bounded metadata from the same scanner and redactor as `list`.
pub fn summary() -> Result<Value> {
    let home = home()?;
    let mut rows = Vec::new();
    for harness in ["claude", "codex", "antigravity"] {
        rows.extend(list(&home, Some(harness), None, FILES_PER_HARNESS)?);
    }
    rows.sort_unstable_by(|a, b| {
        b.updated_utc
            .cmp(&a.updated_utc)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    let mut by_harness = BTreeMap::new();
    for harness in ["claude", "codex", "antigravity"] {
        let matching: Vec<_> = rows.iter().filter(|row| row.harness == harness).collect();
        let newest = matching
            .iter()
            .filter_map(|row| row.updated_utc.as_ref())
            .max();
        by_harness.insert(
            harness,
            json!({"count": matching.len(), "newest_utc": newest}),
        );
    }
    let total = rows.len();
    let recent: Vec<_> = rows
        .into_iter()
        .take(8)
        .map(|row| {
            json!({
                "session_id": row.session_id, "harness": row.harness,
                "updated_utc": row.updated_utc, "turn_count": row.turn_count,
                "preview": row.preview,
            })
        })
        .collect();
    Ok(json!({"total_sessions": total, "by_harness": by_harness, "recent": recent}))
}

fn terms(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

#[derive(Serialize)]
pub struct Match {
    pub session_id: String,
    pub harness: String,
    pub turn_index: usize,
    pub role: String,
    pub score: f64,
    pub timestamp_utc: Option<String>,
    pub snippet: String,
}

pub fn search(home: &Path, query: &str, harness: Option<&str>, limit: usize) -> Result<Vec<Match>> {
    ensure!(limit <= 50, "limit exceeds 50");
    let query_terms: BTreeSet<_> = terms(query).collect();
    ensure!(!query_terms.is_empty(), "query needs at least one word");
    let mut rows = Vec::new();
    let mut frequency = BTreeMap::<String, usize>::new();
    let mut total_length = 0usize;
    let mut documents = 0usize;
    for candidate in candidates(home, harness)? {
        let Some(session) = load(&candidate) else {
            continue;
        };
        for turn in session.turns {
            let mut counts = BTreeMap::<String, usize>::new();
            let mut length = 0;
            for term in terms(&turn.text) {
                length += 1;
                if query_terms.contains(&term) {
                    *counts.entry(term).or_default() += 1;
                }
            }
            documents += 1;
            total_length += length;
            for term in counts.keys() {
                *frequency.entry(term.clone()).or_default() += 1;
            }
            if !counts.is_empty() {
                rows.push((session.id.clone(), session.harness, turn, length, counts));
            }
        }
    }
    if documents == 0 {
        return Ok(Vec::new());
    }
    let average = (total_length as f64 / documents as f64).max(1.0);
    let mut ranked: Vec<_> = rows
        .into_iter()
        .map(|(session_id, harness, turn, length, counts)| {
            let normalization = 1.2 * (0.25 + 0.75 * length as f64 / average);
            let score = counts
                .iter()
                .map(|(term, count)| {
                    let matches = frequency[term] as f64;
                    let idf = ((documents as f64 - matches + 0.5) / (matches + 0.5)).ln_1p();
                    idf * *count as f64 * 2.2 / (*count as f64 + normalization)
                })
                .sum();
            Match {
                session_id,
                harness: harness.into(),
                turn_index: turn.index,
                role: turn.role,
                score,
                timestamp_utc: turn.timestamp_utc,
                snippet: search_snippet(&turn.text, &query_terms),
            }
        })
        .collect();
    ranked.sort_unstable_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.session_id.cmp(&b.session_id))
            .then_with(|| a.turn_index.cmp(&b.turn_index))
    });
    ranked.truncate(limit);
    Ok(ranked)
}

#[derive(Serialize)]
pub struct ReadResult {
    pub session_id: String,
    pub total_turns: usize,
    pub from: usize,
    pub to: usize,
    pub truncated: bool,
    pub turns: Vec<Turn>,
}

pub fn read(
    home: &Path,
    session_id: &str,
    from: usize,
    to: Option<usize>,
    max_bytes: usize,
) -> Result<ReadResult> {
    ensure!(
        max_bytes > 0 && max_bytes <= MAX_READ_BYTES,
        "max_bytes must be 1..=65536"
    );
    let (harness, stem) = session_id.split_once(':').context("invalid session_id")?;
    ensure!(
        !stem.is_empty()
            && stem.len() <= 160
            && stem
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "invalid session_id"
    );
    let mut found = None;
    for candidate in candidates(home, Some(harness))? {
        if candidate_id(&candidate).as_deref() == Some(session_id) {
            ensure!(found.is_none(), "ambiguous session_id");
            found = load(&candidate);
        }
    }
    let session = found.context("session not found")?;
    let total = session.turns.len();
    ensure!(from <= total, "from exceeds total_turns");
    let end = to.unwrap_or(total).min(total);
    ensure!(end >= from, "to precedes from");
    let mut turns = Vec::new();
    let mut used = 0;
    let mut partial = false;
    for mut turn in session
        .turns
        .into_iter()
        .skip(from)
        .take((end - from).min(MAX_READ_TURNS))
    {
        turn.text = redact(&turn.text);
        let remaining = max_bytes - used;
        if remaining == 0 {
            break;
        }
        if turn.text.len() > remaining {
            let mut boundary = remaining;
            while !turn.text.is_char_boundary(boundary) {
                boundary -= 1;
            }
            turn.text.truncate(boundary);
            partial = true;
            turns.push(turn);
            break;
        }
        used += turn.text.len();
        turns.push(turn);
    }
    let actual_to = from + turns.len();
    Ok(ReadResult {
        session_id: session_id.into(),
        total_turns: total,
        from,
        to: actual_to,
        truncated: partial || actual_to < end,
        turns,
    })
}
