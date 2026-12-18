//! Bounded reads and atomic writes for operator-owned config and state paths.

use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};

pub fn absolute(path: &Path) -> Result<PathBuf> {
    ensure!(!path.as_os_str().is_empty(), "path must not be empty");
    let path = std::path::absolute(path)?;
    let mut clean = PathBuf::new();
    for part in path.components() {
        ensure!(
            part != Component::ParentDir,
            "parent traversal is not supported: {}",
            path.display()
        );
        clean.push(part);
    }
    // macOS exposes these system roots through fixed aliases.
    #[cfg(target_os = "macos")]
    for (alias, target) in [("/tmp", "/private/tmp"), ("/var", "/private/var")] {
        if let Ok(rest) = clean.strip_prefix(alias)
            && fs::read_link(alias).is_ok_and(|link| link == Path::new(&target[1..]))
        {
            return Ok(Path::new(target).join(rest));
        }
    }
    Ok(clean)
}

fn checked_metadata_with_links(
    path: &Path,
    directory: bool,
    links_are_absent: bool,
) -> Result<Option<Metadata>> {
    let mut chain = path.ancestors().collect::<Vec<_>>();
    chain.reverse();
    for entry in chain {
        let metadata = match fs::symlink_metadata(entry) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", entry.display()));
            }
        };
        if links_are_absent && metadata.file_type().is_symlink() {
            return Ok(None);
        }
        ensure!(
            !metadata.file_type().is_symlink(),
            "refusing symlink: {}",
            entry.display()
        );
        if entry == path && !directory {
            ensure!(
                metadata.is_file(),
                "expected a regular file: {}",
                entry.display()
            );
            return Ok(Some(metadata));
        }
        ensure!(
            metadata.is_dir(),
            "expected a directory: {}",
            entry.display()
        );
        if entry == path {
            return Ok(Some(metadata));
        }
    }
    Ok(None)
}

fn checked_metadata(path: &Path, directory: bool) -> Result<Option<Metadata>> {
    checked_metadata_with_links(path, directory, false)
}

/// Treat a symlink anywhere in the credential path as an absent credential.
pub fn regular_file_without_links(path: &Path) -> Result<Option<Metadata>> {
    checked_metadata_with_links(path, false, true)
}

pub fn regular_file(path: &Path) -> Result<Option<Metadata>> {
    checked_metadata(path, false)
}

fn read_entries(path: &Path, limit: usize) -> Result<Vec<fs::DirEntry>> {
    let path = absolute(path)?;
    if checked_metadata(&path, true)?.is_none() {
        return Ok(Vec::new());
    }
    Ok(fs::read_dir(path)?.take(limit).collect::<io::Result<_>>()?)
}

/// Bounded sample. The filesystem chooses membership when the limit is exceeded.
pub fn bounded_entries(path: &Path, limit: usize) -> Result<Vec<fs::DirEntry>> {
    let mut entries = read_entries(path, limit)?;
    entries.sort_unstable_by_key(fs::DirEntry::file_name);
    Ok(entries)
}

/// Sorted inventory or None on overflow. Never select from an unordered prefix.
pub fn complete_entries(path: &Path, limit: usize) -> Result<Option<Vec<fs::DirEntry>>> {
    let mut entries = read_entries(path, limit.saturating_add(1))?;
    if entries.len() > limit {
        return Ok(None);
    }
    entries.sort_by_cached_key(fs::DirEntry::file_name);
    Ok(Some(entries))
}

pub fn check_directory(path: &Path) -> Result<()> {
    checked_metadata(path, true)?;
    Ok(())
}

/// Create missing directories with owner-only access, then validate the path again.
pub fn create_private_directory(path: &Path) -> Result<()> {
    if directory(path)?.is_none() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .with_context(|| format!("create {}", path.display()))?;
        check_directory(path)?;
    }
    Ok(())
}

// The open itself refuses a linked leaf and cannot block on a substituted FIFO.
pub fn open_regular(path: &Path) -> Result<File> {
    crate::input::open_regular(path, OpenOptions::new().read(true), false)
        .with_context(|| format!("open {}", path.display()))
}

pub fn read_prefix(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_regular(path)?
        .take(limit as u64)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {}", path.display()))?;
    Ok(bytes)
}

pub fn lock_directory(path: &Path, create: bool) -> Result<File> {
    if checked_metadata(path, true)?.is_none() && create {
        fs::create_dir_all(path).with_context(|| format!("create {}", path.display()))?;
        checked_metadata(path, true)?;
    }
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open directory {}", path.display()))?;
    dir.lock()
        .with_context(|| format!("lock {}", path.display()))?;
    Ok(dir)
}

pub fn atomic_write(path: &Path, bytes: &[u8], permissions: Option<Permissions>) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().context("file has no parent directory")?;
    regular_file(path)?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let staged = parent.join(format!(
        ".keel-stage-{}-{stamp}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)
        .with_context(|| format!("stage {}", path.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("write {}", staged.display()))?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    file.sync_all()
        .with_context(|| format!("sync {}", staged.display()))?;
    regular_file(path)?;
    fs::rename(&staged, path).with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

pub fn directory(path: &Path) -> Result<Option<Metadata>> {
    checked_metadata(path, true)
}

pub fn backup_path(path: &Path) -> Result<PathBuf> {
    let mut name = path
        .file_name()
        .context("file has no filename")?
        .to_os_string();
    name.push(".bak");
    Ok(path.with_file_name(name))
}

pub fn write_with_backup(path: &Path, bytes: &[u8], limit: usize) -> Result<Option<PathBuf>> {
    let Some(metadata) = regular_file(path)? else {
        atomic_write(path, bytes, None)?;
        return Ok(None);
    };
    let original = read_prefix(path, limit + 1)?;
    ensure!(
        original.len() <= limit,
        "backup source exceeds {limit} bytes"
    );
    if original == bytes {
        return Ok(None);
    }
    let backup = backup_path(path)?;
    atomic_write(&backup, &original, Some(metadata.permissions()))?;
    atomic_write(path, bytes, Some(metadata.permissions()))?;
    Ok(Some(backup))
}
