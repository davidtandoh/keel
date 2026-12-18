//! Portable profile data only. Both ends enforce the same settings and asset policy.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use keel::terminal_ws::{base64_decode, base64_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{jobs, local_file, managed_fs, ops_files};

const FILE_LIMIT: usize = 2 * 1024 * 1024;
pub const BATCH_BUDGET: usize = 4 * 1024 * 1024;
// The sorted listing is bounded independently of the number of RPCs.
const DIRECTORY_LIMIT: usize = 65_536;
const ENTRY_LIMIT: usize = 4096;
const MAX_DEPTH: usize = 24;
pub const REQUEST_LIMIT: usize = 8 * 1024 * 1024;
const SKILLS: &str = ".agents/skills";
const GEMINI_SKILLS: &str = ".gemini/config/skills";
const PLUGINS: &str = ".gemini/config/plugins";
const AGY: &str = ".gemini/antigravity-cli/settings.json";
const GEMINI: &str = ".gemini/config/config.json";
const CLAUDE: &str = ".claude/settings.json";
const CODEX: &str = ".codex/config.toml";
const WORKSPACES: &str = "trustedWorkspaces";

// Labels are also the only setting names eligible for display in MCP.
const DOCUMENTS: &[(&str, &str, &[&str])] = &[
    (
        AGY,
        "antigravity",
        &["colorScheme", "model", "toolPermission", "permissions"],
    ),
    (
        GEMINI,
        "gemini",
        &[
            "plugins",
            "userSettings.plugins",
            "userSettings.permissionGrantsV2Migrated",
            "userSettings.sandboxEnabledAtV2Migration",
        ],
    ),
    (
        CLAUDE,
        "claude",
        &["model", "theme", "alwaysThinkingEnabled", "permissions"],
    ),
    (
        CODEX,
        "codex",
        &[
            "model",
            "model_reasoning_effort",
            "model_reasoning_summary",
            "model_verbosity",
            "personality",
            "theme",
        ],
    ),
];

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    settings: BTreeMap<String, Value>,
    workspaces: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    manifest: BTreeMap<PathBuf, ManifestEntry>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asset_batch: bool,
    assets: BTreeMap<PathBuf, Asset>,
    skipped: usize,
}

pub struct MissingAssets<'a> {
    entries: BTreeMap<&'a Path, &'a ManifestEntry>,
    pub skipped: usize,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum ManifestEntry {
    Directory,
    File,
    Link(PathBuf),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Asset {
    Directory,
    File { data: String, executable: bool },
    Link(PathBuf),
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diff {
    pub setting_keys: Vec<String>,
    pub trusted_workspaces_added: usize,
    pub missing_skills: Vec<String>,
    pub missing_plugins: Vec<String>,
    pub excluded_secret_paths_skipped: usize,
}

fn denied(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let s = lower.as_str();
    matches!(
        s,
        "oauth_creds.json"
            | "installation_id"
            | "remotecontrolhostname"
            | "brain"
            | "conversations"
            | "log"
            | "daemon"
            | "crashes"
            | "sidecars"
            | ".agent-kit-backups"
            | ".ds_store"
            | "auth.json"
            | "auth"
            | "apikey"
            | "api-key"
            | "privatekey"
    ) || local_file::secret_field(s)
        || s.starts_with("conversation_summaries.db")
        || ["secret", "token", "credential", ".bak"]
            .iter()
            .any(|p| s.contains(p))
        || [".key", ".pem", ".p12", "~", ".backup", ".swp"]
            .iter()
            .any(|p| s.ends_with(p))
}

// Check assignments in plain text, YAML and TOML as well as structured
// JSON keys. Keep values and matching text out of diagnostics.
fn sensitive_assignment(part: &str) -> bool {
    let Some(key) = part.strip_suffix(['=', ':']) else {
        return false;
    };
    let field = key
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\''))
        .rsplit(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
        .next();
    field.is_some_and(|name| {
        denied(name) || name.ends_with("_api_key") || name.ends_with("_password")
    })
}

fn portable_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    local_file::reject_secrets(text).is_ok()
        && ![
            "private key-----",
            "bearer ",
            "github_pat_",
            "tskey-",
            "xoxb-",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
        && !lower.split_inclusive(['=', ':']).any(sensitive_assignment)
}

fn portable_value(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields
            .iter()
            .all(|(key, v)| !denied(key) && portable_text(key) && portable_value(v)),
        Value::Array(items) => items.iter().all(portable_value),
        Value::String(text) => portable_text(text),
        _ => true,
    }
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let Some(meta) = managed_fs::regular_file(path)? else {
        return Ok(None);
    };
    ensure!(
        meta.len() <= FILE_LIMIT as u64,
        "profile file too large (limit {FILE_LIMIT} bytes)"
    );
    ensure!(meta.nlink() == 1, "refusing hard-linked profile file");
    let file = managed_fs::open_regular(path)?;
    ensure!(
        file.metadata()?.nlink() == 1,
        "refusing hard-linked profile file"
    );
    Ok(Some(ops_files::read_bounded(&file, FILE_LIMIT)?))
}

