//! Read-only inventory of the local engineering method.
mod impact;
mod proposals;
pub mod telemetry;

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::local_file::{display_metadata, read_text};
use crate::managed_fs::{absolute, bounded_entries, regular_file};
use crate::method_sync::{self, Harness};
use crate::schema::Fleet;

const CATALOG_ENTRIES: usize = 256;
const PLAYBOOK_DEPTH: usize = 3;
const PLAYBOOK_ITEMS: usize = 64;
const PLUGIN_DEPTH: usize = 3;
const PLUGIN_ENTRIES: usize = 512;
const DOCUMENT_BYTES: usize = 32 * 1024;
const INSTRUCTION_BYTES: usize = 256 * 1024;
const CONFIG_BYTES: usize = 128 * 1024;

const HARNESSES: [(&str, &str, &[&str]); 4] = [
    ("claude", "CLAUDE.md", &[".claude/CLAUDE.md"]),
    ("codex", "AGENTS.md", &[".codex/AGENTS.md"]),
    (
        "gemini",
        "GEMINI.md",
        &[".gemini/GEMINI.md", ".gemini/config/GEMINI.md"],
    ),
    (
        "kiro",
        "KIRO.md",
        &[
            ".kiro/steering/AGENTS.md",
            ".kiro/steering/KIRO.md",
            ".kiro/KIRO.md",
        ],
    ),
];

#[derive(Default, Serialize)]
pub struct MethodSummary {
    impact: impact::Impact,
    proposals: proposals::Observation,
    pub pak_configured: bool,
    core: Option<Outline>,
    invariants: Option<Outline>,
    instructions: Vec<Projection>,
    rules: Vec<Rule>,
    hooks: Vec<Hook>,
    trigger_count: usize,
    mapped_skills: BTreeSet<String>,
    pub skills: Vec<Skill>,
    telemetry_sources: BTreeSet<&'static str>,
    pub telemetry_coverage: telemetry::TelemetryCoverage,
    playbooks: Vec<CatalogItem>,
    packs: Vec<CatalogItem>,
    subagents: Vec<CatalogItem>,
    harness_profiles: Vec<CatalogItem>,
    pub kb: Option<crate::kb::QueueSummary>,
}

impl MethodSummary {
    pub fn drifted_instructions(&self) -> impl Iterator<Item = (&'static str, &str)> {
        self.instructions
            .iter()
            .filter(|entry| entry.sync_status == "drifted")
            .map(|entry| (entry.harness, entry.path.as_str()))
    }

    pub fn skill_coverage(&self) -> impl Iterator<Item = (&str, &'static str, u64, u64)> {
        self.skills.iter().map(|skill| {
            (
                skill.name.as_str(),
                skill.metrics.coverage_status,
                skill.metrics.invocations_30d,
                skill.metrics.invocations_total,
            )
        })
    }
}

#[derive(Serialize)]
struct Outline {
    bytes: usize,
    lines: usize,
    headings: Vec<String>,
}

impl Outline {
    fn new(text: &str) -> Self {
        Self {
            bytes: text.len(),
            lines: text.lines().count(),
            headings: headings(document(text).1, true).take(12).collect(),
        }
    }
}

#[derive(Serialize)]
struct Projection {
    harness: &'static str,
    template: &'static str,
    path: String,
    present: bool,
    #[serde(flatten)]
    outline: Outline,
    has_managed_markers: bool,
    sync_status: &'static str,
    source: Option<Outline>,
}

#[derive(Serialize)]
struct Rule {
    name: String,
    globs: Vec<String>,
    summary: Option<String>,
    harnesses: BTreeSet<&'static str>,
}

#[derive(Serialize)]
struct Hook {
    stage: &'static str,
    role: &'static str,
    name: String,
    wired_harnesses: BTreeSet<&'static str>,
}

#[derive(Serialize)]
pub struct Skill {
    pub name: String,
    pub description: Option<String>,
    pub sources: BTreeSet<&'static str>,
    pub triggers: BTreeSet<String>,
    pub scope: &'static str,
    pub origin: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(flatten)]
    metrics: telemetry::Metrics,
}

impl Skill {
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Public skill accessors for Wave 2A UI/CLI callers"
        )
    )]
    pub fn coverage_status(&self) -> &'static str {
        self.metrics.coverage_status
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Public skill accessors for Wave 2A UI/CLI callers"
        )
    )]
    pub fn health_status(&self) -> &'static str {
        self.metrics.health_status
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Public skill accessors for Wave 2A UI/CLI callers"
        )
    )]
    pub fn invocations_total(&self) -> u64 {
        self.metrics.invocations_total
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Public skill accessors for Wave 2A UI/CLI callers"
        )
    )]
    pub fn invocations_30d(&self) -> u64 {
        self.metrics.invocations_30d
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Public skill accessors for Wave 2A UI/CLI callers"
        )
    )]
    pub fn friction_count(&self) -> u64 {
        self.metrics.friction_count
    }
}

#[derive(Serialize)]
struct CatalogItem {
    name: String,
    description: Option<String>,
}

