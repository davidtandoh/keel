//! One resolver for the directories that hold project checkouts.
//!
//! Precedence: explicit roots, then `KEEL_WORKSPACE_ROOTS`, then the conventional
//! folders that exist under the home directory. The first conventional folder is
//! the creation default when none exists.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::managed_fs;

/// Colon-separated absolute or `~/` paths. Replaces the conventional folders.
pub const ENV: &str = "KEEL_WORKSPACE_ROOTS";

/// Folders under the home directory that commonly hold checkouts, in priority order.
pub const CONVENTIONAL: [&str; 8] = [
    "workspace",
    "code",
    "projects",
    "src",
    "dev",
    "repos",
    "git",
    "kits",
];

pub const MAX_ROOTS: usize = 16;

/// Resolve roots from the environment or the conventional folders.
pub fn resolve(home: &Path) -> Result<Vec<PathBuf>> {
    resolve_from(&[], std::env::var_os(ENV).as_deref(), home)
}

/// Like [`resolve`], with an explicit root (such as a CLI flag) taking precedence.
pub fn resolve_with(explicit: Option<&Path>, home: &Path) -> Result<Vec<PathBuf>> {
    match explicit {
        Some(path) => resolve_from(&[path.to_path_buf()], None, home),
        None => resolve(home),
    }
}

/// Pure precedence logic, apart from the existence check on conventional folders.
pub fn resolve_from(
    explicit: &[PathBuf],
    env: Option<&OsStr>,
    home: &Path,
) -> Result<Vec<PathBuf>> {
    let mut roots = Vec::new();
    for path in explicit {
        push(&mut roots, managed_fs::absolute(&expand_home(path, home))?)?;
    }
    if !roots.is_empty() {
        return Ok(roots);
    }
    for path in env.into_iter().flat_map(std::env::split_paths) {
        if path.as_os_str().is_empty() {
            continue;
        }
        let path = expand_home(&path, home);
        ensure!(
            path.is_absolute(),
            "{ENV} entries must be absolute or start with ~/"
        );
        let path = managed_fs::absolute(&path).with_context(|| format!("invalid {ENV} entry"))?;
        ensure!(
            path.parent().is_some(),
            "{ENV} must not contain the filesystem root"
        );
        push(&mut roots, path)?;
    }
    if !roots.is_empty() {
        return Ok(roots);
    }
    let home = managed_fs::absolute(home)?;
    roots.extend(
        CONVENTIONAL
            .iter()
            .map(|name| home.join(name))
            .filter(|path| is_directory(path)),
    );
    if roots.is_empty() {
        roots.push(home.join(CONVENTIONAL[0]));
    }
    Ok(roots)
}

/// Whether `path` is strictly inside one of `roots`. Compares normalized paths only.
pub fn contains(roots: &[PathBuf], path: &Path) -> bool {
    roots
        .iter()
        .any(|root| path != root && path.starts_with(root))
}

/// Locate a project folder by name, preferring a Git checkout over a plain folder.
/// Falls back to the path a new project would use under the first root.
pub fn project_dir(roots: &[PathBuf], name: &str) -> Result<PathBuf> {
    let candidates: Vec<_> = roots.iter().map(|root| root.join(name)).collect();
    candidates
        .iter()
        .find(|path| is_directory(path) && is_directory(&path.join(".git")))
        .or_else(|| candidates.iter().find(|path| is_directory(path)))
        .or_else(|| candidates.first())
        .cloned()
        .context("no workspace root is configured")
}

/// Whether any root exists. Symlinked roots are an error, not a silent skip.
pub fn any_exists(roots: &[PathBuf]) -> Result<bool> {
    let mut found = false;
    for root in roots {
        found |= managed_fs::directory(root)?.is_some();
    }
    Ok(found)
}

fn is_directory(path: &Path) -> bool {
    managed_fs::directory(path).is_ok_and(|metadata| metadata.is_some())
}

fn push(roots: &mut Vec<PathBuf>, path: PathBuf) -> Result<()> {
    if !roots.contains(&path) {
        ensure!(
            roots.len() < MAX_ROOTS,
            "at most {MAX_ROOTS} workspace roots are supported"
        );
        roots.push(path);
    }
    Ok(())
}

