use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

use crate::local_file::{open_regular, read_text, reject_secrets};
use crate::schema::InsertionPolicy;
use crate::utc;

const NOTE_BYTES: usize = 64 * 1024;
const DEFAULT_STALE_DAYS: u32 = 90;
const TIERS: [&str; 3] = ["records", "proposals", "staging"];

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Decision,
    Lesson,
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Decision => "DEC",
            Self::Lesson => "LES",
        }
    }

    pub fn argument(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Lesson => "lesson",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Active,
    Proposed,
    Superseded,
    Archived,
    Approved,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    id: String,
    kind: Kind,
    title: String,
    status: Status,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    repos: Vec<String>,
    #[serde(default)]
    source_paths: Vec<PathBuf>,
    provenance: String,
    created_at: String,
    last_cited_at: Option<String>,
    #[serde(default)]
    citations: u64,
}

struct Note {
    metadata: Metadata,
    body: String,
}

impl Note {
    fn load(path: &Path) -> Result<Self> {
        let text = read_text(path, NOTE_BYTES)?;
        Self::parse(text).with_context(|| format!("read knowledge record {}", path.display()))
    }

    fn parse(text: String) -> Result<Self> {
        reject_secrets(&text)?;
        let mut lines = text.split_inclusive('\n');
        ensure!(
            lines
                .next()
                .is_some_and(|line| line.trim_end_matches(['\r', '\n']) == "---"),
            "missing YAML frontmatter"
        );
        let mut yaml_end = 0;
        for line in lines {
            if line.trim_end_matches(['\r', '\n']) == "---" {
                let yaml_start = if text.starts_with("---\r\n") { 5 } else { 4 };
                let end = yaml_start + yaml_end;
                let metadata: Metadata = serde_yaml_ng::from_str(&text[yaml_start..end])
                    .map_err(|_| anyhow::anyhow!("invalid knowledge record frontmatter"))?;
                metadata.validate()?;
                return Ok(Self {
                    metadata,
                    body: text[end + line.len()..].to_owned(),
                });
            }
            yaml_end += line.len();
        }
        bail!("missing closing YAML frontmatter delimiter")
    }

    fn render(&self) -> Result<String> {
        self.metadata.validate()?;
        reject_secrets(&self.body)?;
        let yaml = serde_yaml_ng::to_string(&self.metadata)?;
        let text = format!("---\n{yaml}---\n{}", self.body);
        reject_secrets(&text)?;
        ensure!(text.len() <= NOTE_BYTES, "knowledge record exceeds 64 KiB");
        Ok(text)
    }
}

impl Metadata {
    fn is_stale_uncited(&self, today: i64, stale_days: u32) -> Result<bool> {
        Ok(self.citations == 0 && today - utc::days_at(&self.created_at)? > i64::from(stale_days))
    }

    fn validate(&self) -> Result<()> {
        // Check decoded fields as well as raw Markdown so YAML escapes cannot hide secrets.
        reject_secrets(&serde_json::to_string(self)?)?;
        ensure!(
            valid_id(&self.id) && self.id.starts_with(self.kind.prefix()),
            "record ID must match its kind and use DEC-YYYY-NNN or LES-YYYY-NNN"
        );
        ensure!(!self.title.trim().is_empty(), "title is required");
        ensure!(!self.provenance.trim().is_empty(), "provenance is required");
        utc::days_at(&self.created_at)?;
        if let Some(last_cited_at) = &self.last_cited_at {
            utc::days_at(last_cited_at)?;
        }
        for path in &self.source_paths {
            ensure!(
                !path.as_os_str().is_empty()
                    && path
                        .components()
                        .all(|component| matches!(component, Component::Normal(_))),
                "source paths must be repository-relative paths without traversal"
            );
        }
        Ok(())
    }
}

fn valid_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    matches!(
        bytes,
        [b'D', b'E', b'C', b'-', _, _, _, _, b'-', _, _, _]
            | [b'L', b'E', b'S', b'-', _, _, _, _, b'-', _, _, _]
    ) && bytes[4..8]
        .iter()
        .chain(&bytes[9..])
        .all(u8::is_ascii_digit)
        && &bytes[4..8] != b"0000"
        && &bytes[9..] != b"000"
}

