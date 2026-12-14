//! Local worker containment and lease policy. The caller supplies clock and owner observations.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug)]
pub struct ScopeLimits {
    pub memory_bytes: u64,
    pub cpu_percent: u32,
    pub tasks: u32,
}

impl Default for ScopeLimits {
    fn default() -> Self {
        // Bound one local coding harness and its compiler children.
        Self {
            memory_bytes: 4 << 30,
            cpu_percent: 200,
            tasks: 512,
        }
    }
}

pub fn valid_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn unit_name(id: &str) -> Result<String> {
    ensure!(valid_id(id), "invalid lease task ID");
    Ok(format!("keel-task-{id}.scope"))
}

#[derive(Debug)]
pub struct CgroupScopeSpec {
    scope: Option<(String, ScopeLimits)>,
}

impl CgroupScopeSpec {
    pub fn for_task(task_id: &str, systemd_v2: bool, limits: ScopeLimits) -> Result<Self> {
        let unit = unit_name(task_id)?;
        ensure!(
            limits.memory_bytes > 0 && limits.cpu_percent > 0 && limits.tasks > 0,
            "invalid scope limits"
        );
        Ok(Self {
            scope: systemd_v2.then_some((unit, limits)),
        })
    }

    pub fn unit(&self) -> Option<&str> {
        self.scope.as_ref().map(|(unit, _)| unit.as_str())
    }

    pub fn launch_prefix(&self) -> Vec<String> {
        let Some((unit, limits)) = &self.scope else {
            return Vec::new();
        };
        vec![
            "systemd-run".into(),
            "--user".into(),
            "--scope".into(),
            "--quiet".into(),
            format!("--unit={unit}"),
            format!("--property=MemoryMax={}", limits.memory_bytes),
            format!("--property=CPUQuota={}%", limits.cpu_percent),
            format!("--property=TasksMax={}", limits.tasks),
            "--property=Delegate=yes".into(),
            "--property=TimeoutStopSec=2s".into(),
            "--property=SendSIGKILL=yes".into(),
            "--".into(),
        ]
    }

    pub fn stop_argv(&self) -> Option<Vec<String>> {
        let unit = self.unit()?;
        Some(vec![
            "systemctl".into(),
            "--user".into(),
            "stop".into(),
            unit.to_owned(),
        ])
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    Active,
    Draining,
    Reaped,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseRecord {
    pub task_id: String,
    pub worker_id: String,
    pub pid: u32,
    pub pgid: u32,
    pub cgroup_unit: Option<String>,
    pub cgroup_invocation_id: Option<String>,
    pub host_boot_id: String,
    pub start_time_ticks: u64,
    pub lease_expires_epoch_s: u64,
    /// Same-boot monotonic deadline. A wall-clock jump cannot expire a live worker early.
    pub lease_expires_boot_ns: u64,
    pub grace_secs: u64,
    pub state: LeaseState,
    pub ephemeral_dir: Option<PathBuf>,
}

impl LeaseRecord {
    pub fn can_assign(&self) -> bool {
        self.state == LeaseState::Reaped
    }

    /// Apply a planned transition only to the generation that was evaluated.
    pub fn drain(&mut self, action: &ReapAction) -> Result<()> {
        ensure!(
            self.state != LeaseState::Reaped
                && self.task_id == action.task_id
                && self.worker_id == action.worker_id
                && self.host_boot_id == action.host_boot_id
                && self.pid == action.pid
                && self.pgid == action.pgid
                && self.start_time_ticks == action.start_time_ticks,
            "worker lease generation changed"
        );
        self.state = LeaseState::Draining;
        Ok(())
    }

    pub fn finish_draining(&mut self) -> Result<()> {
        ensure!(
            self.state == LeaseState::Draining,
            "worker must be draining"
        );
        self.state = LeaseState::Reaped;
        Ok(())
    }

    pub fn validate(&self, scratch_root: &Path) -> Result<()> {
        ensure!(
            valid_id(&self.task_id) && valid_id(&self.worker_id),
            "invalid lease ID"
        );
        ensure!(
            (2..=i32::MAX as u32).contains(&self.pid) && (2..=i32::MAX as u32).contains(&self.pgid),
            "unsafe process identity"
        );
        ensure!(
            valid_id(&self.host_boot_id) && self.start_time_ticks > 0,
            "missing process fence"
        );
        let unit = unit_name(&self.task_id)?;
        ensure!(
            match (&self.cgroup_unit, &self.cgroup_invocation_id) {
                (Some(_), Some(id)) => id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
                (None, None) => true,
                _ => false,
            },
            "invalid scope invocation fence"
        );
        ensure!(
            self.cgroup_unit.as_ref().is_none_or(|u| u == &unit),
            "invalid lease scope"
        );
        ensure!(
            self.cgroup_unit.is_some() || self.pgid == self.pid,
            "worker must lead its process group"
        );
        if let Some(path) = &self.ephemeral_dir {
            ensure!(
                scratch_root.is_absolute() && path == &scratch_root.join(&self.task_id),
                "scratch path escapes task directory"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct ObservedLease<'a> {
    pub record: &'a LeaseRecord,
    pub owner_gone: bool,
    pub boot_ns: u64,
}

#[derive(Debug, Serialize)]
pub struct ReapAction {
    pub pid: u32,
    pub host_boot_id: String,
    pub start_time_ticks: u64,
    pub task_id: String,
    pub worker_id: String,
    pub pgid: u32,
    pub cgroup_unit: Option<String>,
    pub ephemeral_dir: Option<PathBuf>,
    pub previous_state: LeaseState,
    pub state: LeaseState,
    pub reason: &'static str,
}

pub fn evaluate_leases(
    records: &[ObservedLease<'_>],
    now_epoch_s: u64,
    max_reap_batch: usize,
) -> Vec<ReapAction> {
    evaluate_with_grace(records, now_epoch_s, max_reap_batch, None)
}

pub fn evaluate_with_grace(
    records: &[ObservedLease<'_>],
    now_epoch_s: u64,
    max_reap_batch: usize,
    grace_secs: Option<u64>,
) -> Vec<ReapAction> {
    records
        .iter()
        .filter_map(|view| {
            let r = view.record;
            let grace = grace_secs.unwrap_or(r.grace_secs);
            let expired = now_epoch_s
                .checked_sub(r.lease_expires_epoch_s)
                .is_some_and(|s| s >= grace)
                && view
                    .boot_ns
                    .checked_sub(r.lease_expires_boot_ns)
                    .is_some_and(|ns| ns / 1_000_000_000 >= grace);
            let reason = match r.state {
                LeaseState::Reaped => return None,
                LeaseState::Draining => "resume_draining",
                LeaseState::Active if view.owner_gone => "owner_gone",
                LeaseState::Active if expired => "lease_expired",
                LeaseState::Active => return None,
            };
            Some(ReapAction {
                pid: r.pid,
                host_boot_id: r.host_boot_id.clone(),
                start_time_ticks: r.start_time_ticks,
                task_id: r.task_id.clone(),
                worker_id: r.worker_id.clone(),
                pgid: r.pgid,
                cgroup_unit: r.cgroup_unit.clone(),
                ephemeral_dir: r.ephemeral_dir.clone(),
                previous_state: r.state,
                state: LeaseState::Draining,
                reason,
            })
        })
        .take(max_reap_batch)
        .collect()
}