/// Validate a configured workspace root entry: absolute or `~/`, with no
/// parent traversal, control characters, or bare filesystem/home root.
pub fn valid_root_entry(path: &str) -> bool {
    if path.is_empty() || path.len() > 4096 || path.chars().any(char::is_control) {
        return false;
    }
    if path.split(['/', '\\']).any(|part| part == "..") {
        return false;
    }
    if let Some(rest) = path.strip_prefix("~/") {
        !rest.is_empty() && rest != "/"
    } else {
        path.starts_with('/') && path != "/"
    }
}

pub fn expand_home(path: &Path, home: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => home.join(rest),
        Err(_) => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Home(PathBuf);

    impl Home {
        fn new() -> Result<Self> {
            let path = std::env::temp_dir().join(format!(
                "keel-roots-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path)?;
            Ok(Self(path.canonicalize()?))
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn precedence_is_explicit_then_environment_then_existing_conventional() -> Result<()> {
        let home = Home::new()?;
        let root = &home.0;
        assert_eq!(
            resolve_from(&[], None, root)?,
            vec![root.join("workspace")],
            "creation default"
        );
        fs::create_dir(root.join("dev"))?;
        fs::create_dir(root.join("code"))?;
        let conventional = vec![root.join("code"), root.join("dev")];
        assert_eq!(resolve_from(&[], None, root)?, conventional);
        assert_eq!(
            resolve_from(&[], Some(OsStr::new("")), root)?,
            conventional,
            "an empty variable is unset"
        );
        let env = OsStr::new("~/checkouts:/srv/repos::~/checkouts/");
        assert_eq!(
            resolve_from(&[], Some(env), root)?,
            vec![root.join("checkouts"), PathBuf::from("/srv/repos")]
        );
        assert_eq!(
            resolve_from(&[PathBuf::from("/opt/explicit")], Some(env), root)?,
            vec![PathBuf::from("/opt/explicit")]
        );
        Ok(())
    }

    #[test]
    fn environment_entries_fail_closed() -> Result<()> {
        let home = Home::new()?;
        for invalid in ["relative", "/", "/srv/../etc", "~/a/../b", "~other/repos"] {
            assert!(
                resolve_from(&[], Some(OsStr::new(invalid)), &home.0).is_err(),
                "{invalid}"
            );
        }
        let many = (0..=MAX_ROOTS)
            .map(|index| format!("/srv/{index}"))
            .collect::<Vec<_>>()
            .join(":");
        assert!(resolve_from(&[], Some(OsStr::new(&many)), &home.0).is_err());
        Ok(())
    }

    #[test]
    fn symlinked_conventional_folder_is_not_a_root() -> Result<()> {
        let home = Home::new()?;
        fs::create_dir(home.0.join("elsewhere"))?;
        std::os::unix::fs::symlink(home.0.join("elsewhere"), home.0.join("code"))?;
        assert_eq!(
            resolve_from(&[], None, &home.0)?,
            vec![home.0.join("workspace")]
        );
        Ok(())
    }

    #[test]
    fn containment_is_strict_and_component_aware() {
        let roots = [PathBuf::from("/a/code"), PathBuf::from("/b")];
        assert!(contains(&roots, Path::new("/a/code/demo")));
        assert!(contains(&roots, Path::new("/b/x/y")));
        for outside in ["/a/code", "/a/code-other/demo", "/a", "/c"] {
            assert!(!contains(&roots, Path::new(outside)), "{outside}");
        }
    }

    #[test]
    fn project_lookup_searches_every_root_and_prefers_checkouts() -> Result<()> {
        let home = Home::new()?;
        let roots = [home.0.join("one"), home.0.join("two")];
        assert_eq!(project_dir(&roots, "demo")?, roots[0].join("demo"));
        fs::create_dir_all(roots[0].join("demo"))?;
        assert_eq!(project_dir(&roots, "demo")?, roots[0].join("demo"));
        fs::create_dir_all(roots[1].join("demo/.git"))?;
        assert_eq!(project_dir(&roots, "demo")?, roots[1].join("demo"));
        Ok(())
    }
}
