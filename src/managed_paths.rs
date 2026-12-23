//! One inventory of the directories that Keel and developer tools manage.
//!
//! It combines the cache catalogue, Keel's state directory, tool-managed Git
//! worktree pools found on the host, and `managed_dirs` from workspace settings.
//! A worktree pool is recognised by structure: a linked worktree below a hidden
//! directory in the home directory. No tool is recognised by name.
//!
//! Every location is a `Template`, so one definition serves three readers: Rust
//! for the local host, and the shell and Python probes that run elsewhere. The
//! probes expand templates against their own host's environment, which costs no
//! extra SSH round trip.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::housekeep::caches::{self, CacheRoot};
use crate::workspace_settings::Settings;

/// Ordered alternatives for one path. Each is an environment variable and a
/// path below its value. The first variable with a usable value wins. `HOME` is
/// always usable, and an empty name marks a literal absolute path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Template(Vec<(&'static str, String)>);

impl Template {
    pub(crate) fn new(alternatives: Vec<(&'static str, String)>) -> Self {
        Self(alternatives)
    }

    /// Resolve against a home directory and environment. A relative value, such
    /// as `GOCACHE=off`, is skipped. So is one that names the home directory or
    /// a parent of it, which must never count as a disposable cache.
    pub(crate) fn expand(
        &self,
        home: &Path,
        env: impl Fn(&str) -> Option<OsString>,
    ) -> Option<PathBuf> {
        self.0.iter().find_map(|(name, sub)| {
            let base = match *name {
                "" => return Some(PathBuf::from(sub)),
                "HOME" => home.to_path_buf(),
                name => env(name)
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute() && !home.starts_with(path))?,
            };
            Some(if sub.is_empty() { base } else { base.join(sub) })
        })
    }

    /// One `NAME=path` line per alternative, as `EXPAND_SH` reads it.
    pub(crate) fn encode(&self) -> String {
        self.0
            .iter()
            .map(|(name, sub)| format!("{name}={sub}\n"))
            .collect()
    }

    /// The path below any home directory, if the template has a default there.
    fn home_relative(&self) -> Option<PathBuf> {
        self.0
            .iter()
            .find(|(name, _)| *name == "HOME")
            .map(|(_, sub)| PathBuf::from(sub))
    }
}

