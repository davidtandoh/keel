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
    core: Option<Outline>,
    invariants: Option<Outline>,
    instructions: Vec<Projection>,
    rules: Vec<Rule>,
    hooks: Vec<Hook>,
    trigger_count: usize,
    mapped_skills: BTreeSet<String>,
    skills: Vec<Skill>,
    telemetry_sources: BTreeSet<&'static str>,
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

    pub fn skill_health(&self) -> impl Iterator<Item = (&str, &'static str, u64)> {
        self.skills.iter().map(|skill| {
            (
                skill.name.as_str(),
                skill.metrics.health_status,
                skill.metrics.invocations_30d,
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
struct Skill {
    name: String,
    description: Option<String>,
    sources: BTreeSet<&'static str>,
    triggers: BTreeSet<String>,
    #[serde(flatten)]
    metrics: telemetry::Metrics,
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

fn skill_inventory(
    home: Option<&Path>,
    repository: Option<&Path>,
    triggers: &TriggerFile,
) -> BTreeMap<String, Skill> {
    let mut skills = BTreeMap::new();
    for (root, relative, source) in [
        (home, ".agents/skills", "agents"),
        (home, ".claude/skills", "claude"),
        (home, ".gemini/config/skills", "gemini"),
        (home, ".codex/skills", "codex"),
        (home, ".kiro/skills", "kiro"),
        (repository, "skills", "method"),
    ] {
        let Some(root) = root else { continue };
        for entry in entries(&root.join(relative)) {
            let path = entry.path();
            let Some(text) = read(&path.join("SKILL.md"), DOCUMENT_BYTES) else {
                continue;
            };
            let (metadata, _) = document(&text);
            let Some(name) = metadata
                .name
                .as_deref()
                .and_then(name)
                .or_else(|| file_name(&path))
            else {
                continue;
            };
            let skill = skills.entry(name.clone()).or_insert_with(|| Skill {
                name,
                description: None,
                sources: BTreeSet::new(),
                triggers: BTreeSet::new(),
                metrics: telemetry::Metrics::default(),
            });
            if skill.description.is_none() {
                skill.description = metadata.description.as_deref().and_then(|text| {
                    display_metadata(&text.split_whitespace().collect::<Vec<_>>().join(" "), 200)
                });
            }
            skill.sources.insert(source);
        }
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
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    discover_method_at(fleet, home.as_deref())
}

pub fn run_local_telemetry(json: bool, out: &mut impl Write) -> Result<std::process::ExitCode> {
    let days = telemetry::DEFAULT_DORMANT_AFTER_DAYS;
    let snapshot = local_telemetry_snapshot(days)?;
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

/// New telemetry consumers use explicit policy; the legacy inventory API keeps
/// its historical health labels for existing callers during CLI integration.
pub fn local_telemetry_snapshot(dormant_after_days: u32) -> Result<telemetry::HostTelemetry> {
    local_telemetry_snapshot_at(
        None,
        env::var_os("HOME").map(PathBuf::from).as_deref(),
        dormant_after_days,
    )
}

pub fn local_telemetry_snapshot_at(
    fleet: Option<&Fleet>,
    home: Option<&Path>,
    dormant_after_days: u32,
) -> Result<telemetry::HostTelemetry> {
    let summary = discover_method_at_with_capture(fleet, home, Some(dormant_after_days));
    let snapshot = telemetry::snapshot(&summary, dormant_after_days)?;
    snapshot.to_json(dormant_after_days)?;
    Ok(snapshot)
}

fn discover_method_at(fleet: Option<&Fleet>, home: Option<&Path>) -> MethodSummary {
    discover_method_at_with_capture(fleet, home, None)
}

fn discover_method_at_with_capture(
    fleet: Option<&Fleet>,
    home: Option<&Path>,
    capture_window_days: Option<u32>,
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
    let root = declaration
        .and_then(|method| method.path.as_deref())
        .and_then(resolve);
    let traces = declaration
        .and_then(|method| method.traces_path.as_deref())
        .and_then(resolve);
    let source = root.as_ref().map(|root| root.join("global-instructions"));
    let source = source.as_deref();
    let source_outline = |file| {
        source
            .and_then(|dir| read(&dir.join(file), INSTRUCTION_BYTES))
            .map(|text| Outline::new(&text))
    };
    let triggers = triggers(home, source);
    let mut skills = skill_inventory(home, root.as_deref(), &triggers);
    for skill in skills.values_mut() {
        skill.metrics.capture = capture_window_days.is_some();
        skill.metrics.window_days = capture_window_days.unwrap_or_default();
    }
    let profiles: Vec<_> = fleet
        .into_iter()
        .flat_map(|fleet| &fleet.agent_profiles)
        .filter_map(|profile| Some((profile.harness, resolve(profile.config_dir.as_deref()?)?)))
        .collect();
    let telemetry_sources = telemetry::collect(home, &profiles, traces.as_deref(), &mut skills);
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
        core: source_outline("core.md"),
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
        playbooks,
        packs: items("packs", true),
        subagents: items("global-instructions/claude-agents", false),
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
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
