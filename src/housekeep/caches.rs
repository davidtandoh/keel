//! The only built-in catalogue of ecosystem caches.
//!
//! Every rule names a standard macOS or Linux cache location relative to the
//! home directory, plus the documented environment override for that tool.
//! Isolated `--root` scans ignore the environment so fixtures stay hermetic.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::managed_paths::Template;

/// Native command that empties a cache root. `{root}` stands for that root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cleaner {
    pub tool: &'static str,
    pub args: &'static [&'static str],
}

struct Rule {
    ecosystem: &'static str,
    /// Documented variables that relocate the root, highest precedence first,
    /// with the directory below the variable's value that is the root.
    env: &'static [(&'static str, &'static str)],
    /// Default roots relative to the home directory.
    roots: &'static [&'static str],
    /// Regenerable directories below the root (`""` means the root itself).
    subdirs: &'static [&'static str],
    /// The root holds nothing but cache, so its total size is a cache size.
    whole_root: bool,
    cleaner: Option<Cleaner>,
}

const RULES: &[Rule] = &[
    Rule {
        ecosystem: "npm",
        // npm reads npm_config_* without regard to case.
        env: &[("npm_config_cache", ""), ("NPM_CONFIG_CACHE", "")],
        roots: &[".npm"],
        subdirs: &["_cacache", "_npx", "_logs"],
        whole_root: true,
        cleaner: Some(Cleaner {
            tool: "npm",
            args: &["cache", "clean", "--force", "--cache", "{root}"],
        }),
    },
    Rule {
        ecosystem: "pnpm",
        // pnpm 11 and later read pnpm_config_*; earlier versions read npm_config_*.
        env: &[("pnpm_config_cache_dir", ""), ("npm_config_cache_dir", "")],
        roots: &[".cache/pnpm", "Library/Caches/pnpm"],
        subdirs: &[""],
        whole_root: true,
        cleaner: None,
    },
    Rule {
        ecosystem: "uv",
        env: &[("UV_CACHE_DIR", "")],
        roots: &[".cache/uv", "Library/Caches/uv"],
        subdirs: &[""],
        whole_root: true,
        cleaner: Some(Cleaner {
            tool: "uv",
            args: &["cache", "clean", "--cache-dir", "{root}"],
        }),
    },
    Rule {
        ecosystem: "pip",
        env: &[("PIP_CACHE_DIR", "")],
        roots: &[".cache/pip", "Library/Caches/pip"],
        subdirs: &[""],
        whole_root: true,
        cleaner: None,
    },
    Rule {
        ecosystem: "cargo",
        env: &[("CARGO_HOME", "")],
        roots: &[".cargo"],
        subdirs: &["registry/cache", "git/db"],
        whole_root: false,
        cleaner: None,
    },
    Rule {
        ecosystem: "homebrew",
        env: &[("HOMEBREW_CACHE", "")],
        roots: &["Library/Caches/Homebrew", ".cache/Homebrew"],
        subdirs: &[""],
        whole_root: true,
        cleaner: None,
    },
    Rule {
        ecosystem: "pub",
        env: &[("PUB_CACHE", "")],
        roots: &[".pub-cache"],
        subdirs: &["hosted", "git"],
        whole_root: false,
        cleaner: None,
    },
    // The largest trees come last, so a bounded probe sizes the others first.
    Rule {
        ecosystem: "gradle",
        env: &[("GRADLE_USER_HOME", "")],
        roots: &[".gradle"],
        subdirs: &["caches"],
        whole_root: false,
        cleaner: None,
    },
    Rule {
        ecosystem: "go",
        env: &[("GOCACHE", "")],
        roots: &["Library/Caches/go-build", ".cache/go-build"],
        subdirs: &[""],
        whole_root: true,
        cleaner: None,
    },
    Rule {
        ecosystem: "pnpm",
        env: &[
            ("pnpm_config_store_dir", ""),
            ("npm_config_store_dir", ""),
            ("PNPM_HOME", "store"),
        ],
        roots: &["Library/pnpm/store", ".local/share/pnpm/store"],
        subdirs: &[""],
        whole_root: true,
        cleaner: None,
    },
];

