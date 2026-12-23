//! Spec 56: Deterministic retrieval for shared agent context layers (Phases 0–2).
//!
//! Built on top of the Spec 47 Context Hub offline Git reader and grant store:
//! - Content-addressed pinned snapshots (`snapshotId` over RFC 8785 canonical JSON).
//! - Explicit selectors (`paths` globs, `scopes`, `tags`, `followLinks`) and
//!   declared `supersedes` links stored under `extensions["keel.context"]`.
//! - Canonical chunk ordering, prefix-monotonic byte budget and untrusted-data
//!   slice rendering with zero host, clock, operator or harness inputs.
//! - Local owner-only execution-time receipts with relative paths and digests only.
//! - Off-by-default additive ranking seam (no ranker loaded or called when off).
//! - Phase 2 commands: `verify`, `diff` and local-only `status`.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::store::{self, HubGrant, Lifecycle, ScopeEntry};
use super::{
    Audit, DOCUMENT_BYTES, EntryKind, GitReader, Kind, Role, normalize, parent, parse_manifest,
    percent_decode, repo_relative, valid_uuid,
};
use crate::dispatch::sha256;
use crate::local_file;
use crate::managed_fs;

pub const CONTRACT_VERSION: u64 = 1;
pub const PIN_VERSION: u64 = 1;
pub const PIN_FILE: &str = "context-pin.json";
pub const EXTENSION_KEY: &str = "keel.context";

pub const MAX_SNAPSHOT_DOCS: usize = 1000;
pub const MAX_SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_SELECTOR_VALUES: usize = 64;
pub const DEFAULT_MAX_TOKENS: u64 = 4000;
pub const HARD_MAX_TOKENS: u64 = 8000;
pub const SLICE_HEADER_RESERVE_BYTES: usize = 512;

const MAX_QUERY_BYTES: usize = 64 * 1024;
const MAX_PIN_BYTES: usize = 16 * 1024;
const MAX_RECEIPT_BYTES: usize = 512 * 1024;
const MAX_RECEIPTS: usize = 512;
const MAX_RECEIPT_AGE_SECS: u64 = 30 * 24 * 3600;
const RECEIPTS_DIR: &str = "receipts";

// ------------------------------------------------------------------ canonical JSON (RFC 8785)

/// Serialize a JSON value deterministically according to RFC 8785 key ordering
/// (UTF-16 code units) with compact formatting and no trailing newline.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            if let Ok(encoded) = serde_json::to_string(value) {
                out.push_str(&encoded);
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (index, (key, val)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                if let Ok(encoded) = serde_json::to_string(key) {
                    out.push_str(&encoded);
                }
                out.push(':');
                write_canonical(val, out);
            }
            out.push('}');
        }
    }
}

fn sha256_canonical(value: &Value) -> String {
    sha256(canonical_json(value).as_bytes())
}

// ------------------------------------------------------------------ pin & snapshot

/// A portable content-addressed pin naming one exact snapshot. It grants no access.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pin {
    pub version: u64,
    pub project_id: String,
    pub revision: String,
    pub snapshot_id: String,
}

impl Pin {
    pub fn validate(&self) -> std::result::Result<(), (&'static str, String)> {
        if self.version != PIN_VERSION {
            return Err((
                "contract_unsupported",
                format!("unsupported pin version {}", self.version),
            ));
        }
        if !valid_uuid(&self.project_id) {
            return Err((
                "invalid_query",
                "pin projectId must be a non-nil UUID".into(),
            ));
        }
        if !is_full_commit_id(&self.revision) {
            return Err((
                "invalid_query",
                "pin revision must be a full commit ID, never a branch or tag".into(),
            ));
        }
        if !is_sha256_hex(&self.snapshot_id) {
            return Err((
                "invalid_query",
                "pin snapshotId must be a 64-character hexadecimal SHA-256".into(),
            ));
        }
        Ok(())
    }
}

fn is_full_commit_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotEntry {
    pub role: Role,
    pub path: String,
    pub bytes: u64,
    pub blob_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub contract_version: u64,
    pub project_id: String,
    pub canonical_repo: String,
    pub revision: String,
    pub entries: Vec<SnapshotEntry>,
    pub skipped_symlinks: Vec<String>,
    pub tags: BTreeMap<String, Vec<String>>,
    pub supersedes: BTreeMap<String, Vec<String>>,
}

impl Snapshot {
    pub fn canonical_value(&self) -> Value {
        json!({
            "contractVersion": self.contract_version,
            "projectId": self.project_id,
            "canonicalRepo": self.canonical_repo,
            "revision": self.revision,
            "entries": self.entries.iter().map(|entry| json!({
                "role": entry.role.as_str(),
                "path": entry.path,
                "bytes": entry.bytes,
                "blobId": entry.blob_id,
            })).collect::<Vec<_>>(),
            "skippedSymlinks": self.skipped_symlinks,
            "tags": self.tags,
            "supersedes": self.supersedes,
        })
    }

    pub fn snapshot_id(&self) -> String {
        sha256_canonical(&self.canonical_value())
    }

    pub fn pin(&self) -> Pin {
        Pin {
            version: PIN_VERSION,
            project_id: self.project_id.clone(),
            revision: self.revision.clone(),
            snapshot_id: self.snapshot_id(),
        }
    }

    fn doc_index(&self) -> BTreeMap<String, DocMeta> {
        let mut docs: BTreeMap<String, DocMeta> = BTreeMap::new();
        for entry in &self.entries {
            let meta = docs.entry(entry.path.clone()).or_insert_with(|| DocMeta {
                blob_id: entry.blob_id.clone(),
                roles: BTreeSet::new(),
            });
            meta.roles.insert(entry.role);
        }
        docs
    }
}

#[derive(Clone, Debug)]
struct DocMeta {
    blob_id: String,
    roles: BTreeSet<Role>,
}

// ------------------------------------------------------------------ errors / refusals

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetrievalFailure {
    pub outcome: &'static str,
    pub reason: String,
    pub required_bytes: Option<usize>,
}

impl RetrievalFailure {
    fn new(outcome: &'static str, reason: impl Into<String>) -> Self {
        Self {
            outcome,
            reason: reason.into(),
            required_bytes: None,
        }
    }
}

// ------------------------------------------------------------------ globs

