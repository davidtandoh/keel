use std::fs::{File, OpenOptions};
use std::path::Path;

use anyhow::{Context, Result, ensure};

pub fn open_regular(path: &Path, options: &mut OpenOptions) -> Result<File> {
    crate::input::open_regular(path, options, false)
        .with_context(|| format!("open {}", path.display()))
}

pub fn read_text(path: &Path, max_bytes: usize) -> Result<String> {
    let file = open_regular(path, OpenOptions::new().read(true))?;
    String::from_utf8(bounded_bytes(file, path, max_bytes)?)
        .with_context(|| format!("read {}", path.display()))
}

/// The proposal lifecycle also forbids hard links on read-only inputs.
pub(crate) fn open_single_link(path: &Path) -> Result<File> {
    let path = crate::managed_fs::absolute(path)?;
    crate::managed_fs::regular_file(&path)?;
    Ok(crate::input::open_regular(
        &path,
        OpenOptions::new().read(true),
        true,
    )?)
}

pub(crate) fn read_single_link(path: &Path, max_bytes: usize) -> Result<Vec<u8>> {
    bounded_bytes(open_single_link(path)?, path, max_bytes)
}

fn bounded_bytes(file: File, path: &Path, max_bytes: usize) -> Result<Vec<u8>> {
    let limit = max_bytes as u64;
    let oversized = || format!("{} exceeds the {max_bytes} byte limit", path.display());
    ensure!(file.metadata()?.len() <= limit, "{}", oversized());
    let bytes = crate::input::read_bounded(file, max_bytes)
        .with_context(|| format!("read {}", path.display()))?;
    ensure!(bytes.len() <= max_bytes, "{}", oversized());
    Ok(bytes)
}

pub fn reject_secrets(text: &str) -> Result<()> {
    let key_prefix = text.match_indices("sk-").any(|(index, _)| {
        text[..index]
            .chars()
            .next_back()
            .is_none_or(|character| !character.is_alphanumeric())
    });
    ensure!(
        !key_prefix
            && ![
                concat!("gh", "p_"),
                concat!("AK", "IA"),
                "BEGIN PRIVATE KEY",
                "Bearer "
            ]
            .iter()
            .any(|marker| text.contains(marker)),
        "input contains a possible secret"
    );
    Ok(())
}

/// Limit operator-authored metadata and suppress common credential formats.
pub fn display_metadata(text: &str, limit: usize) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || reject_secrets(text).is_err() || text.chars().any(char::is_control) {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if [
        "api_key",
        "api-key",
        "apikey",
        "access_token",
        "refresh_token",
        "password=",
        "password:",
        "secret=",
        "secret:",
        "token=",
        "authorization:",
        "bearer ",
        concat!("gh", "o_"),
        concat!("gh", "s_"),
        concat!("gh", "u_"),
        concat!("gh", "r_"),
        "github_pat_",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
        || text
            .split_whitespace()
            .any(|word| word.starts_with("eyJ") && word.matches('.').count() >= 2)
    {
        return None;
    }
    Some(text.chars().take(limit).collect())
}

pub fn secret_field(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "authorization"
            | "password"
            | "token"
            | "api_key"
            | "private_key"
            | "secret"
            | "access_token"
            | "refresh_token"
    )
}