#[derive(Subcommand)]
pub enum Command {
    /// Search active knowledge records.
    Query(Query),
    /// File a new decision or lesson for review.
    Propose(Propose),
    /// Preview or apply promotion of a proposal.
    Approve(Approve),
    /// Report missing sources, duplicates, pending proposals, and stale records.
    Curate(Curate),
}

#[derive(Args)]
struct Location {
    #[arg(long)]
    kb_dir: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct Query {
    /// Search terms. Quote phrases or pass multiple words.
    #[arg(required = true)]
    pub terms: Vec<String>,
    #[command(flatten)]
    location: Location,
    #[arg(long, default_value_t = 10)]
    pub limit: usize,
    /// Maximum retrieved title and body bytes, a conservative token budget.
    #[arg(long, default_value_t = 4096)]
    pub max_tokens: usize,
    #[arg(long)]
    pub repo: Option<String>,
}

#[derive(Args)]
pub struct Propose {
    #[command(flatten)]
    location: Location,
    #[arg(long, value_enum)]
    pub kind: Kind,
    #[arg(long)]
    pub title: String,
    #[arg(long)]
    pub body_file: PathBuf,
    #[arg(long)]
    pub provenance: String,
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    #[arg(long = "repo")]
    pub repos: Vec<String>,
    #[arg(long = "source-path")]
    pub source_paths: Vec<PathBuf>,
    #[arg(long, value_enum, default_value = "proposal-first")]
    pub policy: InsertionPolicy,
}

#[derive(Args)]
pub struct Approve {
    pub proposal_id: String,
    #[command(flatten)]
    location: Location,
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    #[arg(long)]
    pub apply: bool,
}

#[derive(Args)]
pub struct Curate {
    #[command(flatten)]
    location: Location,
    #[arg(long)]
    pub repo_root: Option<PathBuf>,
    #[arg(long, default_value_t = DEFAULT_STALE_DAYS)]
    pub stale_days: u32,
}

#[derive(Serialize)]
pub struct SearchReport {
    pub max_tokens: usize,
    pub tokens_used: usize,
    pub results: Vec<Hit>,
}

#[derive(Serialize)]
pub struct Hit {
    pub id: String,
    pub title: String,
    pub body: String,
    pub score: f64,
    pub truncated: bool,
}

#[derive(Serialize)]
pub struct ProposalReceipt {
    pub id: String,
    pub path: PathBuf,
    pub status: Status,
}

#[derive(Serialize)]
pub struct ApprovalReceipt {
    pub id: String,
    pub proposal_path: PathBuf,
    pub record_path: PathBuf,
    pub applied: bool,
    pub already_approved: bool,
}

#[derive(Serialize)]
pub struct CurationReport {
    pub findings: Vec<Finding>,
}

#[derive(Serialize)]
pub struct Finding {
    pub kind: &'static str,
    pub id: String,
    pub paths: Vec<PathBuf>,
    pub detail: String,
}

/// Knowledge storage and retrieval. The CLI operates on typed requests and receipts.
pub trait KnowledgeAdapter {
    fn query(&self, request: &Query) -> Result<SearchReport>;
    fn propose(&self, request: Propose) -> Result<ProposalReceipt>;
    fn approve(&self, request: &Approve) -> Result<ApprovalReceipt>;
    fn curate(&self, request: &Curate) -> Result<CurationReport>;
}

struct GitMarkdown<'a>(&'a Path);

fn directory(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir(),
                "{} must be a real directory",
                path.display()
            );
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

impl GitMarkdown<'_> {
    fn paths(&self, tier: &str) -> Result<Vec<PathBuf>> {
        let dir = self.0.join(tier);
        if !directory(self.0)? || !directory(&dir)? {
            return Ok(Vec::new());
        }
        let mut paths = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.path().extension().is_some_and(|ext| ext == "md") {
                paths.push(entry.path());
            }
        }
        paths.sort_unstable();
        Ok(paths)
    }

    fn lock(&self) -> Result<File> {
        if !directory(self.0)? {
            fs::create_dir_all(self.0)?;
            directory(self.0)?;
        }
        let lock = open_regular(
            &self.0.join(".keel.lock"),
            OpenOptions::new().write(true).create(true).mode(0o600),
        )?;
        lock.lock()?;
        Ok(lock)
    }

    fn write(&self, path: &Path, text: &str, replace: bool) -> Result<()> {
        let scratch = self.0.join(".keel.pending");
        let previous = self.0.join(".keel.published");
        if exists(&scratch)? {
            let metadata = fs::symlink_metadata(&scratch)?;
            ensure!(
                metadata.is_file(),
                "knowledge transaction must be a regular file"
            );
            if metadata.nlink() > 1 {
                fs::rename(&scratch, &previous)?;
            }
        }
        let mut output = open_regular(
            &scratch,
            OpenOptions::new().write(true).create(true).mode(0o600),
        )?;
        ensure!(
            output.metadata()?.nlink() == 1,
            "knowledge transaction has multiple links"
        );
        output.set_len(0)?;
        output.write_all(text.as_bytes())?;
        output.sync_all()?;
        if replace {
            fs::rename(scratch, path)?;
        } else {
            // Publish complete contents and fail if a destination already exists.
            fs::hard_link(&scratch, path)?;
            fs::rename(scratch, previous)?;
        }
        Ok(())
    }
}

