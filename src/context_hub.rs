//! Spec 47: Context Hub v1. A committed `context-hub.yaml` declares a project's
//! identity and entry points. Declaring is not consent: this module validates
//! committed Git objects offline, previews discovery read-only, and keeps
//! operator-owned grants separate from what a repository claims.
pub mod cli;
pub mod discovery;
pub mod identity;
pub mod retrieval;
pub mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use yaml_rust2::parser::{Event, Parser};
use yaml_rust2::scanner::TScalarStyle;

pub use identity::{RepoIdentity, canonical_repo};

pub const MANIFEST: &str = "context-hub.yaml";
const MANIFEST_BYTES: usize = 64 * 1024;
/// The bounded Git reader keeps at most 1 MiB of output.
pub(crate) const DOCUMENT_BYTES: usize = 1024 * 1024;
const YAML_EVENTS: usize = 16 * 1024;
const YAML_DEPTH: usize = 16;
const MEMBERS: usize = 64;
const DIRECTORY_DOCUMENTS: usize = 64;
const LINK_ISSUES: usize = 64;
const SYMLINK_HOPS: usize = 8;

/// Context health never describes code or build health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextHealth {
    Valid,
    Broken,
    AccessLost,
    Unreachable,
    NotChecked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Hub,
    Member,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Overview,
    Decisions,
    Specs,
    Runbooks,
}

impl Role {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "overview" => Self::Overview,
            "decisions" => Self::Decisions,
            "specs" => Self::Specs,
            "runbooks" => Self::Runbooks,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Decisions => "decisions",
            Self::Specs => "specs",
            Self::Runbooks => "runbooks",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberRef {
    pub repo: String,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

/// A parsed manifest. It is a claim, not a grant.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub version: u64,
    pub kind: Kind,
    pub project_id: String,
    pub name: Option<String>,
    pub canonical_repo: Option<String>,
    pub entry_points: BTreeMap<Role, String>,
    pub members: Vec<MemberRef>,
    pub hub: Option<String>,
    pub extensions: bool,
    /// Raw `extensions["keel.context"]` payload for Spec 56 retrieval.
    #[serde(skip)]
    pub(crate) keel_context: Option<Value>,
}

impl Manifest {
    /// Canonical key of the hub this manifest names: itself for a hub, its pointer for a member.
    pub fn hub_key(&self) -> Option<String> {
        let url = match self.kind {
            Kind::Hub => self.canonical_repo.as_deref(),
            Kind::Member => self.hub.as_deref(),
        }?;
        canonical_repo(url).key().map(str::to_owned)
    }

