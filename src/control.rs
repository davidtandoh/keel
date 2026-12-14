//! Local emergency dispatch and action controls.
use std::fs::{DirBuilder, File, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Result, ensure};
use clap::{ArgGroup, Args};
use serde::{Deserialize, Serialize};

use crate::{jobs, managed_fs};

const MAX_STATE_BYTES: usize = 4096;
const STOP_ACTIVE: &str = "control_stop_active";

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ControlState {
    pub paused: bool,
    pub block_new: bool,
    pub revoke_l3: bool,
    pub reason: Option<String>,
    pub updated_utc: Option<String>,
}

impl ControlState {
    pub fn blocks_new_dispatch(&self) -> bool {
        self.block_new || self.paused
    }

    pub fn ensure_dispatch_allowed(&self) -> Result<()> {
        ensure!(!self.blocks_new_dispatch(), STOP_ACTIVE);
        Ok(())
    }
}

pub fn state() -> Result<ControlState> {
    read(&jobs::state_dir()?)
}

pub fn read(dir: &Path) -> Result<ControlState> {
    let path = dir.join("control.json");
    if managed_fs::regular_file(&path)?.is_none() {
        return Ok(ControlState::default());
    }
    let bytes = managed_fs::read_prefix(&path, MAX_STATE_BYTES + 1)?;
    ensure!(
        bytes.len() <= MAX_STATE_BYTES,
        "control state exceeds size limit"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) fn lock_private_directory(dir: &Path) -> Result<File> {
    if managed_fs::directory(dir)?.is_none() {
        match DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    managed_fs::lock_directory(dir, false)
}

#[derive(Args)]
#[command(group(ArgGroup::new("action").args(["status", "pause", "block_new", "revoke_l3", "clear"])))]
pub struct Options {
    /// Read the current control flags.
    #[arg(long)]
    status: bool,
    /// Pause new dispatch.
    #[arg(long)]
    pause: bool,
    /// Block new dispatch and mutating operator actions.
    #[arg(long)]
    block_new: bool,
    /// Require explicit confirmation for operator actions.
    #[arg(long)]
    revoke_l3: bool,
    /// Reset every emergency stop flag.
    #[arg(long)]
    clear: bool,
    #[arg(long, conflicts_with_all = ["status", "clear"])]
    reason: Option<String>,
    #[arg(long)]
    pub json: bool,
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let mutates = options.pause || options.block_new || options.revoke_l3 || options.clear;
    ensure!(
        mutates || options.reason.is_none(),
        "--reason requires a stop action"
    );
    let current = if mutates {
        let dir = jobs::state_dir()?;
        let _lock = lock_private_directory(&dir)?;
        let prior = read(&dir)?;
        let current = if options.clear {
            ControlState {
                updated_utc: Some(jobs::now()?),
                ..ControlState::default()
            }
        } else {
            ControlState {
                paused: prior.paused || options.pause,
                block_new: prior.block_new || options.block_new || options.pause,
                revoke_l3: prior.revoke_l3 || options.revoke_l3,
                reason: options.reason.or(prior.reason),
                updated_utc: Some(jobs::now()?),
            }
        };
        let bytes = serde_json::to_vec(&current)?;
        ensure!(
            bytes.len() <= MAX_STATE_BYTES,
            "control state exceeds size limit"
        );
        _lock.set_permissions(Permissions::from_mode(0o700))?;
        managed_fs::atomic_write(
            &dir.join("control.json"),
            &bytes,
            Some(Permissions::from_mode(0o600)),
        )?;
        current
    } else {
        state()?
    };
    if options.json {
        crate::json(out, &current)?;
    } else {
        writeln!(
            out,
            "Paused: {}\nBlock new: {}\nRevoke L3: {}",
            current.paused, current.block_new, current.revoke_l3
        )?;
        if let Some(reason) = current.reason {
            writeln!(out, "Reason: {}", crate::terminal(&reason))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}
