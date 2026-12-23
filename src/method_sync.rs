//! Render a portable method checkout into local harness instruction files.

use std::collections::BTreeSet;
use std::fs::Permissions;
use std::io::Write;
use std::ops::Range;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};

use crate::schema::Fleet;
use crate::{component, input, jobs, managed_fs, sessions};

const CORE_BYTES: usize = 128 * 1024;
const RULE_BYTES: usize = 64 * 1024;
const RULE_COUNT: usize = 32;
const DIRECTORY_ENTRIES: usize = 4096;
const CLAUDE_PROFILES: usize = 16;
// Leave space for local prose, including when all rules are inlined in Codex.
pub const TARGET_BYTES: usize = 3 * 1024 * 1024;

#[derive(Args)]
pub struct Options {
    /// Local checkout of the method repository.
    #[arg(long)]
    source: PathBuf,
    /// Config directory for one harness or alternate home directory for all.
    #[arg(long)]
    target_dir: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "all")]
    harness: Selection,
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum Selection {
    Claude,
    Codex,
    All,
}

#[derive(Clone, Copy)]
pub enum Harness {
    Claude,
    Codex,
    Gemini,
}

impl Harness {
    pub fn directory(self) -> &'static str {
        match self {
            Self::Claude => ".claude",
            Self::Codex => ".codex",
            Self::Gemini => ".gemini",
        }
    }

    fn instruction(self) -> &'static str {
        match self {
            Self::Claude => "CLAUDE.md",
            Self::Codex => "AGENTS.md",
            Self::Gemini => "GEMINI.md",
        }
    }

    fn markers(self) -> Markers {
        match self {
            Self::Claude => Markers::new("claude-global"),
            Self::Codex => Markers::new("codex-global"),
            Self::Gemini => Markers::new("antigravity-global"),
        }
    }

    /// Digest of the managed block body that `keel method sync` would write.
    /// Line endings are normalized, so local edits outside the block and CRLF
    /// files do not read as drift.
    fn block_sha256(self, source: &Source) -> Result<String> {
        let body = source.body(self)?;
        let lines: Vec<_> = body
            .trim_end_matches(['\r', '\n'])
            .split('\n')
            .map(|line| line.trim_end_matches('\r'))
            .collect();
        sha256(&lines.join("\n"))
    }
}

fn read(path: &Path, limit: usize) -> Result<Option<(String, Permissions)>> {
    if managed_fs::regular_file(path)?.is_none() {
        return Ok(None);
    }
    let file = managed_fs::open_regular(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.nlink() == 1,
        "refusing hard links: {}",
        path.display()
    );
    let bytes =
        input::read_bounded(file, limit).with_context(|| format!("read {}", path.display()))?;
    ensure!(
        bytes.len() <= limit,
        "{} exceeds {limit} bytes",
        path.display()
    );
    let text =
        String::from_utf8(bytes).with_context(|| format!("invalid UTF-8 in {}", path.display()))?;
    Ok(Some((text, metadata.permissions())))
}

pub struct Source {
    root: PathBuf,
    core: String,
    rules: Vec<(std::ffi::OsString, String)>,
}

impl Source {
    pub fn load(root: &Path) -> Result<Option<Self>> {
        let root = managed_fs::absolute(root)?;
        let instructions = root.join("global-instructions");
        for path in [
            instructions.join("core.md"),
            instructions.join("AGENTS.md"),
            instructions.join("CLAUDE.md"),
            root.join("AGENTS.md"),
            root.join("CLAUDE.md"),
        ] {
            if let Some((core, _)) = read(&path, CORE_BYTES)? {
                let mut rules = Vec::new();
                let entries = managed_fs::bounded_entries(
                    &instructions.join("rules"),
                    DIRECTORY_ENTRIES + 1,
                )?;
                ensure!(
                    entries.len() <= DIRECTORY_ENTRIES,
                    "method rules directory exceeds {DIRECTORY_ENTRIES} entries"
                );
                for entry in entries {
                    if entry.path().extension().is_some_and(|ext| ext == "md") {
                        ensure!(
                            rules.len() < RULE_COUNT,
                            "method source exceeds {RULE_COUNT} Markdown rules"
                        );
                        let (text, _) =
                            read(&entry.path(), RULE_BYTES)?.context("method rule disappeared")?;
                        rules.push((entry.file_name(), text));
                    }
                }
                return Ok(Some(Self { root, core, rules }));
            }
        }
        Ok(None)
    }