    pub fn member_keys(&self) -> BTreeSet<String> {
        self.members
            .iter()
            .filter_map(|member| canonical_repo(&member.repo).key().map(str::to_owned))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Issue {
    pub code: &'static str,
    pub field: String,
    pub message: String,
}

fn issue(code: &'static str, field: impl Into<String>, message: impl Into<String>) -> Issue {
    Issue {
        code,
        field: field.into(),
        message: message.into(),
    }
}

// ------------------------------------------------------------------ format

/// Parse one manifest. Every violation is reported, not only the first.
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, Vec<Issue>> {
    if bytes.len() > MANIFEST_BYTES {
        return Err(vec![issue(
            "too_large",
            "",
            format!("{MANIFEST} exceeds {MANIFEST_BYTES} bytes"),
        )]);
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Err(vec![issue(
            "not_utf8",
            "",
            format!("{MANIFEST} must be UTF-8"),
        )]);
    };
    let value = json_compatible_yaml(text).map_err(|found| vec![found])?;
    manifest_from_value(&value)
}

/// Read YAML as JSON. Duplicate keys at any depth, non-string keys, anchors,
/// aliases, tags, multiple documents and non-finite numbers are rejected.
pub fn json_compatible_yaml(text: &str) -> Result<Value, Issue> {
    enum Frame {
        Map(Map<String, Value>, Option<String>, String),
        Seq(Vec<Value>, String),
    }
    fn place(
        stack: &mut [Frame],
        root: &mut Option<Value>,
        value: Value,
        line: usize,
    ) -> Result<(), Issue> {
        match stack.last_mut() {
            None => *root = Some(value),
            Some(Frame::Seq(items, _)) => items.push(value),
            Some(Frame::Map(map, pending, path)) => match pending.take() {
                Some(key) => {
                    map.insert(key, value);
                }
                None => {
                    let Value::String(key) = value else {
                        return Err(issue(
                            "invalid_type",
                            path.clone(),
                            format!("mapping keys must be strings (line {line})"),
                        ));
                    };
                    if map.contains_key(&key) {
                        let field = if path.is_empty() {
                            key
                        } else {
                            format!("{path}.{key}")
                        };
                        return Err(issue(
                            "duplicate_key",
                            field,
                            format!("duplicate mapping key at line {line}"),
                        ));
                    }
                    *pending = Some(key);
                }
            },
        }
        Ok(())
    }
    fn child_path(stack: &[Frame]) -> String {
        match stack.last() {
            None => String::new(),
            Some(Frame::Map(_, Some(key), path)) if path.is_empty() => key.clone(),
            Some(Frame::Map(_, Some(key), path)) => format!("{path}.{key}"),
            Some(Frame::Map(_, None, path)) => path.clone(),
            Some(Frame::Seq(items, path)) => format!("{path}[{}]", items.len()),
        }
    }
    let invalid =
        |line: usize, message: &str| issue("invalid_yaml", "", format!("{message} at line {line}"));
    let mut parser = Parser::new_from_str(text);
    let mut stack: Vec<Frame> = Vec::new();
    let mut root = None;
    let mut documents = 0;
    for _ in 0..YAML_EVENTS {
        let (event, mark) = parser
            .next_token()
            .map_err(|error| invalid(error.marker().line(), "invalid YAML syntax"))?;
        let line = mark.line();
        match event {
            Event::StreamEnd => {
                return root.ok_or_else(|| issue("invalid_type", "", "manifest is empty"));
            }
            Event::DocumentStart => {
                documents += 1;
                if documents > 1 {
                    return Err(invalid(line, "only one YAML document is allowed"));
                }
            }
            Event::Alias(_) => return Err(invalid(line, "YAML aliases are not JSON-compatible")),
            Event::Scalar(_, _, anchor, tag)
            | Event::MappingStart(anchor, tag)
            | Event::SequenceStart(anchor, tag)
                if anchor != 0 || tag.is_some() =>
            {
                return Err(invalid(
                    line,
                    "YAML anchors and tags are not JSON-compatible",
                ));
            }
            Event::Scalar(text, style, _, _) => {
                let path = child_path(&stack);
                let value = scalar(&text, style).ok_or_else(|| {
                    issue(
                        "invalid_type",
                        path,
                        format!("value at line {line} is not a JSON-compatible scalar"),
                    )
                })?;
                place(&mut stack, &mut root, value, line)?;
            }
            Event::MappingStart(..) | Event::SequenceStart(..) => {
                if stack.len() >= YAML_DEPTH {
                    return Err(invalid(line, "nesting is too deep"));
                }
                let path = child_path(&stack);
                stack.push(if matches!(event, Event::MappingStart(..)) {
                    Frame::Map(Map::new(), None, path)
                } else {
                    Frame::Seq(Vec::new(), path)
                });
            }
            Event::MappingEnd | Event::SequenceEnd => {
                let value = match stack.pop() {
                    Some(Frame::Map(map, _, _)) => Value::Object(map),
                    Some(Frame::Seq(items, _)) => Value::Array(items),
                    None => return Err(invalid(line, "unbalanced YAML")),
                };
                place(&mut stack, &mut root, value, line)?;
            }
            _ => (),
        }
    }
    Err(issue("too_large", "", "manifest has too many YAML events"))
}

/// YAML 1.2 core schema restricted to values JSON can represent.
fn scalar(text: &str, style: TScalarStyle) -> Option<Value> {
    if style != TScalarStyle::Plain {
        return Some(Value::String(text.to_owned()));
    }
    match text {
        "" | "~" | "null" | "Null" | "NULL" => return Some(Value::Null),
        "true" | "True" | "TRUE" => return Some(Value::Bool(true)),
        "false" | "False" | "FALSE" => return Some(Value::Bool(false)),
        _ => (),
    }
    let unsigned = text
        .strip_prefix(['-', '+'])
        .unwrap_or(text)
        .to_ascii_lowercase();
    // Non-finite, hexadecimal and octal numbers have no JSON form.
    if matches!(unsigned.as_str(), ".inf" | ".nan")
        || unsigned.starts_with("0x")
        || unsigned.starts_with("0o")
    {
        return None;
    }
    let numeric = unsigned.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && unsigned.bytes().any(|b| b.is_ascii_digit())
        && unsigned
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'-' | b'+'));
    if numeric {
        if let Ok(int) = text.parse::<i64>() {
            return Some(Value::Number(int.into()));
        }
        if let Ok(float) = text.parse::<f64>() {
            return Number::from_f64(float).map(Value::Number);
        }
    }
    Some(Value::String(text.to_owned()))
}

const HUB_KEYS: [&str; 8] = [
    "version",
    "kind",
    "projectId",
    "name",
    "canonicalRepo",
    "entryPoints",
    "members",
    "extensions",
];
const MEMBER_KEYS: [&str; 5] = ["version", "kind", "projectId", "hub", "extensions"];

fn manifest_from_value(value: &Value) -> Result<Manifest, Vec<Issue>> {
    let Some(root) = value.as_object() else {
        return Err(vec![issue(
            "invalid_type",
            "",
            "manifest must be a mapping",
        )]);
    };
    let mut issues = Vec::new();
    let version = match root.get("version") {
        None => {
            return Err(vec![issue(
                "missing_field",
                "version",
                "version is required",
            )]);
        }
        Some(Value::Number(number)) if number.as_u64() == Some(1) => 1,
        Some(Value::Number(_)) => {
            return Err(vec![issue(
                "unsupported_version",
                "version",
                "only Context Hub version 1 is supported",
            )]);
        }
        Some(_) => {
            return Err(vec![issue(
                "invalid_type",
                "version",
                "version must be the integer 1",
            )]);
        }
    };
    let kind = match root.get("kind").and_then(Value::as_str) {
        Some("hub") => Kind::Hub,
        Some("member") => Kind::Member,
        Some(_) => {
            return Err(vec![issue(
                "invalid_value",
                "kind",
                "kind must be hub or member",
            )]);
        }
        None => return Err(vec![issue("missing_field", "kind", "kind is required")]),
    };
    let allowed: &[&str] = match kind {
        Kind::Hub => &HUB_KEYS,
        Kind::Member => &MEMBER_KEYS,
    };
    for key in root.keys().filter(|key| !allowed.contains(&key.as_str())) {
        issues.push(issue(
            "unknown_key",
            key.clone(),
            "unknown core key; use extensions for metadata",
        ));
    }
    let project_id = match root.get("projectId").and_then(Value::as_str) {
        Some(id) if valid_uuid(id) => id.to_ascii_lowercase(),
        Some(_) => {
            issues.push(issue(
                "invalid_uuid",
                "projectId",
                "projectId must be a non-nil UUID",
            ));
            String::new()
        }
        None => {
            let code = if root.contains_key("projectId") {
                "invalid_uuid"
            } else {
                "missing_field"
            };
            issues.push(issue(code, "projectId", "projectId must be a UUID string"));
            String::new()
        }
    };
    let text = |field: &str, issues: &mut Vec<Issue>, required: bool| -> Option<String> {
        match root.get(field) {
            Some(Value::String(text))
                if !text.trim().is_empty()
                    && text.len() <= 256
                    && !text.chars().any(char::is_control) =>
            {
                Some(text.clone())
            }
            Some(_) => {
                issues.push(issue(
                    "invalid_type",
                    field,
                    format!("{field} must be a short single-line string"),
                ));
                None
            }
            None if required => {
                issues.push(issue(
                    "missing_field",
                    field,
                    format!(
                        "{field} is required for kind {}",
                        if kind == Kind::Hub { "hub" } else { "member" }
                    ),
                ));
                None
            }
            None => None,
        }
    };
    let repo_field = |field: &str, url: Option<String>, issues: &mut Vec<Issue>| {
        if let Some(url) = &url {
            check_repo(field, url, issues);
        }
        url
    };
    let mut manifest = Manifest {
        version,
        kind,
        project_id,
        name: None,
        canonical_repo: None,
        entry_points: BTreeMap::new(),
        members: Vec::new(),
        hub: None,
        extensions: false,
        keel_context: None,
    };
    match kind {
        Kind::Hub => {
            manifest.name = text("name", &mut issues, true);
            manifest.canonical_repo = repo_field(
                "canonicalRepo",
                text("canonicalRepo", &mut issues, true),
                &mut issues,
            );
            manifest.entry_points = entry_points(root.get("entryPoints"), &mut issues);
            manifest.members = members(
                root.get("members"),
                manifest.hub_key().as_deref(),
                &mut issues,
            );
        }
        Kind::Member => {
            manifest.hub = repo_field("hub", text("hub", &mut issues, true), &mut issues);
        }
    }
    if let Some(extensions) = root.get("extensions") {
        manifest.extensions = true;
        match extensions.as_object() {
            Some(map) => {
                for key in map.keys().filter(|key| !namespaced(key)) {
                    issues.push(issue(
                        "invalid_extension",
                        format!("extensions.{key}"),
                        "extension keys must be namespaced, for example org.example.tool",
                    ));
                }
                manifest.keel_context = map.get("keel.context").cloned();
            }
            None => issues.push(issue(
                "invalid_type",
                "extensions",
                "extensions must be a mapping",
            )),
        }
    }
    if issues.is_empty() {
        Ok(manifest)
    } else {
        Err(issues)
    }
}

fn check_repo(field: &str, url: &str, issues: &mut Vec<Issue>) {
    match canonical_repo(url) {
        RepoIdentity::Canonical { .. } => (),
        RepoIdentity::Ambiguous { host } => issues.push(issue(
            "ambiguous_repo",
            field,
            format!("host {host} looks like an SSH alias or relay; commit an ordinary HTTPS or SSH URL and link local checkouts explicitly"),
        )),
        RepoIdentity::Invalid { reason } => issues.push(issue("invalid_repo", field, reason)),
    }
}

fn entry_points(value: Option<&Value>, issues: &mut Vec<Issue>) -> BTreeMap<Role, String> {
    let mut roles = BTreeMap::new();
    let Some(value) = value else {
        issues.push(issue(
            "missing_field",
            "entryPoints.overview",
            "a hub requires entryPoints.overview",
        ));
        return roles;
    };
    let Some(map) = value.as_object() else {
        issues.push(issue(
            "invalid_type",
            "entryPoints",
            "entryPoints must be a mapping",
        ));
        return roles;
    };
    for (key, path) in map {
        let field = format!("entryPoints.{key}");
        let Some(role) = Role::parse(key) else {
            issues.push(issue(
                "unknown_key",
                field,
                "known roles are overview, decisions, specs and runbooks",
            ));
            continue;
        };
        match path.as_str() {
            Some(path) => match repo_relative(path) {
                Ok(clean) => {
                    roles.insert(role, clean);
                }
                Err((code, message)) => issues.push(issue(code, field, message)),
            },
            None => issues.push(issue(
                "invalid_type",
                field,
                "entry points are repository-relative paths",
            )),
        }
    }
    if !roles.contains_key(&Role::Overview)
        && !issues
            .iter()
            .any(|found| found.field == "entryPoints.overview")
    {
        issues.push(issue(
            "missing_field",
            "entryPoints.overview",
            "a hub requires entryPoints.overview",
        ));
    }
    roles
}

fn members(value: Option<&Value>, hub: Option<&str>, issues: &mut Vec<Issue>) -> Vec<MemberRef> {
    let Some(value) = value else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        issues.push(issue("invalid_type", "members", "members must be a list"));
        return Vec::new();
    };
    if items.len() > MEMBERS {
        issues.push(issue(
            "too_large",
            "members",
            format!("at most {MEMBERS} members"),
        ));
        return Vec::new();
    }
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let field = format!("members[{index}]");
        let Some(map) = item.as_object() else {
            issues.push(issue(
                "invalid_type",
                field,
                "each member is a mapping with repo and optional ref",
            ));
            continue;
        };
        for key in map
            .keys()
            .filter(|key| !matches!(key.as_str(), "repo" | "ref"))
        {
            issues.push(issue(
                "unknown_key",
                format!("{field}.{key}"),
                "members accept repo and ref",
            ));
        }
        let Some(repo) = map.get("repo").and_then(Value::as_str) else {
            issues.push(issue(
                "missing_field",
                format!("{field}.repo"),
                "member repo is required",
            ));
            continue;
        };
        let before = issues.len();
        check_repo(&format!("{field}.repo"), repo, issues);
        let reference = match map.get("ref") {
            None => None,
            Some(Value::String(name)) if valid_ref(name) => Some(name.clone()),
            Some(_) => {
                issues.push(issue(
                    "invalid_value",
                    format!("{field}.ref"),
                    "ref must be a plain branch, tag or commit name",
                ));
                None
            }
        };
        if let Some(key) = canonical_repo(repo).key() {
            if Some(key) == hub {
                issues.push(issue(
                    "duplicate_member",
                    format!("{field}.repo"),
                    "the hub repository is implicit; do not list it",
                ));
            } else if !seen.insert(key.to_owned()) {
                issues.push(issue(
                    "duplicate_member",
                    format!("{field}.repo"),
                    "repository is listed twice",
                ));
            }
        }
        if issues.len() == before {
            found.push(MemberRef {
                repo: repo.to_owned(),
                reference,
            });
        }
    }
    found
}