#[derive(Default, Deserialize)]
struct Frontmatter {
    name: Option<String>,
    description: Option<String>,
    paths: Option<Globs>,
    globs: Option<Globs>,
    #[serde(rename = "fileMatchPattern")]
    file_match: Option<Globs>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Globs {
    One(String),
    Many(Vec<String>),
}

impl Globs {
    fn values(self) -> Vec<String> {
        match self {
            Self::One(pattern) => vec![pattern],
            Self::Many(patterns) => patterns,
        }
    }
}

fn document(text: &str) -> (Frontmatter, &str) {
    let mut lines = text.split_inclusive('\n');
    if let Some(first) = lines.next().filter(|line| line.trim_end() == "---") {
        let start = first.len();
        let mut end = start;
        for line in lines {
            if line.trim_end() == "---" {
                let body = &text[end + line.len()..];
                let Ok(fields) = serde_yaml_ng::from_str(&text[start..end]) else {
                    return (Frontmatter::default(), body);
                };
                return (fields, body);
            }
            end += line.len();
        }
        return (Frontmatter::default(), "");
    }
    (Frontmatter::default(), text)
}

fn headings(text: &str, level_two: bool) -> impl Iterator<Item = String> {
    let mut fence: Option<(char, usize)> = None;
    text.lines().filter_map(move |line| {
        let trimmed = line.trim_start();
        for mark in ['`', '~'] {
            let width = trimmed
                .chars()
                .take_while(|&character| character == mark)
                .count();
            if width >= 3 {
                if let Some((open, minimum)) = fence {
                    if open == mark && width >= minimum && trimmed[width..].trim().is_empty() {
                        fence = None;
                    }
                } else {
                    fence = Some((mark, width));
                }
                return None;
            }
        }
        if fence.is_some() {
            return None;
        }
        let title = if level_two {
            line.strip_prefix("## ")?
        } else {
            line.trim_start_matches('#')
                .strip_prefix(' ')
                .filter(|_| line.starts_with('#'))?
        };
        display_metadata(title.trim_end_matches('#'), 160)
    })
}

fn read(path: &Path, limit: usize) -> Option<String> {
    let path = absolute(path).ok()?;
    regular_file(&path).ok()??;
    read_text(&path, limit).ok()
}

fn entries(path: &Path) -> impl Iterator<Item = std::fs::DirEntry> {
    bounded_entries(path, CATALOG_ENTRIES).into_iter().flatten()
}

fn name(value: &str) -> Option<String> {
    if value.len() <= 80
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    {
        return display_metadata(value, 80);
    }
    None
}

fn file_name(path: &Path) -> Option<String> {
    name(path.file_name()?.to_str()?)
}

fn project(home: Option<&Path>, root: Option<&Path>, source: Option<&Path>) -> Vec<Projection> {
    let method = root.and_then(|root| method_sync::Source::load(root).ok().flatten());
    HARNESSES
        .iter()
        .map(|&(harness, template, locations)| {
            let native = match harness {
                "claude" => Some(Harness::Claude),
                "codex" => Some(Harness::Codex),
                "gemini" => Some(Harness::Gemini),
                _ => None,
            };
            let installed = home.and_then(|home| {
                locations.iter().find_map(|relative| {
                    read(&home.join(relative), method_sync::TARGET_BYTES)
                        .map(|text| (*relative, text))
                })
            });
            let (path, text) = installed
                .as_ref()
                .map_or((locations[0], ""), |(path, text)| (*path, text.as_str()));
            let source = method
                .as_ref()
                .zip(native)
                .and_then(|(method, harness)| method.body(harness).ok())
                .or_else(|| source.and_then(|dir| read(&dir.join(template), INSTRUCTION_BYTES)));
            let has_managed_markers = text.lines().any(|line| line.starts_with("<!-- agent-kit:"));
            let sync_status = match (installed.is_some(), source.as_deref()) {
                (false, _) => "missing",
                (true, None) => "local_only",
                (true, Some(expected)) if projection_matches(text, harness, expected) => "synced",
                (true, Some(_)) => "drifted",
            };
            Projection {
                harness,
                template,
                path: format!("~/{path}"),
                present: installed.is_some(),
                outline: Outline::new(text),
                has_managed_markers,
                sync_status,
                source: source.as_deref().map(Outline::new),
            }
        })
        .collect()
}

fn projection_matches(text: &str, harness: &str, expected: &str) -> bool {
    if text.trim_end_matches(['\r', '\n']) == expected.trim_end_matches(['\r', '\n']) {
        return true;
    }
    let labels: &[&str] = if harness == "gemini" {
        &["gemini", "antigravity"]
    } else {
        &[harness]
    };
    labels.iter().any(|label| {
        let begin = format!("<!-- agent-kit:{label}-global:begin -->");
        let end = format!("<!-- agent-kit:{label}-global:end -->");
        let mut lines = text.lines();
        if lines.clone().filter(|line| *line == begin).count() != 1
            || lines.clone().filter(|line| *line == end).count() != 1
            || !lines.any(|line| line == begin)
        {
            return false;
        }
        lines.clone().any(|line| line == end)
            && lines.take_while(|line| *line != end).eq(expected.lines())
    })
}

fn rule_inventory(home: Option<&Path>, source: Option<&Path>) -> Vec<Rule> {
    let mut rules = BTreeMap::<_, BTreeSet<_>>::new();
    for (root, relative, harness) in [
        (home, ".claude/rules", "claude"),
        (home, ".kiro/steering", "kiro"),
        (source, "rules", "claude"),
        (source, "kiro-steering", "kiro"),
    ] {
        let Some(root) = root else { continue };
        for entry in entries(&root.join(relative)) {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "md") {
                continue;
            }
            if let Some((name, globs, summary)) = rule(&path) {
                rules
                    .entry((name, globs, summary))
                    .or_default()
                    .insert(harness);
            }
        }
    }
    rules
        .into_iter()
        .map(|((name, globs, summary), harnesses)| Rule {
            name,
            globs,
            summary,
            harnesses,
        })
        .collect()
}

fn rule(path: &Path) -> Option<(String, Vec<String>, Option<String>)> {
    let name = name(path.file_stem()?.to_str()?)?;
    let text = read(path, DOCUMENT_BYTES)?;
    let (metadata, body) = document(&text);
    let globs = [metadata.paths, metadata.globs, metadata.file_match]
        .into_iter()
        .flatten()
        .flat_map(Globs::values)
        .filter_map(|pattern| display_metadata(&pattern, 160))
        .take(24)
        .collect();
    let summary = headings(body, false).next().or_else(|| {
        let line = body.lines().find(|line| !line.trim().is_empty())?.trim();
        let end = line.find(['.', '?', '!'])?;
        display_metadata(&line[..=end], 160)
    });
    Some((name, globs, summary))
}