impl KnowledgeAdapter for GitMarkdown<'_> {
    fn query(&self, request: &Query) -> Result<SearchReport> {
        search(self.paths("records")?, request)
    }

    fn propose(&self, request: Propose) -> Result<ProposalReceipt> {
        let tier = match request.policy {
            InsertionPolicy::ProposalFirst => "proposals",
            InsertionPolicy::AutoStaged => "staging",
            InsertionPolicy::ReadOnly => bail!("insertion policy is read-only"),
        };
        let created_at = utc::current_date()?;
        let stem = format!("{}-{}", request.kind.prefix(), &created_at[..4]);
        let mut note = Note {
            body: read_text(&request.body_file, NOTE_BYTES)?,
            metadata: Metadata {
                id: format!("{stem}-001"),
                kind: request.kind,
                title: request.title,
                status: Status::Proposed,
                tags: request.tags,
                repos: request.repos,
                source_paths: request.source_paths,
                provenance: request.provenance,
                created_at,
                last_cited_at: None,
                citations: 0,
            },
        };
        note.render()?;
        let _lock = self.lock()?;
        let mut reserved = BTreeSet::new();
        for tier in TIERS {
            for path in self.paths(tier)? {
                if let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) {
                    reserved.insert(name.to_owned());
                }
                reserved.insert(Note::load(&path)?.metadata.id);
            }
        }
        for sequence in 1..=999 {
            let id = format!("{stem}-{sequence:03}");
            if reserved.contains(&id) {
                continue;
            }
            note.metadata.id = id;
            let dir = self.0.join(tier);
            fs::create_dir_all(&dir)?;
            directory(&dir)?;
            let path = dir.join(format!("{}.md", note.metadata.id));
            self.write(&path, &note.render()?, false)?;
            return Ok(ProposalReceipt {
                id: note.metadata.id,
                path,
                status: note.metadata.status,
            });
        }
        bail!("all knowledge record IDs for {stem} are in use")
    }

    fn approve(&self, request: &Approve) -> Result<ApprovalReceipt> {
        let id = &request.proposal_id;
        ensure!(valid_id(id), "invalid proposal ID");
        ensure!(directory(self.0)?, "knowledge directory was not found");
        let _lock = request.apply.then(|| self.lock()).transpose()?;
        let file = format!("{id}.md");
        let mut proposal = None;
        for tier in ["proposals", "staging"] {
            let dir = self.0.join(tier);
            if directory(&dir)? {
                let path = dir.join(&file);
                if exists(&path)? {
                    ensure!(proposal.is_none(), "proposal ID occurs in multiple queues");
                    proposal = Some(path);
                }
            }
        }
        let proposal_path = proposal.context("proposal ID was not found")?;
        let mut note = Note::load(&proposal_path)?;
        ensure!(
            note.metadata.id == *id,
            "proposal ID does not match its frontmatter"
        );
        let already_approved = note.metadata.status == Status::Approved;
        ensure!(
            already_approved || note.metadata.status == Status::Proposed,
            "proposal status must be proposed or approved"
        );
        note.metadata.status = Status::Active;
        let active = note.render()?;
        let records = self.0.join("records");
        let record_path = records.join(file);
        let record_exists = directory(&records)? && exists(&record_path)?;
        if already_approved {
            ensure!(
                record_exists,
                "approved proposal is missing its canonical record"
            );
            ensure!(
                Note::load(&record_path)?.metadata.id == *id,
                "canonical record ID does not match"
            );
        } else if record_exists {
            // Promotion may have published the canonical note before updating the audit record.
            ensure!(
                Note::load(&record_path)?.render()? == active,
                "canonical record already exists with different content"
            );
        }
        if request.apply && !already_approved {
            note.metadata.status = Status::Approved;
            let audit = note.render()?;
            if !record_exists {
                fs::create_dir_all(&records)?;
                directory(&records)?;
                self.write(&record_path, &active, false)?;
            }
            self.write(&proposal_path, &audit, true)?;
        }
        Ok(ApprovalReceipt {
            id: id.clone(),
            proposal_path,
            record_path,
            applied: request.apply && !already_approved,
            already_approved,
        })
    }

    fn curate(&self, request: &Curate) -> Result<CurationReport> {
        curate(self, request, utc::now_days()?)
    }
}

