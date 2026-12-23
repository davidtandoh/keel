//! Deterministic task curation, under-specified filter, and sealed-checkout checks (Spec 55).
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::benchmark::verdict::Profile;
use crate::dispatch::sha256;
use crate::local_file::reject_secrets;
use crate::managed_fs;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum TestKind {
    Pytest,
    PythonUnittest,
    RustIntegration,
    GoTest,
    Vitest,
    Jest,
}

impl TestKind {
    pub fn is_rust(self) -> bool {
        self == Self::RustIntegration
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CandidateSource {
    Session,
    RepoHistory,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CandidateTask {
    pub task_id: String,
    pub repo_name: String,
    pub repo_path: PathBuf,
    pub orig_commit: String,
    pub parent_commit: String,
    pub title: String,
    pub prompt: String,
    pub source: CandidateSource,
    pub test_kind: TestKind,
    pub test_paths: Vec<String>,
    pub verifier: Vec<String>,
    pub files_changed: usize,
    pub non_test_lines: usize,
    pub pinned: bool,
    pub ui_or_snapshot_test: bool,
    pub retries_and_loops: u32,
    pub recency_unix: i64,
}

/// Reject a commit unless it touches at least one file edited during the session.
pub fn has_file_overlap(commit_files: &[String], session_files: &[String]) -> bool {
    let edited: BTreeSet<&str> = session_files.iter().map(String::as_str).collect();
    commit_files
        .iter()
        .any(|path| edited.contains(path.as_str()))
}

/// Check Spec 55 size bounds for quick vs thorough profiles.
pub fn fits_size_limits(profile: Profile, files_changed: usize, non_test_lines: usize) -> bool {
    let lim = profile.limits();
    files_changed > 0
        && files_changed <= lim.max_files
        && non_test_lines >= lim.min_non_test_lines
        && non_test_lines <= lim.max_non_test_lines
}

/// Detect a supported targeted offline verifier from changed test paths.
/// Rust unit tests inside `src/` cannot be hidden and return `None`.
pub fn detect_verifier(paths: &[String]) -> Option<(TestKind, Vec<String>)> {
    let mut pytest = Vec::new();
    let mut rust_int = Vec::new();
    let mut go_pkgs = BTreeSet::new();
    let mut js_tests = Vec::new();

    for raw in paths {
        let p = raw.replace('\\', "/");
        if p.starts_with("tests/") && p.ends_with(".rs")
            || p.contains("/tests/") && p.ends_with(".rs")
        {
            rust_int.push(p);
        } else if (p.ends_with(".py"))
            && (p.starts_with("tests/")
                || p.contains("/tests/")
                || p.rsplit('/').next().is_some_and(|n| n.starts_with("test_")))
        {
            pytest.push(p);
        } else if p.ends_with("_test.go") {
            let dir = p.rsplit_once('/').map_or(".", |(d, _)| d);
            go_pkgs.insert(format!("./{dir}"));
        } else if p.ends_with(".test.ts")
            || p.ends_with(".test.tsx")
            || p.ends_with(".spec.ts")
            || p.ends_with(".spec.tsx")
            || p.ends_with(".test.js")
            || p.ends_with(".spec.js")
        {
            js_tests.push(p);
        }
    }

    if !rust_int.is_empty() {
        let mut argv = vec!["cargo".into(), "test".into(), "--offline".into()];
        for path in rust_int {
            if let Some(stem) = path
                .rsplit('/')
                .next()
                .and_then(|name| name.strip_suffix(".rs"))
            {
                argv.push("--test".into());
                argv.push(stem.to_owned());
            }
        }
        return Some((TestKind::RustIntegration, argv));
    }
    if !pytest.is_empty() {
        let mut argv = vec!["pytest".into(), "-q".into()];
        argv.extend(pytest);
        return Some((TestKind::Pytest, argv));
    }
    if !go_pkgs.is_empty() {
        let mut argv = vec!["go".into(), "test".into()];
        argv.extend(go_pkgs);
        return Some((TestKind::GoTest, argv));
    }
    if !js_tests.is_empty() {
        let mut argv = vec![
            "npx".into(),
            "--no-install".into(),
            "vitest".into(),
            "run".into(),
        ];
        argv.extend(js_tests);
        return Some((TestKind::Vitest, argv));
    }
    None
}

/// Deterministic Spec 55 candidate ranking:
/// 1. pinned sessions
/// 2. real session prompts before repository history
/// 3. logic/unit tests before UI/snapshot tests
/// 4. loops and retries (higher first)
/// 5. recency (newer first)
/// 6. task_id tie-breaker
pub fn rank_candidates(candidates: &mut [CandidateTask]) {
    candidates.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| {
                (b.source == CandidateSource::Session).cmp(&(a.source == CandidateSource::Session))
            })
            .then_with(|| a.ui_or_snapshot_test.cmp(&b.ui_or_snapshot_test))
            .then_with(|| b.retries_and_loops.cmp(&a.retries_and_loops))
            .then_with(|| b.recency_unix.cmp(&a.recency_unix))
            .then_with(|| a.task_id.cmp(&b.task_id))
    });
}