const STAGES: [&str; 5] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Stop",
];

fn hook_command(command: &str) -> Option<String> {
    // Recognize the executable position only. Never project arguments, shell
    // bodies, or values from environment assignments.
    let mut words = command
        .split_whitespace()
        .map(|word| word.trim_matches(['"', '\'']));
    let executable = words
        .by_ref()
        .find(|word| !word.contains('=') && !matches!(*word, "env" | "/usr/bin/env"))?;
    let base = Path::new(executable).file_name()?.to_str()?;
    if matches!(base, "python" | "python3" | "bash" | "sh" | "node") {
        let script = words.next()?;
        if script.starts_with('-') {
            return None;
        }
        let extension = Path::new(script).extension()?.to_str()?;
        return matches!(extension, "py" | "sh" | "js" | "mjs")
            .then(|| file_name(Path::new(script)))?;
    }
    name(base)
}

fn wired_hooks(root: &Path, relative: &str) -> Vec<(&'static str, String)> {
    let mut result = Vec::new();
    let Some(text) = read(&root.join(relative), CONFIG_BYTES) else {
        return result;
    };
    let Ok(config) = serde_json::from_str::<Value>(&text) else {
        return result;
    };
    for stage in STAGES {
        if let Some(groups) = config["hooks"][stage].as_array() {
            for group in groups {
                let children = group["hooks"].as_array().into_iter().flatten();
                for hook in std::iter::once(group).chain(children) {
                    if let Some(name) = hook["command"].as_str().and_then(hook_command) {
                        result.push((stage, name));
                    }
                }
            }
        }
    }
    result
}

fn hook_inventory(home: Option<&Path>, source: Option<&Path>) -> Vec<Hook> {
    let mut files = BTreeSet::new();
    let mut wired = BTreeMap::<_, BTreeSet<_>>::new();
    for (root, relative) in [(home, ".agents/hooks"), (source, "hooks")] {
        if let Some(root) = root {
            files.extend(entries(&root.join(relative)).filter_map(|entry| {
                let path = entry.path();
                let extension = path.extension()?.to_str()?;
                (matches!(extension, "py" | "sh" | "js" | "mjs")
                    && entry.file_type().ok()?.is_file()
                    && !matches!(
                        path.file_stem()?.to_str()?,
                        "hook_state"
                            | "kb_advisor"
                            | "static_checks"
                            | "playbook_matcher"
                            | "skill_triggers"
                            | "git_command_shape"
                            | "destructive_shell_shape"
                    )
                    && std::os::unix::fs::PermissionsExt::mode(
                        &entry.metadata().ok()?.permissions(),
                    ) & 0o111
                        != 0)
                    .then(|| file_name(&path))?
            }));
        }
    }
    if let Some(home) = home {
        for (harness, relative) in [
            ("claude", ".claude/settings.json"),
            ("codex", ".codex/hooks.json"),
            ("gemini", ".gemini/settings.json"),
            ("gemini", ".gemini/config/settings.json"),
        ] {
            for (stage, name) in wired_hooks(home, relative) {
                files.remove(&name);
                wired.entry((stage, name)).or_default().insert(harness);
            }
        }
    }
    wired.extend(
        files
            .into_iter()
            .map(|name| (("Unknown", name), BTreeSet::new())),
    );
    wired
        .into_iter()
        .map(|((stage, name), wired_harnesses)| {
            let stem = name
                .rsplit_once('.')
                .map_or(name.as_str(), |(stem, _)| stem);
            let role = if stem.ends_with("-guard") || stem == "session-lock" {
                "guard"
            } else {
                "advisor"
            };
            Hook {
                stage,
                role,
                name,
                wired_harnesses,
            }
        })
        .collect()
}

#[derive(Default, Deserialize)]
struct TriggerFile {
    rows: Vec<Trigger>,
}

#[derive(Deserialize)]
struct Trigger {
    skills: Vec<TriggerSkill>,
    #[serde(default, alias = "triggers")]
    keywords: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TriggerSkill {
    Name(String),
    Detailed { name: String },
}

impl TriggerSkill {
    fn name(&self) -> &str {
        match self {
            Self::Name(name) | Self::Detailed { name } => name,
        }
    }
}

fn triggers(home: Option<&Path>, source: Option<&Path>) -> TriggerFile {
    for (root, relative) in [
        (source, "hooks/skill-triggers.json"),
        (home, ".agents/hooks/skill-triggers.json"),
    ] {
        if let Some(root) = root
            && let Some(text) = read(&root.join(relative), CONFIG_BYTES)
            && let Ok(file) = serde_json::from_str(&text)
        {
            return file;
        }
    }
    TriggerFile::default()
}

fn default_home() -> Option<PathBuf> {
    env::var_os("KEEL_TEST_HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| env::var_os("HOME").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn env_dir(var: &str) -> Option<PathBuf> {
    let raw = env::var_os(var).filter(|value| !value.is_empty())?;
    let path = PathBuf::from(raw);
    if !path.is_absolute()
        || path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return None;
    }
    absolute(&path).ok()
}

fn canonical_trusted_root(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path)
        .ok()
        .filter(|canon| canon.is_dir())
}

fn trusted_symlink_target(path: &Path, trusted_roots: &[PathBuf]) -> Option<PathBuf> {
    let canon = std::fs::canonicalize(path).ok()?;
    trusted_roots
        .iter()
        .any(|root| canon.starts_with(root))
        .then_some(canon)
}