fn terms(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

struct SearchRow {
    path: PathBuf,
    length: usize,
    frequencies: BTreeMap<String, f64>,
}

fn search(paths: Vec<PathBuf>, request: &Query) -> Result<SearchReport> {
    let query_terms: BTreeSet<_> = request.terms.iter().flat_map(|text| terms(text)).collect();
    ensure!(!query_terms.is_empty(), "query needs at least one word");
    let mut report = SearchReport {
        max_tokens: request.max_tokens,
        tokens_used: 0,
        results: Vec::new(),
    };
    if request.limit == 0 || request.max_tokens == 0 {
        return Ok(report);
    }
    let mut document_frequency = BTreeMap::new();
    let mut document_count = 0;
    let mut total_length = 0;
    let mut rows = Vec::new();
    for path in paths {
        let note = Note::load(&path)?;
        if note.metadata.status != Status::Active
            || request
                .repo
                .as_ref()
                .is_some_and(|repo| !note.metadata.repos.contains(repo))
        {
            continue;
        }
        let mut row = SearchRow {
            path,
            length: 0,
            frequencies: BTreeMap::new(),
        };
        let fields = [
            (note.body.as_str(), 1.0),
            (note.metadata.title.as_str(), 4.0),
        ]
        .into_iter()
        .chain(note.metadata.tags.iter().map(|tag| (tag.as_str(), 3.0)));
        for (field, boost) in fields {
            for word in terms(field) {
                row.length += 1;
                if query_terms.contains(&word) {
                    *row.frequencies.entry(word).or_default() += boost;
                }
            }
        }
        document_count += 1;
        total_length += row.length;
        for word in row.frequencies.keys() {
            *document_frequency.entry(word.clone()).or_insert(0_usize) += 1;
        }
        if !row.frequencies.is_empty() {
            rows.push(row);
        }
    }
    if rows.is_empty() {
        return Ok(report);
    }
    let average_length = total_length as f64 / document_count as f64;
    let mut ranked: Vec<_> = rows
        .into_iter()
        .map(|row| {
            // BM25 with k1 = 1.2 and b = 0.75, using field-weighted term frequency.
            let normalization = 1.2 * (0.25 + 0.75 * row.length as f64 / average_length);
            let score: f64 = row
                .frequencies
                .iter()
                .map(|(word, frequency)| {
                    let matches = document_frequency[word] as f64;
                    let idf = ((document_count as f64 - matches + 0.5) / (matches + 0.5)).ln_1p();
                    idf * frequency * 2.2 / (frequency + normalization)
                })
                .sum();
            (score, row.path)
        })
        .collect();
    ranked.sort_unstable_by(|(a, left), (b, right)| b.total_cmp(a).then_with(|| left.cmp(right)));
    for (score, path) in ranked.into_iter().take(request.limit) {
        let mut available = request.max_tokens - report.tokens_used;
        if available == 0 {
            break;
        }
        let note = Note::load(&path)?;
        if note.metadata.status != Status::Active
            || request
                .repo
                .as_ref()
                .is_some_and(|repo| !note.metadata.repos.contains(repo))
        {
            continue;
        }
        let title = budget_prefix(&note.metadata.title, &mut available);
        let body = if title.len() == note.metadata.title.len() {
            budget_prefix(&note.body, &mut available)
        } else {
            ""
        };
        if title.is_empty() {
            break;
        }
        report.tokens_used += title.len() + body.len();
        let truncated = title.len() < note.metadata.title.len() || body.len() < note.body.len();
        report.results.push(Hit {
            id: note.metadata.id,
            title: title.to_owned(),
            body: body.to_owned(),
            score,
            truncated,
        });
        if truncated {
            break;
        }
    }
    Ok(report)
}

fn budget_prefix<'a>(text: &'a str, available: &mut usize) -> &'a str {
    let end = text.floor_char_boundary((*available).min(text.len()));
    *available -= end;
    &text[..end]
}