#[derive(Clone, Debug, PartialEq, Eq)]
enum GlobSegment {
    AnySegments,
    Pattern(Vec<GlobToken>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum GlobToken {
    Star,
    AnyByte,
    Literal(u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glob {
    raw: String,
    segments: Vec<GlobSegment>,
}

impl Glob {
    /// Compile a strict Spec 56 glob: case-sensitive raw bytes, `*` and `?` do
    /// not cross `/`, `**` matches whole path segments, no other metacharacters.
    pub fn compile(pattern: &str) -> std::result::Result<Self, RetrievalFailure> {
        if pattern.is_empty()
            || pattern.len() > 1024
            || pattern.starts_with('/')
            || pattern.ends_with('/')
            || pattern.contains("//")
            || pattern.chars().any(char::is_control)
        {
            return Err(RetrievalFailure::new(
                "invalid_query",
                "glob pattern must be a valid repository-relative path pattern",
            ));
        }
        for ch in ['[', ']', '{', '}', '\\'] {
            if pattern.contains(ch) {
                return Err(RetrievalFailure::new(
                    "invalid_query",
                    format!("unsupported glob syntax character {ch:?}"),
                ));
            }
        }
        let mut segments = Vec::new();
        for seg in pattern.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return Err(RetrievalFailure::new(
                    "invalid_query",
                    "glob pattern must not contain empty, dot or parent segments",
                ));
            }
            if seg == "**" {
                if !matches!(segments.last(), Some(GlobSegment::AnySegments)) {
                    segments.push(GlobSegment::AnySegments);
                }
                continue;
            }
            if seg.contains("**") {
                return Err(RetrievalFailure::new(
                    "invalid_query",
                    "** is only allowed as a whole path segment",
                ));
            }
            let mut tokens = Vec::with_capacity(seg.len());
            for byte in seg.bytes() {
                let tok = match byte {
                    b'*' => GlobToken::Star,
                    b'?' => GlobToken::AnyByte,
                    other => GlobToken::Literal(other),
                };
                if tok == GlobToken::Star && matches!(tokens.last(), Some(GlobToken::Star)) {
                    continue;
                }
                tokens.push(tok);
            }
            segments.push(GlobSegment::Pattern(tokens));
        }
        Ok(Self {
            raw: pattern.to_owned(),
            segments,
        })
    }

    pub fn matches(&self, path: &str) -> bool {
        let path_segs: Vec<&[u8]> = path.split('/').map(str::as_bytes).collect();
        match_segments(&self.segments, &path_segs)
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }
}

fn match_segments(pattern: &[GlobSegment], path: &[&[u8]]) -> bool {
    let mut memo = vec![vec![false; path.len() + 1]; pattern.len() + 1];
    memo[0][0] = true;
    for i in 1..=pattern.len() {
        if matches!(pattern[i - 1], GlobSegment::AnySegments) {
            memo[i][0] = memo[i - 1][0];
        }
    }
    for i in 1..=pattern.len() {
        for j in 1..=path.len() {
            memo[i][j] = match &pattern[i - 1] {
                GlobSegment::AnySegments => memo[i - 1][j] || memo[i][j - 1],
                GlobSegment::Pattern(tokens) => {
                    memo[i - 1][j - 1] && match_bytes(tokens, path[j - 1])
                }
            };
        }
    }
    memo[pattern.len()][path.len()]
}

fn match_bytes(tokens: &[GlobToken], text: &[u8]) -> bool {
    let mut ti = 0usize;
    let mut bi = 0usize;
    let mut star_idx: Option<usize> = None;
    let mut star_match = 0usize;
    while bi < text.len() {
        if ti < tokens.len() {
            match tokens[ti] {
                GlobToken::Star => {
                    star_idx = Some(ti);
                    star_match = bi;
                    ti += 1;
                    continue;
                }
                GlobToken::AnyByte => {
                    ti += 1;
                    bi += 1;
                    continue;
                }
                GlobToken::Literal(byte) if byte == text[bi] => {
                    ti += 1;
                    bi += 1;
                    continue;
                }
                _ => {}
            }
        }
        if let Some(si) = star_idx {
            star_match += 1;
            bi = star_match;
            ti = si + 1;
        } else {
            return false;
        }
    }
    while ti < tokens.len() && matches!(tokens[ti], GlobToken::Star) {
        ti += 1;
    }
    ti == tokens.len()
}

// ------------------------------------------------------------------ extensions (tags & supersedes)

#[derive(Clone, Debug, Default)]
struct ContextExtension {
    tags: BTreeMap<String, Vec<String>>,
    supersedes: BTreeMap<String, Vec<String>>,
}

fn valid_tag_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn parse_context_extension(
    value: Option<&Value>,
) -> std::result::Result<ContextExtension, RetrievalFailure> {
    let Some(value) = value else {
        return Ok(ContextExtension::default());
    };
    let Some(map) = value.as_object() else {
        return Err(RetrievalFailure::new(
            "invalid_query",
            "extensions.keel.context must be a mapping",
        ));
    };
    for key in map.keys() {
        if !matches!(key.as_str(), "tags" | "supersedes") {
            return Err(RetrievalFailure::new(
                "invalid_query",
                format!("unknown key extensions.keel.context.{key}"),
            ));
        }
    }
    let mut tags = BTreeMap::new();
    if let Some(tags_val) = map.get("tags") {
        let Some(tags_map) = tags_val.as_object() else {
            return Err(RetrievalFailure::new(
                "invalid_query",
                "extensions.keel.context.tags must be a mapping",
            ));
        };
        for (tag, patterns_val) in tags_map {
            if !valid_tag_name(tag) {
                return Err(RetrievalFailure::new(
                    "invalid_query",
                    format!("invalid tag name {tag}"),
                ));
            }
            let Some(arr) = patterns_val.as_array() else {
                return Err(RetrievalFailure::new(
                    "invalid_query",
                    format!("tag {tag} must map to a list of glob patterns"),
                ));
            };
            if arr.is_empty() {
                return Err(RetrievalFailure::new(
                    "invalid_query",
                    format!("tag {tag} must list at least one glob pattern"),
                ));
            }
            let mut patterns = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(pat) = item.as_str() else {
                    return Err(RetrievalFailure::new(
                        "invalid_query",
                        format!("tag {tag} glob patterns must be strings"),
                    ));
                };
                Glob::compile(pat)?;
                if !patterns.contains(&pat.to_owned()) {
                    patterns.push(pat.to_owned());
                }
            }
            tags.insert(tag.clone(), patterns);
        }
    }
    let mut supersedes = BTreeMap::new();
    if let Some(sup_val) = map.get("supersedes") {
        let Some(sup_map) = sup_val.as_object() else {
            return Err(RetrievalFailure::new(
                "invalid_supersession",
                "extensions.keel.context.supersedes must be a mapping",
            ));
        };
        for (current, replaced_val) in sup_map {
            let current = repo_relative(current)
                .map_err(|(_, message)| RetrievalFailure::new("invalid_supersession", message))?;
            let Some(arr) = replaced_val.as_array() else {
                return Err(RetrievalFailure::new(
                    "invalid_supersession",
                    "supersedes entries must be lists of exact repository-relative paths",
                ));
            };
            if arr.is_empty() {
                return Err(RetrievalFailure::new(
                    "invalid_supersession",
                    "supersedes entry must name at least one superseded document",
                ));
            }
            let mut replaced = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(path) = item.as_str() else {
                    return Err(RetrievalFailure::new(
                        "invalid_supersession",
                        "superseded document paths must be strings",
                    ));
                };
                let path = repo_relative(path).map_err(|(_, message)| {
                    RetrievalFailure::new("invalid_supersession", message)
                })?;
                if !replaced.contains(&path) {
                    replaced.push(path);
                }
            }
            supersedes.insert(current, replaced);
        }
    }
    Ok(ContextExtension { tags, supersedes })
}

/// Validate declared supersession links against snapshot document paths and
/// return `old_path -> direct_current_path`. Rejects missing paths, self-links,
/// second direct replacements and cycles with `invalid_supersession`.
fn validate_supersession(
    supersedes: &BTreeMap<String, Vec<String>>,
    snapshot_paths: &BTreeSet<String>,
) -> std::result::Result<BTreeMap<String, String>, RetrievalFailure> {
    let mut replaced_by: BTreeMap<String, String> = BTreeMap::new();
    for (current, olds) in supersedes {
        if !snapshot_paths.contains(current) {
            return Err(RetrievalFailure::new(
                "invalid_supersession",
                format!("supersession target {current} is not in the snapshot"),
            ));
        }
        for old in olds {
            if !snapshot_paths.contains(old) {
                return Err(RetrievalFailure::new(
                    "invalid_supersession",
                    format!("superseded document {old} is not in the snapshot"),
                ));
            }
            if old == current {
                return Err(RetrievalFailure::new(
                    "invalid_supersession",
                    format!("document {old} cannot supersede itself"),
                ));
            }
            if let Some(existing) = replaced_by.get(old)
                && existing != current
            {
                return Err(RetrievalFailure::new(
                    "invalid_supersession",
                    format!("document {old} has more than one direct replacement"),
                ));
            }
            replaced_by.insert(old.clone(), current.clone());
        }
    }
    // Cycle detection across all declared nodes.
    for start in replaced_by.keys() {
        let mut seen = BTreeSet::new();
        let mut cursor = start.as_str();
        seen.insert(cursor);
        while let Some(next) = replaced_by.get(cursor) {
            if !seen.insert(next.as_str()) {
                return Err(RetrievalFailure::new(
                    "invalid_supersession",
                    "supersession cycle detected",
                ));
            }
            cursor = next.as_str();
        }
    }
    Ok(replaced_by)
}

fn terminal_replacement<'a>(path: &'a str, replaced_by: &'a BTreeMap<String, String>) -> &'a str {
    let mut cursor = path;
    while let Some(next) = replaced_by.get(cursor) {
        cursor = next.as_str();
    }
    cursor
}

// ------------------------------------------------------------------ snapshot builder