fn parse_json(bytes: &[u8]) -> Result<Value> {
    let doc: Value = serde_json::from_slice(bytes)
        .ok()
        .context("invalid harness JSON")?;
    ensure!(doc.is_object(), "expected a harness settings object");
    Ok(doc)
}

type Preferences = BTreeMap<String, toml::Spanned<toml::Value>>;

fn parse_toml(text: &str) -> Result<Preferences> {
    toml::from_str(text)
        .ok()
        .context("invalid Codex preferences")
}

fn get<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(doc, |obj, name| obj.get(name))
}

fn allowed(key: &str, value: &Value) -> bool {
    let shape = match key {
        "plugins" | "userSettings.plugins" => value.is_object(),
        "userSettings.permissionGrantsV2Migrated"
        | "userSettings.sandboxEnabledAtV2Migration"
        | "alwaysThinkingEnabled" => value.is_boolean(),
        "permissions" | "toolPermission" => !value.is_null(),
        _ => value
            .as_str()
            .is_some_and(|s| !s.chars().any(char::is_control)),
    };
    shape && portable_value(value)
}

fn workspace_path(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 4096
        && (Path::new(s).is_absolute() || s.starts_with("~/"))
        && !s.chars().any(char::is_control)
        && portable_text(s)
        && !s.starts_with("~//")
        && s.split('/')
            .enumerate()
            .all(|(index, part)| (index == 0 && part == "~") || (part != ".." && !denied(part)))
}

