use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::kb::Kind;
use crate::local_file::{read_text, reject_secrets};
use crate::utc::{DAY_SECONDS, timestamp};

const COHORT_BYTES: usize = 16 * 1024 * 1024;
const INSTRUCTION_BYTES: usize = 256 * 1024;

#[derive(Default, Serialize)]
pub struct HygieneSummary {
    pub l0_candidates: usize,
    pub dormant_skills: usize,
    pub oversized_instructions: usize,
    pub high_friction_skills: usize,
}

#[derive(Serialize)]
struct HygieneCandidate {
    id: String,
    kind: &'static str,
    target_path: String,
    reason: String,
    action: &'static str,
    priority: &'static str,
}

fn instruction_paths(root: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for name in [
        "AGENTS.md",
        "CLAUDE.md",
        "global-instructions/core.md",
        ".codex/AGENTS.md",
        ".claude/CLAUDE.md",
    ] {
        let path = root.join(name);
        if fs::symlink_metadata(&path).is_ok() {
            paths.push(path);
        }
    }
    for directory in [
        "rules",
        "global-instructions/rules",
        ".claude/rules",
        ".kiro/steering",
    ] {
        let dir = root.join(directory);
        match fs::symlink_metadata(&dir) {
            Ok(metadata) => {
                ensure!(
                    metadata.is_dir(),
                    "instruction rules path must be a real directory"
                );
                for entry in fs::read_dir(dir)?.take(256) {
                    let entry = entry?;
                    if entry.path().extension().is_some_and(|ext| ext == "md") {
                        paths.push(entry.path());
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    paths.sort();
    Ok(paths)
}

pub fn hygiene(
    fleet: &crate::schema::Fleet,
    method_root: Option<&Path>,
    cohort: Option<&Path>,
) -> Result<(HygieneSummary, serde_json::Value)> {
    let method = crate::method::discover_method(Some(fleet));
    let value = serde_json::to_value(&method)?;
    let mut summary = HygieneSummary::default();
    let mut l0 = Vec::new();
    let mut l1 = Vec::new();
    for skill in value["skills"].as_array().into_iter().flatten() {
        let name = skill["name"].as_str().unwrap_or_default();
        let status = skill["health_status"].as_str().unwrap_or_default();
        let invocations = skill["invocations_30d"].as_u64().unwrap_or(0);
        let friction = skill["friction_count"].as_u64().unwrap_or(0);
        let (kind, reason, action) = if status == "dormant" && invocations == 0 {
            summary.dormant_skills += 1;
            (
                "dormant_skill",
                "dormant with zero invocations in 30 days".to_owned(),
                "prune_or_archive",
            )
        } else if status == "review_needed" || friction > 0 {
            summary.high_friction_skills += 1;
            (
                "high_friction_skill",
                format!("health_status={status}; friction_count={friction}"),
                "revise_l0_skill",
            )
        } else {
            continue;
        };
        l0.push(HygieneCandidate {
            id: format!("skill:{name}"),
            kind,
            target_path: name.to_owned(),
            reason,
            action,
            priority: "medium",
        });
    }
    let root = method_root.map(Path::to_path_buf).or_else(|| {
        fleet
            .method
            .as_ref()
            .and_then(|method| method.path.as_deref())
            .and_then(|path| {
                crate::adapters::config_relative_path(
                    path,
                    fleet
                        .config_path
                        .as_deref()
                        .unwrap_or(Path::new("fleet.yaml")),
                )
                .ok()
            })
    });
    let mut paths = Vec::new();
    if let Some(root) = root.filter(|root| method_root.is_some() || root.exists()) {
        ensure!(
            fs::symlink_metadata(&root)?.is_dir(),
            "method root must be a real directory"
        );
        paths.extend(instruction_paths(&root)?);
    }
    if let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        paths.extend(instruction_paths(&home)?);
    }
    paths.sort();
    paths.dedup();
    for path in paths {
        let text = read_text(&path, INSTRUCTION_BYTES)?;
        reject_secrets(&text)?;
        let mut seen = BTreeSet::new();
        let duplicate = text
            .lines()
            .filter(|line| line.starts_with('#'))
            .any(|line| !seen.insert(line.trim().to_owned()));
        let lines = text.lines().count();
        let codex = path.ends_with(".codex/AGENTS.md");
        let over_budget = if codex {
            text.len() > 24_576
        } else {
            lines > 200
        };
        if over_budget || duplicate {
            summary.oversized_instructions += usize::from(over_budget);
            l0.push(HygieneCandidate {
                id: format!("instruction:{}", path.display()),
                kind: "instruction_rule",
                target_path: path.display().to_string(),
                reason: format!(
                    "{}; duplicate_heading={duplicate}",
                    if codex {
                        format!("{} / 24576 bytes", text.len())
                    } else {
                        format!("{lines} / 200 lines")
                    }
                ),
                action: "trim_or_cite_l0",
                priority: "medium",
            });
        }
    }
    if let Some(cohort) = cohort {
        let text = read_text(cohort, COHORT_BYTES)?;
        for session in parse(&text)? {
            if session.receipt.tool_retries >= 5
                || session
                    .receipt
                    .latency_overhead_ratio
                    .is_some_and(|ratio| ratio > 4.0)
            {
                l1.push(HygieneCandidate {
                    id: format!("session:{}", session.receipt.session_id),
                    kind: "tool_loop",
                    target_path: cohort.display().to_string(),
                    reason: format!(
                        "{} tool retries; latency overhead {}x",
                        session.receipt.tool_retries,
                        session.receipt.latency_overhead_ratio.unwrap_or(0.0)
                    ),
                    action: "review_single_shot_validation",
                    priority: "high",
                });
            }
        }
    }
    summary.l0_candidates = l0.len();
    Ok((
        summary,
        serde_json::json!({"l0_candidates": l0, "l1_index_candidates": l1}),
    ))
}

fn run_hygiene(options: HygieneOptions, out: &mut impl Write) -> Result<()> {
    let fleet = crate::schema::load(&options.config)?;
    let (summary, details) = hygiene(
        &fleet,
        options.method_root.as_deref(),
        options.cohort.as_deref(),
    )?;
    let report = serde_json::json!({"summary": summary, "l0_candidates": details["l0_candidates"], "l1_index_candidates": details["l1_index_candidates"]});
    if options.json {
        crate::json(out, &report)
    } else {
        writeln!(
            out,
            "L0 candidates: {}; L1 index candidates: {}",
            summary.l0_candidates,
            report["l1_index_candidates"].as_array().map_or(0, Vec::len)
        )
        .map_err(Into::into)
    }
}

#[derive(Args)]
pub struct Options {
    #[command(subcommand)]
    command: Option<Command>,
    #[arg(long)]
    traces: Option<PathBuf>,
    #[arg(long)]
    skills_dir: Option<PathBuf>,
    /// Measure recent activation relative to the newest receipt.
    #[arg(long, default_value_t = 30)]
    dead_days: u32,
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
enum Command {
    Digest(RetroDigestOptions),
    Hygiene(HygieneOptions),
    Dataset(DatasetOptions),
    /// Preview or record findings from recent traces.
    IngestTraces(IngestTraceOptions),
    Ratchet {
        #[arg(long)]
        json: bool,
    },
    Eval {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args)]
struct RetroDigestOptions {
    #[arg(long, conflicts_with = "window")]
    date: Option<String>,
    #[arg(long, value_parser = ["24h"])]
    window: Option<String>,
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

fn run_retro_digest(options: RetroDigestOptions, out: &mut impl Write) -> Result<()> {
    use serde_json::json;
    let date = options.date.clone().map_or_else(
        || {
            crate::utc::date_from_days(
                crate::utc::now_days()? - i64::from(options.window.is_none()),
            )
        },
        Ok,
    )?;
    let day = crate::utc::date_days(&date).context("date must be YYYY-MM-DD")?;
    let (start, end) = if options.window.is_some() {
        let end = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis();
        let end = u64::try_from(end)?;
        (end.saturating_sub(86_400_000), end)
    } else {
        let start = u64::try_from(day * DAY_SECONDS * 1000).context("date predates Unix epoch")?;
        (start, start + 86_400_000)
    };
    let fleet = options
        .config
        .as_deref()
        .map(crate::schema::load)
        .transpose()?;
    let local = crate::traces::retro_window(None, start, end);
    let sessions = crate::traces::retro_sessions(start, end);
    let mut sources = vec![
        json!({"source":"local_traces", "evidence":local}),
        json!({"source":"harness_sessions", "evidence":sessions}),
    ];
    if fleet
        .as_ref()
        .is_some_and(|f| crate::traces::backend(Some(f)) == crate::schema::TracingBackend::Mlflow)
    {
        sources.push(json!({"source":"mlflow", "evidence":crate::traces::retro_window(fleet.as_ref(), start, end)}));
    }
    let findings =
        crate::ratchet::ratchet().unwrap_or_else(|_| json!({"status":"source_unavailable"}));
    sources.push(json!({"source":"retro_findings", "scope":"current ledger", "evidence":findings}));
    let hygiene = fleet.as_ref().map(|f| hygiene(f, None, None));
    let standalone_hygiene = || -> Result<Value> {
        let home = crate::sessions::home()?;
        let mut oversized = 0;
        for path in instruction_paths(&home)? {
            oversized += usize::from(read_text(&path, INSTRUCTION_BYTES)?.lines().count() > 200);
        }
        Ok(json!({"status":"ok","oversized_instructions":oversized}))
    };
    sources.push(
        json!({"source":"local_hygiene", "scope":"this host only", "evidence":match hygiene {
            Some(Ok((summary, _))) => json!({"status":"ok","summary":summary}),
            Some(Err(_)) => json!({"status":"source_unavailable"}),
            None => standalone_hygiene().unwrap_or_else(|_| json!({"status":"source_unavailable"})),
        }}),
    );
    let trace_sources = &sources[..sources.len() - 2];
    let unavailable = trace_sources
        .iter()
        .all(|source| source["evidence"]["status"] != "ok");
    let source_partial = trace_sources.iter().any(|source| {
        !matches!(
            source["evidence"]["status"].as_str(),
            Some("ok" | "not_configured")
        )
    });
    let incomplete_day = options.window.is_none() && day >= crate::utc::now_days()?;
    let truncated = trace_sources
        .iter()
        .any(|source| source["evidence"]["truncated"] == true);
    let empty = trace_sources.iter().all(|source| {
        source["evidence"]["traces"]
            .as_array()
            .is_none_or(Vec::is_empty)
    });
    sources.push(
        json!({"source":"loop_findings","evidence":retro_loop_findings(start, end)
        .unwrap_or_else(|_| json!({"status":"source_unavailable"}))}),
    );
    let mut hosts_missing: Vec<_> = fleet
        .as_ref()
        .into_iter()
        .flat_map(|f| f.hosts.values())
        .enumerate()
        .filter(|(_, host)| !matches!(host.connection, crate::schema::Connection::Local {}))
        .map(|(index, _)| format!("configured_remote_{}: unknown coverage", index + 1))
        .collect();
    if local["status"] != "ok" && sessions["status"] != "ok" {
        hosts_missing.push("this host: unknown coverage".to_owned());
    }
    let status = if unavailable {
        "source_unavailable"
    } else if truncated {
        "truncated"
    } else if incomplete_day || source_partial {
        "partial"
    } else if empty && hosts_missing.is_empty() {
        "zero_activity"
    } else if empty {
        "unknown"
    } else {
        "activity"
    };
    let report = json!({"date":date,"timezone":"UTC","start_ms":start,"end_ms":end,
        "status":status,"incomplete_day":incomplete_day,"status_scope":"dated traces","coverage":if unavailable || !hosts_missing.is_empty() {"unknown"} else if truncated || incomplete_day || source_partial {"partial"} else {"this host only"},
        "hosts_covered":if local["status"] == "ok" || sessions["status"] == "ok" {vec!["this host"]} else {vec![]},
        "hosts_missing":hosts_missing,"sources":sources});
    let root = crate::sessions::home()?.join(".keel/retro");
    let stem = if options.window.is_some() {
        format!("{date}-window-24h")
    } else {
        date.clone()
    };
    let markdown = format!(
        "# Retro digest: {date}\n\nTimezone: UTC\n\nStatus: {status}\n\n```json\n{}\n```\n",
        serde_json::to_string_pretty(&report)?
    );
    crate::managed_fs::atomic_write(&root.join(format!("{stem}.md")), markdown.as_bytes(), None)?;
    crate::managed_fs::atomic_write(
        &root.join(format!("{stem}.json")),
        &serde_json::to_vec_pretty(&report)?,
        None,
    )?;
    if options.json {
        crate::json(out, &report)
    } else {
        write!(out, "{markdown}").map_err(Into::into)
    }
}

fn retro_loop_findings(start: u64, end: u64) -> Result<Value> {
    use serde_json::json;
    let root = crate::sessions::home()?.join(".keel/receipts");
    let Some(entries) = crate::managed_fs::complete_entries(&root, 512)? else {
        return Ok(json!({"status":"truncated"}));
    };
    let mut counts = BTreeMap::<String, usize>::new();
    let mut remaining = 2 * 1024 * 1024;
    for entry in entries {
        let path = entry.path();
        if !entry.file_name().to_string_lossy().starts_with("loop-run-") {
            continue;
        }
        let metadata = crate::managed_fs::regular_file_without_links(&path)?
            .context("missing loop receipt")?;
        let time = u64::try_from(
            metadata
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis(),
        )?;
        if time < start || time >= end {
            continue;
        }
        let limit = remaining.min(1024 * 1024);
        let bytes = crate::managed_fs::read_prefix(&path, limit + 1)?;
        if bytes.len() > limit {
            return Ok(json!({"status":"truncated","counts":counts}));
        }
        remaining -= bytes.len();
        let row: Value = serde_json::from_slice(&bytes)?;
        let status = match row["status"].as_str() {
            Some("applied") => "applied",
            Some("planned") => "planned",
            _ => "unknown",
        };
        *counts.entry(status.to_owned()).or_default() += 1;
    }
    Ok(
        json!({"status":if counts.is_empty() {"zero_activity"} else {"ok"},"time_basis":"receipt modification time","counts":counts}),
    )
}

#[derive(Args)]
struct IngestTraceOptions {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    project: Option<String>,
    #[arg(long, default_value_t = 20)]
    limit: usize,
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct DatasetOptions {
    /// Export only minimized frozen eval cases, including when the ledger is empty.
    #[arg(long, conflicts_with_all = ["input","harness","holdout","min_turns"])]
    frozen_findings: bool,
    #[arg(long, requires = "frozen_findings")]
    expected_sha256: Option<String>,
    #[arg(long)]
    input: Option<PathBuf>,
    #[arg(long, value_parser = ["claude", "codex", "antigravity", "cursor", "kiro"])]
    harness: Option<String>,
    #[arg(long, default_value_t = 0.15)]
    holdout: f64,
    #[arg(long, default_value_t = 2)]
    min_turns: usize,
    #[arg(long)]
    out_dir: Option<PathBuf>,
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct HygieneOptions {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    method_root: Option<PathBuf>,
    #[arg(long)]
    cohort: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

impl Options {
    pub fn json_requested(&self) -> bool {
        self.json
            || self.command.as_ref().is_some_and(|command| match command {
                Command::Digest(options) => options.json,
                Command::Hygiene(options) => options.json,
                Command::Dataset(options) => options.json,
                Command::IngestTraces(options) => options.json,
                Command::Ratchet { json } | Command::Eval { json } => *json,
            })
    }
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Merged,
    Failed,
    Abandoned,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt<'a> {
    #[serde(borrow)]
    session_id: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    timestamp: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    model: std::borrow::Cow<'a, str>,
    skills_loaded: BTreeSet<String>,
    tool_retries: u32,
    #[serde(default)]
    latency_overhead_ratio: Option<f64>,
    hook_blocks: u32,
    tokens_used: u64,
    outcome: Outcome,
    notes: Vec<String>,
}

struct Session<'a> {
    time: (i64, u32),
    receipt: Receipt<'a>,
}

fn parse(text: &str) -> Result<Vec<Session<'_>>> {
    reject_secrets(text)?;
    let mut sessions = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let receipt: Receipt = serde_json::from_str(line)
            .map_err(|_| anyhow::anyhow!("invalid trace receipt at line {}", index + 1))?;
        for value in [
            receipt.session_id.as_ref(),
            &receipt.timestamp,
            &receipt.model,
        ]
        .into_iter()
        .chain(receipt.skills_loaded.iter().map(String::as_str))
        .chain(receipt.notes.iter().map(String::as_str))
        {
            reject_secrets(value)
                .with_context(|| format!("trace receipt at line {}", index + 1))?;
        }
        ensure!(
            !receipt.session_id.trim().is_empty()
                && !receipt.model.trim().is_empty()
                && receipt
                    .skills_loaded
                    .iter()
                    .all(|skill| !skill.trim().is_empty()),
            "empty session ID, model or skill at line {}",
            index + 1
        );
        let time = timestamp(&receipt.timestamp)
            .with_context(|| format!("invalid timestamp at line {}", index + 1))?;
        sessions.push(Session { time, receipt });
    }
    let mut ids = BTreeSet::new();
    for session in &sessions {
        ensure!(
            ids.insert(session.receipt.session_id.as_ref()),
            "duplicate trace session ID"
        );
    }
    sessions.sort_unstable_by(|a, b| {
        a.time
            .cmp(&b.time)
            .then_with(|| a.receipt.session_id.cmp(&b.receipt.session_id))
    });
    Ok(sessions)
}

fn installed(dir: &Path) -> Result<BTreeSet<String>> {
    let mut skills = BTreeSet::new();
    ensure!(
        fs::symlink_metadata(dir)?.is_dir(),
        "skills directory must be a real directory"
    );
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        match fs::symlink_metadata(entry.path().join("SKILL.md")) {
            Ok(metadata) if metadata.is_file() => {
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("skill directory name is not UTF-8"))?;
                reject_secrets(&name)?;
                skills.insert(name);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("check skill inventory"),
        }
    }
    Ok(skills)
}

#[derive(Default, Serialize)]
struct Metrics {
    observations: usize,
    tool_retries: u64,
    hook_blocks: u64,
    failed: usize,
    abandoned: usize,
    mean_tokens: f64,
    friction_rate: f64,
    failure_rate: f64,
}

fn metrics<'a, 'b>(sessions: impl Iterator<Item = &'a Session<'b>>) -> Metrics
where
    'b: 'a,
{
    let mut result = Metrics::default();
    let mut tokens = 0_u128;
    for session in sessions {
        let receipt = &session.receipt;
        result.observations += 1;
        result.tool_retries += u64::from(receipt.tool_retries);
        result.hook_blocks += u64::from(receipt.hook_blocks);
        result.failed += usize::from(receipt.outcome == Outcome::Failed);
        result.abandoned += usize::from(receipt.outcome == Outcome::Abandoned);
        tokens += u128::from(receipt.tokens_used);
    }
    if result.observations > 0 {
        let total = result.observations as f64;
        result.friction_rate = (result.tool_retries + result.hook_blocks) as f64 / total;
        result.failure_rate = result.failed as f64 / total;
        result.mean_tokens = tokens as f64 / total;
    }
    result
}

#[derive(Serialize)]
struct SkillHealth<'a> {
    skill: &'a str,
    recent_activations: usize,
    #[serde(flatten)]
    metrics: Metrics,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SkillProposal<'a> {
    BehavioralNote {
        skill: Option<&'a str>,
        note: &'a str,
        session_ids: Vec<&'a str>,
        recommendation: &'static str,
    },
    DeadWeight {
        skill: &'a str,
        last_activation: Option<&'a str>,
        recommendation: &'static str,
    },
    FrictionHotspot {
        skill: &'a str,
        rate: f64,
        cohort_rate: f64,
        ratio: f64,
        session_ids: Vec<&'a str>,
        friction_session_ids: Vec<&'a str>,
        recommendation: &'static str,
    },
    ModelShiftDrift {
        skill: &'a str,
        before_model: &'a str,
        after_model: &'a str,
        before: Metrics,
        after: Metrics,
        before_session_ids: Vec<&'a str>,
        after_session_ids: Vec<&'a str>,
        recommendation: &'static str,
    },
}

impl SkillProposal<'_> {
    fn summary(&self) -> (&str, &str, &str) {
        match self {
            Self::BehavioralNote {
                skill,
                recommendation,
                ..
            } => (
                "behavioral_note",
                skill.unwrap_or("unattributed"),
                recommendation,
            ),
            Self::DeadWeight {
                skill,
                recommendation,
                ..
            } => ("dead_weight", skill, recommendation),
            Self::FrictionHotspot {
                skill,
                recommendation,
                ..
            } => ("friction_hotspot", skill, recommendation),
            Self::ModelShiftDrift {
                skill,
                recommendation,
                ..
            } => ("model_shift_drift", skill, recommendation),
        }
    }
}

#[derive(Serialize)]
struct KnowledgeCandidate<'a> {
    kind: Kind,
    note: &'a str,
    session_ids: Vec<&'a str>,
    command: Vec<String>,
}

#[derive(Serialize)]
struct Report<'a> {
    cohort: Metrics,
    dead_days: u32,
    as_of: Option<&'a str>,
    skill_health: Vec<SkillHealth<'a>>,
    skill_proposals: Vec<SkillProposal<'a>>,
    kb_candidates: Vec<KnowledgeCandidate<'a>>,
}

fn session_ids<'a>(sessions: &[&'a Session<'_>]) -> Vec<&'a str> {
    sessions
        .iter()
        .map(|session| session.receipt.session_id.as_ref())
        .collect()
}

fn drift<'a>(skill: &'a str, sessions: &[&'a Session<'_>]) -> Option<SkillProposal<'a>> {
    // Compare adjacent periods. If a model returns after a rollback, its older
    // period does not contribute to the new period's rates.
    let after_model = &sessions.last()?.receipt.model;
    let boundary = sessions
        .iter()
        .rposition(|session| session.receipt.model != *after_model)?
        + 1;
    let (history, after_sessions) = sessions.split_at(boundary);
    let before_model = &history.last()?.receipt.model;
    let before_start = history
        .iter()
        .rposition(|session| session.receipt.model != *before_model)
        .map_or(0, |index| index + 1);
    let before_sessions = &history[before_start..];
    let latest_before = before_sessions.last()?;
    let first_after = after_sessions.first()?;
    if latest_before.time == first_after.time {
        return None;
    }
    let before = metrics(before_sessions.iter().copied());
    let after = metrics(after_sessions.iter().copied());
    let before_retry_rate = before.tool_retries as f64 / before.observations as f64;
    let after_retry_rate = after.tool_retries as f64 / after.observations as f64;
    (after.failure_rate > before.failure_rate || after_retry_rate > before_retry_rate)
        .then(|| SkillProposal::ModelShiftDrift {
            skill,
            before_model: &latest_before.receipt.model,
            after_model: &first_after.receipt.model,
            before,
            after,
            before_session_ids: session_ids(before_sessions),
            after_session_ids: session_ids(after_sessions),
            recommendation: "Review steps that duplicate the current model's capabilities. Narrow or remove them and compare the next cohort.",
        })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum NoteRoute {
    Knowledge(Kind),
    Behavior,
}

