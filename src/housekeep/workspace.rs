//! Generic workspace walk: manifest-anchored build outputs and Git checkouts.
//!
//! One bounded, non-following traversal of each workspace root finds
//! regenerable build directories, directories that carry a valid
//! `CACHEDIR.TAG`, and Git checkouts (a `.git` directory or file) for the
//! worktree hygiene layer. A build directory is proven by `BUILD_RULES`, a
//! configured rule, or a marker that its own tool wrote inside it, so outputs
//! in folders without Git or a manifest are found too. Matched directories,
//! `.git`, hidden directories, and `node_modules` are never descended into, so
//! nothing is counted twice.

use std::fs;
use std::path::{Path, PathBuf};

use super::{Coverage, ScanBudget};
use crate::managed_fs;
use crate::workspace_settings::{BuildRule, matches};

/// Conventional workspace directories below the home directory.
const DEFAULT_WORKSPACE_DIRS: &[&str] = &["workspace", "projects", "src", "code", "repos", "dev"];

/// From Cargo's tag comment: "This file is a cache directory tag created by cargo."
const CARGO_TAG_COMMENT: &str = "created by cargo";
/// Cargo's tag is under 200 bytes; a longer file is read only this far.
const CACHE_TAG_BYTES: usize = 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct BuildDir {
    pub path: PathBuf,
    pub project_root: PathBuf,
    /// A live process below this path protects the output.
    pub activity_root: PathBuf,
    /// Manifest, marker or structure that proves the directory is regenerable.
    pub manifest: String,
    /// Only a `CACHEDIR.TAG` marks it, so removal always needs a person.
    pub review_only: bool,
    /// The tool keeps its own Git checkouts inside, so they do not protect it.
    /// Only a built-in rule can say so.
    pub owns_checkouts: bool,
}

#[derive(Debug, Default)]
pub(super) struct WorkspaceScan {
    pub build_dirs: Vec<BuildDir>,
    /// Directories with their own `.git` directory or file.
    pub checkouts: Vec<PathBuf>,
    pub coverage: Coverage,
}

/// First bytes of a valid tag file, whichever tool wrote it (<https://bford.info/cachedir/>).
const CACHEDIR_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
const CACHEDIR_TAG: &str = "CACHEDIR.TAG";
/// Marker that matches any dotted version, such as the Gradle cache `8.14.3`.
const VERSION_MARKER: &str = "<version>";

struct BuiltinRule {
    name: &'static str,
    dirs: &'static [&'static str],
    manifests: &'static [&'static str],
    markers: &'static [&'static str],
}

/// Rules whose tool keeps its own Git checkouts inside the matched directory.
const OWNS_CHECKOUTS: &str = "gradle-home";

/// A build rule and whether nested checkouts belong to its tool. A configured
/// rule never owns checkouts, whatever its name is.
pub(super) struct Rule {
    spec: BuildRule,
    owns_checkouts: bool,
}

struct Evidence {
    manifest: String,
    owns_checkouts: bool,
}

/// Built-in build outputs. See `BuildRule` for what each field proves.
const BUILD_RULES: &[BuiltinRule] = &[
    // A whole Gradle user home is never disposable, only its cache directory.
    BuiltinRule {
        name: "gradle-home",
        dirs: &["caches"],
        manifests: &["wrapper/dists"],
        markers: &[],
    },
    BuiltinRule {
        name: "gradle-home",
        dirs: &["caches"],
        manifests: &[],
        markers: &["modules-2", "jars-*", "transforms-*", VERSION_MARKER],
    },
    BuiltinRule {
        name: "gradle",
        dirs: &[".gradle"],
        manifests: &[
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
        ],
        markers: &[],
    },
    BuiltinRule {
        name: "gradle",
        dirs: &["build"],
        manifests: &["build.gradle", "build.gradle.kts"],
        markers: &[],
    },
    BuiltinRule {
        name: "cargo",
        dirs: &["target"],
        manifests: &["Cargo.toml"],
        markers: &[],
    },
    BuiltinRule {
        name: "maven",
        dirs: &["target"],
        manifests: &["pom.xml"],
        markers: &[],
    },
    BuiltinRule {
        name: "node",
        dirs: &["node_modules", ".next"],
        manifests: &["package.json"],
        markers: &[],
    },
    BuiltinRule {
        name: "dart",
        dirs: &[".dart_tool", "build"],
        manifests: &["pubspec.yaml"],
        markers: &[],
    },
    BuiltinRule {
        name: "cmake",
        dirs: &["build"],
        manifests: &["CMakeLists.txt"],
        markers: &[],
    },
    BuiltinRule {
        name: "python",
        dirs: &[".venv"],
        manifests: &["pyproject.toml", "requirements.txt"],
        markers: &[],
    },
];

