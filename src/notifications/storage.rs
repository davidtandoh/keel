//! Bounded, owner-only (`0o600`) persistence for notification state and receipts.

use std::collections::{BTreeMap, VecDeque};
use std::fs::OpenOptions;
use std::io::{Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::engine::{MAX_ACTIVE_KEYS, MonitorSnapshot};
use super::{
    FleetCoverage, NotificationEvent, NotificationReceipt, redact_identifier, redact_summary,
};
use crate::{input, managed_fs};

pub const MAX_STATE_BYTES: usize = 512 * 1024;
pub const MAX_RECEIPTS_ENTRIES: usize = 500;
pub const MAX_RECEIPTS_BYTES: usize = 1024 * 1024;
pub const MAX_RECENT_EVENTS: usize = 100;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationState {
    #[serde(default)]
    pub snapshot: MonitorSnapshot,
    #[serde(default)]
    pub cooldowns: BTreeMap<String, u64>,
    #[serde(default)]
    pub rate_windows: BTreeMap<String, Vec<u64>>,
    #[serde(default)]
    pub recent_events: Vec<NotificationEvent>,
    #[serde(default)]
    pub coverage: FleetCoverage,
    #[serde(default)]
    pub updated_utc: String,
}

impl NotificationState {
    pub fn bound(&mut self) {
        while self.cooldowns.len() > MAX_ACTIVE_KEYS {
            if let Some(oldest) = self
                .cooldowns
                .iter()
                .min_by_key(|&(_, &ts)| ts)
                .map(|(k, _)| k.clone())
            {
                self.cooldowns.remove(&oldest);
            } else {
                break;
            }
        }
        while self.snapshot.active_alerts.len() > MAX_ACTIVE_KEYS {
            if let Some(first) = self.snapshot.active_alerts.iter().next().cloned() {
                self.snapshot.active_alerts.remove(&first);
            } else {
                break;
            }
        }
        while self.snapshot.grace_pending.len() > MAX_ACTIVE_KEYS {
            if let Some(oldest) = self
                .snapshot
                .grace_pending
                .iter()
                .min_by_key(|&(_, &ts)| ts)
                .map(|(k, _)| k.clone())
            {
                self.snapshot.grace_pending.remove(&oldest);
            } else {
                break;
            }
        }
        for window in self.rate_windows.values_mut() {
            if window.len() > MAX_ACTIVE_KEYS {
                let drop_count = window.len() - MAX_ACTIVE_KEYS;
                window.drain(0..drop_count);
            }
        }
        if self.recent_events.len() > MAX_RECENT_EVENTS {
            let drop_count = self.recent_events.len() - MAX_RECENT_EVENTS;
            self.recent_events.drain(0..drop_count);
        }
        for ev in &mut self.recent_events {
            ev.id = redact_identifier(&ev.id);
            ev.dedupe_key = redact_identifier(&ev.dedupe_key);
            ev.source_host = redact_identifier(&ev.source_host);
            ev.summary = redact_summary(&ev.summary);
        }
    }

    pub fn push_events(&mut self, events: &[NotificationEvent]) {
        for ev in events {
            let mut clean = ev.clone();
            clean.id = redact_identifier(&clean.id);
            clean.dedupe_key = redact_identifier(&clean.dedupe_key);
            clean.source_host = redact_identifier(&clean.source_host);
            clean.summary = redact_summary(&clean.summary);
            self.recent_events.push(clean);
        }
        self.bound();
    }
}

pub fn notifications_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("notifications")
}

pub fn state_path(state_dir: &Path) -> PathBuf {
    notifications_dir(state_dir).join("state.json")
}

pub fn receipts_path(state_dir: &Path) -> PathBuf {
    notifications_dir(state_dir).join("receipts.jsonl")
}

pub fn load_state(state_dir: &Path) -> Result<NotificationState> {
    let path = state_path(state_dir);
    if managed_fs::regular_file(&path)?.is_none() {
        return Ok(NotificationState::default());
    }
    let bytes = managed_fs::read_prefix(&path, MAX_STATE_BYTES + 1)?;
    ensure!(
        bytes.len() <= MAX_STATE_BYTES,
        "notification state exceeds {MAX_STATE_BYTES} bytes"
    );
    let mut state: NotificationState =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    state.bound();
    Ok(state)
}

