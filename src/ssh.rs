//! Shared XDG config roots and strict OpenSSH command construction.

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Result, ensure};

use crate::schema;

/// Return the validated absolute XDG config directory (`$XDG_CONFIG_HOME` or `$HOME/.config`).
pub fn user_config_root() -> Result<Option<PathBuf>> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        Some(xdg) => PathBuf::from(xdg),
        None => match std::env::var_os("HOME").filter(|value| !value.is_empty()) {
            Some(home) => PathBuf::from(home).join(".config"),
            None => return Ok(None),
        },
    };
    ensure!(
        base.is_absolute()
            && !base
                .components()
                .any(|part| part == std::path::Component::ParentDir),
        "configuration root must be absolute"
    );
    Ok(Some(base))
}

/// Return the default Keel fleet manifest path under the user's XDG config root.
pub fn user_config_path() -> Result<Option<PathBuf>> {
    Ok(user_config_root()?.map(|root| root.join("keel/fleet.yaml")))
}

/// Return the isolated Keel-managed `known_hosts` path under the user's XDG config root.
pub fn keel_known_hosts_path() -> Result<Option<PathBuf>> {
    Ok(user_config_root()?.map(|root| root.join("keel/known_hosts")))
}

fn home_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty())?;
    let path = PathBuf::from(home);
    (path.is_absolute()
        && !path
            .components()
            .any(|part| part == std::path::Component::ParentDir))
    .then_some(path)
}

