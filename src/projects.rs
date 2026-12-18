//! Deterministic, read-only repository workshop audit.
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode};

use anyhow::{Result, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::managed_fs::{bounded_entries, directory, read_prefix, regular_file};
use crate::process;

const FILE_LIMIT: usize = 128 * 1024;
const SECTIONS: [&str; 10] = [
    "README.md",
    "vision-and-scope.md",
    "architecture.md",
    "repositories.md",
    "glossary.md",
    "adr",
    "roadmap.md",
    "playbooks.md",
    "runbooks",
    "CHANGELOG.md",
];
#[derive(Args)]
pub struct Options {
    #[command(subcommand)]
    pub command: Option<ProjectCommand>,
    #[arg(long)]
    pub workspace: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}
#[derive(Subcommand)]
pub enum ProjectCommand {
    VerifyDeploy {
        #[arg(long)]
        url: String,
        #[arg(long)]
        expect_text: String,
        #[arg(long)]
        expect_commit: Option<String>,
        #[arg(long)]
        json: bool,
    },
}
impl Options {
    pub fn json_requested(&self) -> bool {
        self.json
            || matches!(
                &self.command,
                Some(ProjectCommand::VerifyDeploy { json: true, .. })
            )
    }
}
pub fn run(options: Options, out: &mut impl Write) -> Result<()> {
    let value = match options.command {
        Some(ProjectCommand::VerifyDeploy {
            url,
            expect_text,
            expect_commit,
            ..
        }) => verify_deploy(&url, &expect_text, expect_commit.as_deref())?,
        None => discover(options.workspace.as_deref())?,
    };
    serde_json::to_writer(&mut *out, &value)?;
    writeln!(out)?;
    Ok(())
}
fn verify_deploy(url: &str, expected: &str, commit: Option<&str>) -> Result<Value> {
    let authority = if let Some(rest) = url.strip_prefix("https://") {
        rest.split('/').next().unwrap_or("")
    } else if let Some(rest) = url.strip_prefix("http://") {
        let authority = rest.split('/').next().unwrap_or("");
        let (host, port) = if let Some(rest) = authority.strip_prefix("[::1]") {
            (
                "[::1]",
                if rest.is_empty() {
                    None
                } else {
                    Some(rest.strip_prefix(':').unwrap_or(""))
                },
            )
        } else if let Some((host, port)) = authority.split_once(':') {
            (host, Some(port))
        } else {
            (authority, None)
        };
        ensure!(
            matches!(host, "localhost" | "127.0.0.1" | "[::1]")
                && port.is_none_or(|port| port.parse::<u16>().is_ok_and(|value| value > 0)),
            "HTTP requires loopback"
        );
        authority
    } else {
        anyhow::bail!("URL must use HTTPS or loopback HTTP");
    };
    ensure!(
        !authority.is_empty()
            && !authority.contains('@')
            && !url.contains(['?', '#'])
            && !url
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || byte == b'\\')
            && url.len() <= 2048,
        "unsafe URL"
    );
    ensure!(
        !expected.is_empty() && expected.len() <= 4096,
        "invalid expected text"
    );
    if let Some(sha) = commit {
        ensure!(
            (7..=64).contains(&sha.len()) && sha.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid expected commit"
        );
    }
    let mut command = ProcessCommand::new("curl");
    command.args([
        "--disable",
        "--silent",
        "--show-error",
        "--max-time",
        "5",
        "--connect-timeout",
        "5",
        "--max-filesize",
        "262144",
        "--proto",
        "=http,https",
        "--max-redirs",
        "0",
        "--output",
        "-",
        "--write-out",
        "\n%{http_code}",
        "--",
        url,
    ]);
    let output = process::bounded_output(&mut command, 5)?;
    ensure!(output.len() <= 256 * 1024 + 8, "response exceeds limit");
    let split = output
        .iter()
        .rposition(|byte| *byte == b'\n')
        .ok_or_else(|| anyhow::anyhow!("invalid HTTP response"))?;
    let status = std::str::from_utf8(&output[split + 1..])?.parse::<u16>()?;
    let body = std::str::from_utf8(&output[..split])?;
    let verified =
        status == 200 && body.contains(expected) && commit.is_none_or(|sha| body.contains(sha));
    ensure!(
        verified,
        "deployed content did not match expected text and commit"
    );
    Ok(
        json!({"verified":verified,"status":status,"expected_text_found":true,"expected_commit_found":commit.map(|_|true)}),
    )
}
fn exists_file(path: &Path) -> bool {
    regular_file(path).ok().flatten().is_some()
}
fn exists_dir(path: &Path) -> bool {
    directory(path).ok().flatten().is_some()
}
fn read(path: &Path) -> Option<String> {
    if !exists_file(path) {
        return None;
    }
    let bytes = read_prefix(path, FILE_LIMIT + 1).ok()?;
    if bytes.len() > FILE_LIMIT {
        return None;
    }
    String::from_utf8(bytes).ok()
}
pub(crate) fn git(path: &Path, args: &[&str]) -> Option<String> {
    let bytes = process::bounded_output(process::git_command(path).args(args), 3).ok()?;
    if bytes.len() > FILE_LIMIT {
        return None;
    }
    String::from_utf8(bytes).ok().map(|s| s.trim().to_owned())
}