/// XDG base directories and the home-relative prefix each one replaces.
const XDG: [(&str, &str); 2] = [
    ("XDG_CACHE_HOME", ".cache/"),
    ("XDG_DATA_HOME", ".local/share/"),
];

/// One cache root with its regenerable directories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CacheSet {
    pub ecosystem: &'static str,
    pub root: PathBuf,
    pub paths: Vec<PathBuf>,
    pub cleaner: Option<Cleaner>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CacheDir {
    pub ecosystem: &'static str,
    pub path: PathBuf,
}

/// One catalogued cache root, before a host's environment resolves it.
pub(crate) struct CacheRoot {
    pub ecosystem: &'static str,
    pub root: Template,
    pub subdirs: &'static [&'static str],
    pub whole_root: bool,
    pub cleaner: Option<Cleaner>,
}

/// Every catalogued root with its documented overrides.
pub(crate) fn cache_roots() -> Vec<CacheRoot> {
    RULES
        .iter()
        .flat_map(|rule| {
            rule.roots.iter().map(move |rel| {
                let mut alternatives: Vec<_> = rule
                    .env
                    .iter()
                    .map(|(name, sub)| (*name, (*sub).to_owned()))
                    .collect();
                alternatives.extend(XDG.iter().filter_map(|(name, prefix)| {
                    rel.strip_prefix(prefix)
                        .map(|rest| (*name, rest.to_owned()))
                }));
                alternatives.push(("HOME", (*rel).to_owned()));
                CacheRoot {
                    ecosystem: rule.ecosystem,
                    root: Template::new(alternatives),
                    subdirs: rule.subdirs,
                    whole_root: rule.whole_root,
                    cleaner: rule.cleaner,
                }
            })
        })
        .collect()
}

/// Top-level hidden directories that hold nothing but one cache.
pub(crate) fn whole_home_roots() -> impl Iterator<Item = &'static str> {
    RULES
        .iter()
        .flat_map(|rule| rule.roots.iter().copied())
        .filter(|root| root.starts_with('.') && !root.contains('/'))
}

/// Resolve every catalogued cache. `env` returns an environment value.
pub(crate) fn cache_sets(home: &Path, env: impl Fn(&str) -> Option<OsString>) -> Vec<CacheSet> {
    let mut sets: Vec<CacheSet> = Vec::new();
    for cache in cache_roots() {
        let Some(root) = cache.root.expand(home, &env) else {
            continue;
        };
        if sets.iter().any(|known| known.root == root) {
            continue;
        }
        let below = |sub: &&str| match *sub {
            "" => root.clone(),
            sub => root.join(sub),
        };
        sets.push(CacheSet {
            ecosystem: cache.ecosystem,
            paths: cache.subdirs.iter().map(below).collect(),
            root,
            cleaner: cache.cleaner,
        });
    }
    sets
}