fn curate(adapter: &GitMarkdown<'_>, request: &Curate, today: i64) -> Result<CurationReport> {
    let root = request
        .repo_root
        .as_ref()
        .map(fs::canonicalize)
        .transpose()?;
    if let Some(root) = &root {
        ensure!(directory(root)?, "repository root was not found");
    }
    let mut findings = Vec::new();
    let mut ids = BTreeMap::<String, Vec<PathBuf>>::new();
    let mut titles = BTreeMap::<String, Vec<(String, PathBuf)>>::new();
    for tier in TIERS {
        for path in adapter.paths(tier)? {
            let metadata = Note::load(&path)?.metadata;
            // An approval receipt is an audit copy of the canonical record.
            if tier != "records" && metadata.status == Status::Approved {
                continue;
            }
            ids.entry(metadata.id.clone())
                .or_default()
                .push(path.clone());
            titles
                .entry(
                    metadata
                        .title
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase(),
                )
                .or_default()
                .push((metadata.id.clone(), path.clone()));
            let mut add = |kind, detail| {
                findings.push(Finding {
                    kind,
                    id: metadata.id.clone(),
                    paths: vec![path.clone()],
                    detail,
                })
            };
            if tier != "records" && metadata.status == Status::Proposed {
                add("pending_proposal", "Record awaits approval".to_owned());
            }
            if tier == "records" && metadata.is_stale_uncited(today, request.stale_days)? {
                add(
                    "stale_uncited",
                    "Record has no citations and exceeds the age threshold".to_owned(),
                );
            }
            if let Some(root) = &root {
                for source in &metadata.source_paths {
                    match fs::canonicalize(root.join(source)) {
                        Ok(resolved) if resolved.starts_with(root) => {}
                        Ok(_) => add("missing_source_path", source.display().to_string()),
                        Err(error) if error.kind() == ErrorKind::NotFound => {
                            add("missing_source_path", source.display().to_string());
                        }
                        Err(error) => {
                            return Err(error).context("check knowledge record source path");
                        }
                    }
                }
            }
        }
    }
    for (title, related_ids) in titles {
        if related_ids.len() > 1 {
            for (id, path) in related_ids {
                findings.push(Finding {
                    kind: "duplicate_title",
                    paths: vec![path],
                    id,
                    detail: title.clone(),
                });
            }
        }
    }
    for (id, paths) in ids {
        if paths.len() > 1 {
            findings.push(Finding {
                kind: "duplicate_id",
                id,
                paths,
                detail: "ID occurs more than once".to_owned(),
            });
        }
    }
    Ok(CurationReport { findings })
}

impl Command {
    fn location(&self) -> &Location {
        match self {
            Self::Query(args) => &args.location,
            Self::Propose(args) => &args.location,
            Self::Approve(args) => &args.location,
            Self::Curate(args) => &args.location,
        }
    }

    pub fn json_requested(&self) -> bool {
        self.location().json
    }

    pub fn run(self, out: &mut impl Write) -> Result<()> {
        let dir = self.location().kb_dir.clone();
        let json = self.json_requested();
        run(self, &GitMarkdown(&dir), json, out)
    }
}