fn read_skill_file(path: &Path, trusted_roots: &[PathBuf]) -> Option<(String, bool)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        let canon = trusted_symlink_target(path, trusted_roots)?;
        if !std::fs::metadata(&canon).ok()?.is_file() {
            return None;
        }
        let text = read_text(&canon, DOCUMENT_BYTES).ok()?;
        Some((text, true))
    } else if meta.is_file() {
        read(path, DOCUMENT_BYTES).map(|text| (text, false))
    } else {
        None
    }
}

fn scope_rank(scope: &str) -> u8 {
    match scope {
        "global" => 3,
        "project" => 2,
        _ => 1,
    }
}

fn origin_rank(origin: &str) -> u8 {
    match origin {
        "custom" => 3,
        "symlink" => 2,
        _ => 1,
    }
}

struct SkillInsert<'a> {
    name: String,
    description: Option<String>,
    source: &'static str,
    scope: &'static str,
    origin: &'static str,
    project: Option<&'a str>,
}

fn upsert_skill(skills: &mut BTreeMap<String, Skill>, item: SkillInsert<'_>) {
    let skill = skills.entry(item.name.clone()).or_insert_with(|| Skill {
        name: item.name,
        description: None,
        sources: BTreeSet::new(),
        triggers: BTreeSet::new(),
        scope: item.scope,
        origin: item.origin,
        project: (item.scope == "project")
            .then(|| item.project.map(str::to_owned))
            .flatten(),
        metrics: telemetry::Metrics::default(),
    });
    if skill.description.is_none() {
        skill.description = item.description;
    }
    skill.sources.insert(item.source);
    if scope_rank(item.scope) > scope_rank(skill.scope) {
        skill.scope = item.scope;
        skill.project = (item.scope == "project")
            .then(|| item.project.map(str::to_owned))
            .flatten();
    } else if skill.scope == "project" && skill.project.is_none() {
        skill.project = item.project.map(str::to_owned);
    }
    if origin_rank(item.origin) > origin_rank(skill.origin) {
        skill.origin = item.origin;
    }
}

fn clean_skill_description(text: &str) -> Option<String> {
    display_metadata(&text.split_whitespace().collect::<Vec<_>>().join(" "), 200)
}

struct SkillScanTarget<'a> {
    source: &'static str,
    scope: &'static str,
    default_origin: &'static str,
    project: Option<&'a str>,
    allow_rule_files: bool,
}

fn scan_skill_dir(
    dir: &Path,
    target: &SkillScanTarget<'_>,
    trusted_roots: &[PathBuf],
    skills: &mut BTreeMap<String, Skill>,
) {
    for entry in entries(dir) {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let is_symlink = meta.file_type().is_symlink();
        if is_symlink {
            let Some(canon_dir) = trusted_symlink_target(&path, trusted_roots) else {
                continue;
            };
            if !canon_dir.is_dir() {
                continue;
            }
            let Some((text, _)) = read_skill_file(&canon_dir.join("SKILL.md"), trusted_roots)
            else {
                continue;
            };
            let (metadata, _) = document(&text);
            let Some(skill_name) = metadata
                .name
                .as_deref()
                .and_then(name)
                .or_else(|| file_name(&path))
            else {
                continue;
            };
            upsert_skill(
                skills,
                SkillInsert {
                    name: skill_name,
                    description: metadata
                        .description
                        .as_deref()
                        .and_then(clean_skill_description),
                    source: target.source,
                    scope: target.scope,
                    origin: if target.default_origin == "plugin" {
                        "plugin"
                    } else {
                        "symlink"
                    },
                    project: target.project,
                },
            );
            continue;
        }
        if meta.is_dir() {
            let Some((text, file_is_symlink)) =
                read_skill_file(&path.join("SKILL.md"), trusted_roots)
            else {
                continue;
            };
            let (metadata, _) = document(&text);
            let Some(skill_name) = metadata
                .name
                .as_deref()
                .and_then(name)
                .or_else(|| file_name(&path))
            else {
                continue;
            };
            let origin = if target.default_origin == "plugin" {
                "plugin"
            } else if file_is_symlink {
                "symlink"
            } else {
                target.default_origin
            };
            upsert_skill(
                skills,
                SkillInsert {
                    name: skill_name,
                    description: metadata
                        .description
                        .as_deref()
                        .and_then(clean_skill_description),
                    source: target.source,
                    scope: target.scope,
                    origin,
                    project: target.project,
                },
            );
        } else if target.allow_rule_files
            && meta.is_file()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| matches!(ext, "mdc" | "md"))
            && let Some(text) = read(&path, DOCUMENT_BYTES)
        {
            let (metadata, body) = document(&text);
            let stem = path.file_stem().and_then(|s| s.to_str()).and_then(name);
            let Some(skill_name) = metadata.name.as_deref().and_then(name).or(stem) else {
                continue;
            };
            if matches!(skill_name.as_str(), "README" | "AGENTS") {
                continue;
            }
            let description = metadata
                .description
                .as_deref()
                .and_then(clean_skill_description)
                .or_else(|| headings(body, false).next());
            upsert_skill(
                skills,
                SkillInsert {
                    name: skill_name,
                    description,
                    source: target.source,
                    scope: target.scope,
                    origin: target.default_origin,
                    project: target.project,
                },
            );
        }
    }
}