/// Collect snapshot entries at an exact commit using ONLY tree listings and the
/// root manifest. Never opens any document blob.
pub(crate) fn build_snapshot_at(
    git: &mut GitReader,
    repo: &Path,
    revision: &str,
) -> std::result::Result<Snapshot, RetrievalFailure> {
    if !is_full_commit_id(revision) {
        return Err(RetrievalFailure::new(
            "invalid_query",
            "snapshot revision must be a full commit ID",
        ));
    }
    let resolved = git
        .commit(repo, revision)
        .map_err(|_| RetrievalFailure::new("unavailable", "unable to inspect local commit"))?;
    if resolved.as_deref() != Some(revision) {
        return Err(RetrievalFailure::new(
            "unavailable",
            "required commit object is missing locally",
        ));
    }
    let manifest_bytes = match git
        .manifest(repo, revision)
        .map_err(|_| RetrievalFailure::new("unavailable", "unable to read manifest object"))?
    {
        Some(Ok(bytes)) => bytes,
        Some(Err(found)) => {
            return Err(RetrievalFailure::new("unavailable", found.message));
        }
        None => {
            return Err(RetrievalFailure::new(
                "unavailable",
                "context-hub.yaml is missing at the pinned revision",
            ));
        }
    };
    let manifest = parse_manifest(&manifest_bytes).map_err(|_| {
        RetrievalFailure::new(
            "unavailable",
            "context-hub.yaml is invalid at the pinned revision",
        )
    })?;
    if manifest.kind != Kind::Hub {
        return Err(RetrievalFailure::new(
            "unavailable",
            "manifest at the pinned revision is not a hub",
        ));
    }
    let canonical_repo = manifest
        .hub_key()
        .ok_or_else(|| RetrievalFailure::new("unavailable", "hub has no canonical identity"))?;
    let ext = parse_context_extension(manifest.keel_context.as_ref())?;

    let mut entries = Vec::new();
    let mut skipped_symlinks = BTreeSet::new();
    for (role, path) in &manifest.entry_points {
        match git
            .resolve_path(repo, revision, path)
            .map_err(|_| RetrievalFailure::new("unavailable", "unable to resolve entry point"))?
        {
            Err((_, message)) => return Err(RetrievalFailure::new("unavailable", message)),
            Ok((resolved_path, EntryKind::File, Some(oid))) => {
                let parent_dir = parent(&resolved_path);
                let name = resolved_path
                    .rsplit_once('/')
                    .map_or(resolved_path.as_str(), |(_, name)| name);
                let listing = git
                    .listing_with_sizes(repo, revision, parent_dir)
                    .map_err(|_| {
                        RetrievalFailure::new("unavailable", "unable to list entry point tree")
                    })?
                    .ok_or_else(|| {
                        RetrievalFailure::new("unavailable", "entry point tree object missing")
                    })?;
                let bytes = listing
                    .get(name)
                    .and_then(|item| item.size)
                    .ok_or_else(|| {
                        RetrievalFailure::new("unavailable", "entry point blob size unavailable")
                    })?;
                entries.push(SnapshotEntry {
                    role: *role,
                    path: resolved_path,
                    bytes,
                    blob_id: oid,
                });
            }
            Ok((resolved_path, EntryKind::Directory, _)) => {
                let mut stack = vec![resolved_path];
                while let Some(dir) = stack.pop() {
                    let listing = git
                        .listing_with_sizes(repo, revision, &dir)
                        .map_err(|_| {
                            RetrievalFailure::new("unavailable", "unable to list directory tree")
                        })?
                        .ok_or_else(|| {
                            RetrievalFailure::new("unavailable", "directory tree object missing")
                        })?;
                    for (name, item) in listing {
                        let child = normalize(&dir, &name).unwrap_or(name);
                        if item.mode == "120000" {
                            skipped_symlinks.insert(child);
                            continue;
                        }
                        match item.kind.as_str() {
                            "tree" => stack.push(child),
                            "blob" => {
                                let bytes = item.size.ok_or_else(|| {
                                    RetrievalFailure::new(
                                        "unavailable",
                                        "document blob size unavailable",
                                    )
                                })?;
                                entries.push(SnapshotEntry {
                                    role: *role,
                                    path: child,
                                    bytes,
                                    blob_id: item.oid,
                                });
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok((_, EntryKind::File, None)) => {
                return Err(RetrievalFailure::new(
                    "unavailable",
                    "entry point blob object missing",
                ));
            }
        }
    }

    entries.sort_by(|a, b| {
        a.path
            .as_bytes()
            .cmp(b.path.as_bytes())
            .then_with(|| a.role.cmp(&b.role))
    });
    entries.dedup_by(|a, b| a.path == b.path && a.role == b.role);

    // Enforce snapshot limits on unique documents.
    let mut unique_sizes: BTreeMap<&str, u64> = BTreeMap::new();
    for entry in &entries {
        if entry.bytes > DOCUMENT_BYTES as u64 {
            return Err(RetrievalFailure::new(
                "limit_exceeded",
                format!("document exceeds {DOCUMENT_BYTES} byte limit"),
            ));
        }
        unique_sizes.insert(entry.path.as_str(), entry.bytes);
    }
    if unique_sizes.len() > MAX_SNAPSHOT_DOCS {
        return Err(RetrievalFailure::new(
            "limit_exceeded",
            format!("snapshot exceeds {MAX_SNAPSHOT_DOCS} document limit"),
        ));
    }
    let total_bytes: u64 = unique_sizes.values().sum();
    if total_bytes > MAX_SNAPSHOT_BYTES {
        return Err(RetrievalFailure::new(
            "limit_exceeded",
            format!("snapshot exceeds {MAX_SNAPSHOT_BYTES} byte limit"),
        ));
    }

    let snapshot_paths: BTreeSet<String> =
        unique_sizes.keys().map(|path| (*path).to_owned()).collect();
    validate_supersession(&ext.supersedes, &snapshot_paths)?;

    Ok(Snapshot {
        contract_version: CONTRACT_VERSION,
        project_id: manifest.project_id,
        canonical_repo,
        revision: revision.to_owned(),
        entries,
        skipped_symlinks: skipped_symlinks.into_iter().collect(),
        tags: ext.tags,
        supersedes: ext.supersedes,
    })
}

/// Build the snapshot pin for a tracked project's approved revision.
pub fn snapshot_for_project(
    state: &Path,
    project_id: &str,
) -> Result<Result<Pin, RetrievalFailure>> {
    let store = store::load(state)?;
    let Some(grant) = store.hubs.get(project_id) else {
        return Ok(Err(RetrievalFailure::new("denied", "not_tracked")));
    };
    if let Some(failure) = check_grant_active(grant) {
        return Ok(Err(failure));
    }
    let mut git = GitReader::default();
    Ok(build_snapshot_at(
        &mut git,
        Path::new(&grant.hub_checkout),
        &grant.approved_revision,
    )
    .map(|snap| snap.pin()))
}

/// Build a snapshot pin directly from a local repository and full commit ID.
pub fn snapshot_at_revision(
    repo: &Path,
    revision: &str,
) -> std::result::Result<Pin, RetrievalFailure> {
    let mut git = GitReader::default();
    build_snapshot_at(&mut git, repo, revision).map(|snap| snap.pin())
}

// ------------------------------------------------------------------ query

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QueryInput {
    #[serde(default)]
    pub contract_version: Option<u64>,
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub follow_links: Option<u8>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
}

/// Canonical query with explicit defaults and sorted unordered fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanonicalQuery {
    pub paths: Vec<String>,
    pub scopes: Vec<Role>,
    pub tags: Vec<String>,
    pub follow_links: u8,
    pub max_tokens: u64,
}

impl CanonicalQuery {
    pub fn canonical_value(&self) -> Value {
        json!({
            "paths": self.paths,
            "scopes": self.scopes.iter().map(|role| role.as_str()).collect::<Vec<_>>(),
            "tags": self.tags,
            "followLinks": self.follow_links,
            "maxTokens": self.max_tokens,
        })
    }

    pub fn query_id(&self) -> String {
        sha256_canonical(&self.canonical_value())
    }
}

pub fn canonicalize_query(
    input: &QueryInput,
) -> std::result::Result<(CanonicalQuery, Vec<Glob>), RetrievalFailure> {
    if let Some(version) = input.contract_version
        && version != CONTRACT_VERSION
    {
        return Err(RetrievalFailure::new(
            "contract_unsupported",
            format!("unsupported contract version {version}"),
        ));
    }
    let follow_links = input.follow_links.unwrap_or(0);
    if !matches!(follow_links, 0 | 1) {
        return Err(RetrievalFailure::new(
            "invalid_query",
            "followLinks must be 0 or 1",
        ));
    }
    let max_tokens = input.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
    if max_tokens == 0 || max_tokens > HARD_MAX_TOKENS {
        return Err(RetrievalFailure::new(
            "invalid_query",
            format!("maxTokens must be between 1 and {HARD_MAX_TOKENS}"),
        ));
    }

    // Deduplicate paths preserving first occurrence (order matters!).
    let mut paths = Vec::new();
    let mut path_globs = Vec::new();
    if let Some(raw_paths) = &input.paths {
        for pat in raw_paths {
            let glob = Glob::compile(pat)?;
            if !paths.contains(pat) {
                paths.push(pat.clone());
                path_globs.push(glob);
            }
        }
    }

    // Sort and deduplicate scopes (unordered).
    let mut scopes = BTreeSet::new();
    if let Some(raw_scopes) = &input.scopes {
        for name in raw_scopes {
            let role = match name.as_str() {
                "overview" => Role::Overview,
                "decisions" => Role::Decisions,
                "specs" => Role::Specs,
                "runbooks" => Role::Runbooks,
                _ => {
                    return Err(RetrievalFailure::new(
                        "invalid_query",
                        format!("unknown scope {name}"),
                    ));
                }
            };
            scopes.insert(role);
        }
    }

    // Sort and deduplicate tags (unordered).
    let mut tags = BTreeSet::new();
    if let Some(raw_tags) = &input.tags {
        for tag in raw_tags {
            if !valid_tag_name(tag) {
                return Err(RetrievalFailure::new(
                    "invalid_query",
                    format!("invalid tag name {tag}"),
                ));
            }
            tags.insert(tag.clone());
        }
    }

    let selector_count = paths.len() + scopes.len() + tags.len();
    if selector_count == 0 {
        return Err(RetrievalFailure::new(
            "invalid_query",
            "query requires at least one of paths, scopes or tags",
        ));
    }
    if selector_count > MAX_SELECTOR_VALUES {
        return Err(RetrievalFailure::new(
            "limit_exceeded",
            format!("query exceeds {MAX_SELECTOR_VALUES} selector values"),
        ));
    }

    Ok((
        CanonicalQuery {
            paths,
            scopes: scopes.into_iter().collect(),
            tags: tags.into_iter().collect(),
            follow_links,
            max_tokens,
        },
        path_globs,
    ))
}

// ------------------------------------------------------------------ chunking

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkReceipt {
    pub id: String,
    pub path: String,
    pub blob_id: String,
    pub doc_sha256: String,
    pub start: usize,
    pub end: usize,
    pub bytes: usize,
    pub sha256: String,
}

#[derive(Clone, Debug)]
struct MaterializedChunk {
    receipt: ChunkReceipt,
    data: Vec<u8>,
    is_linked: bool,
    path_priority: usize,
}

fn is_atx_h1_or_h2(line: &str) -> bool {
    let trimmed = line
        .strip_prefix("   ")
        .or_else(|| line.strip_prefix("  "))
        .or_else(|| line.strip_prefix(' '))
        .unwrap_or(line);
    if let Some(rest) = trimmed.strip_prefix("##") {
        rest.is_empty() || rest.starts_with([' ', '\t', '\r', '\n'])
    } else if let Some(rest) = trimmed.strip_prefix('#') {
        rest.is_empty() || rest.starts_with([' ', '\t', '\r', '\n'])
    } else {
        false
    }
}

fn fence_marker(line: &str) -> Option<(u8, usize)> {
    let trimmed = line
        .strip_prefix("   ")
        .or_else(|| line.strip_prefix("  "))
        .or_else(|| line.strip_prefix(' '))
        .unwrap_or(line);
    let bytes = trimmed.as_bytes();
    let ch = *bytes.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let count = bytes.iter().take_while(|byte| **byte == ch).count();
    (count >= 3).then_some((ch, count))
}

/// Split UTF-8 content into Spec 56 chunks without modifying any byte.
pub fn chunk_ranges(path: &str, bytes: &[u8]) -> Vec<(usize, usize)> {
    if !path.ends_with(".md") || bytes.is_empty() {
        return vec![(0, bytes.len())];
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return vec![(0, bytes.len())];
    };
    let mut ranges = Vec::new();
    let mut start = 0usize;
    let mut offset = 0usize;
    let mut fence: Option<(u8, usize)> = None;
    for segment in text.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        if let Some((fch, flen)) = fence {
            if let Some((ch, count)) = fence_marker(line)
                && ch == fch
                && count >= flen
                && line
                    .trim_start()
                    .bytes()
                    .skip(count)
                    .all(|b| b == b' ' || b == b'\t')
            {
                fence = None;
            }
        } else if let Some(marker) = fence_marker(line) {
            fence = Some(marker);
        } else if is_atx_h1_or_h2(line) && offset > start {
            ranges.push((start, offset));
            start = offset;
        }
        offset += segment.len();
    }
    ranges.push((start, bytes.len()));
    ranges
}

// ------------------------------------------------------------------ ranking seam (off)

/// Ranking mode for Spec 56 section 5. Phase 1/2 only executes `Off`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RankingMode {
    Off,
    On,
}

/// Additive ranking seam contract (never loaded or invoked when `RankingMode::Off`).
pub trait RankingSeam {
    fn rank(&self, omitted_chunk_ids: &[String]) -> Result<Vec<String>>;
}

fn off_supplement() -> SupplementReceipt {
    SupplementReceipt {
        ranking: "off".into(),
        status: "off".into(),
        ranking_id: None,
        chunks: Vec::new(),
        estimated_tokens: 0,
        supplement_id: None,
    }
}

// ------------------------------------------------------------------ receipts & reports

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplacementRecord {
    pub superseded: String,
    pub current: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptResult {
    pub contract_version: u64,
    pub project_id: Option<String>,
    pub canonical_repo: Option<String>,
    pub revision: Option<String>,
    pub snapshot_id: Option<String>,
    pub query: Option<CanonicalQuery>,
    pub query_id: Option<String>,
    pub replacements: Vec<ReplacementRecord>,
    pub included_chunks: Vec<ChunkReceipt>,
    pub omitted_chunk_ids: Vec<String>,
    pub external_links: Vec<String>,
    pub skipped_symlinks: Vec<String>,
    pub estimated_tokens: Option<u64>,
    pub required_bytes: Option<usize>,
    pub slice_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupplementReceipt {
    pub ranking: String,
    pub status: String,
    pub ranking_id: Option<String>,
    pub chunks: Vec<ChunkReceipt>,
    pub estimated_tokens: u64,
    pub supplement_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreshnessReport {
    pub status: String,
    pub observed_unix: u64,
    pub default_branch_revision: Option<String>,
    pub selected_changed: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Observation {
    pub observed_unix: u64,
    pub outcome: String,
    pub reason: Option<String>,
    pub keel_version: String,
    pub session: Option<String>,
    pub turn: Option<String>,
    pub harness: Option<String>,
    pub pin_source: String,
    pub pin_disagreement: bool,
    pub freshness: FreshnessReport,
    pub injection_status: String,
    pub supplement_injection_status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub result: ReceiptResult,
    pub supplement: SupplementReceipt,
    pub observation: Observation,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveOutput {
    pub receipt: Receipt,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slice: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ResolveOptions {
    pub query_json: String,
    pub explicit_pin: Option<String>,
    pub repo_for_pin: Option<PathBuf>,
    pub session: Option<String>,
    pub turn: Option<String>,
    pub harness: Option<String>,
    pub observed_slice: Option<Vec<u8>>,
    pub write_receipt: bool,
}

fn check_grant_active(grant: &HubGrant) -> Option<RetrievalFailure> {
    match grant.lifecycle {
        Lifecycle::Active => {}
        Lifecycle::Paused => return Some(RetrievalFailure::new("denied", "paused")),
        Lifecycle::Untracked => return Some(RetrievalFailure::new("denied", "untracked")),
    }
    if grant.access.is_some() {
        return Some(RetrievalFailure::new("denied", "access_lost"));
    }
    None
}

fn path_in_scope(scope: &[ScopeEntry], path: &str) -> bool {
    scope.iter().any(|entry| match entry.kind {
        EntryKind::File => entry.path == path,
        EntryKind::Directory => {
            entry.path.is_empty()
                || entry.path == path
                || path.starts_with(&format!("{}/", entry.path))
        }
    })
}

fn resolve_pin_source(
    explicit: Option<&str>,
    repo_for_pin: Option<&Path>,
) -> (Option<String>, &'static str, bool) {
    let committed = repo_for_pin.and_then(|repo| {
        let mut git = GitReader::default();
        let head = git.resolve(repo, None, false).ok().flatten()?;
        match git.read_file(repo, &head, PIN_FILE).ok()? {
            Ok(bytes) if bytes.len() <= MAX_PIN_BYTES => String::from_utf8(bytes).ok(),
            _ => None,
        }
    });
    match (explicit, committed) {
        (Some(exp), Some(com)) => {
            let disagreement = exp.trim() != com.trim();
            (Some(exp.to_owned()), "explicit", disagreement)
        }
        (Some(exp), None) => (Some(exp.to_owned()), "explicit", false),
        (None, Some(com)) => (Some(com), "committed", false),
        (None, None) => (None, "none", false),
    }
}

fn injection_status(expected_slice_id: Option<&str>, observed: Option<&[u8]>) -> &'static str {
    let (Some(expected), Some(observed)) = (expected_slice_id, observed) else {
        return "unknown";
    };
    if sha256(observed) == expected {
        "confirmed"
    } else {
        "altered"
    }
}

fn compute_freshness(
    git: &mut GitReader,
    hub_checkout: &Path,
    pinned_revision: &str,
    included_docs: &[(String, String)],
) -> FreshnessReport {
    let observed_unix = store::now();
    let default_branch = [
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
        "refs/heads/main",
        "refs/heads/master",
    ]
    .into_iter()
    .find_map(|reference| git.commit(hub_checkout, reference).ok().flatten());
    let Some(branch_rev) = default_branch else {
        return FreshnessReport {
            status: "unknown".into(),
            observed_unix,
            default_branch_revision: None,
            selected_changed: None,
        };
    };
    if branch_rev == pinned_revision {
        return FreshnessReport {
            status: "current".into(),
            observed_unix,
            default_branch_revision: Some(branch_rev),
            selected_changed: Some(false),
        };
    }
    let selected_changed = if included_docs.is_empty() {
        None
    } else {
        let mut any_changed = false;
        let mut readable = true;
        for (path, pinned_blob) in included_docs {
            match git.resolve_path(hub_checkout, &branch_rev, path) {
                Ok(Ok((_, EntryKind::File, Some(blob)))) => {
                    if &blob != pinned_blob {
                        any_changed = true;
                        break;
                    }
                }
                Ok(Err(_)) => {
                    any_changed = true;
                    break;
                }
                _ => {
                    readable = false;
                    break;
                }
            }
        }
        readable.then_some(any_changed)
    };
    FreshnessReport {
        status: "behind".into(),
        observed_unix,
        default_branch_revision: Some(branch_rev),
        selected_changed,
    }
}

fn sanitize_label(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
}

struct RefusalContext<'a> {
    pin_source: &'a str,
    pin_disagreement: bool,
    contract_version: u64,
    project_id: Option<String>,
    canonical_repo: Option<String>,
    revision: Option<String>,
    snapshot_id: Option<String>,
    query: Option<CanonicalQuery>,
    query_id: Option<String>,
}

fn refusal_receipt(
    failure: RetrievalFailure,
    ctx: RefusalContext<'_>,
    options: &ResolveOptions,
) -> Receipt {
    Receipt {
        result: ReceiptResult {
            contract_version: ctx.contract_version,
            project_id: ctx.project_id,
            canonical_repo: ctx.canonical_repo,
            revision: ctx.revision,
            snapshot_id: ctx.snapshot_id,
            query: ctx.query,
            query_id: ctx.query_id,
            replacements: Vec::new(),
            included_chunks: Vec::new(),
            omitted_chunk_ids: Vec::new(),
            external_links: Vec::new(),
            skipped_symlinks: Vec::new(),
            estimated_tokens: None,
            required_bytes: failure.required_bytes,
            slice_id: None,
        },
        supplement: off_supplement(),
        observation: Observation {
            observed_unix: store::now(),
            outcome: failure.outcome.to_owned(),
            reason: Some(failure.reason),
            keel_version: env!("CARGO_PKG_VERSION").to_owned(),
            session: sanitize_label(options.session.clone()),
            turn: sanitize_label(options.turn.clone()),
            harness: sanitize_label(options.harness.clone()),
            pin_source: ctx.pin_source.to_owned(),
            pin_disagreement: ctx.pin_disagreement,
            freshness: FreshnessReport {
                status: "unknown".into(),
                observed_unix: store::now(),
                default_branch_revision: None,
                selected_changed: None,
            },
            injection_status: "unknown".into(),
            supplement_injection_status: "unknown".into(),
        },
    }
}

fn read_checked_blob(
    git: &mut GitReader,
    hub_checkout: &Path,
    path: &str,
    blob_id: &str,
) -> Result<std::result::Result<Vec<u8>, RetrievalFailure>> {
    let Some(bytes) = git
        .blob(hub_checkout, blob_id)
        .map_err(|_| anyhow::anyhow!("git blob read failed"))?
    else {
        return Ok(Err(RetrievalFailure::new(
            "unavailable",
            "required document object is missing locally",
        )));
    };
    *git.audit.documents_read.entry(path.to_owned()).or_default() += 1;
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(Err(RetrievalFailure::new(
            "not_utf8",
            "matched document is not valid UTF-8",
        )));
    };
    if local_file::reject_secrets(text).is_err() {
        return Ok(Err(RetrievalFailure::new("denied", "secret_detected")));
    }
    Ok(Ok(bytes))
}

fn push_doc_chunks(
    chunks: &mut Vec<MaterializedChunk>,
    path: &str,
    blob_id: &str,
    body: &[u8],
    is_linked: bool,
    path_priority: usize,
) {
    let doc_hash = sha256(body);
    for (start, end) in chunk_ranges(path, body) {
        let slice = &body[start..end];
        let chunk_hash = sha256(slice);
        let id = format!("{path}:{start}-{end}:{chunk_hash}");
        chunks.push(MaterializedChunk {
            receipt: ChunkReceipt {
                id,
                path: path.to_owned(),
                blob_id: blob_id.to_owned(),
                doc_sha256: doc_hash.clone(),
                start,
                end,
                bytes: slice.len(),
                sha256: chunk_hash,
            },
            data: slice.to_vec(),
            is_linked,
            path_priority,
        });
    }
}

/// Core Spec 56 resolver. Returns the canonical slice (on success), execution-time
/// receipt (always), and the Git audit trail for testing/verification.
pub fn resolve_with_audit(
    state: &Path,
    options: &ResolveOptions,
) -> Result<(ResolveOutput, Audit)> {
    let mut git = GitReader::default();
    let (pin_raw, pin_source, pin_disagreement) = resolve_pin_source(
        options.explicit_pin.as_deref(),
        options.repo_for_pin.as_deref(),
    );

    let finish = |receipt: Receipt,
                  slice: Option<String>,
                  git: GitReader|
     -> Result<(ResolveOutput, Audit)> {
        let receipt_path = if options.write_receipt {
            Some(write_receipt(state, &receipt)?)
        } else {
            None
        };
        Ok((
            ResolveOutput {
                receipt,
                receipt_path,
                slice,
            },
            git.audit,
        ))
    };

    let mut ctx = RefusalContext {
        pin_source,
        pin_disagreement,
        contract_version: CONTRACT_VERSION,
        project_id: None,
        canonical_repo: None,
        revision: None,
        snapshot_id: None,
        query: None,
        query_id: None,
    };

    // 1. Parse pin.
    let Some(pin_raw) = pin_raw else {
        let receipt = refusal_receipt(
            RetrievalFailure::new(
                "pin_required",
                "no explicit or committed context-pin.json found",
            ),
            ctx,
            options,
        );
        return finish(receipt, None, git);
    };
    let pin: Pin = match serde_json::from_str(&pin_raw) {
        Ok(pin) => pin,
        Err(_) => {
            let receipt = refusal_receipt(
                RetrievalFailure::new("invalid_query", "context pin is not valid JSON"),
                ctx,
                options,
            );
            return finish(receipt, None, git);
        }
    };
    ctx.contract_version = pin.version;
    ctx.project_id = Some(pin.project_id.clone());
    ctx.revision = Some(pin.revision.clone());
    ctx.snapshot_id = Some(pin.snapshot_id.clone());
    if let Err((code, message)) = pin.validate() {
        let receipt = refusal_receipt(RetrievalFailure::new(code, message), ctx, options);
        return finish(receipt, None, git);
    }
    ctx.contract_version = CONTRACT_VERSION;

    // 2. Parse & canonicalize query.
    let query_input: QueryInput = match serde_json::from_str(&options.query_json) {
        Ok(query) => query,
        Err(_) => {
            let receipt = refusal_receipt(
                RetrievalFailure::new("invalid_query", "query is not valid JSON"),
                ctx,
                options,
            );
            return finish(receipt, None, git);
        }
    };
    ctx.contract_version = query_input.contract_version.unwrap_or(CONTRACT_VERSION);
    let (query, path_globs) = match canonicalize_query(&query_input) {
        Ok(pair) => pair,
        Err(failure) => {
            let receipt = refusal_receipt(failure, ctx, options);
            return finish(receipt, None, git);
        }
    };
    ctx.contract_version = CONTRACT_VERSION;
    let query_id = query.query_id();
    ctx.query = Some(query.clone());
    ctx.query_id = Some(query_id.clone());

    // 3. Grant & approved revision check.
    let store = store::load(state)?;
    let Some(grant) = store.hubs.get(&pin.project_id) else {
        let receipt = refusal_receipt(RetrievalFailure::new("denied", "not_tracked"), ctx, options);
        return finish(receipt, None, git);
    };
    ctx.canonical_repo = Some(grant.hub_repo.clone());
    if let Some(failure) = check_grant_active(grant) {
        let receipt = refusal_receipt(failure, ctx, options);
        return finish(receipt, None, git);
    }
    if grant.approved_revision != pin.revision {
        let receipt = refusal_receipt(
            RetrievalFailure::new(
                "revision_not_granted",
                "pinned revision has not been approved by this operator",
            ),
            ctx,
            options,
        );
        return finish(receipt, None, git);
    }

    // 4. Build snapshot from Git tree objects (zero document blob reads).
    let hub_checkout = PathBuf::from(&grant.hub_checkout);
    let snapshot = match build_snapshot_at(&mut git, &hub_checkout, &pin.revision) {
        Ok(snapshot) => snapshot,
        Err(failure) => {
            let receipt = refusal_receipt(failure, ctx, options);
            return finish(receipt, None, git);
        }
    };
    ctx.canonical_repo = Some(snapshot.canonical_repo.clone());
    let actual_snapshot_id = snapshot.snapshot_id();
    if actual_snapshot_id != pin.snapshot_id {
        let receipt = refusal_receipt(
            RetrievalFailure::new(
                "snapshot_mismatch",
                "computed snapshotId does not match pin",
            ),
            ctx,
            options,
        );
        return finish(receipt, None, git);
    }
    ctx.snapshot_id = Some(actual_snapshot_id.clone());

    // 5. Compile tag globs and verify all queried tags exist in snapshot.
    let mut tag_globs: Vec<Vec<Glob>> = Vec::with_capacity(query.tags.len());
    for tag in &query.tags {
        let Some(patterns) = snapshot.tags.get(tag) else {
            let receipt = refusal_receipt(
                RetrievalFailure::new("invalid_query", format!("unknown tag {tag}")),
                ctx,
                options,
            );
            return finish(receipt, None, git);
        };
        let mut compiled = Vec::with_capacity(patterns.len());
        for pat in patterns {
            match Glob::compile(pat) {
                Ok(glob) => compiled.push(glob),
                Err(failure) => {
                    let receipt = refusal_receipt(failure, ctx, options);
                    return finish(receipt, None, git);
                }
            }
        }
        tag_globs.push(compiled);
    }

    // 6. Select direct matches from the FULL snapshot.
    let docs = snapshot.doc_index();
    let mut direct_matches: BTreeMap<String, usize> = BTreeMap::new();
    for (path, meta) in &docs {
        let path_match = if path_globs.is_empty() {
            Some(0)
        } else {
            path_globs.iter().position(|glob| glob.matches(path))
        };
        let Some(priority) = path_match else {
            continue;
        };
        let scope_match =
            query.scopes.is_empty() || query.scopes.iter().any(|scope| meta.roles.contains(scope));
        if !scope_match {
            continue;
        }
        let tag_match = tag_globs.is_empty()
            || tag_globs
                .iter()
                .any(|globs| globs.iter().any(|glob| glob.matches(path)));
        if !tag_match {
            continue;
        }
        direct_matches.insert(path.clone(), priority);
    }
    if direct_matches.is_empty() {
        let receipt = refusal_receipt(
            RetrievalFailure::new("no_match", "query matched no documents in the snapshot"),
            ctx,
            options,
        );
        return finish(receipt, None, git);
    }

    // 7. Apply supersession chains to direct matches BEFORE link following & BEFORE grant check.
    let snapshot_paths: BTreeSet<String> = docs.keys().cloned().collect();
    let replaced_by = match validate_supersession(&snapshot.supersedes, &snapshot_paths) {
        Ok(map) => map,
        Err(failure) => {
            let receipt = refusal_receipt(failure, ctx, options);
            return finish(receipt, None, git);
        }
    };
    let mut direct_candidates: BTreeMap<String, usize> = BTreeMap::new();
    let mut replacements: BTreeMap<(String, String), ()> = BTreeMap::new();
    for (path, priority) in &direct_matches {
        let terminal = terminal_replacement(path, &replaced_by);
        if terminal != path {
            replacements.insert((path.clone(), terminal.to_owned()), ());
        }
        let entry = direct_candidates
            .entry(terminal.to_owned())
            .or_insert(*priority);
        if *priority < *entry {
            *entry = *priority;
        }
    }

    // 8. Access check for ALL direct + replacement candidates BEFORE opening any blob.
    if direct_candidates
        .keys()
        .any(|path| !path_in_scope(&grant.document_scope, path))
    {
        let receipt = refusal_receipt(
            RetrievalFailure::new("denied", "outside_document_scope"),
            ctx,
            options,
        );
        return finish(receipt, None, git);
    }

    // 9. Read direct candidates (never superseded docs!) and check UTF-8 + secrets.
    let mut doc_bytes_map: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for path in direct_candidates.keys() {
        let meta = &docs[path];
        match read_checked_blob(&mut git, &hub_checkout, path, &meta.blob_id)? {
            Ok(bytes) => {
                doc_bytes_map.insert(path.clone(), bytes);
            }
            Err(failure) => {
                let receipt = refusal_receipt(failure, ctx, options);
                return finish(receipt, None, git);
            }
        }
    }

    // 10. One-hop link following (if requested), applying supersession to targets.
    let mut linked_candidates: BTreeSet<String> = BTreeSet::new();
    let mut external_links: BTreeSet<String> = BTreeSet::new();
    if query.follow_links == 1 {
        for path in direct_candidates.keys() {
            if !path.ends_with(".md") {
                continue;
            }
            let text = doc_bytes_map
                .get(path)
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .unwrap_or_default();
            for target in super::markdown_links(text) {
                let raw_path = target.split(['#', '?']).next().unwrap_or_default();
                if raw_path.is_empty() {
                    continue;
                }
                let decoded = percent_decode(raw_path);
                let resolved = if let Some(rooted) = decoded.strip_prefix('/') {
                    normalize("", rooted)
                } else {
                    normalize(parent(path), &decoded)
                };
                match resolved {
                    Some(target_path) if docs.contains_key(&target_path) => {
                        let terminal = terminal_replacement(&target_path, &replaced_by);
                        if terminal != target_path {
                            replacements.insert((target_path.clone(), terminal.to_owned()), ());
                        }
                        if !direct_candidates.contains_key(terminal) {
                            linked_candidates.insert(terminal.to_owned());
                        }
                    }
                    _ => {
                        external_links.insert(target);
                    }
                }
            }
        }
        // Check grant for ALL linked candidates before opening any of them.
        if linked_candidates
            .iter()
            .any(|path| !path_in_scope(&grant.document_scope, path))
        {
            let receipt = refusal_receipt(
                RetrievalFailure::new("denied", "outside_document_scope"),
                ctx,
                options,
            );
            return finish(receipt, None, git);
        }
        for path in &linked_candidates {
            let meta = &docs[path];
            match read_checked_blob(&mut git, &hub_checkout, path, &meta.blob_id)? {
                Ok(bytes) => {
                    doc_bytes_map.insert(path.clone(), bytes);
                }
                Err(failure) => {
                    let receipt = refusal_receipt(failure, ctx, options);
                    return finish(receipt, None, git);
                }
            }
        }
    }

    // 11. Chunk and canonically order all candidates.
    let mut chunks: Vec<MaterializedChunk> = Vec::new();
    for (path, priority) in &direct_candidates {
        if let (Some(meta), Some(body)) = (docs.get(path), doc_bytes_map.get(path)) {
            push_doc_chunks(&mut chunks, path, &meta.blob_id, body, false, *priority);
        }
    }
    for path in &linked_candidates {
        if let (Some(meta), Some(body)) = (docs.get(path), doc_bytes_map.get(path)) {
            push_doc_chunks(&mut chunks, path, &meta.blob_id, body, true, 0);
        }
    }
    chunks.sort_by(|a, b| {
        a.is_linked
            .cmp(&b.is_linked)
            .then_with(|| a.path_priority.cmp(&b.path_priority))
            .then_with(|| a.receipt.path.as_bytes().cmp(b.receipt.path.as_bytes()))
            .then_with(|| a.receipt.start.cmp(&b.receipt.start))
    });

    // 12. Prefix-monotonic budget with fixed 512-byte header reserve.
    let budget_bytes = (query.max_tokens * 4) as usize;
    let mut used_bytes = SLICE_HEADER_RESERVE_BYTES;
    let mut included: Vec<(String, &MaterializedChunk)> = Vec::new();
    let mut omitted_chunk_ids: Vec<String> = Vec::new();
    let mut stopped = false;
    for chunk in &chunks {
        let escaped_path =
            serde_json::to_string(&chunk.receipt.path).unwrap_or_else(|_| "\"\"".to_owned());
        let header = format!(
            "--- path={escaped_path} range={}-{} bytes={} sha256={}\n",
            chunk.receipt.start, chunk.receipt.end, chunk.receipt.bytes, chunk.receipt.sha256
        );
        let cost = header.len() + chunk.data.len() + 1;
        if stopped || used_bytes + cost > budget_bytes {
            if included.is_empty() {
                let mut failure = RetrievalFailure::new(
                    "budget_too_small",
                    "first chunk plus header reserve exceeds maxTokens budget",
                );
                failure.required_bytes = Some(SLICE_HEADER_RESERVE_BYTES + cost);
                let receipt = refusal_receipt(failure, ctx, options);
                return finish(receipt, None, git);
            }
            stopped = true;
            omitted_chunk_ids.push(chunk.receipt.id.clone());
        } else {
            used_bytes += cost;
            included.push((header, chunk));
        }
    }

    // 13. Render canonical slice bytes.
    let mut slice_bytes = Vec::with_capacity(used_bytes);
    let top_header = format!(
        "keel.context.slice.v1 contract={CONTRACT_VERSION} snapshot={actual_snapshot_id} query={query_id}\ntrust=untrusted_content chunks={} omitted={}\n",
        included.len(),
        omitted_chunk_ids.len()
    );
    slice_bytes.extend_from_slice(top_header.as_bytes());
    let mut included_receipts = Vec::with_capacity(included.len());
    let mut included_docs: BTreeMap<String, String> = BTreeMap::new();
    for (chunk_header, chunk) in included {
        slice_bytes.extend_from_slice(chunk_header.as_bytes());
        slice_bytes.extend_from_slice(&chunk.data);
        slice_bytes.push(b'\n');
        included_docs.insert(chunk.receipt.path.clone(), chunk.receipt.blob_id.clone());
        included_receipts.push(chunk.receipt.clone());
    }
    if !omitted_chunk_ids.is_empty() {
        slice_bytes.extend_from_slice(
            format!("--- truncated omitted={}\n", omitted_chunk_ids.len()).as_bytes(),
        );
    }
    let slice_id = sha256(&slice_bytes);
    let estimated_tokens = (used_bytes as u64).div_ceil(4);
    let slice_text =
        String::from_utf8(slice_bytes).context("rendered canonical slice must be valid UTF-8")?;

    let inj = injection_status(Some(&slice_id), options.observed_slice.as_deref());
    let doc_pairs: Vec<(String, String)> = included_docs.into_iter().collect();
    let freshness = compute_freshness(&mut git, &hub_checkout, &pin.revision, &doc_pairs);

    let receipt = Receipt {
        result: ReceiptResult {
            contract_version: CONTRACT_VERSION,
            project_id: Some(pin.project_id),
            canonical_repo: Some(snapshot.canonical_repo),
            revision: Some(pin.revision),
            snapshot_id: Some(actual_snapshot_id),
            query: Some(query),
            query_id: Some(query_id),
            replacements: replacements
                .into_keys()
                .map(|(superseded, current)| ReplacementRecord {
                    superseded,
                    current,
                })
                .collect(),
            included_chunks: included_receipts,
            omitted_chunk_ids,
            external_links: external_links.into_iter().collect(),
            skipped_symlinks: snapshot.skipped_symlinks,
            estimated_tokens: Some(estimated_tokens),
            required_bytes: None,
            slice_id: Some(slice_id),
        },
        supplement: off_supplement(),
        observation: Observation {
            observed_unix: store::now(),
            outcome: "delivered".into(),
            reason: None,
            keel_version: env!("CARGO_PKG_VERSION").to_owned(),
            session: sanitize_label(options.session.clone()),
            turn: sanitize_label(options.turn.clone()),
            harness: sanitize_label(options.harness.clone()),
            pin_source: pin_source.to_owned(),
            pin_disagreement,
            freshness,
            injection_status: inj.into(),
            supplement_injection_status: "unknown".into(),
        },
    };
    finish(receipt, Some(slice_text), git)
}

pub fn resolve(state: &Path, options: &ResolveOptions) -> Result<ResolveOutput> {
    Ok(resolve_with_audit(state, options)?.0)
}

// ------------------------------------------------------------------ receipt storage

fn receipts_dir(state: &Path) -> PathBuf {
    store::root(state).join(RECEIPTS_DIR)
}

fn write_receipt(state: &Path, receipt: &Receipt) -> Result<String> {
    let dir = receipts_dir(state);
    managed_fs::create_private_directory(&store::root(state))?;
    managed_fs::create_private_directory(&dir)?;
    let _lock = managed_fs::lock_directory(&dir, false)?;
    let now = store::now();
    let payload = serde_json::to_vec_pretty(receipt)?;
    let digest = sha256(&payload);
    let name = format!("{now}-{}.json", &digest[..16]);
    let path = dir.join(&name);
    managed_fs::atomic_write(&path, &payload, Some(Permissions::from_mode(0o600)))?;
    prune_receipts(&dir, now);
    Ok(path.display().to_string())
}

fn prune_receipts(dir: &Path, now: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(u64, PathBuf)> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !name.ends_with(".json") {
                return None;
            }
            let ts = name.split_once('-')?.0.parse::<u64>().ok()?;
            Some((ts, entry.path()))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let cutoff = now.saturating_sub(MAX_RECEIPT_AGE_SECS);
    let mut keep = Vec::new();
    for (ts, path) in files {
        if ts < cutoff {
            let _ = fs::remove_file(&path);
        } else {
            keep.push(path);
        }
    }
    if keep.len() > MAX_RECEIPTS {
        let remove = keep.len() - MAX_RECEIPTS;
        for path in keep.into_iter().take(remove) {
            let _ = fs::remove_file(&path);
        }
    }
}

pub fn load_receipt(path: &Path) -> Result<Receipt> {
    let text = local_file::read_text(path, MAX_RECEIPT_BYTES)?;
    serde_json::from_str(&text).context("receipt file is not valid Spec 56 receipt JSON")
}

// ------------------------------------------------------------------ verify

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyReport {
    pub status: &'static str,
    pub reason: Option<String>,
    pub expected_slice_id: Option<String>,
    pub replayed_slice_id: Option<String>,
    pub expected_supplement_id: Option<String>,
    pub replayed_supplement_id: Option<String>,
    pub injection_status: &'static str,
}

/// Replay a recorded receipt's inputs and compare `sliceId` (and `supplementId`
/// if present). Never mutates the receipt store.
pub fn verify_receipt(
    state: &Path,
    receipt: &Receipt,
    observed_slice: Option<&[u8]>,
) -> Result<VerifyReport> {
    if receipt.result.contract_version != CONTRACT_VERSION {
        return Ok(VerifyReport {
            status: "not_reproducible",
            reason: Some("contract_unsupported".into()),
            expected_slice_id: receipt.result.slice_id.clone(),
            replayed_slice_id: None,
            expected_supplement_id: receipt.supplement.supplement_id.clone(),
            replayed_supplement_id: None,
            injection_status: "unknown",
        });
    }
    let (Some(project_id), Some(revision), Some(snapshot_id), Some(query)) = (
        &receipt.result.project_id,
        &receipt.result.revision,
        &receipt.result.snapshot_id,
        &receipt.result.query,
    ) else {
        return Ok(VerifyReport {
            status: "not_reproducible",
            reason: Some("receipt is missing reproducible pin or query inputs".into()),
            expected_slice_id: receipt.result.slice_id.clone(),
            replayed_slice_id: None,
            expected_supplement_id: receipt.supplement.supplement_id.clone(),
            replayed_supplement_id: None,
            injection_status: "unknown",
        });
    };
    let pin = Pin {
        version: PIN_VERSION,
        project_id: project_id.clone(),
        revision: revision.clone(),
        snapshot_id: snapshot_id.clone(),
    };
    let replayed = resolve(
        state,
        &ResolveOptions {
            query_json: canonical_json(&query.canonical_value()),
            explicit_pin: Some(serde_json::to_string(&pin)?),
            repo_for_pin: None,
            session: None,
            turn: None,
            harness: None,
            observed_slice: observed_slice.map(<[u8]>::to_vec),
            write_receipt: false,
        },
    )?;
    let inj = injection_status(replayed.receipt.result.slice_id.as_deref(), observed_slice);
    if replayed.receipt.observation.outcome != receipt.observation.outcome {
        return Ok(VerifyReport {
            status: "not_reproducible",
            reason: Some(
                replayed
                    .receipt
                    .observation
                    .reason
                    .unwrap_or(replayed.receipt.observation.outcome),
            ),
            expected_slice_id: receipt.result.slice_id.clone(),
            replayed_slice_id: replayed.receipt.result.slice_id,
            expected_supplement_id: receipt.supplement.supplement_id.clone(),
            replayed_supplement_id: replayed.receipt.supplement.supplement_id,
            injection_status: inj,
        });
    }
    let slice_match = replayed.receipt.result.slice_id == receipt.result.slice_id;
    let supp_match = replayed.receipt.supplement.supplement_id == receipt.supplement.supplement_id;
    if slice_match && supp_match {
        Ok(VerifyReport {
            status: "match",
            reason: None,
            expected_slice_id: receipt.result.slice_id.clone(),
            replayed_slice_id: replayed.receipt.result.slice_id,
            expected_supplement_id: receipt.supplement.supplement_id.clone(),
            replayed_supplement_id: replayed.receipt.supplement.supplement_id,
            injection_status: inj,
        })
    } else {
        Ok(VerifyReport {
            status: "mismatch",
            reason: Some("determinism_fault".into()),
            expected_slice_id: receipt.result.slice_id.clone(),
            replayed_slice_id: replayed.receipt.result.slice_id,
            expected_supplement_id: receipt.supplement.supplement_id.clone(),
            replayed_supplement_id: replayed.receipt.supplement.supplement_id,
            injection_status: inj,
        })
    }
}

// ------------------------------------------------------------------ diff

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentChange {
    pub path: String,
    pub left_blob_id: Option<String>,
    pub right_blob_id: Option<String>,
    pub left_doc_sha256: Option<String>,
    pub right_doc_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffReport {
    pub first_difference: &'static str,
    pub determinism_fault: bool,
    pub left_outcome: String,
    pub right_outcome: String,
    pub changed_documents: Vec<DocumentChange>,
    pub changed_chunks: Vec<String>,
}

/// Compare two receipts without reading any documents. Accepts old contract
/// versions per owner decision #4.
pub fn diff_receipts(left: &Receipt, right: &Receipt) -> DiffReport {
    let first_difference = if left.result.contract_version != right.result.contract_version {
        "contract"
    } else if left.result.snapshot_id != right.result.snapshot_id
        || left.result.revision != right.result.revision
        || left.result.project_id != right.result.project_id
        || left.result.canonical_repo != right.result.canonical_repo
    {
        "snapshot"
    } else if left.result.query_id != right.result.query_id {
        "query"
    } else if left.supplement.ranking != right.supplement.ranking
        || left.supplement.ranking_id != right.supplement.ranking_id
    {
        "ranking"
    } else if left.result.slice_id != right.result.slice_id
        || left.supplement.supplement_id != right.supplement.supplement_id
    {
        "determinism_fault"
    } else {
        "none"
    };
    let mut left_docs: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    for chunk in &left.result.included_chunks {
        left_docs.insert(&chunk.path, (&chunk.blob_id, &chunk.doc_sha256));
    }
    let mut right_docs: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    for chunk in &right.result.included_chunks {
        right_docs.insert(&chunk.path, (&chunk.blob_id, &chunk.doc_sha256));
    }
    let all_paths: BTreeSet<&str> = left_docs.keys().chain(right_docs.keys()).copied().collect();
    let mut changed_documents = Vec::new();
    for path in all_paths {
        let l = left_docs.get(path).copied();
        let r = right_docs.get(path).copied();
        if l != r {
            changed_documents.push(DocumentChange {
                path: path.to_owned(),
                left_blob_id: l.map(|(blob, _)| blob.to_owned()),
                right_blob_id: r.map(|(blob, _)| blob.to_owned()),
                left_doc_sha256: l.map(|(_, hash)| hash.to_owned()),
                right_doc_sha256: r.map(|(_, hash)| hash.to_owned()),
            });
        }
    }
    let left_chunks: BTreeSet<&str> = left
        .result
        .included_chunks
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    let right_chunks: BTreeSet<&str> = right
        .result
        .included_chunks
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    let changed_chunks: Vec<String> = left_chunks
        .symmetric_difference(&right_chunks)
        .map(|id| (*id).to_owned())
        .collect();
    DiffReport {
        first_difference,
        determinism_fault: first_difference == "determinism_fault",
        left_outcome: left.observation.outcome.clone(),
        right_outcome: right.observation.outcome.clone(),
        changed_documents,
        changed_chunks,
    }
}

// ------------------------------------------------------------------ status

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPinGroup {
    pub revision: String,
    pub snapshot_id: String,
    pub sessions: Vec<String>,
    pub freshness: FreshnessReport,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectStatus {
    pub project_id: String,
    pub split: bool,
    pub pins: Vec<SessionPinGroup>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReport {
    pub projects: Vec<ProjectStatus>,
    /// Remote machines are never inferred to be consistent.
    pub machines: &'static str,
}

pub fn local_status(state: &Path, project_filter: Option<&str>) -> Result<StatusReport> {
    let store = store::load(state)?;
    let dir = receipts_dir(state);
    // project_id -> ((revision, snapshot_id) -> (sessions, latest_docs))
    type PinKey = (String, String);
    type PinGroupState = (BTreeSet<String>, BTreeMap<String, String>);
    let mut grouped: BTreeMap<String, BTreeMap<PinKey, PinGroupState>> = BTreeMap::new();
    if dir.is_dir() {
        let mut paths: Vec<PathBuf> = fs::read_dir(&dir)?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        paths.sort();
        for path in paths {
            let Ok(receipt) = load_receipt(&path) else {
                continue;
            };
            let (Some(project_id), Some(revision), Some(snapshot_id)) = (
                receipt.result.project_id,
                receipt.result.revision,
                receipt.result.snapshot_id,
            ) else {
                continue;
            };
            if let Some(filter) = project_filter
                && filter != project_id
            {
                continue;
            }
            let session_label = receipt
                .observation
                .session
                .unwrap_or_else(|| "default".into());
            let entry = grouped
                .entry(project_id)
                .or_default()
                .entry((revision, snapshot_id))
                .or_default();
            entry.0.insert(session_label);
            for chunk in receipt.result.included_chunks {
                entry.1.insert(chunk.path, chunk.blob_id);
            }
        }
    }
    let mut projects = Vec::new();
    for (project_id, pins_map) in grouped {
        let split = pins_map.len() > 1;
        let mut pins = Vec::new();
        for ((revision, snapshot_id), (sessions, docs)) in pins_map {
            let freshness = match store.hubs.get(&project_id) {
                Some(grant) => {
                    let mut git = GitReader::default();
                    let pairs: Vec<(String, String)> = docs.into_iter().collect();
                    compute_freshness(&mut git, Path::new(&grant.hub_checkout), &revision, &pairs)
                }
                None => FreshnessReport {
                    status: "unknown".into(),
                    observed_unix: store::now(),
                    default_branch_revision: None,
                    selected_changed: None,
                },
            };
            pins.push(SessionPinGroup {
                revision,
                snapshot_id,
                sessions: sessions.into_iter().collect(),
                freshness,
            });
        }
        projects.push(ProjectStatus {
            project_id,
            split,
            pins,
        });
    }
    Ok(StatusReport {
        projects,
        machines: "not_checked",
    })
}

// ------------------------------------------------------------------ JSON helpers for CLI

pub fn read_query_file(path: &Path) -> Result<String> {
    local_file::read_text(path, MAX_QUERY_BYTES)
}

pub fn read_pin_file(path: &Path) -> Result<String> {
    local_file::read_text(path, MAX_PIN_BYTES)
}

pub fn read_observed_slice(path: &Path) -> Result<Vec<u8>> {
    let file = local_file::open_regular(path, fs::OpenOptions::new().read(true))?;
    Ok(crate::input::read_bounded(file, DOCUMENT_BYTES * 2)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_keys_deterministically() {
        let a = json!({"z": 1, "a": {"d": true, "b": [2, 1]}, "m": "x"});
        let b = json!({"m": "x", "a": {"b": [2, 1], "d": true}, "z": 1});
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_eq!(
            canonical_json(&a),
            r#"{"a":{"b":[2,1],"d":true},"m":"x","z":1}"#
        );
    }

    #[test]
    fn glob_matches_strictly_and_rejects_unsupported_syntax() {
        let g = Glob::compile("docs/specs/**/*.md").unwrap_or_else(|_| unreachable!());
        assert!(g.matches("docs/specs/a.md"));
        assert!(g.matches("docs/specs/messaging/retry.md"));
        assert!(g.matches("docs/specs/a/b/c.md"));
        assert!(!g.matches("docs/spec/a.md"));
        assert!(!g.matches("docs/specs/a.txt"));

        let s = Glob::compile("adr/*queue*.md").unwrap_or_else(|_| unreachable!());
        assert!(s.matches("adr/0007-queue.md"));
        assert!(!s.matches("adr/sub/0007-queue.md"));

        let q = Glob::compile("docs/0?.md").unwrap_or_else(|_| unreachable!());
        assert!(q.matches("docs/01.md"));
        assert!(!q.matches("docs/0/.md"));

        for bad in [
            "",
            "/abs.md",
            "docs/../secret.md",
            "docs/[ab].md",
            "docs/{a,b}.md",
            "docs/a**b.md",
            "docs\\a.md",
            "docs//a.md",
        ] {
            assert_eq!(
                Glob::compile(bad).map_err(|e| e.outcome),
                Err("invalid_query"),
                "pattern {bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn markdown_chunking_ignores_fenced_headings() {
        let doc = "# One\nintro\n```md\n# Not a heading\n## Also not\n```\n## Two\nbody\n";
        let ranges = chunk_ranges("doc.md", doc.as_bytes());
        assert_eq!(ranges.len(), 2);
        assert_eq!(
            &doc[ranges[0].0..ranges[0].1],
            "# One\nintro\n```md\n# Not a heading\n## Also not\n```\n"
        );
        assert_eq!(&doc[ranges[1].0..ranges[1].1], "## Two\nbody\n");
    }

    #[test]
    fn query_id_ignores_unordered_field_order_and_respects_paths_order() {
        let q1 = canonicalize_query(&QueryInput {
            paths: Some(vec!["a.md".into(), "b.md".into()]),
            scopes: Some(vec!["specs".into(), "decisions".into()]),
            tags: Some(vec!["z".into(), "a".into()]),
            follow_links: None,
            max_tokens: None,
            contract_version: None,
        })
        .unwrap_or_else(|_| unreachable!())
        .0;
        let q2 = canonicalize_query(&QueryInput {
            paths: Some(vec!["a.md".into(), "b.md".into()]),
            scopes: Some(vec!["decisions".into(), "specs".into()]),
            tags: Some(vec!["a".into(), "z".into()]),
            follow_links: Some(0),
            max_tokens: Some(4000),
            contract_version: Some(1),
        })
        .unwrap_or_else(|_| unreachable!())
        .0;
        assert_eq!(q1.query_id(), q2.query_id());

        let q3 = canonicalize_query(&QueryInput {
            paths: Some(vec!["b.md".into(), "a.md".into()]),
            scopes: Some(vec!["decisions".into(), "specs".into()]),
            tags: Some(vec!["a".into(), "z".into()]),
            follow_links: Some(0),
            max_tokens: Some(4000),
            contract_version: Some(1),
        })
        .unwrap_or_else(|_| unreachable!())
        .0;
        assert_ne!(q1.query_id(), q3.query_id());
    }
}