fn run(
    command: Command,
    adapter: &dyn KnowledgeAdapter,
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    use crate::terminal;
    match command {
        Command::Query(args) => {
            let report = adapter.query(&args)?;
            if json {
                return crate::json(out, &report);
            }
            if report.results.is_empty() {
                writeln!(out, "No matching knowledge records.")?;
            }
            for hit in report.results {
                writeln!(
                    out,
                    "{}  {:.3}  {}",
                    hit.id,
                    hit.score,
                    terminal(&hit.title)
                )?;
                for line in hit.body.lines() {
                    writeln!(out, "  {}", terminal(line))?;
                }
            }
        }
        Command::Propose(args) => {
            let receipt = adapter.propose(args)?;
            if json {
                return crate::json(out, &receipt);
            }
            writeln!(
                out,
                "Proposed {} at {}",
                receipt.id,
                terminal(&receipt.path.display().to_string())
            )?;
        }
        Command::Approve(args) => {
            let receipt = adapter.approve(&args)?;
            if json {
                return crate::json(out, &receipt);
            }
            let action = if receipt.already_approved {
                "Already approved"
            } else if receipt.applied {
                "Approved"
            } else {
                "Would approve"
            };
            writeln!(
                out,
                "{action} {} to {}",
                receipt.id,
                terminal(&receipt.record_path.display().to_string())
            )?;
        }
        Command::Curate(args) => {
            let report = adapter.curate(&args)?;
            if json {
                return crate::json(out, &report);
            }
            if report.findings.is_empty() {
                writeln!(out, "No knowledge hygiene findings.")?;
            }
            for finding in report.findings {
                writeln!(
                    out,
                    "{}  {}  {}",
                    finding.kind,
                    finding.id,
                    terminal(&finding.detail)
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_budget_stops_at_utf8_boundary() {
        let mut available = 4;
        assert_eq!(budget_prefix("a界b", &mut available), "a界");
        assert_eq!(available, 0);
        let mut available = 3;
        assert_eq!(budget_prefix("a界b", &mut available), "a");
        assert_eq!(available, 2);
    }

    #[test]
    fn escaped_frontmatter_secret_is_rejected() {
        let note = "---\nid: DEC-2025-001\nkind: decision\nstatus: active\ntitle: \"s\\x6b-example\"\nprovenance: sample\ncreated_at: 2025-01-01\n---\n";
        let error = Note::parse(note.to_owned()).err().unwrap();
        assert!(error.to_string().contains("secret"));
    }
}

#[derive(Default, Serialize)]
pub struct QueueSummary {
    pub decisions: usize,
    pub lessons: usize,
    pub pending: Vec<PendingProposal>,
    #[serde(skip)]
    pub pending_ids: BTreeSet<String>,
    #[serde(skip)]
    pub stale_citation_count: Option<usize>,
}

#[derive(Serialize)]
pub struct PendingProposal {
    id: String,
    title: String,
    kind: Kind,
    approve_command: String,
}

/// Summarize the same record tiers and metadata that `keel kb approve` reads.
pub fn queue_summary(root: &Path) -> QueueSummary {
    let mut result = QueueSummary::default();
    let mut pending = Vec::new();
    let mut queued = BTreeSet::new();
    let mut duplicate = BTreeSet::new();
    let today = utc::now_days().ok();
    let mut stale = today.map(|_| 0);
    for tier in TIERS {
        let Ok(entries) = crate::managed_fs::bounded_entries(&root.join(tier), 256) else {
            if tier == "records" {
                stale = None;
            }
            continue;
        };
        if tier == "records" && entries.len() == 256 {
            stale = None;
        }
        for entry in entries {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "md") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|id| valid_id(id))
            else {
                continue;
            };
            if tier != "records" && !queued.insert(id.to_owned()) {
                duplicate.insert(id.to_owned());
            }
            let Ok(note) = Note::load(&path) else {
                if tier == "records" {
                    stale = None;
                }
                continue;
            };
            if id != note.metadata.id {
                continue;
            }
            if tier == "records"
                && let Some((today, count)) = today.zip(stale)
            {
                stale = note
                    .metadata
                    .is_stale_uncited(today, DEFAULT_STALE_DAYS)
                    .ok()
                    .map(|is_stale| count + usize::from(is_stale));
            }
            let Metadata {
                id: note_id,
                title,
                kind,
                status,
                ..
            } = note.metadata;
            if tier == "records" {
                match kind {
                    Kind::Decision => result.decisions += 1,
                    Kind::Lesson => result.lessons += 1,
                }
            } else if status == Status::Proposed {
                result.pending_ids.insert(note_id.clone());
                if let Some(title) = crate::local_file::display_metadata(&title, 160)
                    && let Some(directory) = root.to_str()
                    && crate::local_file::display_metadata(directory, directory.chars().count())
                        .is_some()
                {
                    let approve_command = format!(
                        "keel kb approve {id} --kb-dir {}",
                        crate::process::shell_word(directory)
                    );
                    pending.push(PendingProposal {
                        id: note_id,
                        title,
                        kind,
                        approve_command,
                    });
                }
            }
        }
    }
    pending.retain(|proposal| !duplicate.contains(&proposal.id));
    result.pending_ids.retain(|id| !duplicate.contains(id));
    result.stale_citation_count = stale;
    pending.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    result.pending = pending;
    result
}