fn note_route(note: &str) -> Option<(NoteRoute, &str)> {
    let note = note.trim();
    if let Some((prefix, body)) = note.split_once(':') {
        let route = match prefix.trim().to_ascii_lowercase().as_str() {
            "decision" | "adr" | "architecture" => Some(NoteRoute::Knowledge(Kind::Decision)),
            "fact" | "factual" | "lesson" | "pattern" => Some(NoteRoute::Knowledge(Kind::Lesson)),
            "rfc" | "behavior" | "behaviour" | "skill" | "rule" | "instruction" => {
                Some(NoteRoute::Behavior)
            }
            _ => None,
        };
        if let Some(route) = route {
            return (!body.trim().is_empty()).then_some((route, body.trim()));
        }
    }
    let lower = note.to_lowercase();
    let (subject, predicate) = lower.split_once(char::is_whitespace)?;
    if [
        "always", "never", "use", "run", "retry", "avoid", "prefer", "check", "add", "remove",
        "update", "load",
    ]
    .contains(&subject)
        || lower.contains(" should ")
        || lower.contains(" must ")
    {
        return Some((NoteRoute::Behavior, note));
    }
    if ["architecture ", "adr-", "the architecture "]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return Some((NoteRoute::Knowledge(Kind::Decision), note));
    }
    predicate
        .split_whitespace()
        .any(|word| {
            matches!(
                word,
                "owns" | "stores" | "requires" | "uses" | "provides" | "contains"
            )
        })
        .then_some((NoteRoute::Knowledge(Kind::Lesson), note))
}