impl Bundle {
    pub fn capture_manifest(home: &Path) -> Result<Self> {
        let mut data = Self::default();
        for &(file, label, keys) in DOCUMENTS {
            let Some(bytes) = read(&home.join(file))? else {
                continue;
            };
            let doc = if file == CODEX {
                let prefs = parse_toml(std::str::from_utf8(&bytes)?)?;
                let mut selected = json!({});
                for &key in keys {
                    if let Some(value) = prefs.get(key).and_then(|v| v.get_ref().as_str()) {
                        selected[key] = json!(value);
                    }
                }
                selected
            } else {
                parse_json(&bytes)?
            };
            for group in [&doc, &doc["userSettings"]] {
                if let Some(fields) = group.as_object() {
                    data.skipped += fields.keys().filter(|k| denied(k)).count();
                }
            }
            if file == AGY
                && let Some(paths) = doc.get(WORKSPACES)
            {
                let paths = paths
                    .as_array()
                    .context("expected trustedWorkspaces array")?;
                ensure!(paths.len() <= ENTRY_LIMIT, "too many trusted workspaces");
                data.workspaces.extend(
                    paths
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|s| workspace_path(s))
                        .map(str::to_owned),
                );
            }
            for &key in keys {
                let Some(mut value) = get(&doc, key).cloned() else {
                    continue;
                };
                if key.ends_with("plugins")
                    && let Some(map) = value.as_object_mut()
                {
                    map.retain(|name, plugin| {
                        let keep = !denied(name) && portable_text(name) && portable_value(plugin);
                        if !keep {
                            data.skipped += 1;
                        }
                        keep
                    });
                }
                if allowed(key, &value) {
                    data.settings.insert(format!("{label}.{key}"), value);
                } else {
                    data.skipped += 1;
                }
            }
        }
        for root in [SKILLS, GEMINI_SKILLS, PLUGINS] {
            let entries = managed_fs::complete_entries(&home.join(root), DIRECTORY_LIMIT)?
                .context("too many top-level profile entries")?;
            for entry in entries {
                let path = Path::new(root).join(entry.file_name());
                if let Some(kind) = source_entry(home, &path)? {
                    data.manifest.insert(path, kind);
                } else {
                    data.skipped += 1;
                }
            }
        }
        Ok(data)
    }

    pub fn settings_only(&self) -> Self {
        Self {
            settings: self.settings.clone(),
            workspaces: self.workspaces.clone(),
            skipped: self.skipped,
            ..Self::default()
        }
    }

    // Never turn an untrusted peer's response into a local filesystem walk.
    pub fn missing_targets(&self, diff: &Diff) -> Result<MissingAssets<'_>> {
        let mut entries = BTreeMap::new();
        let mut select = |path: &Path| -> Result<()> {
            let (source, kind) = self
                .manifest
                .get_key_value(path)
                .context("unknown profile target")?;
            ensure!(
                source.as_os_str() == path.as_os_str(),
                "invalid profile target"
            );
            entries.insert(source.as_path(), kind);
            Ok(())
        };
        for item in &diff.missing_skills {
            let path = Path::new(item);
            ensure!(!path.starts_with(PLUGINS), "invalid missing skill");
            select(path)?;
        }
        for name in &diff.missing_plugins {
            ensure!(
                asset_name(name) && !name.contains('/'),
                "invalid missing plugin"
            );
            select(&Path::new(PLUGINS).join(name))?;
        }
        Ok(MissingAssets {
            entries,
            skipped: diff.excluded_secret_paths_skipped,
        })
    }

    pub fn capture_missing_batches(
        home: &Path,
        missing: &MissingAssets<'_>,
        send: impl FnMut(&Bundle) -> Result<()>,
    ) -> Result<usize> {
        let mut stream = BatchStream {
            batch: Bundle {
                asset_batch: true,
                ..Bundle::default()
            },
            size: 0,
            skipped: 0,
            send,
        };
        // Walk twice so even a tree of aliases cannot grow an unbounded link queue.
        // Root order is explicit because plugins sort before Gemini skills.
        for links in [false, true] {
            for root in [SKILLS, GEMINI_SKILLS, PLUGINS] {
                if links && root == PLUGINS {
                    continue;
                }
                for (path, entry) in &missing.entries {
                    if path.starts_with(root) {
                        stream.visit(home, path, entry, links)?;
                    }
                }
            }
        }
        stream.flush()?;
        Ok(stream.skipped)
    }
}

// Inspect metadata only. A relative link must resolve without traversing any
// other link. Checking that single destination does not enumerate its contents.
fn source_entry(home: &Path, path: &Path) -> Result<Option<ManifestEntry>> {
    let Some((root, _)) = asset_root(path) else {
        return Ok(None);
    };
    let source = home.join(path);
    let meta = fs::symlink_metadata(&source)?;
    if meta.is_dir() {
        return Ok(Some(ManifestEntry::Directory));
    }
    if meta.is_file() && meta.nlink() == 1 {
        return Ok(Some(ManifestEntry::File));
    }
    if meta.is_symlink() && root != PLUGINS {
        let target = fs::read_link(source)?;
        if link_destination(path, &target).is_some_and(|dest| real_target(home, &dest).is_some()) {
            return Ok(Some(ManifestEntry::Link(target)));
        }
    }
    Ok(None)
}

fn real_target(home: &Path, path: &Path) -> Option<ManifestEntry> {
    let dest = home.join(path);
    if matches!(managed_fs::directory(&dest), Ok(Some(_))) {
        Some(ManifestEntry::Directory)
    } else if matches!(managed_fs::regular_file(&dest), Ok(Some(meta)) if meta.nlink() == 1) {
        Some(ManifestEntry::File)
    } else {
        None
    }
}

struct BatchStream<F> {
    batch: Bundle,
    size: usize,
    skipped: usize,
    send: F,
}