pub fn valid_uuid(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    groups.iter().map(|group| group.len()).eq([8, 4, 4, 4, 12])
        && groups
            .iter()
            .all(|group| group.bytes().all(|b| b.is_ascii_hexdigit()))
        && id.bytes().any(|b| b.is_ascii_hexdigit() && b != b'0')
}

pub(crate) fn valid_ref(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with(['-', '/', '.'])
        && !name.ends_with(['/', '.'])
        && !name.contains("..")
        && !name.contains("//")
        && !name.ends_with(".lock")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
}

fn namespaced(key: &str) -> bool {
    key.len() <= 128
        && key.split('.').count() >= 2
        && key.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
}

/// Lexically normalize a repository-relative path. `""` is the repository root.
pub(crate) fn repo_relative(path: &str) -> Result<String, (&'static str, String)> {
    if path.starts_with(['/', '\\']) || path.contains('\\') || path.get(1..2) == Some(":") {
        return Err((
            "absolute_path",
            format!("{path} must be repository-relative"),
        ));
    }
    if path.is_empty() || path.chars().any(char::is_control) || path.len() > 1024 {
        return Err((
            "invalid_value",
            "path must be a non-empty single-line string".into(),
        ));
    }
    normalize("", path).ok_or_else(|| ("path_escape", format!("{path} leaves the repository")))
}