    pub fn body(&self, harness: Harness) -> Result<String> {
        // A checkout can provide the condensed template shared by Gemini and Antigravity.
        if matches!(harness, Harness::Gemini)
            && let Some((text, _)) =
                read(&self.root.join("global-instructions/GEMINI.md"), CORE_BYTES)?
        {
            return Ok(text);
        }
        let rules = Markers::new("rules");
        let region = rules.range(&self.core)?;
        let codex = matches!(harness, Harness::Codex);
        let mut body = self.core.clone();
        if codex && self.rules.is_empty() {
            return Ok(body);
        }
        let mut inline = String::new();
        if codex && !self.rules.is_empty() {
            for (name, rule) in &self.rules {
                let (metadata, text) = rule_parts(rule)
                    .with_context(|| format!("render rule {}", name.to_string_lossy()))?;
                if metadata.codex.as_deref() == Some("directory") {
                    continue;
                }
                if !inline.is_empty() {
                    inline.push_str("\n\n");
                }
                inline.push_str(text.trim_matches('\n'));
                if !metadata.paths.is_empty() {
                    inline.push_str("\n\nApplies to files matching ");
                    inline.push_str(&metadata.paths.join(", "));
                    inline.push('.');
                }
            }
        }
        if let Some(region) = region {
            body.replace_range(region, &inline);
        } else if !inline.is_empty() {
            body.push_str(if body.ends_with("\n\n") {
                ""
            } else if body.ends_with('\n') {
                "\n"
            } else {
                "\n\n"
            });
            body.push_str(&inline);
        }
        Ok(body)
    }
}

#[derive(Default, Deserialize)]
struct RuleMetadata {
    codex: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
}