impl<F: FnMut(&Bundle) -> Result<()>> BatchStream<F> {
    fn visit(&mut self, home: &Path, path: &Path, kind: &ManifestEntry, links: bool) -> Result<()> {
        match kind {
            ManifestEntry::Directory => {
                let entries = managed_fs::complete_entries(&home.join(path), DIRECTORY_LIMIT)?
                    .context("too many entries in profile directory")?;
                if !links {
                    self.push(path, Asset::Directory)?;
                }
                for entry in entries {
                    let child = path.join(entry.file_name());
                    ensure!(
                        child.components().count() <= MAX_DEPTH,
                        "profile directory too deep"
                    );
                    if links && entry.file_type()?.is_file() {
                        continue;
                    }
                    if let Some(kind) = source_entry(home, &child)? {
                        self.visit(home, &child, &kind, links)?;
                    } else if !links {
                        self.skipped += 1;
                    }
                }
            }
            ManifestEntry::File if !links => {
                let source = home.join(path);
                let bytes = read(&source)?.context("profile asset disappeared")?;
                if !safe_content(&bytes) {
                    self.skipped += 1;
                    return Ok(());
                }
                self.push(
                    path,
                    Asset::File {
                        data: base64_encode(&bytes),
                        executable: fs::symlink_metadata(source)?.mode() & 0o111 != 0,
                    },
                )?;
            }
            ManifestEntry::Link(target) if links => self.push(path, Asset::Link(target.clone()))?,
            _ => (),
        }
        Ok(())
    }

    fn push(&mut self, path: &Path, asset: Asset) -> Result<()> {
        // Base64 never needs JSON escaping. Measure the empty file wrapper
        // without allocating a second encoded copy. Tuple punctuation covers
        // the map colon and separator. The sender checks the final wire size.
        const ENVELOPE: usize = 512;
        let cost = match &asset {
            Asset::File { data, executable } => {
                let empty = Asset::File {
                    data: String::new(),
                    executable: *executable,
                };
                data.len() + serde_json::to_vec(&(path, empty))?.len()
            }
            _ => serde_json::to_vec(&(path, &asset))?.len(),
        };
        ensure!(cost + ENVELOPE <= BATCH_BUDGET, "profile asset too large");
        if self.batch.assets.len() == ENTRY_LIMIT || self.size + cost + ENVELOPE > BATCH_BUDGET {
            self.flush()?;
        }
        self.size += cost;
        self.batch.assets.insert(path.to_owned(), asset);
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if !self.batch.assets.is_empty() {
            (self.send)(&self.batch)?;
            self.batch.assets.clear();
            self.size = 0;
        }
        Ok(())
    }
}

fn safe_content(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    portable_text(&text)
        && serde_json::from_slice::<Value>(bytes).map_or(true, |v| portable_value(&v))
}

fn asset_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && !s.chars().any(char::is_control)
        && !denied(s)
        && portable_text(s)
}

fn asset_root(path: &Path) -> Option<(&'static str, &Path)> {
    let root = [SKILLS, GEMINI_SKILLS, PLUGINS]
        .into_iter()
        .find(|root| path.starts_with(root))?;
    let tail = path.strip_prefix(root).ok()?;
    (!tail.as_os_str().is_empty()
        && path.components().count() <= MAX_DEPTH
        && tail.to_str()?.split('/').all(asset_name))
    .then_some((root, tail))
}

// Resolve leading parent steps lexically, stopping at HOME. Forbid a later
// parent step through an unchecked directory (which could be a link).
fn link_destination(path: &Path, target: &Path) -> Option<PathBuf> {
    let mut dest = path.parent()?.to_path_buf();
    let mut descending = false;
    for part in target.components() {
        match part {
            Component::CurDir => (),
            Component::ParentDir if !descending => {
                if !dest.pop() {
                    return None;
                }
            }
            Component::Normal(name) => {
                descending = true;
                dest.push(name);
            }
            _ => return None,
        }
    }
    let (root, _) = asset_root(&dest)?;
    (root != PLUGINS && !path.starts_with(&dest)).then_some(dest)
}

fn top_level(path: &Path) -> Result<PathBuf> {
    let (root, tail) = asset_root(path).context("invalid profile asset path")?;
    Ok(Path::new(root).join(tail.iter().next().context("missing asset name")?))
}

impl Diff {
    fn record_missing(&mut self, path: &Path) -> Result<()> {
        if let Ok(name) = path.strip_prefix(PLUGINS) {
            self.missing_plugins
                .push(name.to_str().context("invalid plugin name")?.to_owned());
        } else {
            self.missing_skills
                .push(path.to_str().context("invalid skill path")?.to_owned());
        }
        Ok(())
    }
}

