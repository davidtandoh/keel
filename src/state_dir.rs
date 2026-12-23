//! One resolver for Keel's per-user state directory.
//!
//! Precedence: an explicit path, `KEEL_STATE_DIR`, `KEEL_HOME`, then the default
//! `$HOME/.keel`. Both variables name the state directory itself, in the way
//! `CARGO_HOME` names `~/.cargo`. An empty variable counts as unset. A relative
//! path or one with `..` is an error, so state never lands somewhere surprising.
//! The embedded worker probe applies the same order on the host it runs on.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::managed_fs;

/// Variables that relocate the state directory, highest precedence first.
pub const ENV_NAMES: [&str; 2] = ["KEEL_STATE_DIR", "KEEL_HOME"];
/// Default state directory below the home directory.
pub const DEFAULT_NAME: &str = ".keel";

/// The default location below `home`, ignoring the environment.
pub fn default_in(home: &Path) -> PathBuf {
    home.join(DEFAULT_NAME)
}

/// Apply the precedence to a supplied environment and home directory.
pub fn resolve_from(
    explicit: Option<&Path>,
    env: impl Fn(&str) -> Option<OsString>,
    home: &Path,
) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return managed_fs::absolute(path);
    }
    for name in ENV_NAMES {
        if let Some(value) = env(name).filter(|value| !value.is_empty()) {
            let path = PathBuf::from(value);
            ensure!(
                path.is_absolute() && !path.components().any(|part| part == Component::ParentDir),
                "{name} must be an absolute path without '..'"
            );
            return managed_fs::absolute(&path);
        }
    }
    Ok(default_in(home))
}

/// The state directory for `home`, honouring the process environment.
pub fn for_home(home: &Path) -> Result<PathBuf> {
    resolve_from(None, |name| std::env::var_os(name), home)
}

/// True when the environment relocates state away from the default.
pub fn overridden() -> bool {
    ENV_NAMES
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

/// The current user's state directory.
pub fn resolve(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return managed_fs::absolute(path);
    }
    let home = std::env::var_os("KEEL_TEST_HOME")
        .or_else(|| std::env::var_os("HOME"))
        .context("HOME is unset")?;
    managed_fs::absolute(&for_home(Path::new(&home))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolved(explicit: Option<&str>, env: &[(&str, &str)]) -> Result<PathBuf> {
        resolve_from(
            explicit.map(Path::new),
            |name| {
                env.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(value))
            },
            Path::new("/home/example"),
        )
    }

    #[test]
    fn explicit_path_then_state_dir_then_keel_home_then_default() -> Result<()> {
        let both = [("KEEL_HOME", "/srv/home"), ("KEEL_STATE_DIR", "/srv/state")];
        assert_eq!(resolved(Some("/srv/flag"), &both)?, Path::new("/srv/flag"));
        assert_eq!(resolved(None, &both)?, Path::new("/srv/state"));
        assert_eq!(resolved(None, &both[..1])?, Path::new("/srv/home"));
        assert_eq!(resolved(None, &[])?, Path::new("/home/example/.keel"));
        assert_eq!(
            resolved(None, &[("KEEL_STATE_DIR", ""), ("KEEL_HOME", "/srv/home")])?,
            Path::new("/srv/home"),
            "an empty variable counts as unset"
        );
        Ok(())
    }

    #[test]
    fn unsafe_environment_paths_fail_instead_of_falling_back() {
        for value in ["relative/state", "/srv/../etc"] {
            let error = resolved(None, &[("KEEL_STATE_DIR", value)])
                .err()
                .map(|error| error.to_string());
            assert!(error.is_some_and(|text| text.contains("KEEL_STATE_DIR")));
        }
    }
}