#[derive(Default)]
struct NoteSuggestions<'a> {
    knowledge: Vec<KnowledgeCandidate<'a>>,
    behavior: Vec<SkillProposal<'a>>,
}

fn routed_notes<'a>(sessions: &'a [Session<'_>]) -> NoteSuggestions<'a> {
    let mut notes = BTreeMap::<_, (_, BTreeMap<_, _>)>::new();
    for session in sessions {
        for note in &session.receipt.notes {
            if let Some((route, body)) = note_route(note) {
                let normalized = body
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
                let (_, evidence) = notes
                    .entry((route, normalized))
                    .or_insert_with(|| (body, BTreeMap::new()));
                evidence.insert(
                    session.receipt.session_id.as_ref(),
                    &session.receipt.skills_loaded,
                );
            }
        }
    }

    let mut suggestions = NoteSuggestions::default();
    for ((route, _), (note, evidence)) in notes {
        if evidence.len() < 2 {
            continue;
        }
        let session_ids: Vec<_> = evidence.keys().copied().collect();
        match route {
            NoteRoute::Knowledge(kind) => suggestions.knowledge.push(KnowledgeCandidate {
                kind,
                note,
                command: propose_command(kind, note, session_ids[0], session_ids[1]),
                session_ids,
            }),
            NoteRoute::Behavior => {
                let mut inventories = evidence.values();
                let skill = inventories.next().and_then(|first| {
                    let mut shared = first
                        .iter()
                        .filter(|skill| inventories.clone().all(|skills| skills.contains(*skill)));
                    let candidate = shared.next()?;
                    shared.next().is_none().then_some(candidate.as_str())
                });
                suggestions.behavior.push(SkillProposal::BehavioralNote {
                    skill,
                    note,
                    session_ids,
                    recommendation: "Review the repeated instruction for a skill or rule change.",
                });
            }
        }
    }
    suggestions
}

fn propose_command(kind: Kind, note: &str, first: &str, second: &str) -> Vec<String> {
    let title_end = note.floor_char_boundary(note.len().min(100));
    [
        "keel",
        "kb",
        "propose",
        "--kb-dir",
        "<kb-dir>",
        "--kind",
        kind.argument(),
        &format!("--title={}", &note[..title_end]),
        "--body-file",
        "<reviewed-note.md>",
        "--provenance",
        &format!("trace:{first},trace:{second}"),
        "--policy",
        "proposal-first",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn analyze<'a>(
    sessions: &'a [Session<'_>],
    installed: &'a BTreeSet<String>,
    dead_days: u32,
) -> Report<'a> {
    let cohort = metrics(sessions.iter());
    let newest = sessions.last();
    let cutoff = newest.map(|session| {
        (
            session.time.0 - i64::from(dead_days) * DAY_SECONDS,
            session.time.1,
        )
    });
    let mut by_skill = BTreeMap::<&str, Vec<_>>::new();
    for skill in installed {
        by_skill.insert(skill, Vec::new());
    }
    for session in sessions {
        for skill in &session.receipt.skills_loaded {
            by_skill.entry(skill).or_default().push(session);
        }
    }
    let suggestions = routed_notes(sessions);
    let mut report = Report {
        cohort,
        dead_days,
        as_of: newest.map(|session| session.receipt.timestamp.as_ref()),
        skill_health: Vec::new(),
        skill_proposals: Vec::new(),
        kb_candidates: suggestions.knowledge,
    };
    for (skill, activations) in by_skill {
        let recent_activations = activations
            .iter()
            .filter(|session| cutoff.is_some_and(|cutoff| session.time >= cutoff))
            .count();
        let health = metrics(activations.iter().copied());
        if cutoff.is_some() && recent_activations == 0 && installed.contains(skill) {
            report.skill_proposals.push(SkillProposal::DeadWeight {
                skill,
                last_activation: activations.last().map(|session| session.receipt.timestamp.as_ref()),
                recommendation: "Review whether to archive the skill or remove it from startup context.",
            });
        }
        if health.observations >= 2
            && report.cohort.friction_rate > 0.0
            && health.friction_rate >= 1.5 * report.cohort.friction_rate
        {
            report.skill_proposals.push(SkillProposal::FrictionHotspot {
                skill,
                rate: health.friction_rate,
                cohort_rate: report.cohort.friction_rate,
                ratio: health.friction_rate / report.cohort.friction_rate,
                session_ids: session_ids(&activations),
                friction_session_ids: activations.iter().filter_map(|session| {
                    let receipt = &session.receipt;
                    (receipt.tool_retries > 0 || receipt.hook_blocks > 0).then_some(receipt.session_id.as_ref())
                }).collect(),
                recommendation: "Inspect retries and hook blocks in the flagged sessions. Put the required preflight before the first affected tool call.",
            });
        }
        report.skill_proposals.extend(drift(skill, &activations));
        report.skill_health.push(SkillHealth {
            skill,
            recent_activations,
            metrics: health,
        });
    }
    report.skill_proposals.extend(suggestions.behavior);
    report
}