impl Bundle {
    fn compare_manifest(&self, home: &Path, diff: &mut Diff) -> Result<()> {
        for (path, kind) in &self.manifest {
            ensure!(
                *path == top_level(path)?,
                "manifest entry must be top-level"
            );
            if exists(&home.join(path))? {
                continue;
            }
            if let ManifestEntry::Link(target) = kind {
                let dest = link_destination(path, target).context("invalid manifest link")?;
                let top = top_level(&dest)?;
                ensure!(
                    !path.starts_with(PLUGINS)
                        && matches!(
                            self.manifest.get(&top),
                            Some(ManifestEntry::Directory | ManifestEntry::File)
                        ),
                    "invalid manifest link target"
                );
                // An existing skill is authoritative, including its missing children.
                if exists(&home.join(&top))?
                    && (real_target(home, &top).as_ref() != self.manifest.get(&top)
                        || (dest != top && real_target(home, &dest).is_none()))
                {
                    diff.excluded_secret_paths_skipped =
                        diff.excluded_secret_paths_skipped.saturating_add(1);
                    continue;
                }
            }
            diff.record_missing(path)?;
        }
        Ok(())
    }

    pub fn sync(&self, home: &Path, apply: bool) -> Result<Diff> {
        ensure!(
            self.workspaces.len() <= ENTRY_LIMIT
                && self.workspaces.iter().all(|s| workspace_path(s)),
            "invalid workspace list"
        );
        ensure!(self.assets.len() <= ENTRY_LIMIT, "too many profile assets");
        ensure!(
            self.manifest.is_empty() || (!apply && self.assets.is_empty()),
            "manifest is preview-only"
        );
        ensure!(
            !self.asset_batch
                || (apply
                    && !self.assets.is_empty()
                    && self.settings.is_empty()
                    && self.workspaces.is_empty()),
            "invalid profile asset batch"
        );
        let mut diff = Diff {
            excluded_secret_paths_skipped: self.skipped,
            ..Diff::default()
        };
        let mut checked = 0;
        let mut updates = Vec::new();
        for &(file, label, keys) in DOCUMENTS {
            let mut changes = BTreeMap::new();
            for &key in keys {
                if let Some(value) = self.settings.get(&format!("{label}.{key}")) {
                    ensure!(allowed(key, value), "invalid portable setting");
                    changes.insert(key, value);
                    checked += 1;
                }
            }
            if changes.is_empty() && (file != AGY || self.workspaces.is_empty()) {
                continue;
            }
            let path = home.join(file);
            let original = read(&path)?;
            let count = diff.setting_keys.len();
            let updated = if file == CODEX {
                let text = match &original {
                    Some(bytes) => std::str::from_utf8(bytes)?,
                    None => "",
                };
                update_toml(text, changes, &mut diff)?.into_bytes()
            } else {
                let mut doc = match &original {
                    Some(bytes) => parse_json(bytes)?,
                    None => json!({}),
                };
                for (key, value) in changes {
                    if update_json(&mut doc, key, value)? {
                        diff.setting_keys.push(format!("{label}.{key}"));
                    }
                }
                if file == AGY && !self.workspaces.is_empty() {
                    diff.trusted_workspaces_added =
                        merge_workspaces(home, &mut doc, &self.workspaces)?;
                }
                serde_json::to_vec(&doc)?
            };
            if count < diff.setting_keys.len() || (file == AGY && diff.trusted_workspaces_added > 0)
            {
                ensure!(updated.len() <= FILE_LIMIT, "merged profile file too large");
                updates.push((path, original, updated));
            }
        }
        ensure!(checked == self.settings.len(), "unknown portable setting");
        self.compare_manifest(home, &mut diff)?;
        self.install_assets(home, apply, &mut diff)?;
        if apply {
            for (path, original, updated) in updates {
                replace(&path, original.as_deref(), &updated)?;
            }
        }
        Ok(diff)
    }

    fn valid_target(&self, home: &Path, path: &Path) -> bool {
        let Some(kind) = real_target(home, path) else {
            return false;
        };
        match self.assets.get(path) {
            Some(Asset::Directory) => kind == ManifestEntry::Directory,
            Some(Asset::File { .. }) => kind == ManifestEntry::File,
            Some(Asset::Link(_)) => false,
            None => self.asset_batch,
        }
    }

