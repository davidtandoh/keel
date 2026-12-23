//! Optional per-user workspace settings in `~/.config/keel/workspace.toml`.
//!
//! The file adds to Keel's built-in catalogues: workspace roots, managed
//! directories, caches, build-output rules, project exclusions and the container
//! engine. A missing file means the built-in defaults. An invalid file is an
//! error, because a silent fallback could widen or narrow a cleanup.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::{managed_fs, ops_files};

const MAX_BYTES: usize = 64 * 1024;
/// Bound every list, so one file cannot turn a bounded scan into a long one.
const MAX_ITEMS: usize = 64;

/// Commented example written by `keel cleanup --init-settings --apply`.
pub const TEMPLATE: &str = r#"# Keel workspace settings. Every key is optional.
# Paths are absolute or start with ~/.

# Workspace roots, used when --workspace-root is absent.
# roots = ["~/workspace", "/srv/checkouts"]

# Extra tool-managed directories, such as worktree pools.
# managed_dirs = ["~/worktree-pool"]

# Project names that `keel projects` leaves out. One * matches any text.
# exclude_projects = ["scratch/*"]

# Container engine name or path. The default is the first of docker, podman
# and nerdctl that answers. Use "none" to skip container caches.
# container_engine = "podman"

# Removed only with --approve-declared-caches.
# [[caches]]
# name = "bazel"
# path = "~/.cache/bazel"

# Removed only when idle and with --approve-build-outputs. A directory matches
# when a manifest sits beside it and, if markers are listed, one is inside it.
# [[build_rules]]
# name = "zig"
# dirs = [".zig-cache", "zig-out"]
# manifests = ["build.zig"]
# markers = []
"#;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub roots: Vec<PathBuf>,
    pub managed_dirs: Vec<PathBuf>,
    pub exclude_projects: Vec<String>,
    pub container_engine: Option<String>,
    pub caches: Vec<DeclaredCache>,
    pub build_rules: Vec<BuildRule>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeclaredCache {
    pub name: String,
    pub path: PathBuf,
}

/// Evidence that a directory is a regenerable build output.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct BuildRule {
    pub name: String,
    /// Directory names the rule applies to.
    pub dirs: Vec<String>,
    /// One of these must exist beside the directory. A name with `/` is a
    /// directory; any other name is a regular file.
    pub manifests: Vec<String>,
    /// One of these entries must exist inside the directory.
    pub markers: Vec<String>,
}

/// Match `name` against a pattern in which one `*` stands for any text.
pub fn matches(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == name,
        Some((prefix, suffix)) => {
            name.len() >= prefix.len() + suffix.len()
                && name.starts_with(prefix)
                && name.ends_with(suffix)
        }
    }
}

/// Resolve a configured path against the home directory of the scanned host.
pub fn expand(path: &Path, home: &Path) -> PathBuf {
    path.strip_prefix("~")
        .map_or_else(|_| path.to_path_buf(), |rest| home.join(rest))
}

/// Default settings path for a home directory, honouring the XDG config root.
/// An isolated `--root` scan reads only the file below that root.
pub fn path(isolated_root: Option<&Path>) -> Result<PathBuf> {
    let base = match isolated_root {
        Some(root) => root.join(".config"),
        None => keel::ssh::user_config_root()?.context("HOME is unset")?,
    };
    Ok(base.join("keel/workspace.toml"))
}

pub fn load(isolated_root: Option<&Path>) -> Result<Settings> {
    // Configuration directories are often links into a dotfiles checkout.
    let path = match path(isolated_root)?.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Settings::default()),
        Err(error) => return Err(error).context("resolve workspace settings"),
    };
    managed_fs::regular_file(&path)?;
    let bytes = managed_fs::read_prefix(&path, MAX_BYTES + 1)?;
    ensure!(
        bytes.len() <= MAX_BYTES,
        "{} exceeds 64 KiB",
        path.display()
    );
    std::str::from_utf8(&bytes)
        .context("settings must be UTF-8")
        .and_then(parse)
        .with_context(|| format!("invalid workspace settings {}", path.display()))
}