fn scan_plugin_skills(
    dir: &Path,
    depth: usize,
    source: &'static str,
    entries_left: &mut usize,
    trusted_roots: &[PathBuf],
    skills: &mut BTreeMap<String, Skill>,
) {
    if *entries_left == 0 {
        return;
    }
    let Ok(dir_entries) = bounded_entries(dir, (*entries_left).min(CATALOG_ENTRIES)) else {
        return;
    };
    *entries_left = entries_left.saturating_sub(dir_entries.len());
    for entry in dir_entries {
        if *entries_left == 0 {
            break;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() || kind.is_symlink() {
            continue;
        }
        let Some(dir_name) = entry.file_name().into_string().ok() else {
            continue;
        };
        if dir_name.starts_with('.') || matches!(dir_name.as_str(), "node_modules" | "target") {
            continue;
        }
        if let Some((text, _)) = read_skill_file(&path.join("SKILL.md"), trusted_roots) {
            let (metadata, _) = document(&text);
            if let Some(skill_name) = metadata
                .name
                .as_deref()
                .and_then(name)
                .or_else(|| file_name(&path))
            {
                upsert_skill(
                    skills,
                    SkillInsert {
                        name: skill_name,
                        description: metadata
                            .description
                            .as_deref()
                            .and_then(clean_skill_description),
                        source,
                        scope: "plugin",
                        origin: "plugin",
                        project: None,
                    },
                );
            }
        }
        if depth < PLUGIN_DEPTH && *entries_left > 0 {
            scan_plugin_skills(
                &path,
                depth + 1,
                source,
                entries_left,
                trusted_roots,
                skills,
            );
        }
    }
}

fn skill_inventory(
    home: Option<&Path>,
    repository: Option<&Path>,
    extra_skill_roots: &[PathBuf],
    workspace_repos: &[(String, PathBuf)],
    triggers: &TriggerFile,
) -> BTreeMap<String, Skill> {
    let mut skills = BTreeMap::new();
    let env_claude = env_dir("CLAUDE_CONFIG_DIR");
    let env_codex = env_dir("CODEX_HOME");
    let env_xdg = env_dir("XDG_CONFIG_HOME");

    let mut trusted_roots = Vec::new();
    for candidate in home
        .into_iter()
        .chain(repository)
        .chain(extra_skill_roots.iter().map(PathBuf::as_path))
        .chain(env_claude.as_deref())
        .chain(env_codex.as_deref())
        .chain(env_xdg.as_deref())
    {
        if let Some(canon) = canonical_trusted_root(candidate) {
            trusted_roots.push(canon);
        }
    }
    if let Some(home) = home
        && let Some(canon) = canonical_trusted_root(&home.join("workspace"))
    {
        trusted_roots.push(canon);
    }

    let mut seen_dirs = BTreeSet::new();
    let mut scan = |dir: PathBuf,
                    source: &'static str,
                    scope: &'static str,
                    origin: &'static str,
                    project: Option<&str>,
                    allow_rule_files: bool| {
        let key = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if seen_dirs.insert((key, source, scope, project.map(str::to_owned))) {
            let target = SkillScanTarget {
                source,
                scope,
                default_origin: origin,
                project,
                allow_rule_files,
            };
            scan_skill_dir(&dir, &target, &trusted_roots, &mut skills);
        }
    };

    if let Some(home) = home {
        for (relative, source, allow_rule_files) in [
            (".agents/skills", "agents", false),
            (".claude/skills", "claude", false),
            (".gemini/config/skills", "gemini", false),
            (".codex/skills", "codex", false),
            (".kiro/skills", "kiro", false),
            (".cursor/skills", "cursor", false),
            (".cursor/rules", "cursor", true),
        ] {
            scan(
                home.join(relative),
                source,
                "global",
                "custom",
                None,
                allow_rule_files,
            );
        }
    }
    if let Some(dir) = &env_claude {
        scan(
            dir.join("skills"),
            "claude",
            "global",
            "custom",
            None,
            false,
        );
    }
    if let Some(dir) = &env_codex {
        scan(dir.join("skills"), "codex", "global", "custom", None, false);
    }
    if let Some(xdg) = &env_xdg {
        for (relative, source, allow_rule_files) in [
            ("agents/skills", "agents", false),
            ("claude/skills", "claude", false),
            ("codex/skills", "codex", false),
            ("gemini/skills", "gemini", false),
            ("gemini/config/skills", "gemini", false),
            ("kiro/skills", "kiro", false),
            ("cursor/skills", "cursor", false),
            ("cursor/rules", "cursor", true),
        ] {
            scan(
                xdg.join(relative),
                source,
                "global",
                "custom",
                None,
                allow_rule_files,
            );
        }
    }
    if let Some(root) = repository {
        scan(
            root.join("skills"),
            "method",
            "global",
            "custom",
            None,
            false,
        );
    }
    for root in extra_skill_roots {
        scan(root.clone(), "custom", "global", "custom", None, false);
    }

    for (project_name, repo_root) in workspace_repos {
        for (relative, source, allow_rule_files) in [
            (".claude/skills", "claude", false),
            (".agents/skills", "agents", false),
            (".codex/skills", "codex", false),
            (".cursor/skills", "cursor", false),
            (".cursor/rules", "cursor", true),
        ] {
            scan(
                repo_root.join(relative),
                source,
                "project",
                "custom",
                Some(project_name.as_str()),
                allow_rule_files,
            );
        }
    }

    let mut seen_plugin_roots = BTreeSet::new();
    let mut scan_plugins = |dir: PathBuf, source: &'static str| {
        let key = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if seen_plugin_roots.insert((key, source)) {
            let mut entries_left = PLUGIN_ENTRIES;
            scan_plugin_skills(
                &dir,
                0,
                source,
                &mut entries_left,
                &trusted_roots,
                &mut skills,
            );
        }
    };
    if let Some(home) = home {
        for (relative, source) in [
            (".claude/plugins", "claude"),
            (".gemini/config/plugins", "gemini"),
            (".gemini/plugins", "gemini"),
        ] {
            scan_plugins(home.join(relative), source);
        }
    }
    if let Some(dir) = &env_claude {
        scan_plugins(dir.join("plugins"), "claude");
    }

    for row in &triggers.rows {
        for name in &row.skills {
            if let Some(skill) = skills.get_mut(name.name()) {
                skill.triggers.extend(
                    row.keywords
                        .iter()
                        .take(24)
                        .filter_map(|term| display_metadata(term, 80)),
                );
            }
        }
    }
    skills
}

