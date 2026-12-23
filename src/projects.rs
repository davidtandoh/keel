//! Deterministic, read-only repository workshop audit.
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::managed_fs::{bounded_entries, directory, read_prefix, regular_file};
use crate::process;
use crate::workspace_roots;
use crate::workspace_settings::{self, Settings, matches};

const MAX_REPOS: usize = 64;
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
        None => report(options.workspace.as_deref())?,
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
fn test_file(name: &str) -> bool {
    let Some((stem, _)) = name.rsplit_once('.') else {
        return false;
    };
    stem.starts_with("test_")
        || ["_test", ".test", "_spec", ".spec"]
            .iter()
            .any(|suffix| stem.ends_with(suffix))
}
/// Look for tests in the root and one level down, which covers monorepos.
fn has_tests(root: &Path) -> bool {
    let holds_tests = |dir: &Path| {
        bounded_entries(dir, 128).is_ok_and(|entries| {
            entries.iter().any(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if ["test", "tests", "spec", "__tests__"].contains(&&*name) {
                    exists_dir(&entry.path())
                } else {
                    test_file(&name) && exists_file(&entry.path())
                }
            })
        })
    };
    holds_tests(root)
        || bounded_entries(root, 64).is_ok_and(|entries| {
            entries.iter().any(|entry| {
                !entry.file_name().to_string_lossy().starts_with('.')
                    && exists_dir(&entry.path())
                    && holds_tests(&entry.path())
            })
        })
}
fn has_ci(root: &Path) -> bool {
    [
        ".gitlab-ci.yml",
        ".circleci/config.yml",
        ".travis.yml",
        "azure-pipelines.yml",
        "bitbucket-pipelines.yml",
        "Jenkinsfile",
    ]
    .into_iter()
    .any(|p| exists_file(&root.join(p)))
        || bounded_entries(&root.join(".github/workflows"), 64).is_ok_and(|entries| {
            entries.iter().any(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == "yml" || ext == "yaml")
            })
        })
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
    let docs = exists_dir(&root.join("docs"))
        || ["README.md", "README.rst", "README.txt", "README"]
            .into_iter()
            .any(|p| exists_file(&root.join(p)));
    let tests = has_tests(root);
    let ci = has_ci(root);
    let manifest = [
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "setup.py",
        "requirements.txt",
        "go.mod",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "Gemfile",
        "composer.json",
        "mix.exs",
        "pubspec.yaml",
        "CMakeLists.txt",
        "Makefile",
        "justfile",
    ]
    .into_iter()
    .any(|p| exists_file(&root.join(p)));
    let lockfile = [
        "Cargo.lock",
        "package-lock.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "bun.lock",
        "uv.lock",
        "poetry.lock",
        "go.sum",
        "Gemfile.lock",
        "composer.lock",
        "mix.lock",
        "pubspec.lock",
        "gradle.lockfile",
    ]
    .into_iter()
    .any(|p| exists_file(&root.join(p)));
    let gitignore = exists_file(&root.join(".gitignore"));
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
    // Score only signals that apply to any repository. Context hub links,
    // agent instructions and lockfiles stay in the report without a penalty.
    let build = ci || manifest || lockfile;
    let mut score = 100usize;
    for (present, penalty) in [(docs, 20), (tests, 25), (build, 20), (gitignore, 10)] {
        if !present {
            score -= penalty;
        }
    }
    score = score.saturating_sub((broken * 5).min(25));
    let gaps: Vec<_> = [
        (docs, "a README or docs directory"),
        (tests, "tests"),
        (build, "a CI workflow or build manifest"),
        (gitignore, "a .gitignore"),
    ]
    .into_iter()
    .filter_map(|(present, gap)| (!present).then_some(gap))
    .collect();
    let mut proposals = Vec::new();
    if !gaps.is_empty() {
        proposals.push(json!({"priority":1,"kind":"stage_0","title":"Add repository basics","detail":format!("Add {}", gaps.join(", "))}));
    }
    if broken > 0 {
        proposals.push(json!({"priority":2,"kind":"docs","title":"Repair project documentation","detail":format!("{broken} broken links")}));
    }
    if !missing.is_empty() {
        proposals.push(json!({"priority":3,"kind":"context_hub","title":"Complete context hub","detail":format!("{} missing sections",missing.len())}));
    }
    let mut project = json!({"name":name,"path":root,"kind":kind,"is_linked_worktree":false,"context_hub":pointer,"hub_audit":{"sections":sections.iter().map(|(s,p)|json!({"section":s,"present":p})).collect::<Vec<_>>(),"missing_sections":missing,"placeholder_count":placeholders},"stage_0":{"instruction_file":instruction_path,"instruction_lines":instruction_lines,"under_100_lines":instruction_path.is_some() && instruction_lines<=100,"duplicate_headings":duplicates,"has_docs":docs,"has_tests":tests,"has_ci":ci,"has_build":build,"has_lockfile":lockfile,"has_gitignore":gitignore,"has_features_map":exists_file(&root.join("FEATURES.md")),"broken_doc_links":broken},"delivery":{"branch":branch,"dirty":dirty,"worktree_count":worktrees,"stack":stack,"semantic_eval":eval},"health_score":score,"proposals":proposals});
    if let Some(entity) = catalog {
        project["catalog"] = json!(entity);
    }
    project
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Checkout {
    Primary,
    LinkedWorktree,
}