/// Join `relative` onto repository directory `base`; `None` when it escapes the root.
pub(crate) fn normalize(base: &str, relative: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();
    for part in relative.split('/') {
        match part {
            "" | "." => (),
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

pub(crate) fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

// ------------------------------------------------------------------ git

/// Evidence that inspection stayed local. Only object-reading subcommands can run,
/// and the shared runner disables every transport protocol.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Audit {
    pub git_commands: BTreeMap<String, usize>,
    pub manifests_read: usize,
    /// Documents read per repository path while validating links.
    pub documents_read: BTreeMap<String, usize>,
    pub network_operations: usize,
    pub fetches: usize,
    pub clones: usize,
    pub indexed_documents: usize,
}

const READ_COMMANDS: [&str; 4] = ["rev-parse", "ls-tree", "cat-file", "config"];

#[derive(Clone, Debug)]
pub(crate) struct TreeEntry {
    pub(crate) mode: String,
    pub(crate) kind: String,
    pub(crate) oid: String,
}

#[derive(Clone, Debug)]
pub(crate) struct SizedTreeEntry {
    pub(crate) mode: String,
    pub(crate) kind: String,
    pub(crate) oid: String,
    pub(crate) size: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Directory,
}

/// A tracked path, its kind and its blob, or why it is unusable.
type Resolved = Result<(String, EntryKind, Option<String>), (&'static str, String)>;
/// A peer's resolved revision and its root manifest, when declared.
type PeerManifest = (String, Option<Result<Manifest, Vec<Issue>>>);

#[derive(Default)]
pub(crate) struct GitReader {
    pub(crate) audit: Audit,
    trees: BTreeMap<(PathBuf, String, String), Option<BTreeMap<String, TreeEntry>>>,
}

impl GitReader {
    fn run(&mut self, repo: &Path, args: &[&str]) -> Result<Option<Vec<u8>>> {
        let command = args.first().copied().unwrap_or_default();
        ensure!(
            READ_COMMANDS.contains(&command),
            "context hub inspection may not run git {command}"
        );
        *self
            .audit
            .git_commands
            .entry(command.to_owned())
            .or_default() += 1;
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let done = crate::experiment::runner::git(repo, &args)?;
        Ok(done
            .status
            .is_some_and(|status| status.success())
            .then_some(done.stdout))
    }

    fn text(&mut self, repo: &Path, args: &[&str]) -> Result<Option<String>> {
        Ok(self
            .run(repo, args)?
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty()))
    }

    /// The checkout's own origin URL from local configuration.
    pub(crate) fn origin(&mut self, repo: &Path) -> Result<Option<String>> {
        self.text(repo, &["config", "--local", "--get", "remote.origin.url"])
    }

    pub(crate) fn commit(&mut self, repo: &Path, name: &str) -> Result<Option<String>> {
        let spec = format!("{name}^{{commit}}");
        let found = self.text(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &spec,
            ],
        )?;
        Ok(found.filter(|sha| sha.len() >= 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())))
    }

    /// Resolve a ref from local objects only. Without a ref, a member uses the
    /// remote default branch recorded locally, then HEAD.
    pub(crate) fn resolve(
        &mut self,
        repo: &Path,
        reference: Option<&str>,
        default_branch: bool,
    ) -> Result<Option<String>> {
        match reference {
            Some(name) => {
                ensure!(valid_ref(name), "invalid ref name");
                for candidate in [
                    format!("refs/heads/{name}"),
                    format!("refs/remotes/origin/{name}"),
                    format!("refs/tags/{name}"),
                    name.to_owned(),
                ] {
                    if let Some(sha) = self.commit(repo, &candidate)? {
                        return Ok(Some(sha));
                    }
                }
                Ok(None)
            }
            None if default_branch => match self.commit(repo, "refs/remotes/origin/HEAD")? {
                Some(sha) => Ok(Some(sha)),
                None => self.commit(repo, "HEAD"),
            },
            None => self.commit(repo, "HEAD"),
        }
    }

    pub(crate) fn listing(
        &mut self,
        repo: &Path,
        revision: &str,
        dir: &str,
    ) -> Result<Option<BTreeMap<String, TreeEntry>>> {
        let key = (repo.to_path_buf(), revision.to_owned(), dir.to_owned());
        if let Some(found) = self.trees.get(&key) {
            return Ok(found.clone());
        }
        let spec = if dir.is_empty() {
            format!("{revision}^{{tree}}")
        } else {
            format!("{revision}:{dir}")
        };
        let listing = self
            .run(repo, &["ls-tree", "-z", "--end-of-options", &spec])?
            .map(|bytes| {
                bytes
                    .split(|byte| *byte == 0)
                    .filter_map(|record| {
                        let record = std::str::from_utf8(record).ok()?;
                        let (meta, name) = record.split_once('\t')?;
                        let mut meta = meta.split(' ');
                        let entry = TreeEntry {
                            mode: meta.next()?.to_owned(),
                            kind: meta.next()?.to_owned(),
                            oid: meta.next()?.to_owned(),
                        };
                        Some((name.to_owned(), entry))
                    })
                    .collect()
            });
        self.trees.insert(key, listing.clone());
        Ok(listing)
    }

    /// List one directory with blob byte sizes without reading any blob content.
    pub(crate) fn listing_with_sizes(
        &mut self,
        repo: &Path,
        revision: &str,
        dir: &str,
    ) -> Result<Option<BTreeMap<String, SizedTreeEntry>>> {
        let spec = if dir.is_empty() {
            format!("{revision}^{{tree}}")
        } else {
            format!("{revision}:{dir}")
        };
        let listing = self
            .run(repo, &["ls-tree", "-l", "-z", "--end-of-options", &spec])?
            .map(|bytes| {
                bytes
                    .split(|byte| *byte == 0)
                    .filter_map(|record| {
                        let record = std::str::from_utf8(record).ok()?;
                        let (meta, name) = record.split_once('\t')?;
                        let mut meta = meta.split_whitespace();
                        let entry = SizedTreeEntry {
                            mode: meta.next()?.to_owned(),
                            kind: meta.next()?.to_owned(),
                            oid: meta.next()?.to_owned(),
                            size: meta.next().and_then(|value| value.parse::<u64>().ok()),
                        };
                        Some((name.to_owned(), entry))
                    })
                    .collect()
            });
        Ok(listing)
    }

    pub(crate) fn blob(&mut self, repo: &Path, oid: &str) -> Result<Option<Vec<u8>>> {
        self.run(repo, &["cat-file", "blob", oid])
    }

    /// Resolve a tracked path, following committed symlinks only while they stay inside the repository.
    pub(crate) fn resolve_path(
        &mut self,
        repo: &Path,
        revision: &str,
        path: &str,
    ) -> Result<Resolved> {
        let mut pending: Vec<String> = path
            .split('/')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect();
        pending.reverse();
        let mut done: Vec<String> = Vec::new();
        let mut hops = 0;
        while let Some(part) = pending.pop() {
            let dir = done.join("/");
            let Some(listing) = self.listing(repo, revision, &dir)? else {
                return Ok(Err((
                    "not_tracked",
                    format!("{path} is not tracked at {revision}"),
                )));
            };
            let Some(entry) = listing.get(&part).cloned() else {
                return Ok(Err((
                    "not_tracked",
                    format!("{path} is not tracked at {revision}"),
                )));
            };
            match (entry.mode.as_str(), entry.kind.as_str()) {
                ("120000", _) => {
                    hops += 1;
                    if hops > SYMLINK_HOPS {
                        return Ok(Err((
                            "symlink_loop",
                            format!("{path} has too many symlinks"),
                        )));
                    }
                    let target = self
                        .blob(repo, &entry.oid)?
                        .and_then(|bytes| String::from_utf8(bytes).ok())
                        .unwrap_or_default();
                    let rest: Vec<String> = pending.iter().rev().cloned().collect();
                    let joined = if rest.is_empty() {
                        target.clone()
                    } else {
                        format!("{target}/{}", rest.join("/"))
                    };
                    let resolved = if target.starts_with('/') {
                        None
                    } else {
                        normalize(&dir, &joined)
                    };
                    let Some(resolved) = resolved else {
                        return Ok(Err((
                            "symlink_escape",
                            format!("{path} is a symlink that resolves outside the repository"),
                        )));
                    };
                    pending = resolved
                        .split('/')
                        .filter(|p| !p.is_empty())
                        .map(str::to_owned)
                        .collect();
                    pending.reverse();
                    done.clear();
                }
                (_, "tree") => done.push(part),
                (_, "blob") if pending.is_empty() => {
                    done.push(part);
                    return Ok(Ok((done.join("/"), EntryKind::File, Some(entry.oid))));
                }
                _ => {
                    return Ok(Err((
                        "not_tracked",
                        format!("{path} is not a tracked file or directory"),
                    )));
                }
            }
        }
        Ok(Ok((done.join("/"), EntryKind::Directory, None)))
    }

    /// Committed manifest bytes, or `None` when the repository does not declare one.
    pub(crate) fn manifest(
        &mut self,
        repo: &Path,
        revision: &str,
    ) -> Result<Option<Result<Vec<u8>, Issue>>> {
        let Some(root) = self.listing(repo, revision, "")? else {
            return Ok(Some(Err(issue(
                "unreachable",
                "",
                "revision tree is unreadable",
            ))));
        };
        let Some(entry) = root.get(MANIFEST).cloned() else {
            return Ok(None);
        };
        if entry.kind != "blob" || entry.mode == "120000" {
            return Ok(Some(Err(issue(
                "not_tracked",
                MANIFEST,
                "the manifest must be a regular tracked file, not a symlink",
            ))));
        }
        self.audit.manifests_read += 1;
        Ok(Some(self.blob(repo, &entry.oid)?.ok_or_else(|| {
            issue("unreachable", MANIFEST, "manifest object is unreadable")
        })))
    }

    fn document(&mut self, repo: &Path, oid: &str) -> Result<Option<Vec<u8>>> {
        *self
            .audit
            .documents_read
            .entry(repo.display().to_string())
            .or_default() += 1;
        self.blob(repo, oid)
    }

    /// Read one approved file at an exact revision for scoped delivery.
    pub(crate) fn read_file(
        &mut self,
        repo: &Path,
        revision: &str,
        path: &str,
    ) -> Result<Result<Vec<u8>, &'static str>> {
        match self.resolve_path(repo, revision, path)? {
            Ok((_, EntryKind::File, Some(oid))) => Ok(self.blob(repo, &oid)?.ok_or("unreachable")),
            Ok(_) => Ok(Err("not_a_file")),
            Err((code, _)) => Ok(Err(code)),
        }
    }
}