pub fn run(options: Options, out: &mut impl Write) -> Result<()> {
    match options.command {
        Some(Command::Digest(digest)) => return run_retro_digest(digest, out),
        Some(Command::Hygiene(hygiene)) => return run_hygiene(hygiene, out),
        Some(Command::Dataset(dataset)) => return run_dataset(dataset, out),
        Some(Command::IngestTraces(ingest)) => {
            return run_ingest_traces(ingest, options.json, out);
        }
        Some(Command::Ratchet { .. }) => return crate::json(out, &crate::ratchet::ratchet()?),
        Some(Command::Eval { .. }) => return crate::json(out, &crate::ratchet::eval()?),
        None => {}
    }
    if options.traces.is_none() && options.skills_dir.is_none() {
        return crate::json(out, &crate::ratchet::eval()?);
    }
    let traces = options
        .traces
        .as_deref()
        .context("--traces is required for cohort analysis")?;
    let text = read_text(traces, COHORT_BYTES)?;
    let sessions = parse(&text)?;
    let skills = options
        .skills_dir
        .as_deref()
        .map(installed)
        .transpose()?
        .unwrap_or_default();
    let report = analyze(&sessions, &skills, options.dead_days);
    if options.json {
        return crate::json(out, &report);
    }
    use crate::terminal;
    writeln!(
        out,
        "Sessions  {}   Cohort retries and blocks per session  {:.2}",
        report.cohort.observations, report.cohort.friction_rate
    )?;
    for health in &report.skill_health {
        writeln!(
            out,
            "{}  {} activations  {} recent  {:.2} retries and blocks per session",
            terminal(health.skill),
            health.metrics.observations,
            health.recent_activations,
            health.metrics.friction_rate
        )?;
    }
    for proposal in &report.skill_proposals {
        let (kind, skill, recommendation) = proposal.summary();
        writeln!(out, "{kind}  {}  {recommendation}", terminal(skill))?;
        match proposal {
            SkillProposal::BehavioralNote {
                note, session_ids, ..
            } => {
                writeln!(
                    out,
                    "  {}  Sessions {}",
                    terminal(note),
                    terminal(&session_ids.join(", "))
                )?;
            }
            SkillProposal::DeadWeight { .. } => {}
            SkillProposal::FrictionHotspot {
                ratio, session_ids, ..
            } => {
                writeln!(
                    out,
                    "  {ratio:.2}x baseline  Sessions {}",
                    terminal(&session_ids.join(", "))
                )?;
            }
            SkillProposal::ModelShiftDrift {
                before_model,
                after_model,
                before_session_ids,
                after_session_ids,
                ..
            } => {
                writeln!(
                    out,
                    "  {} ({}) → {} ({})",
                    terminal(before_model),
                    terminal(&before_session_ids.join(", ")),
                    terminal(after_model),
                    terminal(&after_session_ids.join(", "))
                )?;
            }
        }
    }
    for candidate in &report.kb_candidates {
        writeln!(out, "KB candidate  {}", terminal(candidate.note))?;
        writeln!(
            out,
            "  Sessions {}",
            terminal(&candidate.session_ids.join(", "))
        )?;
        writeln!(
            out,
            "  Suggested command arguments {}",
            serde_json::to_string(&candidate.command)?
        )?;
    }
    Ok(())
}