    fn install_assets(&self, home: &Path, apply: bool, diff: &mut Diff) -> Result<()> {
        let mut additions = BTreeMap::new();
        let mut links = Vec::new();
        let mut existing_skills = BTreeSet::new();
        let mut plugins = BTreeSet::new();
        // Ordered paths put shared skills first and parents before files.
        // Validate all entries before the first write, even for direct sync-host requests.
        for (path, asset) in &self.assets {
            let top = top_level(path)?;
            let (root, name) = asset_root(&top).context("invalid profile asset")?;
            let parent = path.parent().context("missing asset parent")?;
            ensure!(
                parent == Path::new(root)
                    || matches!(self.assets.get(parent), Some(Asset::Directory))
                    || (self.asset_batch
                        && !self.assets.contains_key(parent)
                        && managed_fs::directory(&home.join(parent))?.is_some()),
                "invalid asset parent"
            );
            if existing_skills.contains(&top) {
                continue;
            }
            let dest = home.join(path);
            if self.asset_batch {
                ensure!(!exists(&dest)?, "profile asset appeared during sync");
            } else if root != PLUGINS && path == &top && exists(&dest)? {
                existing_skills.insert(top);
                continue;
            }
            let addition = match asset {
                Asset::Link(target) => {
                    let resolved =
                        link_destination(path, target).context("invalid profile link")?;
                    ensure!(
                        root != PLUGINS
                            && (self.asset_batch
                                || matches!(
                                    self.assets.get(&resolved),
                                    Some(Asset::Directory | Asset::File { .. })
                                )),
                        "invalid profile link"
                    );
                    links.push((path, target, resolved));
                    continue;
                }
                Asset::Directory => {
                    if managed_fs::directory(&dest)?.is_some() {
                        continue;
                    }
                    Addition::Directory
                }
                Asset::File { data, executable } => {
                    if exists(&dest)? {
                        continue;
                    }
                    ensure!(
                        data.len() <= FILE_LIMIT.div_ceil(3) * 4,
                        "profile file too large"
                    );
                    let bytes = base64_decode(data).context("invalid profile file")?;
                    ensure!(
                        bytes.len() <= FILE_LIMIT && safe_content(&bytes),
                        "invalid profile file content"
                    );
                    Addition::File(bytes, *executable)
                }
            };
            if !self.asset_batch && root == PLUGINS {
                plugins.insert(name.to_string_lossy().into_owned());
            } else if path == &top {
                diff.record_missing(path)?;
            }
            additions.insert(path, addition);
        }
        diff.missing_plugins.extend(plugins);
        let mut aliases = Vec::new();
        for (path, target, resolved) in links {
            if !additions.contains_key(&resolved) && !self.valid_target(home, &resolved) {
                diff.excluded_secret_paths_skipped =
                    diff.excluded_secret_paths_skipped.saturating_add(1);
                continue;
            }
            if exists(&home.join(path))? {
                continue;
            }
            if asset_root(path).is_some_and(|(_, tail)| tail.components().count() == 1) {
                diff.record_missing(path)?;
            }
            aliases.push((path, target, resolved));
        }
        if apply {
            for (path, addition) in additions {
                let dest = home.join(path);
                match addition {
                    Addition::Directory => managed_fs::create_private_directory(&dest)?,
                    Addition::File(bytes, executable) => {
                        managed_fs::create_private_directory(
                            dest.parent().context("missing asset parent")?,
                        )?;
                        ops_files::create_new(
                            &dest,
                            &bytes,
                            if executable { 0o700 } else { 0o600 },
                        )?;
                    }
                }
            }
            for (path, target, resolved) in aliases {
                let dest = home.join(path);
                managed_fs::create_private_directory(
                    dest.parent().context("missing link parent")?,
                )?;
                ensure!(
                    self.valid_target(home, &resolved),
                    "profile link target changed"
                );
                symlink(target, dest)?;
            }
        }
        Ok(())
    }
}

enum Addition {
    Directory,
    File(Vec<u8>, bool),
}