fn rule_parts(text: &str) -> Result<(RuleMetadata, &str)> {
    let Some((first, rest)) = text
        .split_once('\n')
        .filter(|(first, _)| first.trim_end() == "---")
    else {
        return Ok((RuleMetadata::default(), text));
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            let fields = serde_yaml_ng::from_str(&rest[..offset])?;
            return Ok((fields, &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    anyhow::bail!("missing closing frontmatter delimiter after {first:?}")
}

const MARKER_PREFIX: &str = "<!-- keel:method:";
// Files written before the rename keep these delimiters until the next sync.
const LEGACY_MARKER_PREFIX: &str = "<!-- agent-kit:";

pub fn is_managed_marker(line: &str) -> bool {
    line.starts_with(MARKER_PREFIX) || line.starts_with(LEGACY_MARKER_PREFIX)
}

/// Begin and end lines accepted for a managed block, current names first.
pub fn marker_pairs(label: &str) -> [(String, String); 2] {
    [MARKER_PREFIX, LEGACY_MARKER_PREFIX].map(|prefix| {
        (
            format!("{prefix}{label}:begin -->"),
            format!("{prefix}{label}:end -->"),
        )
    })
}

struct Markers {
    pairs: [(String, String); 2],
}

impl Markers {
    fn new(label: &str) -> Self {
        Self {
            pairs: marker_pairs(label),
        }
    }

    fn range(&self, text: &str) -> Result<Option<Range<usize>>> {
        let mut found = None;
        for (begin, end) in &self.pairs {
            if let Some(range) = Self::pair_range(begin, end, text)? {
                ensure!(
                    found.is_none(),
                    "malformed managed block: duplicate {begin}"
                );
                found = Some(range);
            }
        }
        Ok(found)
    }

    fn pair_range(
        begin_marker: &str,
        end_marker: &str,
        text: &str,
    ) -> Result<Option<Range<usize>>> {
        let mut begin = None;
        let mut end = None;
        let mut offset = 0;
        for line in text.split_inclusive('\n') {
            let marker = line.trim_end_matches(['\r', '\n']);
            if marker == begin_marker {
                ensure!(
                    begin.is_none(),
                    "malformed managed block: duplicate {begin_marker}"
                );
                begin = Some(offset);
            } else if marker == end_marker {
                ensure!(
                    begin.is_some() && end.is_none(),
                    "malformed managed block: unexpected {end_marker}"
                );
                end = Some(offset + marker.len());
            }
            offset += line.len();
        }
        match (begin, end) {
            (Some(begin), Some(end)) => Ok(Some(begin..end)),
            (None, None) => Ok(None),
            _ => anyhow::bail!("malformed managed block: missing {end_marker}"),
        }
    }

    fn merge(&self, mut current: String, body: &str) -> Result<String> {
        ensure!(
            self.range(body)?.is_none(),
            "source contains a destination managed block"
        );
        // Always write the current names, which also migrates a legacy block.
        let (begin, end) = &self.pairs[0];
        let block = format!("{begin}\n{}\n{end}", body.trim_end_matches(['\r', '\n']),);
        if let Some(range) = self.range(&current)? {
            current.replace_range(range, &block);
        } else {
            if !current.is_empty() && !current.ends_with("\n\n") {
                if !current.ends_with('\n') {
                    current.push('\n');
                }
                current.push('\n');
            }
            current.push_str(&block);
            current.push('\n');
        }
        Ok(current)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Created,
    Updated,
    Unchanged,
}

#[derive(Serialize)]
pub struct FileDiff {
    path: String,
    status: Status,
    before_sha256: Option<String>,
    after_sha256: String,
}

impl FileDiff {
    pub fn changed(&self) -> bool {
        !matches!(self.status, Status::Unchanged)
    }
}

struct FileChange {
    diff: FileDiff,
    path: PathBuf,
    body: String,
}

fn sha256(text: &str) -> Result<String> {
    component::digest(text.as_bytes(), TARGET_BYTES as u64)
}

impl FileChange {
    fn plan(path: PathBuf, body: &str, markers: Option<Markers>) -> Result<Self> {
        let current = read(&path, TARGET_BYTES)?;
        let before_sha256 = current.as_ref().map(|(text, _)| sha256(text)).transpose()?;
        let private = current
            .as_ref()
            .is_some_and(|(_, mode)| mode.mode() & 0o7777 == 0o600);
        let original = current.map_or_else(String::new, |(text, _)| text);
        let body = match markers {
            Some(markers) => markers
                .merge(original, body)
                .with_context(|| format!("render {}", path.display()))?,
            None => body.to_owned(),
        };
        ensure!(
            body.len() <= TARGET_BYTES,
            "projection exceeds {TARGET_BYTES} bytes: {}",
            path.display()
        );
        let after_sha256 = sha256(&body)?;
        let status = match &before_sha256 {
            None => Status::Created,
            Some(previous) if *previous == after_sha256 && private => Status::Unchanged,
            Some(_) => Status::Updated,
        };
        let diff = FileDiff {
            path: path
                .to_str()
                .context("projection path must be UTF-8")?
                .to_owned(),
            status,
            before_sha256,
            after_sha256,
        };
        Ok(Self { diff, path, body })
    }
}

#[derive(Default)]
pub struct Plan {
    directories: BTreeSet<PathBuf>,
    files: Vec<FileChange>,
}

impl Plan {
    pub fn add(&mut self, source: &Source, harness: Harness, target: &Path) -> Result<()> {
        managed_fs::check_directory(target)?;
        ensure!(
            !target.starts_with(&source.root) && !source.root.starts_with(target),
            "projection target overlaps the method checkout"
        );
        self.directories.insert(target.to_owned());
        let body = source.body(harness)?;
        self.add_file(
            target.join(harness.instruction()),
            &body,
            Some(harness.markers()),
        )?;
        if matches!(harness, Harness::Claude) && !source.rules.is_empty() {
            let rules = target.join("rules");
            self.directories.insert(rules.clone());
            for (name, body) in &source.rules {
                self.add_file(rules.join(name), body, None)?;
            }
        }
        Ok(())
    }

    fn add_file(&mut self, path: PathBuf, body: &str, markers: Option<Markers>) -> Result<()> {
        let change = FileChange::plan(path, body, markers)?;
        if let Some(existing) = self.files.iter().find(|file| file.path == change.path) {
            ensure!(
                existing.body == change.body,
                "conflicting projections for {}",
                change.path.display()
            );
        } else {
            self.files.push(change);
        }
        Ok(())
    }

    pub fn diffs(&self) -> Vec<&FileDiff> {
        self.files.iter().map(|file| &file.diff).collect()
    }

    pub fn diffs_for(&self, harness: Harness, target: &Path) -> Vec<&FileDiff> {
        let instruction = target.join(harness.instruction());
        let rules = target.join("rules");
        self.files
            .iter()
            .filter(|file| {
                file.path == instruction
                    || (matches!(harness, Harness::Claude) && file.path.parent() == Some(&rules))
            })
            .map(|file| &file.diff)
            .collect()
    }

    pub fn apply(&self) -> Result<()> {
        let mut locks = Vec::new();
        for dir in &self.directories {
            managed_fs::create_private_directory(dir)?;
            locks.push(managed_fs::lock_directory(dir, false)?);
        }
        for file in &self.files {
            let current = read(&file.path, TARGET_BYTES)?;
            let digest = current.as_ref().map(|(text, _)| sha256(text)).transpose()?;
            ensure!(
                digest == file.diff.before_sha256,
                "projection changed during apply: {}",
                file.path.display()
            );
        }
        for dir in &locks {
            if dir.metadata()?.permissions().mode() & 0o7777 != 0o700 {
                dir.set_permissions(Permissions::from_mode(0o700))?;
            }
        }
        for file in &self.files {
            if file.diff.changed() {
                managed_fs::atomic_write(
                    &file.path,
                    file.body.as_bytes(),
                    Some(Permissions::from_mode(0o600)),
                )?;
            }
        }
        Ok(())
    }
}

/// The configured method kit root. `method.kit_root` wins over `method.path`.
pub fn kit_root(fleet: &Fleet, config: &Path) -> Option<String> {
    let method = fleet.method.as_ref()?;
    method
        .kit_root
        .as_deref()
        .or(method.path.as_deref())
        .map(|raw| {
            if raw.starts_with("~/") || Path::new(raw).is_absolute() {
                raw.to_string()
            } else {
                config
                    .parent()
                    .unwrap_or(Path::new("."))
                    .join(raw)
                    .to_string_lossy()
                    .into_owned()
            }
        })
}

/// What the account probe needs to detect method drift: accepted markers and
/// the digest `keel method sync` would produce. Null without a configured kit
/// and an opted-in profile. An unreadable kit leaves digests null, so the probe
/// then checks only that a managed block exists.
pub fn expectations(fleet: Option<&Fleet>) -> serde_json::Value {
    let Some(fleet) = fleet.filter(|fleet| fleet.agent_profiles.iter().any(|p| p.sync_method))
    else {
        return serde_json::Value::Null;
    };
    let config = fleet
        .config_path
        .as_deref()
        .unwrap_or(Path::new("fleet.yaml"));
    let Some(root) = kit_root(fleet, config) else {
        return serde_json::Value::Null;
    };
    let root = match root.strip_prefix("~/") {
        Some(rest) => sessions::home().map(|home| home.join(rest)),
        None => Ok(PathBuf::from(&root)),
    };
    let source = root
        .ok()
        .and_then(|root| Source::load(&root).ok().flatten());
    let expected = |harness: Harness| {
        serde_json::json!({
            "markers": harness.markers().pairs,
            "sha256": source.as_ref().and_then(|source| harness.block_sha256(source).ok()),
        })
    };
    serde_json::json!({
        "read_limit": TARGET_BYTES,
        "claude": expected(Harness::Claude),
        "codex": expected(Harness::Codex),
    })
}

pub fn claude_profiles(home: &Path) -> Result<Vec<PathBuf>> {
    let entries = managed_fs::bounded_entries(home, DIRECTORY_ENTRIES + 1)?;
    ensure!(
        entries.len() <= DIRECTORY_ENTRIES,
        "home directory exceeds {DIRECTORY_ENTRIES} entries; select a single harness and --target-dir"
    );
    let mut paths = vec![home.join(Harness::Claude.directory())];
    for entry in entries {
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".claude-") {
            let kind = entry.file_type()?;
            if kind.is_dir() || kind.is_symlink() {
                ensure!(
                    paths.len() < CLAUDE_PROFILES,
                    "more than {CLAUDE_PROFILES} Claude profiles; select --target-dir"
                );
                paths.push(entry.path());
            }
        }
    }
    Ok(paths)
}

#[derive(Serialize)]
struct Report<'a> {
    status: &'static str,
    files: Vec<&'a FileDiff>,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt_path: Option<String>,
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let source = Source::load(&options.source)?
        .context("method checkout has no core.md, AGENTS.md, or CLAUDE.md")?;
    let home = managed_fs::absolute(&sessions::home()?)?;
    let target = options
        .target_dir
        .as_deref()
        .map(managed_fs::absolute)
        .transpose()?;
    let mut plan = Plan::default();
    match (options.harness, target.as_deref()) {
        (Selection::Claude, Some(path)) => plan.add(&source, Harness::Claude, path)?,
        (Selection::Claude | Selection::All, _) => {
            let root = target.as_deref().unwrap_or(&home);
            for path in claude_profiles(root)? {
                plan.add(&source, Harness::Claude, &path)?;
            }
            if matches!(options.harness, Selection::All) {
                for harness in [Harness::Codex, Harness::Gemini] {
                    plan.add(&source, harness, &root.join(harness.directory()))?;
                }
            }
        }
        (Selection::Codex, target) => {
            let default = home.join(Harness::Codex.directory());
            plan.add(&source, Harness::Codex, target.unwrap_or(&default))?;
        }
    }
    let mut report = Report {
        status: if options.apply { "applied" } else { "planned" },
        files: plan.diffs(),
        receipt_path: None,
    };
    if options.apply {
        let receipts = keel::state_dir::for_home(&home)?.join("receipts");
        let path = receipts.join(format!("method-sync-{}.json", jobs::new_id()?));
        ensure!(
            managed_fs::regular_file(&path)?.is_none(),
            "receipt already exists"
        );
        ensure!(
            !receipts.starts_with(&source.root),
            "receipt directory overlaps the method checkout"
        );
        report.receipt_path = Some(
            path.to_str()
                .context("receipt path must be UTF-8")?
                .to_owned(),
        );
        let mut bytes = serde_json::to_vec(&report)?;
        bytes.push(b'\n');
        managed_fs::create_private_directory(&receipts)?;
        plan.apply()?;
        managed_fs::atomic_write(&path, &bytes, Some(Permissions::from_mode(0o600)))
            .context("publish method sync receipt atomically")?;
    }

    if options.json {
        crate::json(out, &report)?;
    } else {
        writeln!(out, "Method sync {}", report.status)?;
        for file in &report.files {
            let status = match file.status {
                Status::Created => "created",
                Status::Updated => "updated",
                Status::Unchanged => "unchanged",
            };
            writeln!(out, "  {status:<9} {}", crate::terminal(&file.path))?;
        }
        if let Some(path) = report.receipt_path {
            writeln!(out, "Receipt {}", crate::terminal(&path))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}