/// Deduplicate by `orig_commit` and cap at 2 tasks per repo when alternatives exist.
pub fn select_diverse(mut candidates: Vec<CandidateTask>, max_keep: usize) -> Vec<CandidateTask> {
    rank_candidates(&mut candidates);
    let mut seen_commits = BTreeSet::new();
    let mut deduped = Vec::new();
    for cand in candidates {
        if seen_commits.insert(cand.orig_commit.clone()) {
            deduped.push(cand);
        }
    }
    let mut per_repo: BTreeMap<String, usize> = BTreeMap::new();
    let mut primary = Vec::new();
    let mut overflow = Vec::new();
    for cand in deduped {
        let count = per_repo.entry(cand.repo_name.clone()).or_default();
        if *count < 2 {
            *count += 1;
            primary.push(cand);
        } else {
            overflow.push(cand);
        }
    }
    primary.extend(overflow);
    primary.truncate(max_keep);
    primary
}

/// After two consecutive slow Rust checks (> 12 s), move remaining Rust
/// candidates behind every other test kind while preserving relative order.
pub fn deprioritize_rust_after_two_slow(
    queue: &mut Vec<CandidateTask>,
    consecutive_slow_rust: usize,
) {
    if consecutive_slow_rust < 2 {
        return;
    }
    let (rust, other): (Vec<_>, Vec<_>) = queue.drain(..).partition(|c| c.test_kind.is_rust());
    queue.extend(other);
    queue.extend(rust);
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FilterOutcome {
    Pass,
    UnderSpecified {
        reason: &'static str,
        detail: String,
    },
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_quoted_literals(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '"' || ch == '\'' || ch == '`' {
            let quote = ch;
            let mut buf = String::new();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if let Some(esc) = chars.next() {
                        buf.push(esc);
                    }
                    continue;
                }
                if c == quote {
                    closed = true;
                    break;
                }
                buf.push(c);
            }
            if !closed {
                continue;
            }
            // Split Rust `{...}` or JS `${...}` format strings into fixed literal parts.
            if buf.contains('{') && buf.contains('}') {
                let mut part = String::new();
                let mut depth = 0usize;
                let mut bchars = buf.chars().peekable();
                while let Some(bc) = bchars.next() {
                    if bc == '$' && bchars.peek() == Some(&'{') {
                        bchars.next();
                        if !part.is_empty() {
                            out.push(std::mem::take(&mut part));
                        }
                        depth += 1;
                    } else if bc == '{' && depth == 0 {
                        if !part.is_empty() {
                            out.push(std::mem::take(&mut part));
                        }
                        depth = 1;
                    } else if bc == '}' && depth > 0 {
                        depth -= 1;
                    } else if depth == 0 {
                        part.push(bc);
                    }
                }
                if !part.is_empty() {
                    out.push(part);
                }
            } else {
                out.push(buf);
            }
        }
    }
    out
}

fn is_interesting_literal(lit: &str) -> bool {
    let trimmed = lit.trim();
    if trimmed.is_empty() || trimmed.len() < 3 {
        return false;
    }
    // Skip pure punctuation or format separators.
    trimmed.chars().any(char::is_alphanumeric)
}

