//! Watch-first admission and a durable, append-only milestone takeover ledger.

use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{input, managed_fs, session_backend::SessionBackendKind};

const AUDIT_BYTES: usize = 4 * 1024 * 1024;
const RECEIPT_BYTES: usize = 4096;
// Fail immediately so a caller can retry without waiting behind an effect.
const LOCK_TIMEOUT: Duration = Duration::ZERO;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    #[default]
    Watch,
    Takeover,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProtocolError {
    WatchModeReadOnly,
    Busy,
    RecoveryRequired,
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WatchModeReadOnly => f.write_str("watch mode is read-only"),
            Self::Busy => write!(
                f,
                "takeover gate busy ({} ms lock timeout)",
                LOCK_TIMEOUT.as_millis()
            ),
            Self::RecoveryRequired => {
                f.write_str("torn takeover receipt; use forced handback to recover")
            }
        }
    }
}

impl std::error::Error for ProtocolError {}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Action {
    #[serde(rename = "worker.takeover.start")]
    Start,
    #[serde(rename = "worker.takeover.end")]
    End,
    #[serde(rename = "worker.takeover.recovery")]
    Recovery,
    #[serde(rename = "worker.nudge")]
    Nudge,
}

#[derive(Debug)]
pub enum NudgeKind {
    Prompt(String),
    /// Send SIGINT to the worker.
    Interrupt,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NudgeOutcome {
    Sent,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuditReceipt {
    pub event: Action,
    /// Unix timestamp in milliseconds.
    pub timestamp: u64,
    pub worker_id: String,
    pub host: String,
    pub backend: SessionBackendKind,
    pub reason: String,
    pub paused_loop: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<NudgeOutcome>,
}

pub struct TakeoverGate {
    directory: PathBuf,
}

/// Proof of an active worker's write authorization. Holds the gate until dropped.
pub struct TakeoverLease {
    _guard: GateLease,
}

pub struct GateLease {
    lock: File,
    latest: Option<AuditReceipt>,
    complete_bytes: usize,
    torn: bool,
}

impl GateLease {
    pub fn active(&self) -> Option<&AuditReceipt> {
        self.latest
            .as_ref()
            .filter(|receipt| receipt.event == Action::Start)
    }

    pub fn recovery_required(&self) -> bool {
        self.torn
    }

    fn require_clean(&self) -> Result<()> {
        ensure!(!self.torn, ProtocolError::RecoveryRequired);
        Ok(())
    }

    fn authorize(&self, worker_id: &str) -> Result<&AuditReceipt> {
        self.require_clean()?;
        self.active()
            .filter(|receipt| receipt.worker_id == worker_id)
            .ok_or_else(|| ProtocolError::WatchModeReadOnly.into())
    }
}

impl Drop for GateLease {
    fn drop(&mut self) {
        // A child forked by another thread shares this lock until it calls exec.
        // Closing our descriptor would leave the gate busy for that window.
        // Closing still releases the lock if this explicit unlock fails.
        let _ = self.lock.unlock();
    }
}

impl TakeoverGate {
    pub fn for_milestone(milestone: &str) -> Result<Self> {
        let home = std::env::var_os("KEEL_TEST_HOME")
            .or_else(|| std::env::var_os("HOME"))
            .context("HOME is not set")?;
        Self::at_home(Path::new(&home), milestone)
    }

    pub fn at_home(home: &Path, milestone: &str) -> Result<Self> {
        ensure!(
            (2..=64).contains(&milestone.len())
                && milestone.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                && milestone.bytes().all(|b| b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'-' | b'_')),
            "invalid milestone id"
        );
        Ok(Self {
            directory: crate::state_dir::for_home(&managed_fs::absolute(home)?)?
                .join("milestones")
                .join(milestone),
        })
    }

    fn audit_path(&self) -> PathBuf {
        self.directory.join("takeover.jsonl")
    }

    pub fn lease(&self) -> Result<GateLease> {
        self.lock(false)
    }

    fn lock(&self, shared: bool) -> Result<GateLease> {
        managed_fs::check_directory(&self.directory)?;
        let lock = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.directory)
            .context("open takeover directory")?;
        // try_lock_shared and try_lock use the same zero-wait policy.
        match if shared {
            lock.try_lock_shared()
        } else {
            lock.try_lock()
        } {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Err(ProtocolError::Busy.into()),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let mut lease = GateLease {
            lock,
            latest: None,
            complete_bytes: 0,
            torn: false,
        };
        let path = self.audit_path();
        if managed_fs::regular_file(&path)?.is_some() {
            let mut file = managed_fs::open_regular(&path)?;
            let bytes = usize::try_from(file.metadata()?.len())?;
            ensure!(bytes <= AUDIT_BYTES, "takeover ledger too large");
            // A crash can leave one partial receipt after the last complete receipt.
            let offset = bytes.saturating_sub(2 * RECEIPT_BYTES + 1);
            file.seek(SeekFrom::Start(offset as u64))?;
            let tail = input::read_bounded(file, 2 * RECEIPT_BYTES + 1)?;
            lease.torn = !tail.is_empty() && !tail.ends_with(b"\n");
            if let Some(end) = tail.iter().rposition(|byte| *byte == b'\n') {
                lease.complete_bytes = offset + end + 1;
                let body = &tail[..end];
                let line = match body.iter().rposition(|byte| *byte == b'\n') {
                    Some(index) => &body[index + 1..],
                    None if offset == 0 => body,
                    None => anyhow::bail!("takeover receipt too large"),
                };
                let receipt: AuditReceipt = serde_json::from_slice(line)?;
                ensure!(receipt.paused_loop, "invalid takeover receipt");
                lease.latest = Some(receipt);
            } else {
                ensure!(offset == 0, "takeover receipt too large");
            }
        }
        Ok(lease)
    }

    pub fn write_lease(&self, worker_id: &str) -> Result<TakeoverLease> {
        let guard = self.lease()?;
        guard.authorize(worker_id)?;
        Ok(TakeoverLease { _guard: guard })
    }

    pub fn check_write(&self, worker_id: &str) -> Result<()> {
        self.lock(true)?.authorize(worker_id)?;
        Ok(())
    }

    /// Authorize and forward one stdin operation while handback is excluded.
    pub fn with_write<T>(&self, worker_id: &str, write: impl FnOnce() -> Result<T>) -> Result<T> {
        let _lease = self.write_lease(worker_id)?;
        write()
    }

    pub fn mode(&self, worker_id: &str) -> Result<SessionMode> {
        let lease = self.lock(true)?;
        Ok(
            if lease
                .active()
                .is_some_and(|active| active.worker_id == worker_id)
            {
                SessionMode::Takeover
            } else {
                SessionMode::Watch
            },
        )
    }

    pub fn start(
        &self,
        worker_id: &str,
        host: &str,
        backend: SessionBackendKind,
        reason: &str,
    ) -> Result<AuditReceipt> {
        let lease = self.lease()?;
        lease.require_clean()?;
        ensure!(lease.active().is_none(), "milestone already in takeover");
        let receipt = Self::receipt(Action::Start, worker_id, host, backend, reason)?;
        self.append(&lease, receipt)
    }

    pub fn handback(
        &self,
        worker_id: &str,
        reason: &str,
        continuation: Option<String>,
        force: bool,
    ) -> Result<AuditReceipt> {
        let lease = self.lease()?;
        let mut receipt = if force && lease.torn {
            if let Some(latest) = &lease.latest {
                ensure!(
                    latest.worker_id == worker_id,
                    ProtocolError::WatchModeReadOnly
                );
            }
            Self::receipt(
                Action::Recovery,
                worker_id,
                lease
                    .latest
                    .as_ref()
                    .map_or("unknown", |latest| &latest.host),
                lease
                    .latest
                    .as_ref()
                    .map_or(SessionBackendKind::None, |latest| latest.backend),
                reason,
            )?
        } else {
            let active = lease.authorize(worker_id)?;
            Self::receipt(Action::End, worker_id, &active.host, active.backend, reason)?
        };
        if let Some(note) = &continuation {
            ensure!(
                !note.trim().is_empty() && note.len() <= 1024,
                "invalid continuation note"
            );
        }
        receipt.continuation = continuation;
        self.append(&lease, receipt)
    }

    /// Forward one nudge and record the result while takeover is excluded.
    pub fn nudge(
        &self,
        worker_id: &str,
        host: &str,
        backend: SessionBackendKind,
        reason: &str,
        kind: NudgeKind,
        send: impl FnOnce(&NudgeKind) -> Result<()>,
    ) -> Result<AuditReceipt> {
        let lease = self.lease()?;
        lease.require_clean()?;
        ensure!(lease.active().is_none(), "milestone already in takeover");
        let mut receipt = Self::receipt(Action::Nudge, worker_id, host, backend, reason)?;
        // Validate capacity for either outcome before forwarding the request.
        receipt.outcome = Some(NudgeOutcome::Failed);
        Self::encode(&lease, &receipt)?;
        let result = send(&kind);
        if result.is_ok() {
            receipt.outcome = Some(NudgeOutcome::Sent);
        }
        let receipt = self.append(&lease, receipt)?;
        result?;
        Ok(receipt)
    }

    fn receipt(
        event: Action,
        worker_id: &str,
        host: &str,
        backend: SessionBackendKind,
        reason: &str,
    ) -> Result<AuditReceipt> {
        ensure!(
            event == Action::Recovery
                || matches!(
                    backend,
                    SessionBackendKind::Herdr | SessionBackendKind::Rex | SessionBackendKind::Tmux
                ),
            "backend does not support terminal input"
        );
        for (value, max) in [(worker_id, 128), (host, 64), (reason, 1024)] {
            ensure!(
                !value.trim().is_empty()
                    && value.len() <= max
                    && !value.chars().any(char::is_control),
                "invalid takeover receipt field"
            );
        }
        Ok(AuditReceipt {
            event,
            timestamp: SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
            worker_id: worker_id.into(),
            host: host.into(),
            backend,
            reason: reason.into(),
            paused_loop: true,
            continuation: None,
            outcome: None,
        })
    }

    fn encode(lease: &GateLease, receipt: &AuditReceipt) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec(receipt)?;
        bytes.push(b'\n');
        let reserve = if matches!(receipt.event, Action::Start | Action::Nudge) {
            RECEIPT_BYTES
        } else {
            0
        };
        ensure!(bytes.len() <= RECEIPT_BYTES, "takeover receipt too large");
        ensure!(
            lease.complete_bytes + bytes.len() + reserve <= AUDIT_BYTES,
            "takeover ledger is full"
        );
        Ok(bytes)
    }