/// Classify a directory by Git's own layout, never by its name. A linked
/// worktree has a `.git` file whose Git directory names a separate common
/// directory in `commondir`; `git rev-parse` compares the same two paths. A
/// `.git` file without one is a repository with a relocated Git directory.
fn checkout(path: &Path) -> Option<Checkout> {
    let marker = path.join(".git");
    if exists_dir(&marker) {
        return Some(Checkout::Primary);
    }
    regular_file(&marker).ok()??;
    let bytes = read_prefix(&marker, 4096).ok()?;
    let pointer = std::str::from_utf8(&bytes).ok()?;
    let git_dir = path.join(pointer.strip_prefix("gitdir:")?.trim());
    if git_dir.join("commondir").is_file() {
        return Some(Checkout::LinkedWorktree);
    }
    if git_dir.join("HEAD").is_file() {
        return Some(Checkout::Primary);
    }
    // The main repository is gone, but Git keeps worktree metadata here.
    git_dir
        .parent()
        .is_some_and(|parent| parent.ends_with("worktrees"))
        .then_some(Checkout::LinkedWorktree)
}

struct Found<'a> {
    name: String,
    path: PathBuf,
    root: &'a Path,
}

/// Checkouts across every workspace root. `MAX_REPOS` bounds each list in total.
#[derive(Default)]
struct Checkouts<'a> {
    primary: Vec<Found<'a>>,
    linked: Vec<Found<'a>>,
    names: BTreeSet<String>,
    paths: BTreeSet<PathBuf>,
}

impl<'a> Checkouts<'a> {
    /// Record a checkout. Returns false when `path` is not one. A name already
    /// used by an earlier root gains its root folder as a prefix.
    fn add(&mut self, root: &'a Path, name: &str, path: &Path) -> bool {
        let list = match checkout(path) {
            Some(Checkout::Primary) => &mut self.primary,
            Some(Checkout::LinkedWorktree) => &mut self.linked,
            None => return false,
        };
        if list.len() < MAX_REPOS && self.paths.insert(path.to_path_buf()) {
            let folder = root.file_name().unwrap_or_default().to_string_lossy();
            let name = [name.to_owned(), format!("{folder}/{name}")]
                .into_iter()
                .find(|name| !self.names.contains(name))
                .unwrap_or_else(|| path.display().to_string());
            self.names.insert(name.clone());
            list.push(Found {
                name,
                path: path.to_path_buf(),
                root,
            });
        }
        true
    }
}

fn real_subdirs(path: &Path, limit: usize) -> Vec<(String, PathBuf)> {
    bounded_entries(path, limit)
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .collect()
}

/// `exclude_projects` patterns match the name below its own workspace root.
fn checkouts<'a>(roots: &'a [PathBuf], settings: &Settings) -> Checkouts<'a> {
    let excluded = |name: &str| {
        settings
            .exclude_projects
            .iter()
            .any(|pattern| matches(pattern, name))
    };
    let mut found = Checkouts::default();
    for root in roots.iter().filter(|root| exists_dir(root)) {
        for (name, path) in real_subdirs(root, 64) {
            if excluded(&name) || found.add(root, &name, &path) || name.starts_with('.') {
                continue;
            }
            for (child, path) in real_subdirs(&path, 32) {
                let name = format!("{name}/{child}");
                if !excluded(&name) {
                    found.add(root, &name, &path);
                }
            }
        }
    }
    found
}

/// Primary repositories across the workspace roots, without linked worktrees.
pub(crate) fn repos_in(roots: &[PathBuf]) -> Vec<(String, PathBuf)> {
    workspace_settings::load(None)
        .map(|settings| checkouts(roots, &settings).primary)
        .unwrap_or_default()
        .into_iter()
        .map(|found| (found.name, found.path))
        .collect()
}

fn roots(workspace: Option<&Path>) -> Result<Vec<PathBuf>> {
    match workspace {
        Some(path) => Ok(vec![path.to_owned()]),
        None => workspace_roots::resolve(&crate::sessions::home()?),
    }
}