fn run_ingest_traces(options: IngestTraceOptions, json: bool, out: &mut impl Write) -> Result<()> {
    let fleet = crate::schema::load(&options.config)?;
    let traces =
        crate::traces::list_traces(Some(&fleet), options.limit, options.project.as_deref());
    ensure!(
        traces["status"] == "ok",
        "trace listing: {}",
        traces["status"].as_str().unwrap_or("unavailable")
    );
    let rows = traces["traces"].as_array().context("missing trace list")?;
    let report = crate::ratchet::ingest_traces(
        rows,
        crate::traces::backend(Some(&fleet)),
        options.apply,
        None,
    )?;
    if json || options.json || options.apply {
        return crate::json(out, &report);
    }
    writeln!(
        out,
        "{} new trace findings",
        report["findings"].as_array().map_or(0, Vec::len)
    )?;
    for finding in report["findings"].as_array().into_iter().flatten() {
        writeln!(
            out,
            "{}  {}  {}",
            finding["project"].as_str().unwrap_or("Unassigned"),
            finding["reason"].as_str().unwrap_or_default(),
            finding["suggested_remediation_tier"]
                .as_str()
                .unwrap_or_default(),
        )?;
    }
    Ok(())
}

const DATASET_FILE_BYTES: usize = 1024 * 1024;
const DATASET_FILES: usize = 64;
const LOCAL_TRANSCRIPT_BYTES: usize = 64 * 1024;
const LOCAL_TRANSCRIPT_ENTRIES: usize = 2048;
const DATASET_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Serialize)]
struct DatasetMessage {
    role: String,
    text: String,
}