    fn append(&self, lease: &GateLease, receipt: AuditReceipt) -> Result<AuditReceipt> {
        let bytes = Self::encode(lease, &receipt)?;
        let path = self.audit_path();
        if receipt.event == Action::Recovery {
            let mut ledger = managed_fs::read_prefix(&path, lease.complete_bytes)?;
            ensure!(
                ledger.len() == lease.complete_bytes,
                "takeover ledger changed during recovery"
            );
            ledger.extend_from_slice(&bytes);
            managed_fs::atomic_write(&path, &ledger, None)?;
        } else {
            let mut file = input::open_regular(
                &path,
                OpenOptions::new().append(true).create(true).mode(0o600),
                true,
            )?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        lease.lock.sync_all()?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_a_lease_releases_a_lock_shared_with_a_forked_child() -> Result<()> {
        let home = std::env::temp_dir().join(format!("keel-takeover-{}", std::process::id()));
        let gate = TakeoverGate::at_home(&home, "sample")?;
        std::fs::create_dir_all(&gate.directory)?;
        let lease = gate.lease()?;
        // A duplicate shares the open file description, as a forked child's copy does.
        let inherited = lease.lock.try_clone()?;
        let busy = gate.lease().err().context("held gate was not busy")?;
        assert_eq!(
            busy.downcast_ref::<ProtocolError>(),
            Some(&ProtocolError::Busy)
        );
        drop(lease);
        let released = gate.lease().map(drop);
        drop(inherited);
        std::fs::remove_dir_all(&home)?;
        released
    }
}