// ------------------------------------------------------------------ checkouts

/// A local checkout. Its path is a location, never the repository's identity.
#[derive(Clone, Debug, Serialize)]
pub struct Checkout {
    pub path: PathBuf,
    pub remote: Option<String>,
    pub origin_identity: Option<RepoIdentity>,
    /// Canonical key from an operator-owned manual link, when one exists.
    pub linked: Option<String>,
    pub head: Option<String>,
}

impl Checkout {
    pub fn key(&self) -> Option<&str> {
        self.origin_identity
            .as_ref()
            .and_then(RepoIdentity::key)
            .or(self.linked.as_deref())
    }

    pub fn needs_link(&self) -> bool {
        self.linked.is_none()
            && matches!(self.origin_identity, Some(RepoIdentity::Ambiguous { .. }))
    }
}

/// Resolve an operator-selected location. Identity never comes from this path.
pub fn local_path(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path)
        .map_err(|_| anyhow::anyhow!("{} is not an accessible local path", path.display()))
}

pub(crate) fn is_repository(path: &Path) -> bool {
    std::fs::symlink_metadata(path.join(".git")).is_ok_and(|meta| meta.is_dir() || meta.is_file())
}

pub(crate) fn inspect_checkout(
    git: &mut GitReader,
    path: &Path,
    links: &BTreeMap<String, String>,
) -> Result<Option<Checkout>> {
    if !is_repository(path) {
        return Ok(None);
    }
    let remote = git.origin(path)?;
    Ok(Some(Checkout {
        origin_identity: remote.as_deref().map(canonical_repo),
        remote,
        linked: links.get(&path.display().to_string()).cloned(),
        head: git.resolve(path, None, false)?,
        path: path.to_path_buf(),
    }))
}