#[derive(Serialize)]
struct DatasetExample<'a> {
    session_id: &'a str,
    turn_index: usize,
    messages: &'a [DatasetMessage],
}

#[derive(Serialize)]
struct DatasetPlan {
    sessions_total: usize,
    truncated_sessions: usize,
    train_sessions: usize,
    holdout_sessions: usize,
    train_examples: usize,
    holdout_examples: usize,
    estimated_tokens: usize,
    raw_message_bytes: usize,
    unique_message_bytes: usize,
    duplication_ratio: f64,
    estimated_lora_usd_low: f64,
    estimated_lora_usd_high: f64,
    applied: bool,
}

fn dataset_redact(text: &str) -> String {
    keel::local_file::redact(text)
}

fn dataset_message(role: &str, text: &str) -> Result<DatasetMessage> {
    ensure!(
        matches!(role, "user" | "assistant" | "system" | "tool"),
        "invalid turn role"
    );
    let text = dataset_redact(text);
    reject_secrets(&text)?;
    Ok(DatasetMessage {
        role: role.into(),
        text,
    })
}

fn transcript_content(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            let text = parts
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

fn dataset_line(value: &Value) -> Result<Option<DatasetMessage>> {
    let message = value.get("message").or_else(|| value.get("payload"));
    let role = value["role"]
        .as_str()
        .or_else(|| message?["role"].as_str())
        .or_else(|| {
            value["type"]
                .as_str()
                .filter(|kind| matches!(*kind, "user" | "assistant"))
        });
    let Some(role) = role else { return Ok(None) };
    // Native logs also contain developer instructions and non-conversation events.
    if !matches!(role, "user" | "assistant" | "system" | "tool") {
        return Ok(None);
    }
    let content = |row: &Value| {
        row["text"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| transcript_content(&row["content"]))
    };
    content(value)
        .or_else(|| message.and_then(content))
        .map(|text| dataset_message(role, &text))
        .transpose()
}

fn dataset_row(
    sessions: &mut BTreeMap<String, Vec<DatasetMessage>>,
    value: &Value,
    fallback: &str,
    harness: Option<&str>,
) -> Result<()> {
    let matches = |row: &Value| {
        harness.is_none_or(|selected| row["harness"].as_str().is_none_or(|name| name == selected))
    };
    if !matches(value) {
        return Ok(());
    }
    let id = value["session_id"]
        .as_str()
        .or_else(|| value["sessionId"].as_str())
        .unwrap_or(fallback);
    let turns = value["messages"]
        .as_array()
        .or_else(|| value["turns"].as_array())
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
    for turn in turns.iter().filter(|turn| matches(turn)) {
        if let Some(message) = dataset_line(turn)? {
            ensure!(!id.is_empty() && id.len() <= 256, "invalid session ID");
            reject_secrets(id)?;
            sessions.entry(id.into()).or_default().push(message);
        }
    }
    Ok(())
}

fn dataset_input(
    path: &Path,
    harness: Option<&str>,
) -> Result<BTreeMap<String, Vec<DatasetMessage>>> {
    use crate::managed_fs;
    let path = managed_fs::absolute(path)?;
    let files = if managed_fs::regular_file(&path)?.is_some() {
        vec![path]
    } else {
        ensure!(
            managed_fs::directory(&path)?.is_some(),
            "input path does not exist"
        );
        let entries = managed_fs::bounded_entries(&path, DATASET_FILES + 1)?;
        ensure!(
            entries.len() <= DATASET_FILES,
            "input directory exceeds 64 files"
        );
        entries.into_iter().map(|entry| entry.path()).collect()
    };
    let mut sessions = BTreeMap::new();
    for file in files {
        ensure!(
            managed_fs::regular_file(&file)?.is_some(),
            "input must contain regular files"
        );
        let text = read_text(&file, DATASET_FILE_BYTES)?;
        let fallback = file
            .file_stem()
            .and_then(|stem| stem.to_str())
            .context("invalid input filename")?;
        for (index, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(line)
                .with_context(|| format!("invalid JSONL at {}:{}", file.display(), index + 1))?;
            dataset_row(&mut sessions, &value, fallback, harness)?;
        }
    }
    Ok(sessions)
}

// Match Method telemetry's native roots. The sessions command only knows the
// other three harnesses. Share a traversal budget across each harness's roots.
fn dataset_transcripts(home: &Path, harness: &str) -> Result<Vec<PathBuf>> {
    let roots: &[&str] = match harness {
        "cursor" => &[".cursor/projects"],
        "kiro" => &[".kiro/sessions", ".kiro/spec-sessions", ".kiro/logs"],
        _ => return Ok(Vec::new()),
    };
    let mut pending: Vec<_> = roots
        .iter()
        .rev()
        .map(|root| (home.join(root), 3))
        .collect();
    let mut files = Vec::new();
    let mut remaining = LOCAL_TRANSCRIPT_ENTRIES;
    while let Some((dir, depth)) = pending.pop() {
        if remaining == 0 {
            break;
        }
        let entries = crate::managed_fs::bounded_entries(&dir, remaining)?;
        remaining -= entries.len();
        for entry in entries {
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() && depth > 0 {
                pending.push((path, depth - 1));
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "jsonl") {
                files.push((std::cmp::Reverse(entry.metadata()?.modified()?), path));
            }
        }
    }
    files.sort_unstable();
    Ok(files
        .into_iter()
        .take(DATASET_FILES)
        .map(|(_, path)| path)
        .collect())
}

fn dataset_local(harness: Option<&str>) -> Result<(BTreeMap<String, Vec<DatasetMessage>>, usize)> {
    let home = crate::managed_fs::absolute(&crate::sessions::home()?)?;
    let mut sessions = BTreeMap::new();
    let mut truncated_sessions = 0;
    for name in ["cursor", "kiro"]
        .into_iter()
        .filter(|name| harness.is_none_or(|h| h == *name))
    {
        let mut native = BTreeMap::new();
        for file in dataset_transcripts(&home, name)? {
            let mut bytes = crate::managed_fs::read_prefix(&file, LOCAL_TRANSCRIPT_BYTES + 1)?;
            if bytes.len() > LOCAL_TRANSCRIPT_BYTES {
                truncated_sessions += 1;
                bytes.truncate(
                    bytes[..LOCAL_TRANSCRIPT_BYTES]
                        .iter()
                        .rposition(|&b| b == b'\n')
                        .unwrap_or(0),
                );
            }
            // Different projects often use the same transcript filename.
            let fallback =
                dataset_digest(file.strip_prefix(&home)?.as_os_str().as_encoded_bytes())?;
            for line in bytes.split(|&b| b == b'\n') {
                if let Ok(row) = serde_json::from_slice(line) {
                    dataset_row(&mut native, &row, &fallback, Some(name))?;
                }
            }
        }
        sessions.extend(
            native
                .into_iter()
                .map(|(id, turns)| (format!("{name}:{id}"), turns)),
        );
    }
    if matches!(harness, Some("cursor" | "kiro")) {
        return Ok((sessions, truncated_sessions));
    }
    let summaries = crate::sessions::list(&home, harness, None, 100)?;
    for summary in summaries {
        reject_secrets(&summary.session_id)?;
        let read =
            crate::sessions::read(&home, &summary.session_id, 0, None, LOCAL_TRANSCRIPT_BYTES)?;
        if read.truncated {
            truncated_sessions += 1;
        }
        let turns = read
            .turns
            .iter()
            .filter(|turn| matches!(turn.role.as_str(), "user" | "assistant" | "system" | "tool"))
            .map(|turn| dataset_message(&turn.role, &turn.text))
            .collect::<Result<Vec<_>>>()?;
        sessions.insert(summary.session_id, turns);
    }
    Ok((sessions, truncated_sessions))
}

fn dataset_digest(bytes: &[u8]) -> Result<String> {
    crate::component::digest(bytes, DATASET_OUTPUT_BYTES as u64)
}

fn dataset_append(out: &mut Vec<u8>, example: &DatasetExample<'_>) -> Result<()> {
    let bytes = serde_json::to_vec(example)?;
    reject_secrets(std::str::from_utf8(&bytes)?)?;
    ensure!(
        out.len() + bytes.len() < DATASET_OUTPUT_BYTES,
        "dataset output exceeds 64 MiB"
    );
    out.extend_from_slice(&bytes);
    out.push(b'\n');
    Ok(())
}

fn run_dataset(options: DatasetOptions, out: &mut impl Write) -> Result<()> {
    use crate::managed_fs;
    ensure!(
        options.holdout.is_finite() && (0.0..=0.5).contains(&options.holdout),
        "holdout must be between 0.0 and 0.5"
    );
    ensure!(options.min_turns > 0, "min-turns must be positive");
    let out_dir = if options.apply {
        Some(managed_fs::absolute(
            options
                .out_dir
                .as_deref()
                .context("--apply requires --out-dir")?,
        )?)
    } else {
        None
    };
    if options.frozen_findings {
        let report =
            crate::ratchet::eval_dataset(out_dir.as_deref(), options.expected_sha256.as_deref())?;
        return crate::json(out, &report);
    }
    if let Some(dir) = &out_dir {
        managed_fs::check_directory(dir)?;
        for name in ["train.jsonl", "holdout.jsonl", "post-train.manifest.json"] {
            managed_fs::regular_file(&dir.join(name))?;
        }
    }
    let (sessions, truncated_sessions) = match &options.input {
        Some(path) => (dataset_input(path, options.harness.as_deref())?, 0),
        None => dataset_local(options.harness.as_deref())?,
    };
    let mut plan = DatasetPlan {
        sessions_total: sessions.len(),
        truncated_sessions,
        train_sessions: 0,
        holdout_sessions: 0,
        train_examples: 0,
        holdout_examples: 0,
        estimated_tokens: 0,
        raw_message_bytes: 0,
        unique_message_bytes: 0,
        duplication_ratio: 1.0,
        estimated_lora_usd_low: 0.0,
        estimated_lora_usd_high: 0.0,
        applied: false,
    };
    let mut train = Vec::new();
    let mut holdout = Vec::new();
    let mut unique = BTreeMap::<String, usize>::new();
    for (id, turns) in &sessions {
        if turns.len() < options.min_turns {
            continue;
        }
        let hash = dataset_digest(id.as_bytes())?;
        let bucket = u64::from_str_radix(&hash[..16], 16)? % 10_000;
        let held = bucket < (options.holdout * 10_000.0) as u64;
        if held {
            plan.holdout_sessions += 1;
        } else {
            plan.train_sessions += 1;
        }
        for (index, turn) in turns.iter().enumerate() {
            if turn.role != "assistant" {
                continue;
            }
            let example = DatasetExample {
                session_id: id,
                turn_index: index,
                messages: &turns[..=index],
            };
            for message in example.messages {
                let bytes = message.role.len() + message.text.len();
                plan.raw_message_bytes += bytes;
                let key = serde_json::to_vec(message)?;
                let digest = dataset_digest(&key)?;
                unique.entry(digest).or_insert(bytes);
            }
            if held {
                plan.holdout_examples += 1;
                dataset_append(&mut holdout, &example)?;
            } else {
                plan.train_examples += 1;
                dataset_append(&mut train, &example)?;
            }
        }
    }
    plan.unique_message_bytes = unique.values().sum();
    if plan.unique_message_bytes > 0 {
        plan.duplication_ratio = plan.raw_message_bytes as f64 / plan.unique_message_bytes as f64;
    }
    plan.estimated_tokens = plan.raw_message_bytes / 4;
    if plan.train_examples + plan.holdout_examples > 0 {
        plan.estimated_lora_usd_low = (plan.estimated_tokens as f64 * 0.000003).max(1.0);
        plan.estimated_lora_usd_high = (plan.estimated_tokens as f64 * 0.000010).max(1.0);
    }
    if let Some(dir) = out_dir {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
        let created_utc = crate::utc::format_timestamp((now.as_secs() as i64, now.subsec_nanos()))
            .context("cannot format current UTC time")?;
        plan.applied = true;
        let mut manifest = serde_json::to_value(&plan)?;
        let fields = manifest.as_object_mut().context("invalid dataset plan")?;
        fields.insert(
            "train_sha256".into(),
            Value::String(dataset_digest(&train)?),
        );
        fields.insert(
            "holdout_sha256".into(),
            Value::String(dataset_digest(&holdout)?),
        );
        fields.insert("created_utc".into(), Value::String(created_utc));
        fields.insert("holdout_ratio".into(), serde_json::json!(options.holdout));
        let mut manifest_bytes = serde_json::to_vec(&manifest)?;
        manifest_bytes.push(b'\n');
        let _lock = managed_fs::lock_directory(&dir, true)?;
        managed_fs::atomic_write(&dir.join("train.jsonl"), &train, None)?;
        managed_fs::atomic_write(&dir.join("holdout.jsonl"), &holdout, None)?;
        managed_fs::atomic_write(&dir.join("post-train.manifest.json"), &manifest_bytes, None)?;
    }
    if options.json {
        crate::json(out, &plan)
    } else {
        writeln!(
            out,
            "Sessions: {} (train {}, holdout {})",
            plan.sessions_total, plan.train_sessions, plan.holdout_sessions
        )?;
        writeln!(
            out,
            "Examples: train {}, holdout {}; estimated tokens {}",
            plan.train_examples, plan.holdout_examples, plan.estimated_tokens
        )?;
        writeln!(
            out,
            "Prefix bytes: raw {}, unique {}, ratio {:.2}x",
            plan.raw_message_bytes, plan.unique_message_bytes, plan.duplication_ratio
        )?;
        writeln!(
            out,
            "Estimated LoRA cost: ${:.2}–${:.2}; applied: {}",
            plan.estimated_lora_usd_low, plan.estimated_lora_usd_high, plan.applied
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_explicit_and_declarative_fact_notes() {
        assert!(matches!(
            note_route("Architecture: Database owns state."),
            Some((NoteRoute::Knowledge(Kind::Decision), "Database owns state."))
        ));
        assert!(matches!(
            note_route("Database owns state."),
            Some((NoteRoute::Knowledge(Kind::Lesson), _))
        ));
        assert!(matches!(
            note_route("Skill: Database owns state."),
            Some((NoteRoute::Behavior, _))
        ));
        assert!(matches!(
            note_route("Always verify that the database owns state."),
            Some((NoteRoute::Behavior, _))
        ));
        assert!(matches!(
            note_route("The database should own state."),
            Some((NoteRoute::Behavior, _))
        ));
    }

    #[test]
    fn rejects_malformed_and_secret_cohorts() {
        assert!(parse(r#"{"session_id":"sample"}"#).is_err());
        let line = r#"{"session_id":"sample","timestamp":"2025-01-01","model":"sample",
            "skills_loaded":[],"tool_retries":0,"hook_blocks":0,"tokens_used":0,
            "outcome":"merged","notes":["s\u006b-example"]}"#
            .replace('\n', "");
        let error = parse(&line).err().unwrap();
        assert!(format!("{error:#}").contains("secret"));
    }
}