pub(crate) fn git_dirty(path: &Path) -> Option<bool> {
    let (status, keys) = process::bounded_output_status(
        process::git_command(path).args([
            "config",
            "--name-only",
            "--null",
            "--get-regexp",
            r"^filter\..*\.(clean|process)$",
        ]),
        3,
    )
    .ok()?;
    // Git can run clean filters when comparing a file whose stat data changed.
    // An unavailable result is safer than running checkout-configured helpers.
    if status.code() != Some(1) || !keys.is_empty() {
        return None;
    }
    git(
        path,
        &[
            "status",
            "--porcelain=v1",
            "--no-renames",
            "--ignore-submodules=all",
        ],
    )
    .map(|output| !output.is_empty())
}

fn headings(text: &str) -> bool {
    let mut seen = BTreeSet::new();
    text.lines()
        .filter_map(|line| line.strip_prefix('#'))
        .map(str::trim)
        .any(|heading| !seen.insert(heading.to_ascii_lowercase()))
}
fn broken_links(root: &Path, text: &str) -> usize {
    text.split("](")
        .skip(1)
        .take(128)
        .filter_map(|tail| tail.split(')').next())
        .filter(|link| {
            let link = link.split('#').next().unwrap_or("");
            if link.is_empty()
                || link.starts_with("http:")
                || link.starts_with("https:")
                || link.starts_with('#')
            {
                return false;
            }
            let path = Path::new(link);
            if path.is_absolute()
                || path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return true;
            }
            !exists_file(&root.join(path)) && !exists_dir(&root.join(path))
        })
        .count()
}
fn audit(root: &Path, name: &str, cache_root: &Path) -> Value {
    let instruction = ["AGENTS.md", "CLAUDE.md"]
        .into_iter()
        .find_map(|p| read(&root.join(p)).map(|s| (p, s)));
    let pointer = instruction.as_ref().and_then(|(_, text)| {
        text.lines().find_map(|line| {
            line.strip_prefix("Context hub: ")
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .map(str::to_owned)
        })
    });
    let sections: Vec<_> = SECTIONS
        .iter()
        .map(|section| {
            (
                *section,
                if matches!(*section, "adr" | "runbooks") {
                    exists_dir(&root.join(section))
                } else {
                    exists_file(&root.join(section))
                        || (*section == "architecture.md"
                            && exists_file(&root.join("ARCHITECTURE.md")))
                },
            )
        })
        .collect();
    let catalog = crate::catalog::read_repo_entity(root);
    let is_hub = sections
        .iter()
        .filter(|(section, present)| {
            *present
                && matches!(
                    *section,
                    "vision-and-scope.md" | "repositories.md" | "glossary.md" | "architecture.md"
                )
        })
        .count()
        >= 3;
    let is_hub = is_hub
        || catalog
            .as_ref()
            .is_some_and(|entity| entity.kind.eq_ignore_ascii_case("System"));
    let kind = if is_hub {
        "context_hub"
    } else if pointer.is_some()
        || catalog
            .as_ref()
            .is_some_and(|entity| entity.system.is_some())
    {
        "member_repo"
    } else {
        "unlinked"
    };
    let missing: Vec<_> = if is_hub {
        sections
            .iter()
            .filter(|(_, present)| !*present)
            .map(|(section, _)| *section)
            .collect()
    } else {
        Vec::new()
    };
    let placeholders = if is_hub {
        SECTIONS
            .iter()
            .filter_map(|s| read(&root.join(s)))
            .map(|s| s.matches("TODO(hub)").count())
            .sum::<usize>()
    } else {
        0
    };
    let (instruction_path, instruction_lines, duplicates) = instruction
        .as_ref()
        .map(|(path, text)| (Some(*path), text.lines().count(), headings(text)))
        .unwrap_or((None, 0, false));
    let mut broken = 0;
    for file in ["README.md", "AGENTS.md", "CLAUDE.md"] {
        if let Some(text) = read(&root.join(file)) {
            broken += broken_links(root, &text);
        }
    }
    let rules = [".claude/rules", ".kiro/steering"].into_iter().any(|p| {
        bounded_entries(&root.join(p), 64).is_ok_and(|entries| {
            entries
                .iter()
                .any(|e| e.path().extension().is_some_and(|x| x == "md"))
        })
    });
    let gate = [
        "scripts/validate.sh",
        "scripts/check.sh",
        "Makefile",
        "justfile",
        "Cargo.toml",
    ]
    .into_iter()
    .any(|p| exists_file(&root.join(p)));
    let conformance = bounded_entries(&root.join("tests"), 64)
        .unwrap_or_default()
        .iter()
        .any(|e| e.file_name().to_string_lossy().contains("conformance"));
    let lockfile = [
        "Cargo.lock",
        "uv.lock",
        "package-lock.json",
        "pnpm-lock.yaml",
        "poetry.lock",
        "images.json",
    ]
    .into_iter()
    .any(|p| exists_file(&root.join(p)))
        || bounded_entries(root, 64)
            .unwrap_or_default()
            .iter()
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("components.lock")
            });
    let branch = git(root, &["branch", "--show-current"]);
    let dirty =
        git(root, &["status", "--porcelain", "--untracked-files=no"]).map(|s| !s.is_empty());
    let worktrees = git(root, &["worktree", "list", "--porcelain"])
        .map(|s| s.lines().filter(|l| l.starts_with("worktree ")).count());
    let stack: Vec<_> = [
        ("rust", "Cargo.toml"),
        ("python", "pyproject.toml"),
        ("node", "package.json"),
        ("flutter", "pubspec.yaml"),
        ("kotlin", "build.gradle.kts"),
        ("go", "go.mod"),
    ]
    .into_iter()
    .filter_map(|(name, file)| exists_file(&root.join(file)).then_some(name))
    .collect();
    let eval = read(&cache_root.join(name.replace('/', "__")).join("eval.json"))
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let mut score = 100usize;
    if kind == "unlinked" {
        score = score.saturating_sub(25);
    }
    score = score.saturating_sub(missing.len() * 4 + placeholders * 2 + broken * 5);
    if instruction_path.is_none() {
        score = score.saturating_sub(15);
    } else if instruction_lines > 100 {
        score = score.saturating_sub(10);
    }
    if duplicates {
        score = score.saturating_sub(5);
    }
    if !rules {
        score = score.saturating_sub(5);
    }
    if !gate {
        score = score.saturating_sub(10);
    }
    if !conformance {
        score = score.saturating_sub(10);
    }
    if !lockfile {
        score = score.saturating_sub(10);
    }
    let mut proposals = Vec::new();
    if kind == "unlinked" {
        proposals.push(json!({"priority":1,"kind":"context_hub","title":"Link to a context hub","detail":"Add a 'Context hub: <hub>' pointer in AGENTS.md or CLAUDE.md","suggested_skill":"context-hub"}));
    } else if !missing.is_empty() {
        proposals.push(json!({"priority":1,"kind":"context_hub","title":"Complete context hub","detail":format!("{} missing sections",missing.len()),"suggested_skill":"context-hub"}));
    }
    if instruction_path.is_none() || instruction_lines > 100 || !gate || !conformance || !lockfile {
        proposals.push(json!({"priority":2,"kind":"stage_0","title":"Complete Stage 0 foundations","detail":"Review instructions, gate, conformance tests, and lockfile","suggested_skill":"new-project"}));
    }
    if broken > 0 || duplicates {
        proposals.push(json!({"priority":3,"kind":"docs","title":"Repair project documentation","detail":format!("{broken} broken links"),"suggested_skill":"untangle"}));
    }
    let mut project = json!({"name":name,"path":root,"kind":kind,"context_hub":pointer,"hub_audit":{"sections":sections.iter().map(|(s,p)|json!({"section":s,"present":p})).collect::<Vec<_>>(),"missing_sections":missing,"placeholder_count":placeholders},"stage_0":{"instruction_file":instruction_path,"instruction_lines":instruction_lines,"under_100_lines":instruction_path.is_some() && instruction_lines<=100,"duplicate_headings":duplicates,"has_path_rules":rules,"has_gate_script":gate,"has_conformance_tests":conformance,"has_lockfile":lockfile,"has_features_map":exists_file(&root.join("FEATURES.md")),"broken_doc_links":broken},"delivery":{"branch":branch,"dirty":dirty,"worktree_count":worktrees,"stack":stack,"semantic_eval":eval},"health_score":score,"proposals":proposals});
    if let Some(entity) = catalog {
        project["catalog"] = json!(entity);
    }
    project
}
fn is_scratch_worktree_dir(name: &str) -> bool {
    name == "keel-workers" || name == ".treehouse" || name.starts_with("wt-")
}