// ------------------------------------------------------------------ validation

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ManifestState {
    Declared,
    NotDeclared,
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Backlink {
    /// The member's root pointer names this hub and project.
    Declared,
    /// The member has no root pointer. Optional, so not an error.
    NotDeclared,
    /// The member's root manifest claims a different hub or project.
    Mismatch,
    /// No local checkout or ref. Keel does not fetch to find out.
    NotChecked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerStatus {
    /// Unconfirmed until the hub declares the same project and lists this repository.
    Hint,
    Confirmed,
    Mismatch,
}

#[derive(Clone, Debug, Serialize)]
pub struct EntryPointReport {
    pub role: Role,
    pub path: String,
    pub kind: Option<EntryKind>,
    pub documents_checked: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct MemberReport {
    pub repo: String,
    pub identity: Option<String>,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    pub checkouts: Vec<String>,
    pub revision: Option<String>,
    pub backlink: Backlink,
}

#[derive(Clone, Debug, Serialize)]
pub struct HubPointer {
    pub hub: String,
    pub identity: Option<String>,
    pub status: PointerStatus,
    pub hub_checkout: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ValidationReport {
    pub path: String,
    pub manifest: ManifestState,
    pub kind: Option<Kind>,
    pub project_id: Option<String>,
    pub name: Option<String>,
    pub canonical_repo: Option<String>,
    pub repo_identity: Option<String>,
    #[serde(rename = "ref")]
    pub reference: String,
    pub revision: Option<String>,
    pub manifest_sha256: Option<String>,
    pub entry_points: Vec<EntryPointReport>,
    pub members: Vec<MemberReport>,
    pub hub_pointer: Option<HubPointer>,
    pub extensions_declared: bool,
    pub issues: Vec<Issue>,
    pub notes: Vec<String>,
    pub context_health: ContextHealth,
    /// Context validation never runs or judges code; that health is reported elsewhere.
    pub code_build_health: &'static str,
    #[serde(skip)]
    pub(crate) parsed: Option<Manifest>,
}

impl ValidationReport {
    fn new(path: &Path, reference: Option<&str>) -> Self {
        Self {
            path: path.display().to_string(),
            manifest: ManifestState::NotDeclared,
            kind: None,
            project_id: None,
            name: None,
            canonical_repo: None,
            repo_identity: None,
            reference: reference.unwrap_or("HEAD").to_owned(),
            revision: None,
            manifest_sha256: None,
            entry_points: Vec::new(),
            members: Vec::new(),
            hub_pointer: None,
            extensions_declared: false,
            issues: Vec::new(),
            notes: Vec::new(),
            context_health: ContextHealth::NotChecked,
            code_build_health: "not_checked",
            parsed: None,
        }
    }

    pub fn manifest(&self) -> Option<&Manifest> {
        self.parsed.as_ref()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ValidateOptions<'a> {
    pub reference: Option<&'a str>,
    /// Local checkouts available for reciprocal checks. Never fetched or cloned.
    pub checkouts: &'a [Checkout],
}

/// Standalone offline validation of one checkout.
pub fn validate(root: &Path, options: ValidateOptions<'_>) -> Result<ValidationReport> {
    let root = local_path(root)?;
    Ok(validate_with(&mut GitReader::default(), &root, options))
}

pub(crate) fn validate_with(
    git: &mut GitReader,
    root: &Path,
    options: ValidateOptions<'_>,
) -> ValidationReport {
    let mut report = ValidationReport::new(root, options.reference);
    if let Err(error) = validate_into(git, root, options, &mut report) {
        report
            .issues
            .push(issue("unreachable", "", format!("{error:#}")));
        report.context_health = ContextHealth::Unreachable;
    }
    report
}

fn validate_into(
    git: &mut GitReader,
    root: &Path,
    options: ValidateOptions<'_>,
    report: &mut ValidationReport,
) -> Result<()> {
    let unreachable = |report: &mut ValidationReport, message: &str| {
        report.issues.push(issue("unreachable", "", message));
        report.context_health = ContextHealth::Unreachable;
    };
    if !is_repository(root) {
        unreachable(report, "not a local Git checkout");
        return Ok(());
    }
    let Some(revision) = git.resolve(root, options.reference, false)? else {
        unreachable(
            report,
            "ref does not resolve to a local commit; Keel does not fetch",
        );
        return Ok(());
    };
    report.revision = Some(revision.clone());
    let own = inspect_checkout(git, root, &BTreeMap::new())?;
    let bytes = match git.manifest(root, &revision)? {
        None => return Ok(()),
        Some(Err(found)) => {
            report.manifest = ManifestState::Invalid;
            report.issues.push(found);
            report.context_health = ContextHealth::Broken;
            return Ok(());
        }
        Some(Ok(bytes)) => bytes,
    };
    report.manifest_sha256 = Some(crate::dispatch::sha256(&bytes));
    let manifest = match parse_manifest(&bytes) {
        Ok(manifest) => manifest,
        Err(found) => {
            report.manifest = ManifestState::Invalid;
            report.issues.extend(found);
            report.context_health = ContextHealth::Broken;
            return Ok(());
        }
    };
    report.manifest = ManifestState::Declared;
    report.kind = Some(manifest.kind);
    report.project_id = Some(manifest.project_id.clone());
    report.name.clone_from(&manifest.name);
    report.canonical_repo.clone_from(&manifest.canonical_repo);
    report.extensions_declared = manifest.extensions;
    match manifest.kind {
        Kind::Hub => {
            report.repo_identity = manifest.hub_key();
            if let (Some(own), Some(key)) =
                (own.as_ref().and_then(Checkout::key), &report.repo_identity)
                && own != key
            {
                report.notes.push(format!("checkout origin {own} differs from canonicalRepo; identity follows canonicalRepo"));
            }
            check_entry_points(git, root, &revision, &manifest, report)?;
            check_members(git, &manifest, options.checkouts, report)?;
        }
        Kind::Member => {
            report.repo_identity = own.as_ref().and_then(Checkout::key).map(str::to_owned);
            let own = report.repo_identity.clone();
            check_pointer(git, &manifest, own.as_deref(), options.checkouts, report)?;
        }
    }
    report.context_health = if report.issues.is_empty() {
        ContextHealth::Valid
    } else {
        ContextHealth::Broken
    };
    report.parsed = Some(manifest);
    Ok(())
}

fn check_entry_points(
    git: &mut GitReader,
    root: &Path,
    revision: &str,
    manifest: &Manifest,
    report: &mut ValidationReport,
) -> Result<()> {
    for (role, path) in &manifest.entry_points {
        let field = format!("entryPoints.{}", role.as_str());
        let mut entry = EntryPointReport {
            role: *role,
            path: path.clone(),
            kind: None,
            documents_checked: 0,
        };
        match git.resolve_path(root, revision, path)? {
            Err((code, message)) => report.issues.push(issue(code, field, message)),
            Ok((resolved, kind, oid)) => {
                entry.kind = Some(kind);
                let documents: Vec<(String, String)> = match (kind, oid) {
                    (EntryKind::File, Some(oid)) => vec![(resolved, oid)],
                    _ => {
                        let listing = git.listing(root, revision, &resolved)?.unwrap_or_default();
                        let markdown: Vec<_> = listing
                            .into_iter()
                            .filter(|(name, entry)| {
                                entry.kind == "blob"
                                    && entry.mode != "120000"
                                    && name.ends_with(".md")
                            })
                            .map(|(name, entry)| {
                                (normalize(&resolved, &name).unwrap_or(name), entry.oid)
                            })
                            .collect();
                        if markdown.len() > DIRECTORY_DOCUMENTS {
                            report.notes.push(format!(
                                "{field}: checked the first {DIRECTORY_DOCUMENTS} Markdown files"
                            ));
                        }
                        markdown.into_iter().take(DIRECTORY_DOCUMENTS).collect()
                    }
                };
                for (document, oid) in documents {
                    if !document.ends_with(".md") {
                        continue;
                    }
                    let Some(bytes) = git.document(root, &oid)? else {
                        continue;
                    };
                    if bytes.len() > DOCUMENT_BYTES {
                        report
                            .notes
                            .push(format!("{document}: too large to check links"));
                        continue;
                    }
                    entry.documents_checked += 1;
                    check_links(
                        git,
                        root,
                        revision,
                        &document,
                        &String::from_utf8_lossy(&bytes),
                        &field,
                        report,
                    )?;
                }
            }
        }
        report.entry_points.push(entry);
    }
    Ok(())
}

fn check_links(
    git: &mut GitReader,
    root: &Path,
    revision: &str,
    document: &str,
    text: &str,
    field: &str,
    report: &mut ValidationReport,
) -> Result<()> {
    for target in markdown_links(text) {
        if report
            .issues
            .iter()
            .filter(|found| found.code == "broken_link")
            .count()
            >= LINK_ISSUES
        {
            report
                .notes
                .push("link check stopped after too many broken links".into());
            return Ok(());
        }
        let path = target.split(['#', '?']).next().unwrap_or_default();
        if path.is_empty() {
            continue;
        }
        let path = percent_decode(path);
        let resolved = if let Some(rooted) = path.strip_prefix('/') {
            normalize("", rooted)
        } else {
            normalize(parent(document), &path)
        };
        let broken = match resolved {
            None => Some("leaves the repository".to_owned()),
            Some(resolved) => match git.resolve_path(root, revision, &resolved)? {
                Ok(_) => None,
                Err((_, _)) => Some(format!(
                    "is not tracked at {}",
                    &revision[..12.min(revision.len())]
                )),
            },
        };
        if let Some(why) = broken {
            report.issues.push(issue(
                "broken_link",
                field,
                format!("{document}: link {target} {why}"),
            ));
        }
    }
    Ok(())
}

/// Local link targets from inline links and reference definitions, outside code.
pub(crate) fn markdown_links(text: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut fence: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(open) = &fence {
            if trimmed.starts_with(open.as_str()) {
                fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = Some(trimmed[..3].to_owned());
            continue;
        }
        let mut code = false;
        let visible: String = line
            .chars()
            .filter(|c| {
                if *c == '`' {
                    code = !code;
                    return false;
                }
                !code
            })
            .collect();
        if let Some(rest) = visible.trim_start().strip_prefix('[')
            && let Some((_, definition)) = rest.split_once("]:")
            && let Some(target) = definition.split_whitespace().next()
        {
            links.push(target.trim_matches(['<', '>']).to_owned());
        }
        let mut rest = visible.as_str();
        while let Some(start) = rest.find("](") {
            rest = &rest[start + 2..];
            let target = if let Some(angle) = rest.strip_prefix('<') {
                angle.split('>').next().unwrap_or_default()
            } else {
                let mut depth = 0usize;
                let end = rest
                    .char_indices()
                    .find(|(_, c)| match c {
                        '(' => {
                            depth += 1;
                            false
                        }
                        ')' if depth == 0 => true,
                        ')' => {
                            depth -= 1;
                            false
                        }
                        c => c.is_whitespace(),
                    })
                    .map_or(rest.len(), |(index, _)| index);
                &rest[..end]
            };
            links.push(target.to_owned());
        }
    }
    links.retain(|target| {
        let scheme = target.split_once(':').is_some_and(|(scheme, _)| {
            !scheme.is_empty()
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
        });
        !target.is_empty() && !target.starts_with('#') && !target.starts_with("//") && !scheme
    });
    links
}

pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = text.get(index + 1..index + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Read another checkout's root manifest at a local ref, without reading its documents.
fn peer_manifest(
    git: &mut GitReader,
    checkout: &Path,
    reference: Option<&str>,
) -> Result<Option<PeerManifest>> {
    let Some(revision) = git.resolve(checkout, reference, true)? else {
        return Ok(None);
    };
    let manifest = match git.manifest(checkout, &revision)? {
        None => None,
        Some(Err(found)) => Some(Err(vec![found])),
        Some(Ok(bytes)) => Some(parse_manifest(&bytes)),
    };
    Ok(Some((revision, manifest)))
}

fn check_members(
    git: &mut GitReader,
    manifest: &Manifest,
    checkouts: &[Checkout],
    report: &mut ValidationReport,
) -> Result<()> {
    let hub_key = manifest.hub_key();
    for (index, member) in manifest.members.iter().enumerate() {
        let key = canonical_repo(&member.repo).key().map(str::to_owned);
        let local: Vec<&Checkout> = checkouts
            .iter()
            .filter(|checkout| key.is_some() && checkout.key() == key.as_deref())
            .collect();
        let mut row = MemberReport {
            repo: member.repo.clone(),
            identity: key.clone(),
            reference: member.reference.clone(),
            checkouts: local
                .iter()
                .map(|checkout| checkout.path.display().to_string())
                .collect(),
            revision: None,
            backlink: Backlink::NotChecked,
        };
        for checkout in local {
            let Some((revision, found)) =
                peer_manifest(git, &checkout.path, member.reference.as_deref())?
            else {
                report.notes.push(format!(
                    "{}: ref is not available locally; Keel does not fetch",
                    member.repo
                ));
                continue;
            };
            row.revision.get_or_insert(revision);
            let backlink = match found {
                None => Backlink::NotDeclared,
                Some(Ok(pointer))
                    if pointer.kind == Kind::Member
                        && pointer.project_id == manifest.project_id
                        && pointer.hub_key() == hub_key =>
                {
                    Backlink::Declared
                }
                Some(_) => Backlink::Mismatch,
            };
            if row.backlink != Backlink::Mismatch {
                row.backlink = backlink;
            }
        }
        if row.backlink == Backlink::Mismatch {
            report.issues.push(issue(
                "backlink_mismatch",
                format!("members[{index}].repo"),
                format!(
                    "{}: its root manifest names a different hub or project",
                    member.repo
                ),
            ));
        }
        report.members.push(row);
    }
    Ok(())
}

fn check_pointer(
    git: &mut GitReader,
    manifest: &Manifest,
    own: Option<&str>,
    checkouts: &[Checkout],
    report: &mut ValidationReport,
) -> Result<()> {
    let hub = manifest.hub.clone().unwrap_or_default();
    let key = manifest.hub_key();
    let mut pointer = HubPointer {
        hub,
        identity: key.clone(),
        status: PointerStatus::Hint,
        hub_checkout: None,
    };
    for checkout in checkouts
        .iter()
        .filter(|checkout| key.is_some() && checkout.key() == key.as_deref())
    {
        let Some((_, Some(Ok(declared)))) = peer_manifest(git, &checkout.path, None)? else {
            continue;
        };
        pointer.hub_checkout = Some(checkout.path.display().to_string());
        if declared.kind != Kind::Hub || declared.project_id != manifest.project_id {
            pointer.status = PointerStatus::Mismatch;
            report.issues.push(issue(
                "backlink_mismatch",
                "projectId",
                "the named hub declares a different project",
            ));
            break;
        }
        if own.is_some_and(|own| declared.member_keys().contains(own)) {
            pointer.status = PointerStatus::Confirmed;
            break;
        }
        report
            .notes
            .push("the hub does not list this repository yet; the pointer stays a hint".into());
    }
    report.hub_pointer = Some(pointer);
    Ok(())
}