/// Preview or create the commented example. Never replaces an existing file.
pub fn init(isolated_root: Option<&Path>, apply: bool) -> Result<serde_json::Value> {
    let path = managed_fs::absolute(&path(isolated_root)?)?;
    let exists = managed_fs::regular_file(&path)?.is_some();
    if apply {
        ensure!(!exists, "{} already exists", path.display());
        let parent = path.parent().context("settings path has no parent")?;
        managed_fs::create_private_directory(parent)?;
        ops_files::create_new(&path, TEMPLATE.as_bytes(), 0o600)?;
    }
    Ok(serde_json::json!({
        "kind": "workspace_settings",
        "status": if apply { "applied" } else if exists { "present" } else { "planned" },
        "path": path,
        "content": TEMPLATE,
    }))
}

fn parse(text: &str) -> Result<Settings> {
    let settings: Settings = toml::from_str(text)?;
    ensure!(
        [
            settings.roots.len(),
            settings.managed_dirs.len(),
            settings.exclude_projects.len(),
            settings.caches.len(),
            settings.build_rules.len(),
        ]
        .iter()
        .all(|len| *len <= MAX_ITEMS),
        "each list allows at most {MAX_ITEMS} entries"
    );
    for path in settings
        .roots
        .iter()
        .chain(&settings.managed_dirs)
        .chain(settings.caches.iter().map(|cache| &cache.path))
    {
        let below_home = path
            .strip_prefix("~")
            .is_ok_and(|rest| rest != Path::new(""));
        ensure!(
            (below_home || (path.is_absolute() && path.parent().is_some()))
                && path
                    .to_str()
                    .is_some_and(|text| !text.contains(char::is_control))
                && !path.components().any(|part| part == Component::ParentDir),
            "path must be absolute or start with ~/, without '..': {}",
            path.display()
        );
    }
    for cache in &settings.caches {
        ensure!(!cache.name.trim().is_empty(), "a cache needs a name");
    }
    for rule in &settings.build_rules {
        let valid = |name: &String| {
            !name.is_empty()
                && !name.starts_with('/')
                && !name.split('/').any(|part| matches!(part, "" | "." | ".."))
        };
        ensure!(
            !rule.name.trim().is_empty()
                && !rule.dirs.is_empty()
                && !(rule.manifests.is_empty() && rule.markers.is_empty()),
            "a build rule needs a name, dirs, and a manifest or marker"
        );
        ensure!(
            rule.dirs
                .iter()
                .chain(&rule.markers)
                .all(|name| valid(name) && !name.contains('/') && name != ".git")
                && rule.manifests.iter().all(valid),
            "build rule {} has an unsafe name",
            rule.name
        );
    }
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_is_valid_and_every_example_parses_when_uncommented() -> Result<()> {
        assert_eq!(parse(TEMPLATE)?, Settings::default());
        let enabled: String = TEMPLATE
            .lines()
            .filter_map(|line| line.strip_prefix("# "))
            .filter(|line| line.contains(" = ") || line.starts_with("[["))
            .map(|line| format!("{line}\n"))
            .collect();
        let settings = parse(&enabled)?;
        assert_eq!(settings.container_engine.as_deref(), Some("podman"));
        assert_eq!(settings.caches.len(), 1);
        assert_eq!(settings.build_rules[0].manifests, ["build.zig"]);
        Ok(())
    }

    #[test]
    fn unsafe_or_unprovable_settings_are_rejected() {
        for text in [
            "roots = ['relative']",
            "managed_dirs = ['~']",
            "managed_dirs = ['/']",
            "[[caches]]\nname = 'x'\npath = '~/../etc'",
            "[[build_rules]]\nname = 'x'\ndirs = ['out']",
            "[[build_rules]]\nname = 'x'\ndirs = ['../out']\nmanifests = ['a']",
            "[[build_rules]]\nname = 'x'\ndirs = ['.git']\nmanifests = ['a']",
            "unknown = 1",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn one_star_matches_any_text() {
        assert!(matches("scratch/*", "scratch/a"));
        assert!(matches("*-tmp", "app-tmp"));
        assert!(matches("exact", "exact"));
        assert!(!matches("exact", "exactly"));
        assert!(!matches("ab*ba", "aba"));
    }
}