pub(crate) fn workspace_repo_roots(workspace: &Path) -> Vec<(String, PathBuf)> {
    if !exists_dir(workspace) {
        return Vec::new();
    }
    let Ok(entries) = bounded_entries(workspace, 64) else {
        return Vec::new();
    };
    let mut repos = Vec::new();
    for entry in entries {
        if repos.len() >= 64 {
            break;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() || kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if !exists_dir(&path) {
            continue;
        }
        let Some(name) = entry.file_name().into_string().ok() else {
            continue;
        };
        if is_scratch_worktree_dir(&name) {
            continue;
        }
        if exists_dir(&path.join(".git")) {
            repos.push((name, path));
            continue;
        }
        if exists_file(&path.join(".git")) || name.starts_with('.') {
            continue;
        }
        if let Ok(nested) = bounded_entries(&path, 32) {
            for child in nested {
                if repos.len() >= 64 {
                    break;
                }
                let Ok(child_kind) = child.file_type() else {
                    continue;
                };
                if !child_kind.is_dir() || child_kind.is_symlink() {
                    continue;
                }
                let child_path = child.path();
                let Some(child_name) = child.file_name().into_string().ok() else {
                    continue;
                };
                if is_scratch_worktree_dir(&child_name) {
                    continue;
                }
                if !exists_dir(&child_path) || !exists_dir(&child_path.join(".git")) {
                    continue;
                }
                repos.push((format!("{name}/{child_name}"), child_path));
            }
        }
    }
    repos
}

pub fn discover(workspace: Option<&Path>) -> Result<Value> {
    let root = if let Some(path) = workspace {
        path.to_owned()
    } else {
        crate::sessions::home()?.join("workspace")
    };
    ensure!(
        exists_dir(&root),
        "workspace directory unavailable or symlinked"
    );
    let cache = root.join(".keel/projects");
    let projects: Vec<_> = workspace_repo_roots(&root)
        .into_iter()
        .map(|(name, path)| audit(&path, &name, &cache))
        .collect();
    let hubs = projects
        .iter()
        .filter(|p| p["kind"] == "context_hub")
        .count();
    Ok(
        json!({"workspace_root":root,"total_projects":projects.len(),"hubs":hubs,"projects":projects}),
    )
}

#[derive(Subcommand)]
pub enum ContextCommand {
    /// Check a local decision index and its records. Exit 2 reports gaps.
    Audit {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

impl ContextCommand {
    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let Self::Audit { repo, json } = self;
        let audit = audit_decisions(&crate::managed_fs::absolute(&repo)?)?;
        if json {
            serde_json::to_writer(&mut *out, &audit)?;
            writeln!(out)?;
        } else {
            writeln!(
                out,
                "{} records, {} findings",
                audit.records,
                audit.findings.len()
            )?;
            for finding in &audit.findings {
                writeln!(out, "{}  {}", finding.kind, finding.file)?;
            }
        }
        Ok(if audit.findings.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(2)
        })
    }
}

#[derive(Default, serde::Serialize)]
struct DecisionAudit {
    records: usize,
    findings: Vec<DecisionGap>,
}

#[derive(serde::Serialize)]
struct DecisionGap {
    kind: &'static str,
    file: String,
}

impl DecisionAudit {
    fn gap(&mut self, kind: &'static str, file: &str) {
        self.findings.push(DecisionGap {
            kind,
            file: file.to_owned(),
        });
    }
}

fn has_section(text: &str, wanted: &[&str]) -> bool {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if let Some(title) = line.strip_prefix("## ") {
            inside = wanted.contains(&title);
        } else if inside && !line.is_empty() && !line.starts_with('#') {
            return true;
        }
    }
    false
}