/// Candidate directories for Tier 1 reclaim.
pub(super) fn cache_dirs(home: &Path, env: impl Fn(&str) -> Option<OsString>) -> Vec<CacheDir> {
    cache_sets(home, env)
        .into_iter()
        .flat_map(|set| {
            set.paths.into_iter().map(move |path| CacheDir {
                ecosystem: set.ecosystem,
                path,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| {
            owned
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn default_rules_cover_standard_macos_and_linux_locations() {
        let home = Path::new("/home/example");
        let dirs = cache_dirs(home, env_of(&[]));
        for (ecosystem, rel) in [
            ("npm", ".npm/_cacache"),
            ("pnpm", "Library/pnpm/store"),
            ("pnpm", ".local/share/pnpm/store"),
            ("uv", "Library/Caches/uv"),
            ("pip", ".cache/pip"),
            ("cargo", ".cargo/registry/cache"),
            ("cargo", ".cargo/git/db"),
            ("gradle", ".gradle/caches"),
            ("homebrew", "Library/Caches/Homebrew"),
            ("pub", ".pub-cache/hosted"),
            ("go", ".cache/go-build"),
        ] {
            assert!(
                dirs.contains(&CacheDir {
                    ecosystem,
                    path: home.join(rel)
                }),
                "missing {ecosystem} {rel}"
            );
        }
    }

    #[test]
    fn environment_overrides_relocate_caches_and_ignore_sentinels() {
        let home = Path::new("/home/example");
        let dirs = cache_dirs(
            home,
            env_of(&[
                ("CARGO_HOME", "/opt/cargo"),
                ("GOCACHE", "off"),
                ("XDG_CACHE_HOME", "/var/cache/me"),
                ("UV_CACHE_DIR", "relative/uv"),
            ]),
        );
        let paths: Vec<&Path> = dirs.iter().map(|d| d.path.as_path()).collect();
        assert!(paths.contains(&Path::new("/opt/cargo/registry/cache")));
        assert!(paths.contains(&Path::new("/opt/cargo/git/db")));
        assert!(!paths.contains(&home.join(".cargo/registry/cache").as_path()));
        // GOCACHE=off falls back to defaults, remapped under XDG_CACHE_HOME.
        assert!(paths.contains(&Path::new("/var/cache/me/go-build")));
        assert!(paths.contains(&Path::new("/var/cache/me/uv")));
        assert!(paths.contains(&home.join("Library/Caches/go-build").as_path()));
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), paths.len(), "cache paths are deduplicated");
    }

    #[test]
    fn npm_and_pnpm_follow_their_documented_overrides() {
        let home = Path::new("/home/example");
        let paths = |pairs: &[(&str, &str)]| -> Vec<PathBuf> {
            cache_dirs(home, env_of(pairs))
                .into_iter()
                .filter(|dir| matches!(dir.ecosystem, "npm" | "pnpm"))
                .map(|dir| dir.path)
                .collect()
        };
        for name in ["npm_config_cache", "NPM_CONFIG_CACHE"] {
            let npm = paths(&[(name, "/opt/npm")]);
            assert!(npm.contains(&"/opt/npm/_cacache".into()), "{name}");
            assert!(npm.contains(&"/opt/npm/_npx".into()));
            assert!(!npm.contains(&home.join(".npm/_cacache")));
        }
        let pnpm = paths(&[
            ("pnpm_config_store_dir", "/opt/new-store"),
            ("npm_config_store_dir", "/opt/old-store"),
            ("npm_config_cache_dir", "/opt/pnpm-cache"),
            ("PNPM_HOME", "/opt/pnpm"),
        ]);
        assert!(pnpm.contains(&"/opt/new-store".into()));
        assert!(pnpm.contains(&"/opt/pnpm-cache".into()));
        assert!(!pnpm.contains(&"/opt/old-store".into()));
        assert!(!pnpm.contains(&"/opt/pnpm/store".into()));
        assert!(paths(&[("PNPM_HOME", "/opt/pnpm")]).contains(&"/opt/pnpm/store".into()));
        assert!(paths(&[("XDG_DATA_HOME", "/opt/data")]).contains(&"/opt/data/pnpm/store".into()));
    }

    #[test]
    fn overrides_never_offer_the_home_directory_as_a_cache() {
        let home = Path::new("/home/example");
        for value in ["/", "/home", "/home/example"] {
            let sets = cache_sets(
                home,
                env_of(&[("UV_CACHE_DIR", value), ("pnpm_config_store_dir", value)]),
            );
            assert!(
                sets.iter()
                    .all(|set| set.root.starts_with(home) && set.root != home),
                "{value}"
            );
        }
    }
}