/// Shell form of `Template::expand`, plus `hidden_roots`, which lists the real
/// hidden directories in the home directory apart from the names it is given.
/// `expand` needs `base` and sets `root`. Its `eval` reads variable names from
/// the compiled catalogue only: configured paths use `HOME` or an empty name.
pub(crate) const EXPAND_SH: &str = r#"
newline='
'
expand() {
  rest=$1
  while [ -n "$rest" ]; do
    line=${rest%%"$newline"*}
    rest=${rest#*"$newline"}
    name=${line%%=*}
    sub=${line#*=}
    case "$name" in
      '') root=$sub; return 0 ;;
      HOME) value=$base ;;
      *)
        eval "value=\${$name-}"
        while [ "${value%/}" != "$value" ]; do value=${value%/}; done
        case "$value" in /*) ;; *) continue ;; esac
        case "$base/" in "$value"/*) continue ;; esac ;;
    esac
    root=$value${sub:+/$sub}
    return 0
  done
  return 1
}
hidden_roots() {
  for hidden in "$base"/.[!.]*; do
    if [ ! -d "$hidden" ] || [ -L "$hidden" ]; then continue; fi
    for skip do
      if [ "$hidden" = "$base/$skip" ]; then continue 2; fi
    done
    printf '%s\n' "$hidden"
  done
}
"#;

/// Hidden home directories that hold caches only, so never worktrees.
pub(crate) fn skipped_names() -> Vec<&'static str> {
    let mut names = vec![".cache", ".Trash"];
    names.extend(caches::whole_home_roots());
    names
}

/// Directories that hold managed Git worktrees, apart from discovered pools.
pub(crate) fn worktree_roots(settings: &Settings) -> Vec<Template> {
    let mut state: Vec<_> = keel::state_dir::ENV_NAMES
        .iter()
        .map(|name| (*name, "worktrees".to_owned()))
        .collect();
    state.push((
        "HOME",
        format!("{}/worktrees", keel::state_dir::DEFAULT_NAME),
    ));
    let mut roots = vec![Template(state)];
    roots.extend(settings.managed_dirs.iter().map(|dir| {
        let (name, path) = dir
            .strip_prefix("~")
            .map_or(("", dir.as_path()), |rest| ("HOME", rest));
        Template(vec![(name, path.to_string_lossy().into_owned())])
    }));
    roots
}

/// Directories that should carry a macOS `.metadata_never_index` marker. The
/// inventory probe adds the worktree pools that it discovers.
pub(crate) fn marker_dirs(settings: &Settings) -> Vec<Template> {
    let mut dirs: Vec<_> = caches::cache_roots()
        .into_iter()
        .map(|cache| cache.root)
        .collect();
    dirs.extend(worktree_roots(settings));
    dirs
}

/// Home-relative marker directories for a rendered plan. A plan cannot see its
/// host, so it holds the defaults and the configured `~/` additions only.
pub(crate) fn declared(settings: &Settings) -> Vec<PathBuf> {
    marker_dirs(settings)
        .iter()
        .filter_map(Template::home_relative)
        .collect()
}

/// The inventory as JSON for the Python probe.
pub(crate) fn python_inventory(settings: &Settings) -> String {
    let caches: Vec<Value> = caches::cache_roots()
        .into_iter()
        .map(
            |CacheRoot {
                 root,
                 subdirs,
                 whole_root,
                 ..
             }| {
                json!({"root": root.0, "subdirs": subdirs, "whole_root": whole_root})
            },
        )
        .collect();
    let worktree_roots: Vec<_> = worktree_roots(settings)
        .into_iter()
        .map(|root| root.0)
        .collect();
    json!({"caches": caches, "worktree_roots": worktree_roots, "skip": skipped_names()}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const HOME: &str = "/home/example";

    fn settings() -> Settings {
        Settings {
            managed_dirs: vec!["~/worktree-pool".into(), "/srv/pool".into()],
            ..Settings::default()
        }
    }

    #[test]
    fn inventory_combines_catalogue_state_and_configuration() {
        let env = |name: &str| match name {
            "npm_config_cache" => Some(OsString::from("/opt/npm")),
            "KEEL_STATE_DIR" => Some(OsString::from("/srv/keel")),
            _ => None,
        };
        let dirs: Vec<_> = marker_dirs(&settings())
            .iter()
            .filter_map(|dir| dir.expand(Path::new(HOME), env))
            .collect();
        for expected in [
            "/opt/npm",
            "/home/example/.cache/uv",
            "/srv/keel/worktrees",
            "/home/example/worktree-pool",
            "/srv/pool",
        ] {
            assert!(dirs.contains(&PathBuf::from(expected)), "{expected}");
        }
        assert!(!dirs.contains(&Path::new(HOME).join(".npm")));

        let portable = declared(&settings());
        for expected in [".npm", ".keel/worktrees", "worktree-pool"] {
            assert!(portable.contains(&PathBuf::from(expected)), "{expected}");
        }
        assert!(portable.iter().all(|dir| dir.is_relative()));
    }

    /// The probes must place every directory exactly where Rust does.
    #[test]
    fn shell_expansion_matches_rust() -> anyhow::Result<()> {
        let templates = marker_dirs(&settings());
        let script = format!(
            "set -eu\nbase=$HOME\n{EXPAND_SH}\nfor item do expand \"$item\"; printf '%s\\n' \"$root\"; done"
        );
        let environments: [&[(&str, &str)]; 4] = [
            &[],
            &[
                ("XDG_CACHE_HOME", "/x/cache"),
                ("XDG_DATA_HOME", "/x/data/"),
            ],
            &[
                ("NPM_CONFIG_CACHE", "/n"),
                ("npm_config_store_dir", "/s"),
                ("PNPM_HOME", "/p"),
                ("KEEL_HOME", "/k"),
                ("GOCACHE", "off"),
            ],
            &[
                ("UV_CACHE_DIR", "/home/example"),
                ("CARGO_HOME", "/"),
                ("PIP_CACHE_DIR", "/home"),
                ("PNPM_HOME", "/p"),
            ],
        ];
        for pairs in environments {
            let output = Command::new("sh")
                .args(["-c", &script, "sh"])
                .args(templates.iter().map(Template::encode))
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", HOME)
                .envs(pairs.iter().copied())
                .output()?;
            assert!(output.status.success(), "{output:?}");
            let shell: Vec<PathBuf> = String::from_utf8(output.stdout)?
                .lines()
                .map(PathBuf::from)
                .collect();
            let rust: Vec<PathBuf> = templates
                .iter()
                .filter_map(|template| {
                    template.expand(Path::new(HOME), |name| {
                        pairs
                            .iter()
                            .find(|(key, _)| *key == name)
                            .map(|(_, value)| OsString::from(value))
                    })
                })
                .collect();
            assert_eq!(shell, rust, "{pairs:?}");
        }
        Ok(())
    }
}