fn exists(path: &Path) -> Result<bool> {
    managed_fs::check_directory(path.parent().context("missing asset parent")?)?;
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn update_json(doc: &mut Value, key: &str, value: &Value) -> Result<bool> {
    let (parent, field) = if let Some((group, name)) = key.split_once('.') {
        if doc.get(group).is_none() {
            doc[group] = json!({});
        }
        (&mut doc[group], name)
    } else {
        (doc, key)
    };
    let fields = parent.as_object_mut().context("invalid settings group")?;
    if field == "plugins" {
        let plugins = value.as_object().context("invalid plugin map")?;
        if plugins.is_empty() {
            return Ok(false);
        }
        let target = fields
            .entry(field)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("invalid target plugins")?;
        let mut changed = false;
        for (name, plugin) in plugins {
            if target.get(name) != Some(plugin) && target.get(name).is_none_or(portable_value) {
                target.insert(name.clone(), plugin.clone());
                changed = true;
            }
        }
        return Ok(changed);
    }
    if fields.get(field) == Some(value) || fields.get(field).is_some_and(|v| !portable_value(v)) {
        return Ok(false);
    }
    fields.insert(field.to_owned(), value.clone());
    Ok(true)
}

fn merge_workspaces(home: &Path, doc: &mut Value, source: &[String]) -> Result<usize> {
    let mut new_paths = Vec::new();
    let paths = match doc.get_mut(WORKSPACES) {
        Some(value) => value
            .as_array_mut()
            .context("invalid target trustedWorkspaces")?,
        None => &mut new_paths,
    };
    let mut seen: BTreeSet<_> = paths
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let before = paths.len();
    for path in source {
        let dir = path
            .strip_prefix("~/")
            .map_or_else(|| PathBuf::from(path), |rest| home.join(rest));
        if seen.insert(path.clone())
            && matches!(
                managed_fs::absolute(&dir).and_then(|p| managed_fs::directory(&p)),
                Ok(Some(_))
            )
        {
            paths.push(json!(path));
        }
    }
    let added = paths.len() - before;
    if !new_paths.is_empty() {
        doc[WORKSPACES] = Value::Array(new_paths);
    }
    Ok(added)
}

// Only edit string value spans. Comments, unrelated tables and host-only
// settings retain their original bytes. New keys precede the first table.
fn update_toml(text: &str, changes: BTreeMap<&str, &Value>, diff: &mut Diff) -> Result<String> {
    let prefs = parse_toml(text)?;
    let mut added = String::new();
    let mut edits = Vec::new();
    for (key, value) in changes {
        let string = value.as_str().context("invalid Codex setting")?;
        let literal = serde_json::to_string(string)?;
        if let Some(current) = prefs.get(key) {
            let old = current
                .get_ref()
                .as_str()
                .context("invalid target Codex setting")?;
            if old == string {
                continue;
            }
            edits.push((current.span(), literal));
        } else {
            added.push_str(&format!("{key} = {literal}\n"));
        }
        diff.setting_keys.push(format!("codex.{key}"));
    }
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut result = text.to_owned();
    for (range, literal) in edits {
        ensure!(
            result.get(range.clone()).is_some(),
            "invalid preference span"
        );
        result.replace_range(range, &literal);
    }
    result.insert_str(0, &added);
    parse_toml(&result)?;
    Ok(result)
}

fn replace(path: &Path, original: Option<&[u8]>, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("missing profile directory")?;
    managed_fs::create_private_directory(parent)?;
    let _lock = managed_fs::lock_directory(parent, false)?;
    ensure!(
        read(path)?.as_deref() == original,
        "profile changed during sync"
    );
    if let Some(previous) = original {
        let stamp: String = jobs::now()?
            .chars()
            .filter(char::is_ascii_digit)
            .take(14)
            .collect();
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("invalid profile filename")?;
        let backup = path.with_file_name(format!("{name}.bak-{stamp}"));
        ops_files::create_new(&backup, previous, 0o600).context("save private profile backup")?;
    }
    managed_fs::atomic_write(path, bytes, Some(Permissions::from_mode(0o600)))
}

impl Bundle {
    // A peer can report only keys and asset names actually in our snapshot.
    pub fn agent_diff(&self, mut diff: Diff) -> Diff {
        diff.setting_keys.retain(|k| self.settings.contains_key(k));
        let names = |items: Vec<String>, plugins: bool| {
            items
                .into_iter()
                .filter_map(|item| {
                    let path = if plugins {
                        Path::new(PLUGINS).join(item)
                    } else {
                        PathBuf::from(item)
                    };
                    let (root, tail) = asset_root(&path)?;
                    if (root == PLUGINS) != plugins || !self.manifest.contains_key(&path) {
                        return None;
                    }
                    let name = tail.iter().next()?.to_str()?;
                    asset_name(name).then(|| name.to_owned())
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        diff.missing_skills = names(diff.missing_skills, false);
        diff.missing_plugins = names(diff.missing_plugins, true);
        diff.trusted_workspaces_added = diff.trusted_workspaces_added.min(self.workspaces.len());
        diff
    }
}