/// Audit the primary repositories in one workspace, or in every workspace root.
pub fn discover(workspace: Option<&Path>) -> Result<Value> {
    discover_in(&roots(workspace)?)
}

pub(crate) fn discover_in(roots: &[PathBuf]) -> Result<Value> {
    Ok(survey(roots)?.0)
}

/// `discover`, plus a short unaudited row for each linked worktree.
pub fn report(workspace: Option<&Path>) -> Result<Value> {
    let (mut report, linked) = survey(&roots(workspace)?)?;
    if let Some(rows) = report["projects"].as_array_mut() {
        rows.extend(linked.into_iter().map(|(name, path)| {
            json!({"name":name,"path":path,"kind":"linked_worktree","is_linked_worktree":true})
        }));
    }
    Ok(report)
}

fn survey(roots: &[PathBuf]) -> Result<(Value, Vec<(String, PathBuf)>)> {
    let roots: Vec<_> = roots
        .iter()
        .filter(|root| exists_dir(root))
        .cloned()
        .collect();
    let root = roots.first().with_context(|| {
        format!(
            "workspace directory unavailable or symlinked; pass --workspace or set {}",
            workspace_roots::ENV
        )
    })?;
    let found = checkouts(&roots, &workspace_settings::load(None)?);
    let projects = found
        .primary
        .into_iter()
        .map(|found| {
            let cache = keel::state_dir::for_home(found.root)?.join("projects");
            Ok(audit(&found.path, &found.name, &cache))
        })
        .collect::<Result<Vec<_>>>()?;
    let hubs = projects
        .iter()
        .filter(|p| p["kind"] == "context_hub")
        .count();
    let linked = found
        .linked
        .into_iter()
        .map(|found| (found.name, found.path))
        .collect();
    Ok((
        json!({"workspace_root":root,"workspace_roots":roots,"total_projects":projects.len(),"hubs":hubs,"projects":projects}),
        linked,
    ))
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
    /// Emit a content-addressed pin for an approved Context Hub revision (Spec 56).
    Snapshot {
        #[arg(long)]
        project: String,
        #[arg(long)]
        json: bool,
    },
    /// Resolve a canonical query against a pinned snapshot into deterministic slice bytes (Spec 56).
    Resolve {
        #[arg(long)]
        query: PathBuf,
        #[arg(long)]
        pin: Option<PathBuf>,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        turn: Option<String>,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        observed_slice: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Replay a receipt and verify its sliceId and supplementId (Spec 56).
    Verify {
        receipt: PathBuf,
        #[arg(long)]
        observed_slice: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Compare two receipts without reading documents (Spec 56).
    Diff {
        left: PathBuf,
        right: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Show local session pins, pin splits and local-only freshness (Spec 56).
    Status {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Check L0 core instruction budget, mandatory controls and volatile content (Spec 53).
    CoreCheck {
        /// Core instruction files loaded in every session (repeat for imports).
        #[arg(long = "file", required = true)]
        files: Vec<PathBuf>,
        /// Mandatory control label or text that must remain in the core.
        #[arg(long = "required-control")]
        required_controls: Vec<String>,
        #[arg(long = "max-lines", default_value_t = keel::on_demand_context::CORE_MAX_LINES)]
        max_lines: usize,
        #[arg(long = "max-bytes", default_value_t = keel::on_demand_context::CORE_MAX_BYTES)]
        max_bytes: usize,
        #[arg(long)]
        json: bool,
    },
    /// Find up to three bounded context pointers via Spec 56 pinned snapshot retrieval (Spec 53).
    Lookup {
        #[arg(long)]
        project: String,
        #[arg(long)]
        query: String,
        #[arg(long, value_enum)]
        role: Option<keel::context_hub::Role>,
        #[arg(long = "path")]
        paths: Vec<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long)]
        pin: Option<PathBuf>,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long = "max-tokens")]
        max_tokens: Option<u64>,
        #[arg(long = "task-tokens-used", default_value_t = 0)]
        task_tokens_used: u64,
        #[arg(long = "task-token-limit", default_value_t = keel::on_demand_context::TASK_DEFAULT_MAX_TOKENS)]
        task_token_limit: u64,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        turn: Option<String>,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Read one bounded section from a Spec 53 pointer, re-verifying Spec 56 grants (Spec 53).
    Read {
        #[arg(long = "ref")]
        pointer: PathBuf,
        #[arg(long)]
        pin: Option<PathBuf>,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long = "max-tokens")]
        max_tokens: Option<u64>,
        #[arg(long = "task-tokens-used", default_value_t = 0)]
        task_tokens_used: u64,
        #[arg(long = "task-token-limit", default_value_t = keel::on_demand_context::TASK_DEFAULT_MAX_TOKENS)]
        task_token_limit: u64,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        turn: Option<String>,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Build a deterministic keel.context.report.v1 report from normalized trace JSON (Spec 53).
    Report {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Score a paired eager-vs-on-demand context evaluation with task-level bootstrap (Spec 53).
    Eval {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

impl ContextCommand {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::Audit { json, .. }
            | Self::Snapshot { json, .. }
            | Self::Resolve { json, .. }
            | Self::Verify { json, .. }
            | Self::Diff { json, .. }
            | Self::Status { json, .. }
            | Self::CoreCheck { json, .. }
            | Self::Lookup { json, .. }
            | Self::Read { json, .. }
            | Self::Report { json, .. }
            | Self::Eval { json, .. } => *json,
        }
    }

    pub fn run(self, state: &Path, out: &mut impl Write) -> Result<ExitCode> {
        match self {
            Self::Audit { repo, json } => {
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
            Self::Snapshot { project, json } => {
                keel::context_hub::cli::run_snapshot(state, &project, json, out)
            }
            Self::Resolve {
                query,
                pin,
                repo,
                session,
                turn,
                harness,
                observed_slice,
                json,
            } => keel::context_hub::cli::run_resolve(
                state,
                &query,
                pin.as_deref(),
                repo.as_deref(),
                session,
                turn,
                harness,
                observed_slice.as_deref(),
                json,
                out,
            ),
            Self::Verify {
                receipt,
                observed_slice,
                json,
            } => keel::context_hub::cli::run_verify(
                state,
                &receipt,
                observed_slice.as_deref(),
                json,
                out,
            ),
            Self::Diff { left, right, json } => {
                keel::context_hub::cli::run_diff(&left, &right, json, out)
            }
            Self::Status { project, json } => {
                keel::context_hub::cli::run_status(state, project.as_deref(), json, out)
            }
            Self::CoreCheck {
                files,
                required_controls,
                max_lines,
                max_bytes,
                json,
            } => keel::on_demand_context::run_core_check(
                &files,
                &required_controls,
                max_lines,
                max_bytes,
                json,
                out,
            ),
            Self::Lookup {
                project,
                query,
                role,
                paths,
                tags,
                pin,
                repo,
                max_tokens,
                task_tokens_used,
                task_token_limit,
                session,
                turn,
                harness,
                json,
            } => keel::on_demand_context::run_lookup(
                state,
                project,
                query,
                role,
                paths,
                tags,
                pin.as_deref(),
                repo.as_deref(),
                max_tokens,
                task_tokens_used,
                task_token_limit,
                session,
                turn,
                harness,
                json,
                out,
            ),
            Self::Read {
                pointer,
                pin,
                repo,
                max_tokens,
                task_tokens_used,
                task_token_limit,
                session,
                turn,
                harness,
                json,
            } => keel::on_demand_context::run_read(
                state,
                &pointer,
                pin.as_deref(),
                repo.as_deref(),
                max_tokens,
                task_tokens_used,
                task_token_limit,
                session,
                turn,
                harness,
                json,
                out,
            ),
            Self::Report { input, json } => keel::on_demand_context::run_report(&input, json, out),
            Self::Eval { input, json } => keel::on_demand_context::run_eval(&input, json, out),
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn health_uses_repository_signals_without_house_conventions() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("keel-projects-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let score = || audit(&root, "sample", &root);

        let empty = score();
        assert_eq!(empty["health_score"], 25);
        assert_eq!(empty["proposals"][0]["kind"], "stage_0");

        fs::write(root.join("README.md"), "# Sample\n").unwrap();
        fs::write(root.join(".gitignore"), "").unwrap();
        fs::write(root.join("go.mod"), "").unwrap();
        // A test helper name alone is not a test.
        fs::write(root.join("latest.go"), "").unwrap();
        assert_eq!(score()["health_score"], 75);
        fs::create_dir(root.join("server")).unwrap();
        fs::write(root.join("server/main_test.go"), "").unwrap();
        let healthy = score();
        // No hub, agent instructions, path rules or lockfile, and no penalty.
        assert_eq!(healthy["health_score"], 100);
        assert_eq!(healthy["kind"], "unlinked");
        assert_eq!(healthy["proposals"], json!([]));

        fs::write(root.join("README.md"), "[gone](missing.md)\n").unwrap();
        let broken = score();
        assert_eq!(broken["health_score"], 95);
        assert_eq!(broken["proposals"][0]["kind"], "docs");
        fs::remove_dir_all(&root).unwrap();
    }
}
