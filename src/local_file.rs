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

fn match_secret_prefix(rest: &str) -> Option<usize> {
    const EXACT_PREFIXES: &[&str] = &[
        "sk-",
        concat!("gh", "p_"),
        concat!("gh", "o_"),
        concat!("gh", "u_"),
        concat!("gh", "s_"),
        concat!("gh", "r_"),
        concat!("github", "_pat_"),
        "tskey-",
        concat!("AK", "IA"),
        "AIza",
        "xoxb-",
    ];
    if let Some(p) = EXACT_PREFIXES.iter().find(|p| rest.starts_with(*p)) {
        return Some(p.len());
    }
    const CI_PREFIXES: &[&str] = &[
        "bearer ",
        "api-key=",
        "api-key:",
        "api_key=",
        "api_key:",
        "password=",
        "password:",
        "token=",
        "token:",
    ];
    let mut prefix_buf = String::with_capacity(16);
    for ch in rest.chars().take(16) {
        for lc in ch.to_lowercase() {
            prefix_buf.push(lc);
        }
    }
    if let Some(p) = CI_PREFIXES.iter().find(|p| prefix_buf.starts_with(*p)) {
        let after = rest.get(p.len()..).unwrap_or("");
        let skip_ws = after.len() - after.trim_start_matches([' ', '\t']).len();
        return Some(p.len() + skip_ws);
    }
    None
}

/// Redact common credential formats and private key blocks in free text.
pub fn redact(text: &str) -> String {
    let mut output = String::new();
    let mut offset = 0;
    while offset < text.len() {
        let rest = &text[offset..];
        if rest.starts_with("-----BEGIN ") && rest.contains("PRIVATE KEY-----") {
            if let Some(end) = rest.find("-----END ")
                && let Some(close) = rest[end + "-----END ".len()..].find("-----")
            {
                offset += end + "-----END ".len() + close + 5;
                output.push_str("[REDACTED]");
                continue;
            }
            output.push_str("[REDACTED]");
            break;
        }
        if let Some(prefix_len) = match_secret_prefix(rest) {
            let value = &rest[prefix_len..];
            let len = value
                .find(|ch: char| {
                    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | '}' | ']' | '&')
                })
                .unwrap_or(value.len());
            if len > 0 {
                output.push_str("[REDACTED]");
                offset += prefix_len + len;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap_or_default();
        output.push(ch);
        offset += ch.len_utf8();
    }
    output
}
