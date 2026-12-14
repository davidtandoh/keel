use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};

pub fn open_regular(path: &Path) -> Result<File> {
    crate::input::open_regular(path, OpenOptions::new().read(true), false)
        .with_context(|| format!("open {}", path.display()))
}

pub fn read_bounded(file: &File, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "file exceeds {limit} bytes");
    Ok(bytes)
}

// Require real directories at every existing component. Allow missing suffixes
// when the caller is about to create a directory or test for an absent path.
pub fn checked_path(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    ensure!(
        !path
            .components()
            .any(|part| matches!(part, Component::ParentDir)),
        "parent traversal is not allowed"
    );
    let mut current = PathBuf::new();
    for part in absolute.components() {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) => ensure!(!meta.is_symlink(), "symlink at {}", current.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(absolute)
}

pub fn create_new(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .with_context(|| format!("create {}", path.display()))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

// Harness configuration and cache roots may be redirected by environment.
// Refuse locations inside a Git checkout, including linked worktrees.
pub fn require_outside_checkout(path: &Path) -> Result<()> {
    for parent in path.parent().into_iter().flat_map(Path::ancestors) {
        match fs::symlink_metadata(parent.join(".git")) {
            Ok(_) => anyhow::bail!("path is inside a Git checkout"),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub fn backup_path(path: &Path, original: &[u8], limit: usize) -> Result<PathBuf> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("configuration name must be UTF-8")?;
    for index in 0..100 {
        let suffix = if index == 0 {
            ".bak".into()
        } else {
            format!(".bak.{index}")
        };
        let backup = checked_path(&path.with_file_name(format!("{name}{suffix}")))?;
        match fs::symlink_metadata(&backup) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(backup),
            Ok(meta) if meta.is_file() => {
                if meta.len() == original.len() as u64
                    && read_bounded(&open_regular(&backup)?, limit)? == original
                {
                    return Ok(backup);
                }
            }
            Ok(_) => anyhow::bail!("backup path must be a regular file"),
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("all 100 configuration backup slots are in use")
}

pub fn replace_with_backup(
    path: &Path,
    backup: &Path,
    original: &[u8],
    updated: &[u8],
    limit: usize,
    revalidate: impl Fn() -> Result<()>,
) -> Result<()> {
    let path = checked_path(path)?;
    require_outside_checkout(&path)?;
    let file = open_regular(&path)?;
    file.try_lock().context("configuration file is locked")?;
    ensure!(
        read_bounded(&file, limit)? == original,
        "configuration changed"
    );
    revalidate()?;
    let backup = checked_path(backup)?;
    if !backup.exists() {
        create_new(&backup, original, 0o600)?;
    }
    ensure!(
        read_bounded(&open_regular(&backup)?, limit)? == original,
        "backup differs from original configuration"
    );
    let staged = path.with_extension(format!("keel-stage-{}", std::process::id()));
    let original_meta = file.metadata()?;
    create_new(&staged, updated, original_meta.mode() & 0o777)?;
    let current = open_regular(&checked_path(&path)?)?;
    let meta = current.metadata()?;
    ensure!(
        (meta.dev(), meta.ino()) == (original_meta.dev(), original_meta.ino())
            && read_bounded(&current, limit)? == original,
        "configuration changed; preserved staged copy at {}",
        staged.display()
    );
    revalidate()?;
    fs::rename(&staged, &path)?;
    Ok(())
}