fn is_assertion_or_probe_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("assert")
        || lower.contains("expect(")
        || lower.contains("subprocess")
        || lower.contains("check_output")
        || lower.contains("getbytext")
        || lower.contains("getbyrole")
        || lower.contains("contains(")
        || lower.contains("format!(")
        || lower.contains("assert_eq!")
        || lower.contains("assert_ne!")
        || lower.contains("--")
        || lower.contains("/api/")
        || lower.contains("/v1/")
}

fn extract_identifiers(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quote: Option<char> = None;
    for ch in line.chars() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' || ch == '`' {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            in_quote = Some(ch);
            continue;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn extract_defined_symbols(non_test_diff_added: &str) -> BTreeSet<String> {
    let mut defs = BTreeSet::new();
    for line in non_test_diff_added.lines() {
        let t = line.trim();
        for kw in [
            "def ",
            "fn ",
            "class ",
            "struct ",
            "enum ",
            "function ",
            "const ",
            "let ",
        ] {
            if let Some(rest) = t.strip_prefix(kw) {
                let ident: String = rest
                    .trim_start()
                    .trim_start_matches("pub ")
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if ident.len() >= 3 {
                    defs.insert(ident);
                }
            }
        }
        // Exported JS/TS declarations
        if let Some(rest) = t.strip_prefix("export ") {
            for kw in ["function ", "const ", "class ", "type ", "interface "] {
                if let Some(inner) = rest.strip_prefix(kw) {
                    let ident: String = inner
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if ident.len() >= 3 {
                        defs.insert(ident);
                    }
                }
            }
        }
    }
    defs
}

/// Extract normalized GitHub Actions expressions (`${{ ... }}`) and
/// `steps.<id>.outputs.<name>` references from added lines.
pub fn extract_gha_expressions(text: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("${{") {
        let after = &rest[start + 3..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let expr = format!("${{{{ {} }}}}", collapse_ws(&after[..end]));
        if !hits.contains(&expr) {
            hits.push(expr);
        }
        rest = &after[end + 2..];
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let Some(rel) = text[i..].find("steps.") else {
            break;
        };
        let pos = i + rel;
        let prev_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric() && bytes[pos - 1] != b'_';
        if prev_ok {
            let tail = &text[pos + "steps.".len()..];
            let step_id_len = tail
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
                .count();
            if step_id_len > 0 && tail[step_id_len..].starts_with(".outputs.") {
                let out_tail = &tail[step_id_len + ".outputs.".len()..];
                let out_len = out_tail
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
                    .count();
                if out_len > 0 {
                    let full_len = "steps.".len() + step_id_len + ".outputs.".len() + out_len;
                    let candidate = text[pos..pos + full_len].to_owned();
                    if !hits.contains(&candidate) {
                        hits.push(candidate);
                    }
                    i = pos + full_len;
                    continue;
                }
            }
        }
        i = pos + "steps.".len();
    }
    hits
}

/// Reject added lines containing GitHub Actions expressions or step outputs
/// absent from both the prompt and start commit (Spec 55 Lane 0 v7 guard).
pub fn check_gha_expressions(
    prompt: &str,
    parent_corpus: &str,
    added_lines: &str,
) -> FilterOutcome {
    let prompt_norm = collapse_ws(prompt);
    let corpus_norm = collapse_ws(parent_corpus);
    for expr in extract_gha_expressions(added_lines) {
        if !prompt_norm.contains(&expr) && !corpus_norm.contains(&expr) {
            return FilterOutcome::UnderSpecified {
                reason: "missing_gha_expression",
                detail: expr.chars().take(120).collect(),
            };
        }
    }
    FilterOutcome::Pass
}

/// Strict Spec 55 under-specified task filter (zero model calls, zero repo execution).
pub fn check_under_specified(
    prompt: &str,
    parent_corpus: &str,
    added_test_lines: &str,
    added_non_test_lines: &str,
) -> FilterOutcome {
    let gha = check_gha_expressions(prompt, parent_corpus, added_test_lines);
    if gha != FilterOutcome::Pass {
        return gha;
    }
    let prompt_norm = collapse_ws(prompt);
    let corpus_norm = collapse_ws(parent_corpus);
    let new_defs = extract_defined_symbols(added_non_test_lines);

    let known = |needle: &str| -> bool {
        let n = collapse_ws(needle);
        !n.is_empty() && (prompt_norm.contains(&n) || corpus_norm.contains(&n))
    };

    for raw_line in added_test_lines.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("//")
            || line.starts_with('#')
            || line.starts_with('*')
        {
            continue;
        }
        if is_assertion_or_probe_line(line) {
            for lit in extract_quoted_literals(line) {
                if is_interesting_literal(&lit) {
                    // Check full literal, CLI flags (`--flag`), and route paths (`/api/...`, `/v1/...`).
                    let looks_relevant = line.to_ascii_lowercase().contains("assert")
                        || line.to_ascii_lowercase().contains("expect(")
                        || line.to_ascii_lowercase().contains("getby")
                        || line.to_ascii_lowercase().contains("subprocess")
                        || line.to_ascii_lowercase().contains("contains(")
                        || line.to_ascii_lowercase().contains("format!(")
                        || lit.starts_with("--")
                        || lit.starts_with("/api/")
                        || lit.starts_with("/v1/");
                    if looks_relevant && !known(&lit) {
                        return FilterOutcome::UnderSpecified {
                            reason: "missing_literal",
                            detail: lit,
                        };
                    }
                }
            }
        }
        // Check newly introduced symbols (including private `_helper` / `._attr`).
        for ident in extract_identifiers(line) {
            if new_defs.contains(&ident) && !known(&ident) {
                return FilterOutcome::UnderSpecified {
                    reason: "unseen_symbol",
                    detail: ident,
                };
            }
            if ident.starts_with('_')
                && !ident.starts_with("__")
                && ident.len() >= 4
                && !known(&ident)
                && (line.contains(&format!("{ident}(")) || line.contains(&format!(".{ident}")))
            {
                return FilterOutcome::UnderSpecified {
                    reason: "unseen_symbol",
                    detail: ident,
                };
            }
        }
    }
    FilterOutcome::Pass
}

/// Stable digest of a task input so check results can be cached deterministically.
pub fn task_digest(
    prompt: &str,
    parent_commit: &str,
    hidden_paths: &[String],
    verifier: &[String],
) -> String {
    let payload = serde_json::json!({
        "prompt": prompt,
        "parent_commit": parent_commit,
        "hidden_paths": hidden_paths,
        "verifier": verifier,
        "verifier_version": 1,
    });
    sha256(&serde_json::to_vec(&payload).unwrap_or_default())
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct SealedCheck {
    pub fetch_head_deleted: bool,
    pub original_commit_absent: bool,
    pub log_only_parent: bool,
    pub no_remote: bool,
    pub no_source_path_in_git_meta: bool,
}

impl SealedCheck {
    pub fn ok(&self) -> bool {
        self.fetch_head_deleted
            && self.original_commit_absent
            && self.log_only_parent
            && self.no_remote
            && self.no_source_path_in_git_meta
    }
}

fn write_private_json(state_dir: &Path, subdir: &str, id: &str, content: &str) -> Result<PathBuf> {
    reject_secrets(content)?;
    ensure!(
        !id.is_empty()
            && id.len() <= 64
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "invalid {subdir} id"
    );
    let state_dir = managed_fs::absolute(state_dir)?;
    let dir = state_dir.join(subdir);
    managed_fs::create_private_directory(&dir)?;
    let path = dir.join(format!("{id}.json"));
    managed_fs::atomic_write(&path, content.as_bytes(), None)
        .with_context(|| format!("write {subdir} {}", path.display()))?;
    Ok(path)
}

/// Persist a private suite JSON under `<state>/benchmark-suites/`.
/// Never writes to `<state>/benchmarks/`, which Studio scans for scorecards.
pub fn write_private_suite(state_dir: &Path, suite_id: &str, content: &str) -> Result<PathBuf> {
    write_private_json(state_dir, "benchmark-suites", suite_id, content)
}

/// Persist a private checked-task summary under `<state>/benchmark-tasks/`.
pub fn write_private_task(state_dir: &Path, task_key: &str, content: &str) -> Result<PathBuf> {
    write_private_json(state_dir, "benchmark-tasks", task_key, content)
}

/// Persist a private completed benchmark run under `<state>/benchmark-runs/`.
pub fn write_private_run(state_dir: &Path, run_id: &str, content: &str) -> Result<PathBuf> {
    write_private_json(state_dir, "benchmark-runs", run_id, content)
}