fn decision_name(name: &str) -> bool {
    let stem = name.strip_prefix("ADR-").unwrap_or(name);
    stem.ends_with(".md")
        && stem
            .split_once('-')
            .is_some_and(|(id, _)| id.len() == 4 && id.bytes().all(|b| b.is_ascii_digit()))
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

// One directory level, at most 16 MiB of record input, one record in memory.
// Never resolve a Markdown destination as a filesystem path.
fn audit_decisions(root: &Path) -> Result<DecisionAudit> {
    const MAX_ENTRIES: usize = 128;
    ensure!(exists_dir(root), "repository directory unavailable");
    let mut report = DecisionAudit::default();
    for file in ["AGENTS.md", "CLAUDE.md"] {
        if let Some(text) = read(&root.join(file)) {
            if text
                .lines()
                .filter(|line| line.starts_with("Context hub:"))
                .count()
                > 1
            {
                report.gap("duplicate_hub_pointer", file);
            }
            break;
        }
    }
    let mut found = false;
    for dir in ["adr", "docs/adr"] {
        let folder = root.join(dir);
        if !exists_dir(&folder) {
            continue;
        }
        if found {
            report.gap("multiple_decision_directories", dir);
            break;
        }
        found = true;
        let index = read(&folder.join("README.md")).unwrap_or_default();
        if index.trim().is_empty() {
            report.gap("missing_or_unreadable_index", dir);
        }
        let mut linked = BTreeSet::new();
        let mut fence: Option<&str> = None;
        for target in index
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                if let Some(marker) = fence {
                    if line.starts_with(marker)
                        && line.trim_end().trim_start_matches(&marker[..1]).is_empty()
                    {
                        fence = None;
                    }
                    return false;
                }
                if line.starts_with("```") || line.starts_with("~~~") {
                    fence = Some(&line[..line.len() - line.trim_start_matches(&line[..1]).len()]);
                    return false;
                }
                true
            })
            .flat_map(|line| line.split("](").skip(1))
            .filter_map(|tail| tail.split_once(')').map(|pair| pair.0))
        {
            let file = target
                .trim_start_matches("./")
                .split('#')
                .next()
                .unwrap_or("");
            if decision_name(file) {
                if linked.len() >= MAX_ENTRIES {
                    report.gap("index_limit", dir);
                    break;
                }
                linked.insert(file);
            }
        }
        let entries = bounded_entries(&folder, MAX_ENTRIES + 1)?;
        if entries.len() > MAX_ENTRIES {
            report.gap("directory_limit", dir);
            return Ok(report);
        }
        let mut ids = BTreeSet::new();
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !decision_name(&name) {
                continue;
            }
            if !ids.insert(
                name.trim_start_matches("ADR-")
                    .chars()
                    .take(4)
                    .collect::<String>(),
            ) {
                report.gap("duplicate_id", &name);
            }
            if !linked.remove(name.as_str()) {
                report.gap("unindexed_record", &name);
            }
            let Some(text) = read(&entry.path()) else {
                report.gap("unreadable_record", &name);
                continue;
            };
            report.records += 1;
            if !has_section(&text, &["Status"]) {
                report.gap("missing_status", &name);
            }
            if !has_section(&text, &["Decision", "Decision Outcome"]) {
                report.gap("missing_decision", &name);
            }
            if !has_section(
                &text,
                &[
                    "Context and Problem Statement",
                    "Context",
                    "Rationale",
                    "Decision Drivers",
                ],
            ) {
                report.gap("missing_rationale", &name);
            }
        }
        for file in linked {
            report.gap("missing_record", file);
        }
    }
    if !found {
        report.gap("missing_decision_directory", ".");
    } else if report.records == 0 {
        report.gap("no_readable_records", ".");
    }
    Ok(report)
}