pub fn save_state(state_dir: &Path, state: &mut NotificationState) -> Result<()> {
    let dir = notifications_dir(state_dir);
    managed_fs::create_private_directory(&dir)?;
    state.bound();
    let encoded = serde_json::to_vec(state)?;
    ensure!(
        encoded.len() <= MAX_STATE_BYTES,
        "notification state exceeds {MAX_STATE_BYTES} bytes"
    );
    managed_fs::atomic_write(&state_path(state_dir), &encoded, None)
}

fn redact_receipt(receipt: &NotificationReceipt) -> NotificationReceipt {
    NotificationReceipt {
        event_id: redact_identifier(&receipt.event_id),
        dedupe_key: redact_identifier(&receipt.dedupe_key),
        kind: receipt.kind,
        severity: receipt.severity,
        source_host: redact_identifier(&receipt.source_host),
        channel_id: redact_identifier(&receipt.channel_id),
        outcome: redact_summary(&receipt.outcome),
        http_status: receipt.http_status,
        attempts: receipt.attempts,
        duration_ms: receipt.duration_ms,
        recorded_utc: redact_identifier(&receipt.recorded_utc),
    }
}

pub fn append_receipts(state_dir: &Path, receipts: &[NotificationReceipt]) -> Result<()> {
    if receipts.is_empty() {
        return Ok(());
    }
    let dir = notifications_dir(state_dir);
    managed_fs::create_private_directory(&dir)?;
    let path = receipts_path(state_dir);
    let mut file = input::open_regular(
        &path,
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600),
        true,
    )
    .with_context(|| format!("open {}", path.display()))?;
    file.lock()?;

    let mut previous = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_RECEIPTS_BYTES as u64 + 1)
        .read_to_end(&mut previous)?;
    if previous.len() > MAX_RECEIPTS_BYTES {
        previous.clear();
    }

    let mut entries: VecDeque<Vec<u8>> = VecDeque::new();
    let mut total_bytes = 0usize;
    for raw_line in previous
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        if serde_json::from_slice::<NotificationReceipt>(raw_line).is_ok() {
            total_bytes += raw_line.len() + 1;
            entries.push_back(raw_line.to_vec());
        }
    }
    for receipt in receipts {
        let clean = redact_receipt(receipt);
        let line = serde_json::to_vec(&clean)?;
        if line.len() + 1 > MAX_RECEIPTS_BYTES {
            continue;
        }
        total_bytes += line.len() + 1;
        entries.push_back(line);
        while entries.len() > MAX_RECEIPTS_ENTRIES || total_bytes > MAX_RECEIPTS_BYTES {
            if let Some(evicted) = entries.pop_front() {
                total_bytes = total_bytes.saturating_sub(evicted.len() + 1);
            } else {
                break;
            }
        }
    }

    let mut updated = Vec::with_capacity(total_bytes);
    for entry in entries {
        updated.extend_from_slice(&entry);
        updated.push(b'\n');
    }
    file.rewind()?;
    file.write_all(&updated)?;
    file.set_len(updated.len() as u64)?;
    file.sync_all()?;
    Ok(())
}

pub fn read_receipts(state_dir: &Path, limit: usize) -> Result<Vec<NotificationReceipt>> {
    let path = receipts_path(state_dir);
    if managed_fs::regular_file(&path)?.is_none() {
        return Ok(Vec::new());
    }
    let bytes = managed_fs::read_prefix(&path, MAX_RECEIPTS_BYTES + 1)?;
    let mut out = Vec::new();
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        if let Ok(receipt) = serde_json::from_slice::<NotificationReceipt>(line) {
            out.push(receipt);
        }
    }
    let cap = limit.min(MAX_RECEIPTS_ENTRIES);
    if out.len() > cap {
        let drop_count = out.len() - cap;
        out.drain(0..drop_count);
    }
    out.reverse();
    Ok(out)
}