/// The built-in table followed by the configured rules.
pub(super) fn build_rules(custom: &[BuildRule]) -> Vec<Rule> {
    let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    BUILD_RULES
        .iter()
        .map(|rule| Rule {
            spec: BuildRule {
                name: rule.name.to_owned(),
                dirs: owned(rule.dirs),
                manifests: owned(rule.manifests),
                markers: owned(rule.markers),
            },
            owns_checkouts: rule.name == OWNS_CHECKOUTS,
        })
        .chain(custom.iter().map(|rule| Rule {
            spec: rule.clone(),
            owns_checkouts: false,
        }))
        .collect()
}

fn marker_matches(marker: &str, name: &str) -> bool {
    if marker == VERSION_MARKER {
        return name.contains('.')
            && name
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    }
    matches(marker, name)
}

/// Inspect immediate entries only, within the shared scan budget. A link never
/// counts. A rule that owns checkouts skips a safety check, so it needs a real
/// directory as proof.
fn has_marker(path: &Path, rule: &Rule, budget: &mut ScanBudget) -> Result<bool, Coverage> {
    for entry in fs::read_dir(path).map_err(|_| Coverage::Unknown)? {
        if let Some(limit) = budget.visit() {
            return Err(limit);
        }
        let entry = entry.map_err(|_| Coverage::Unknown)?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| rule.spec.markers.iter().any(|m| marker_matches(m, name)))
        {
            let kind = entry.file_type().map_err(|_| Coverage::Unknown)?;
            if kind.is_dir() || (kind.is_file() && !rule.owns_checkouts) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Return the rule evidence that proves `parent/name` is a build output.
fn build_evidence(
    rules: &[Rule],
    parent: &Path,
    name: &str,
    has_file: impl Fn(&str) -> bool,
    budget: &mut ScanBudget,
) -> Result<Option<Evidence>, Coverage> {
    for rule in rules
        .iter()
        .filter(|rule| rule.spec.dirs.iter().any(|d| d == name))
    {
        let manifest = rule.spec.manifests.iter().find(|manifest| {
            if manifest.contains('/') {
                real_dir(&parent.join(manifest))
            } else {
                has_file(manifest)
            }
        });
        if (manifest.is_none() && !rule.spec.manifests.is_empty())
            || (!rule.spec.markers.is_empty() && !has_marker(&parent.join(name), rule, budget)?)
        {
            continue;
        }
        return Ok(Some(Evidence {
            manifest: manifest
                .map_or_else(|| format!("{} structure", rule.spec.name), Clone::clone),
            owns_checkouts: rule.owns_checkouts,
        }));
    }
    Ok(None)
}

/// True for a regular tag file that starts with the standard signature.
fn cachedir_tagged(path: &Path) -> bool {
    let tag = path.join(CACHEDIR_TAG);
    fs::symlink_metadata(&tag).is_ok_and(|meta| meta.is_file())
        && managed_fs::read_prefix(&tag, CACHEDIR_SIGNATURE.len())
            .is_ok_and(|bytes| bytes == CACHEDIR_SIGNATURE)
}

fn real_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

/// Recognise a Cargo target directory with any name (`CARGO_TARGET_DIR`).
///
/// Other tools write the same cache tag signature, so the signature alone is
/// not enough. Either the tag carries Cargo's comment and the directory has a
/// Cargo layout, or the directory holds `.rustc_info.json`, which only Cargo
/// writes.
fn is_cargo_target(dir: &Path) -> bool {
    let tag = dir.join(CACHEDIR_TAG);
    if !real_file(&tag) {
        return false;
    }
    let Ok(text) = managed_fs::read_prefix(&tag, CACHE_TAG_BYTES) else {
        return false;
    };
    if !text.starts_with(CACHEDIR_SIGNATURE) {
        return false;
    }
    real_file(&dir.join(".rustc_info.json"))
        || (String::from_utf8_lossy(&text).contains(CARGO_TAG_COMMENT)
            && (real_file(&dir.join(".cargo-lock"))
                || real_dir(&dir.join("debug"))
                || real_dir(&dir.join("release"))))
}

/// Marker inside a dependency directory that proves which tool created it,
/// for copies left behind without their manifest.
fn own_marker(dir: &Path, name: &str) -> Option<&'static str> {
    let markers: &[&'static str] = match name {
        ".venv" | "venv" => &["pyvenv.cfg"],
        "node_modules" => &[".package-lock.json", ".modules.yaml", ".yarn-integrity"],
        _ => return None,
    };
    markers
        .iter()
        .copied()
        .find(|marker| real_file(&dir.join(marker)))
}

/// Resolve workspace roots: explicit roots win; otherwise existing conventional
/// directories below `home`. Roots are canonical and deduplicated.
pub(super) fn workspace_roots(explicit: &[PathBuf], home: &Path) -> Vec<PathBuf> {
    let raw: Vec<PathBuf> = if explicit.is_empty() {
        DEFAULT_WORKSPACE_DIRS
            .iter()
            .map(|d| home.join(d))
            .collect()
    } else {
        explicit.to_vec()
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    for path in raw {
        let is_real_dir = fs::symlink_metadata(&path)
            .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink());
        if let (true, Ok(canonical)) = (is_real_dir, path.canonicalize()) {
            push_root(&mut roots, canonical);
        }
    }
    roots
}

/// Add a canonical root unless another root already covers it.
pub(super) fn push_root(roots: &mut Vec<PathBuf>, canonical: PathBuf) {
    if !roots.iter().any(|known| canonical.starts_with(known)) {
        roots.retain(|known| !known.starts_with(&canonical));
        roots.push(canonical);
    }
}

fn real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Only explicitly selected scratch roots participate. Never search system temp by default.
pub(super) fn scratch_gradle(roots: &[PathBuf], budget: &mut ScanBudget) -> WorkspaceScan {
    let mut rules = build_rules(&[]);
    rules.retain(|rule| {
        rule.spec.name.starts_with("gradle") && rule.spec.dirs.iter().any(|dir| dir != "build")
    });
    let mut result = scan(roots, &rules, budget);
    result.checkouts.clear();
    result.build_dirs.retain(|dir| {
        dir.owns_checkouts || dir.path.file_name().is_some_and(|name| name == ".gradle")
    });
    result
}

pub(super) fn scan(roots: &[PathBuf], rules: &[Rule], budget: &mut ScanBudget) -> WorkspaceScan {
    let mut result = WorkspaceScan::default();
    let mut stack: Vec<(PathBuf, usize)> = roots.iter().rev().map(|r| (r.clone(), 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        if let Some(limit) = budget.visit() {
            result.coverage = result.coverage.combine(limit);
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            result.coverage = result.coverage.combine(Coverage::Unknown);
            continue;
        };
        let mut files = Vec::new();
        let mut subdirs = Vec::new();
        for entry in entries {
            if let Some(limit) = budget.visit() {
                result.coverage = result.coverage.combine(limit);
                stack.clear();
                break;
            }
            let Ok(entry) = entry else {
                result.coverage = result.coverage.combine(Coverage::Unknown);
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_dir() {
                subdirs.push(name);
            } else if kind.is_file() {
                files.push(name);
            }
        }
        if subdirs.iter().chain(&files).any(|name| name == ".git") {
            result.checkouts.push(dir.clone());
        }
        subdirs.sort();
        for name in subdirs.into_iter().rev() {
            let path = dir.join(&name);
            if name == ".git" {
                continue;
            }
            let has_file = |file: &str| files.iter().any(|name| name == file);
            // A hidden tool home is not walked, but its cache may be disposable.
            let found = if name.starts_with('.') && real_dir(&path.join("caches")) {
                build_evidence(rules, &path, "caches", |_| false, budget)
                    .map(|found| found.map(|manifest| (path.join("caches"), manifest)))
            } else {
                Ok(None)
            };
            let found = match found {
                Ok(None) => build_evidence(rules, &dir, &name, has_file, budget)
                    .map(|found| found.map(|manifest| (path.clone(), manifest))),
                found => found,
            };
            let found = match found {
                Ok(found) => found,
                Err(limit) => {
                    result.coverage = result.coverage.combine(limit);
                    continue;
                }
            };
            if name == "wrapper" && real_dir(&path.join("dists")) && real_dir(&dir.join("caches")) {
                continue;
            }
            if let Some((path, evidence)) = found {
                let project_root = path.parent().unwrap_or(&dir).to_path_buf();
                result.build_dirs.push(BuildDir {
                    path,
                    activity_root: project_root.clone(),
                    project_root,
                    manifest: evidence.manifest,
                    review_only: false,
                    owns_checkouts: evidence.owns_checkouts,
                });
            } else if let Some(marker) = own_marker(&path, &name) {
                result.build_dirs.push(BuildDir {
                    path,
                    project_root: dir.clone(),
                    activity_root: dir.clone(),
                    manifest: marker.to_owned(),
                    review_only: false,
                    owns_checkouts: false,
                });
            } else if is_cargo_target(&path) {
                // Directly below a scan root the parent is the whole workspace,
                // where some process is nearly always running. Only the target
                // itself then says anything about activity.
                let shared_parent = depth == 0 && !has_file("Cargo.toml");
                result.build_dirs.push(BuildDir {
                    activity_root: if shared_parent {
                        path.clone()
                    } else {
                        dir.clone()
                    },
                    path,
                    project_root: dir.clone(),
                    manifest: CACHEDIR_TAG.to_owned(),
                    review_only: false,
                    owns_checkouts: false,
                });
            } else if cachedir_tagged(&path) && fs::symlink_metadata(path.join(".git")).is_err() {
                // No known project, so only activity in the directory counts.
                result.build_dirs.push(BuildDir {
                    activity_root: path.clone(),
                    path,
                    project_root: dir.clone(),
                    manifest: CACHEDIR_TAG.to_owned(),
                    review_only: true,
                    owns_checkouts: false,
                });
            } else if name.starts_with('.') || name == "node_modules" {
                continue;
            } else if depth < budget.max_depth {
                stack.push((path, depth + 1));
            } else {
                result.coverage = result.coverage.combine(Coverage::Truncated);
            }
        }
    }
    result.build_dirs.sort_by(|a, b| a.path.cmp(&b.path));
    result.checkouts.sort();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget() -> ScanBudget {
        ScanBudget {
            deadline: None,
            max_entries: 10_000,
            max_depth: 8,
            entries_visited: 0,
        }
    }

    fn evidence(name: &str, manifest: &str) -> Option<String> {
        let missing = Path::new("/nonexistent-keel-fixture");
        build_evidence(
            &build_rules(&[]),
            missing,
            name,
            |file| file == manifest,
            &mut budget(),
        )
        .unwrap_or(None)
        .map(|found| found.manifest)
    }

    #[test]
    fn manifest_rules_anchor_each_build_directory_to_its_ecosystem() {
        for (name, manifest) in [
            ("target", "Cargo.toml"),
            ("target", "pom.xml"),
            ("node_modules", "package.json"),
            (".next", "package.json"),
            (".dart_tool", "pubspec.yaml"),
            ("build", "pubspec.yaml"),
            ("build", "build.gradle.kts"),
            ("build", "CMakeLists.txt"),
            (".gradle", "settings.gradle"),
            (".venv", "requirements.txt"),
        ] {
            assert_eq!(
                evidence(name, manifest).as_deref(),
                Some(manifest),
                "{name}"
            );
        }
        assert_eq!(evidence("target", "package.json"), None);
        assert_eq!(evidence("build", "Cargo.toml"), None);
        assert_eq!(evidence("src", "Cargo.toml"), None);
    }

    #[test]
    fn walk_reports_valid_cache_tags_for_review_and_applies_custom_rules() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("keel-walk-{}", std::process::id()));
        let write = |rel: &str, body: &[u8]| -> anyhow::Result<()> {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap_or(&root))?;
            Ok(fs::write(path, body)?)
        };
        let tag = [CACHEDIR_SIGNATURE, b"\n# comment\n"].concat();
        write("app/Cargo.toml", b"")?;
        write("app/target/CACHEDIR.TAG", &tag)?;
        write("shared-out/CACHEDIR.TAG", &tag)?;
        write("app/.lint_cache/CACHEDIR.TAG", &tag)?;
        write("app/forged/CACHEDIR.TAG", b"Signature: 0000")?;
        write("checkout/CACHEDIR.TAG", &tag)?;
        write("checkout/.git/HEAD", b"")?;
        write("zig/build.zig", b"")?;
        write("zig/zig-out/bin/app", b"")?;
        write("zig/other/build.zig", b"")?;
        write("zig/other/zig-out/notes.txt", b"")?;
        std::os::unix::fs::symlink(root.join("shared-out/CACHEDIR.TAG"), {
            fs::create_dir_all(root.join("app/linked"))?;
            root.join("app/linked/CACHEDIR.TAG")
        })?;
        let custom = BuildRule {
            name: "zig".into(),
            dirs: vec!["zig-out".into()],
            manifests: vec!["build.zig".into()],
            markers: vec!["bin".into()],
        };
        let found = scan(
            std::slice::from_ref(&root),
            &build_rules(&[custom]),
            &mut budget(),
        );
        let rows: Vec<_> = found
            .build_dirs
            .iter()
            .map(|dir| {
                let rel = dir.path.strip_prefix(&root).unwrap_or(&dir.path);
                (
                    rel.to_string_lossy(),
                    dir.manifest.as_str(),
                    dir.review_only,
                )
            })
            .collect();
        let expected = [
            ("app/.lint_cache", "CACHEDIR.TAG", true),
            ("app/target", "Cargo.toml", false),
            ("shared-out", "CACHEDIR.TAG", true),
            ("zig/zig-out", "build.zig", false),
        ];
        assert_eq!(rows.len(), expected.len(), "{rows:?}");
        for (row, want) in rows.iter().zip(expected) {
            assert_eq!((row.0.as_ref(), row.1, row.2), want);
        }
        assert_eq!(found.checkouts, [root.join("checkout")]);
        fs::remove_dir_all(&root)?;
        Ok(())
    }
}