fn catalog(root: &Path, relative: &str, directories: bool) -> Vec<CatalogItem> {
    entries(&root.join(relative))
        .filter_map(|entry| {
            let path = entry.path();
            let kind = entry.file_type().ok()?;
            let (name, text) = if directories && kind.is_dir() {
                (
                    file_name(&path)?,
                    read(&path.join("README.md"), DOCUMENT_BYTES),
                )
            } else if !directories
                && kind.is_file()
                && path.extension().is_some_and(|extension| extension == "md")
            {
                (
                    name(path.file_stem()?.to_str()?)?,
                    read(&path, DOCUMENT_BYTES),
                )
            } else {
                return None;
            };
            if name == "README" || name == "AGENTS" || name == "_base" {
                return None;
            }
            let description = text.as_deref().and_then(catalog_description);
            Some(CatalogItem { name, description })
        })
        .collect()
}

fn catalog_description(text: &str) -> Option<String> {
    let (metadata, body) = document(text);
    metadata
        .description
        .as_deref()
        .and_then(|text| display_metadata(text, 160))
        .or_else(|| headings(body, false).next())
}

fn discover_playbooks(
    directory: &Path,
    depth: usize,
    entries_left: &mut usize,
    items: &mut Vec<CatalogItem>,
) {
    let Ok(entries) = bounded_entries(directory, *entries_left) else {
        return;
    };
    *entries_left -= entries.len();
    for entry in entries {
        if items.len() >= PLAYBOOK_ITEMS {
            break;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let (name, document) = if kind.is_dir() && depth < PLAYBOOK_DEPTH {
            (file_name(&path), path.join("README.md"))
        } else if kind.is_file() && path.extension().is_some_and(|extension| extension == "md") {
            (
                path.file_stem().and_then(|stem| name(stem.to_str()?)),
                entry.path(),
            )
        } else {
            continue;
        };
        if let Some(name) =
            name.filter(|name| !matches!(name.as_str(), "README" | "AGENTS" | "_base"))
            && let Some(text) = read(&document, DOCUMENT_BYTES)
        {
            items.push(CatalogItem {
                name,
                description: catalog_description(&text),
            });
        }
        if kind.is_dir() && *entries_left > 0 && items.len() < PLAYBOOK_ITEMS {
            discover_playbooks(&path, depth + 1, entries_left, items);
        }
    }
}

pub fn discover_method(fleet: Option<&Fleet>) -> MethodSummary {
    let home = default_home();
    discover_method_at_options(fleet, home.as_deref(), None, true)
}

pub(crate) fn discover_method_local(fleet: Option<&Fleet>) -> MethodSummary {
    let home = default_home();
    discover_method_at_options(fleet, home.as_deref(), None, false)
}

pub fn export_host_telemetry(
    home: Option<&Path>,
    fleet: Option<&Fleet>,
) -> Result<telemetry::HostTelemetry> {
    let resolved_home = home.map(PathBuf::from).or_else(default_home);
    local_telemetry_snapshot_at(
        fleet,
        resolved_home.as_deref(),
        telemetry::DEFAULT_DORMANT_AFTER_DAYS,
    )
}

pub fn run_host_telemetry(
    fleet: Option<&Fleet>,
    json: bool,
    out: &mut impl Write,
) -> Result<std::process::ExitCode> {
    let days = telemetry::DEFAULT_DORMANT_AFTER_DAYS;
    let snapshot = export_host_telemetry(None, fleet)?;
    if json {
        out.write_all(&snapshot.to_json(days)?)?;
        writeln!(out)?;
    } else {
        let merged = telemetry::merge_host_telemetry(&[snapshot], &[], days)?;
        for (name, usage) in merged.skills {
            writeln!(out, "{name}  {}", usage.health_status)?;
        }
    }
    Ok(std::process::ExitCode::SUCCESS)
}

pub fn local_telemetry_snapshot_at(
    fleet: Option<&Fleet>,
    home: Option<&Path>,
    dormant_after_days: u32,
) -> Result<telemetry::HostTelemetry> {
    let summary = discover_method_at_options(fleet, home, Some(dormant_after_days), false);
    let snapshot = telemetry::snapshot(&summary, dormant_after_days)?;
    snapshot.to_json(dormant_after_days)?;
    Ok(snapshot)
}

#[cfg(test)]
fn discover_method_at(fleet: Option<&Fleet>, home: Option<&Path>) -> MethodSummary {
    discover_method_at_options(fleet, home, None, true)
}

fn subagent_inventory(
    root: Option<&Path>,
    home: Option<&Path>,
    workspace_repos: &[(String, PathBuf)],
) -> Vec<CatalogItem> {
    let mut merged = BTreeMap::<String, Option<String>>::new();
    let mut insert = |items: Vec<CatalogItem>| {
        for item in items {
            merged
                .entry(item.name)
                .and_modify(|desc| {
                    if desc.is_none() {
                        *desc = item.description.clone();
                    }
                })
                .or_insert(item.description);
        }
    };
    if let Some(root) = root {
        insert(catalog(root, "global-instructions/claude-agents", false));
    }
    if let Some(home) = home {
        insert(catalog(home, ".claude/agents", false));
    }
    for (_, repo_root) in workspace_repos {
        insert(catalog(repo_root, ".claude/agents", false));
    }
    merged
        .into_iter()
        .map(|(name, description)| CatalogItem { name, description })
        .collect()
}

fn discover_method_at_options(
    fleet: Option<&Fleet>,
    home: Option<&Path>,
    capture_window_days: Option<u32>,
    include_remote: bool,
) -> MethodSummary {
    let config = fleet
        .and_then(|fleet| fleet.config_path.as_deref())
        .map_or_else(|| Path::new("fleet.yaml"), |path| path);
    let resolve = |path: &str| {
        crate::adapters::config_relative_path(path, config)
            .ok()
            .and_then(|path| absolute(&path).ok())
    };
    let declaration = fleet.and_then(|fleet| fleet.method.as_ref());
    let explicit_kit_root = declaration
        .and_then(|method| method.kit_root.as_deref())
        .and_then(resolve);
    let root = explicit_kit_root.clone().or_else(|| {
        declaration
            .and_then(|method| method.path.as_deref())
            .and_then(resolve)
    });
    let traces = declaration
        .and_then(|method| method.traces_path.as_deref())
        .and_then(resolve);
    let extra_skill_roots: Vec<PathBuf> = declaration
        .map(|method| {
            method
                .skill_roots
                .iter()
                .filter_map(|path| resolve(path))
                .collect()
        })
        .unwrap_or_default();
    let workspace_repos = home
        .map(|home| crate::projects::workspace_repo_roots(&home.join("workspace")))
        .unwrap_or_default();
    let source = root.as_ref().map(|root| root.join("global-instructions"));
    let source = source.as_deref();
    let source_outline = |file| {
        source
            .and_then(|dir| read(&dir.join(file), INSTRUCTION_BYTES))
            .map(|text| Outline::new(&text))
    };
    let core = source_outline("core.md");
    let pak_configured = explicit_kit_root.is_some()
        || core.is_some()
        || root
            .as_ref()
            .is_some_and(|dir| read(&dir.join("core.md"), INSTRUCTION_BYTES).is_some());
    let triggers = triggers(home, source);
    let mut skills = skill_inventory(
        home,
        root.as_deref(),
        &extra_skill_roots,
        &workspace_repos,
        &triggers,
    );
    let remote =
        telemetry::collect_remote_hosts(fleet, include_remote && capture_window_days.is_none());
    let capture_for_merge = capture_window_days.is_some() || !remote.snapshots.is_empty();
    let window_days = capture_window_days.unwrap_or(telemetry::DEFAULT_DORMANT_AFTER_DAYS);
    for skill in skills.values_mut() {
        skill.metrics.capture = capture_for_merge;
        skill.metrics.window_days = if capture_for_merge { window_days } else { 0 };
    }
    let profiles: Vec<_> = fleet
        .into_iter()
        .flat_map(|fleet| &fleet.agent_profiles)
        .filter_map(|profile| Some((profile.harness, resolve(profile.config_dir.as_deref()?)?)))
        .collect();
    let local_report =
        telemetry::collect_with_report(home, &profiles, traces.as_deref(), &mut skills);
    let mut telemetry_sources = local_report.sources;
    let mut sessions_scanned = local_report.sessions_scanned;
    let mut merged_partial = false;
    let mut stale_hosts = Vec::new();
    let mut incomplete_hosts = Vec::new();
    if !remote.snapshots.is_empty() {
        let mut all_snapshots = Vec::with_capacity(1 + remote.snapshots.len());
        if let Ok(mut local_snapshot) = telemetry::snapshot_skills(skills.values(), window_days) {
            local_snapshot.truncated |= local_report.hit_cap;
            all_snapshots.push(local_snapshot);
        }
        let mut remote_sessions = BTreeSet::new();
        for snap in &remote.snapshots {
            for event in &snap.events {
                remote_sessions.insert((snap.host.as_str(), event.session_id.as_str()));
            }
        }
        sessions_scanned += remote_sessions.len();
        all_snapshots.extend(remote.snapshots);
        if let Ok(merged) = telemetry::merge_host_telemetry(&all_snapshots, &[], window_days) {
            merged_partial = merged.is_partial;
            stale_hosts = merged.stale_hosts;
            incomplete_hosts = merged.incomplete_hosts;
            telemetry_sources.insert("ssh_telemetry");
            for (skill_name, usage) in &merged.skills {
                if let Some(skill) = skills.get_mut(skill_name) {
                    skill
                        .metrics
                        .apply_merged(usage, !telemetry_sources.is_empty());
                }
            }
        }
        for skill in skills.values_mut() {
            skill.metrics.capture = capture_window_days.is_some();
        }
    }
    let is_partial = !remote.hosts_missing.is_empty()
        || local_report.hit_cap
        || remote.any_truncated
        || merged_partial
        || telemetry_sources.is_empty();
    for skill in skills.values_mut() {
        skill.metrics.update_coverage_status(is_partial);
    }
    let coverage_summary = if is_partial {
        if !remote.hosts_missing.is_empty() {
            format!(
                "{}/{} hosts sampled (missing: {}); {} sessions scanned (partial)",
                remote.hosts_sampled,
                remote.hosts_total,
                remote.hosts_missing.join(", "),
                sessions_scanned
            )
        } else if !stale_hosts.is_empty() || !incomplete_hosts.is_empty() {
            format!(
                "{}/{} hosts sampled (stale: {:?}, truncated: {:?}); {} sessions scanned (partial)",
                remote.hosts_sampled,
                remote.hosts_total,
                stale_hosts,
                incomplete_hosts,
                sessions_scanned
            )
        } else if telemetry_sources.is_empty() {
            format!(
                "{}/{} hosts sampled; 0 sessions scanned (no telemetry sources)",
                remote.hosts_sampled, remote.hosts_total
            )
        } else {
            format!(
                "{}/{} hosts sampled; {} sessions scanned (capped sample, agy limit {})",
                remote.hosts_sampled,
                remote.hosts_total,
                sessions_scanned,
                telemetry::ANTIGRAVITY_SESSIONS
            )
        }
    } else {
        format!(
            "{}/{} hosts sampled; {} sessions scanned (complete)",
            remote.hosts_sampled, remote.hosts_total, sessions_scanned
        )
    };
    let telemetry_coverage = telemetry::TelemetryCoverage {
        hosts_sampled: remote.hosts_sampled,
        hosts_total: remote.hosts_total,
        hosts_missing: remote.hosts_missing,
        sessions_scanned,
        antigravity_limit: telemetry::ANTIGRAVITY_SESSIONS,
        is_partial,
        summary: coverage_summary,
    };
    let playbooks_root = match declaration.and_then(|method| method.playbooks_path.as_deref()) {
        Some(path) => resolve(path),
        None => root.as_ref().map(|root| root.join("playbooks")),
    };
    let mut playbooks = Vec::new();
    if let Some(path) = playbooks_root {
        let mut entries_left = CATALOG_ENTRIES;
        discover_playbooks(&path, 0, &mut entries_left, &mut playbooks);
    }
    let items = |relative, directories| {
        root.as_deref()
            .map_or_else(Vec::new, |root| catalog(root, relative, directories))
    };
    MethodSummary {
        impact: impact::collect(home),
        proposals: proposals::collect(home),
        pak_configured,
        core,
        invariants: source_outline("invariants.json"),
        instructions: project(home, root.as_deref(), source),
        rules: rule_inventory(home, source),
        hooks: hook_inventory(home, source),
        trigger_count: triggers.rows.len(),
        mapped_skills: triggers
            .rows
            .iter()
            .flat_map(|row| &row.skills)
            .filter_map(|value| name(value.name()))
            .collect(),
        skills: skills.into_values().collect(),
        telemetry_sources,
        telemetry_coverage,
        playbooks,
        packs: items("packs", true),
        subagents: subagent_inventory(root.as_deref(), home, &workspace_repos),
        harness_profiles: items("harness-profiles", false),
        kb: fleet
            .and_then(|fleet| fleet.knowledge.source_path.as_deref())
            .and_then(resolve)
            .map(|root| crate::kb::queue_summary(&root)),
    }
}

pub fn print(summary: &MethodSummary, out: &mut impl Write) -> Result<()> {
    writeln!(out, "Instructions")?;
    for row in &summary.instructions {
        writeln!(
            out,
            "  {}  {}  {} lines  {} bytes  {}",
            row.harness, row.sync_status, row.outline.lines, row.outline.bytes, row.path
        )?;
        for heading in &row.outline.headings {
            writeln!(out, "    {heading}")?;
        }
    }
    writeln!(out, "Hooks and rules")?;
    for hook in &summary.hooks {
        writeln!(out, "  {}  {}  {}", hook.stage, hook.role, hook.name)?;
    }
    for rule in &summary.rules {
        writeln!(out, "  {}  {}", rule.name, rule.globs.join(", "))?;
    }
    writeln!(out, "Skills (7d / 30d / sampled total)")?;
    for skill in &summary.skills {
        let metrics = &skill.metrics;
        writeln!(
            out,
            "  {}  {} / {} / {}  {}",
            skill.name,
            metrics.invocations_7d,
            metrics.invocations_30d,
            metrics.invocations_total,
            metrics.health_status
        )?;
    }
    for (label, items) in [
        ("Playbooks", &summary.playbooks),
        ("Stack packs", &summary.packs),
        ("Subagents", &summary.subagents),
        ("Harness profiles", &summary.harness_profiles),
    ] {
        writeln!(out, "{label}")?;
        for item in items {
            writeln!(
                out,
                "  {}  {}",
                item.name,
                item.description
                    .as_deref()
                    .map_or_else(|| "", |description| description)
            )?;
        }
    }
    writeln!(out, "PAK proposals  {}", summary.proposals.summary())?;
    if let Some(kb) = &summary.kb {
        writeln!(
            out,
            "Knowledge queue  {} decisions  {} lessons  {} pending",
            kb.decisions,
            kb.lessons,
            kb.pending.len()
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_playbooks_include_nested_markdown_and_directory_readmes() -> Result<()> {
        let root = env::temp_dir().join(crate::jobs::new_id()?);
        let directory = root.join("handbook/operations/runbooks");
        std::fs::create_dir_all(directory.join("restore/archive"))?;
        std::fs::write(directory.join("rotate.md"), "# Rotate credentials")?;
        std::fs::write(directory.join("restore/README.md"), "# Restore service")?;
        std::fs::write(directory.join("restore/archive/too-deep.md"), "# Too deep")?;
        std::fs::write(directory.join("AGENTS.md"), "# Instructions")?;
        let mut fleet = crate::schema::parse(
            "schema_version: '2'\nrung: 1\nhosts:\n  local:\n    profile: laptop\n    connection: {kind: local}\n    capabilities: [core]\nmethod:\n  playbooks_path: handbook\n",
        )?;
        fleet.config_path = Some(root.join("fleet.yaml"));
        let summary = discover_method_at(Some(&fleet), None);
        let items: BTreeMap<_, _> = summary
            .playbooks
            .iter()
            .map(|item| (item.name.as_str(), item.description.as_deref()))
            .collect();
        assert_eq!(
            items,
            BTreeMap::from([
                ("restore", Some("Restore service")),
                ("rotate", Some("Rotate credentials")),
            ])
        );
        let exported = export_host_telemetry(Some(&root), Some(&fleet))?;
        assert_eq!(exported.host, "local");
        let summary_methods = &summary.skills;
        for skill in summary_methods {
            let _ = (
                skill.coverage_status(),
                skill.health_status(),
                skill.invocations_total(),
                skill.invocations_30d(),
                skill.friction_count(),
            );
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