fn read_ssh_config_text() -> Option<String> {
    let path = home_dir()?.join(".ssh/config");
    let _ = crate::managed_fs::regular_file_without_links(&path).ok()??;
    let bytes =
        crate::managed_fs::read_prefix(&path, crate::discover::MAX_SSH_CONFIG_BYTES + 1).ok()?;
    if bytes.len() > crate::discover::MAX_SSH_CONFIG_BYTES {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn expand_ssh_known_hosts_path(raw: &str, home: Option<&PathBuf>) -> Option<String> {
    let resolved = if let Some(rest) = raw.strip_prefix("~/") {
        let home = home?;
        home.join(rest).to_string_lossy().into_owned()
    } else if raw == "~" {
        home?.to_string_lossy().into_owned()
    } else {
        raw.to_owned()
    };
    if resolved.is_empty()
        || resolved.contains("..")
        || resolved
            .chars()
            .any(|ch| matches!(ch, '"' | '\n' | '\r' | '\0') || ch.is_control())
    {
        return None;
    }
    Some(resolved)
}

/// Return an OpenSSH `UserKnownHostsFile` option layering Keel's isolated file
/// ahead of any custom `~/.ssh/config` `UserKnownHostsFile` and `~/.ssh/known_hosts`.
pub fn known_hosts_option_for(identity: Option<&str>) -> Option<String> {
    let path = keel_known_hosts_path().ok().flatten()?;
    let display = path.to_string_lossy();
    if display.is_empty()
        || display
            .chars()
            .any(|ch| matches!(ch, '"' | '\n' | '\r' | '\0'))
    {
        return None;
    }
    let mut files = vec![display.into_owned()];
    let home = home_dir();
    if let Some(identity) = identity
        && let Some(config_text) = read_ssh_config_text()
    {
        for raw_file in crate::discover::ssh_config_known_hosts_files(&config_text, identity) {
            if let Some(expanded) = expand_ssh_known_hosts_path(&raw_file, home.as_ref())
                && !files.iter().any(|existing| existing == &expanded)
            {
                files.push(expanded);
            }
        }
    }
    let default_user_kh = "~/.ssh/known_hosts".to_owned();
    if !files.iter().any(|existing| existing == &default_user_kh) {
        files.push(default_user_kh);
    }
    let joined = files
        .into_iter()
        .map(|entry| format!("\"{entry}\""))
        .collect::<Vec<_>>()
        .join(" ");
    Some(format!("UserKnownHostsFile={joined}"))
}

/// Return an OpenSSH `UserKnownHostsFile` option layering Keel's isolated file
/// ahead of the user's default `~/.ssh/known_hosts`.
pub fn known_hosts_option() -> Option<String> {
    known_hosts_option_for(None)
}

/// Shared hardened OpenSSH options applied to every Keel SSH command.
pub const STRICT_SSH_OPTIONS: &[&str] = &[
    "StrictHostKeyChecking=yes",
    "UpdateHostKeys=no",
    "ControlPath=none",
    "PermitLocalCommand=no",
    "ClearAllForwardings=yes",
    "ForwardAgent=no",
    "ProxyCommand=none",
    "ProxyJump=none",
    "RemoteCommand=none",
];

/// Apply Keel's standard hardened OpenSSH flags to an existing command, preserving
/// any custom `UserKnownHostsFile` configured for `identity` in `~/.ssh/config`.
pub fn apply_strict_options_for(
    command: &mut Command,
    connect_timeout_secs: u64,
    disable_tty: bool,
    identity: Option<&str>,
) {
    command.args([
        "-o",
        "BatchMode=yes",
        "-o",
        &format!("ConnectTimeout={connect_timeout_secs}"),
    ]);
    for opt in STRICT_SSH_OPTIONS {
        command.args(["-o", opt]);
    }
    if let Some(option) = known_hosts_option_for(identity) {
        command.args(["-o", &option]);
    }
    if disable_tty {
        command.arg("-T");
    }
}

/// Apply Keel's standard hardened OpenSSH flags to an existing command.
pub fn apply_strict_options(command: &mut Command, connect_timeout_secs: u64, disable_tty: bool) {
    apply_strict_options_for(command, connect_timeout_secs, disable_tty, None);
}

/// Construct a hardened non-interactive OpenSSH command targeting `identity`.
pub fn ssh_command(
    identity: &str,
    connect_timeout_secs: u64,
    remote_command: &str,
) -> Result<Command> {
    ensure!(schema::valid_ssh(identity), "invalid SSH destination");
    let mut command = Command::new("ssh");
    apply_strict_options_for(&mut command, connect_timeout_secs, true, Some(identity));
    command.args(["--", identity, remote_command]);
    Ok(command)
}

// SSH wire strings carry a big-endian length. Never allocate from that length.
fn wire_string<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (len, rest) = input.split_first_chunk::<4>()?;
    let (field, rest) = rest.split_at_checked(u32::from_be_bytes(*len) as usize)?;
    *input = rest;
    Some(field)
}

fn valid_public_blob(kind: &str, mut blob: &[u8]) -> bool {
    if wire_string(&mut blob) != Some(kind.as_bytes()) {
        return false;
    }
    let valid = match kind {
        "ssh-ed25519" => wire_string(&mut blob).is_some_and(|key| key.len() == 32),
        "ecdsa-sha2-nistp256" => {
            wire_string(&mut blob) == Some(b"nistp256")
                && wire_string(&mut blob).is_some_and(|point| point.len() == 65 && point[0] == 4)
        }
        "ssh-rsa" => {
            let positive = |n: &[u8]| matches!(n, [1..=127, ..] | [0, 128..=255, ..]);
            wire_string(&mut blob).is_some_and(positive)
                && wire_string(&mut blob).is_some_and(positive)
        }
        _ => false,
    };
    valid && blob.is_empty()
}

/// OpenSSH hashes the decoded public blob, including its embedded algorithm.
pub(crate) fn host_key_fingerprint(kind: &str, data: &str) -> Result<String> {
    use crate::terminal_ws::{base64_decode, base64_encode};
    let blob =
        base64_decode(data).ok_or_else(|| anyhow::anyhow!("invalid base64 host key payload"))?;
    ensure!(
        base64_encode(&blob) == data && valid_public_blob(kind, &blob),
        "invalid SSH public key blob"
    );
    let digest = crate::dispatch::sha256_bytes(&blob);
    Ok(format!(
        "SHA256:{}",
        base64_encode(&digest).trim_end_matches('=')
    ))
}
