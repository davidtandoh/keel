//! Host adapter for local worker leases. Registration and transitions share a directory lock.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use keel::reaper::{
    CgroupScopeSpec, LeaseRecord, LeaseState, ObservedLease, ReapAction, ScopeLimits,
    evaluate_with_grace, unit_name,
};
use serde::{Deserialize, Serialize};

use crate::{managed_fs, process};

const MAX_RECORDS: usize = 128;
const MAX_BYTES: usize = 256 * 1024;
const MAX_BATCH: usize = 16;
// Kernel observations and scratch operations are local; bound a stalled syscall or user manager.
const PROBE_SECONDS: u64 = 5;
// Permit TERM handling and systemd job completion. A timeout leaves the lease draining.
const STOP_SECONDS: u64 = 10;
const DEFAULT_GRACE_SECS: u64 = 30;
const GROUP: &str = include_str!("worker_group.py");
const IDENTITY: &str = include_str!("worker_identity.py");
const SCRATCH: &str = include_str!("worker_scratch.py");

fn python(script: &str) -> Command {
    let mut command = Command::new("/usr/bin/python3");
    command.args(["-IBS", "-c", script]);
    command
}

#[derive(Deserialize)]
struct Snapshot {
    boot_id: String,
    boot_ns: u64,
    epoch_s: u64,
    processes: BTreeMap<u32, Option<(u32, u64)>>,
}

impl Snapshot {
    fn read<'a>(pids: impl Iterator<Item = (u32, &'a str)>) -> Result<Self> {
        let bytes = process::bounded_output(
            python(IDENTITY).args(pids.map(|(pid, boot)| format!("{boot}/{pid}"))),
            PROBE_SECONDS,
        )
        .context("read kernel process birth and boot clock")?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn owner(&self, pid: u32) -> Result<Option<(u32, u64)>> {
        self.processes
            .get(&pid)
            .copied()
            .context("missing process observation")
    }
}

struct Store {
    dir: PathBuf,
    scratch: PathBuf,
}

impl Store {
    fn new(state: &Path) -> Self {
        Self {
            dir: state.join("worker-leases"),
            scratch: state.join("worker-tmp"),
        }
    }

    fn lock(&self, create: bool) -> Result<Option<File>> {
        if create {
            managed_fs::create_private_directory(&self.dir)?;
        } else if managed_fs::directory(&self.dir)?.is_none() {
            return Ok(None);
        }
        Ok(Some(managed_fs::lock_directory(&self.dir, false)?))
    }

    fn read(&self) -> Result<Vec<LeaseRecord>> {
        let path = self.dir.join("leases.json");
        if managed_fs::regular_file(&path)?.is_none() {
            return Ok(Vec::new());
        }
        let bytes = managed_fs::read_prefix(&path, MAX_BYTES + 1)?;
        ensure!(bytes.len() <= MAX_BYTES, "worker lease store too large");
        let records: Vec<LeaseRecord> = serde_json::from_slice(&bytes)?;
        ensure!(records.len() <= MAX_RECORDS, "too many leases");
        let (mut tasks, mut workers) = (BTreeSet::new(), BTreeSet::new());
        for record in &records {
            record.validate(&self.scratch)?;
            ensure!(
                tasks.insert(&record.task_id) && workers.insert(&record.worker_id),
                "duplicate worker lease"
            );
        }
        Ok(records)
    }

    fn save(&self, records: &[LeaseRecord], lock: &File) -> Result<()> {
        let bytes = serde_json::to_vec(records)?;
        ensure!(bytes.len() <= MAX_BYTES, "lease store exceeds budget");
        managed_fs::atomic_write(&self.dir.join("leases.json"), &bytes, None)?;
        lock.sync_all()?;
        Ok(())
    }
}

fn has_user_scopes() -> Result<bool> {
    if !cfg!(target_os = "linux")
        || !Path::new("/sys/fs/cgroup/cgroup.controllers").try_exists()?
        || !Path::new("/run/systemd/system").try_exists()?
    {
        return Ok(false);
    }
    let (status, _) = process::bounded_output_status(
        Command::new("systemctl").args(["--user", "show", "--property=Version", "--value"]),
        PROBE_SECONDS,
    )?;
    Ok(status.success())
}

pub fn launch_command(id: &str) -> Result<Command> {
    let spec = CgroupScopeSpec::for_task(id, has_user_scopes()?, ScopeLimits::default())?;
    let prefix = spec.launch_prefix();
    let exe = std::env::current_exe()?;
    let mut cmd = if let Some((program, args)) = prefix.split_first() {
        let mut cmd = Command::new(program);
        cmd.args(args).arg(exe);
        cmd
    } else {
        Command::new(exe)
    };
    cmd.arg("_exec-worker").arg(id);
    if spec.unit().is_some() {
        cmd.arg("--scope");
    }
    Ok(cmd)
}

fn fingerprint(r: &LeaseRecord) -> String {
    format!(
        "{}:{}:{}:{}",
        r.task_id, r.host_boot_id, r.pid, r.start_time_ticks
    )
}

fn invocation(unit: &str) -> Result<Option<String>> {
    let (status, bytes) = process::bounded_output_status(
        Command::new("systemctl").args([
            "--user",
            "show",
            "--property=LoadState",
            "--property=InvocationID",
            unit,
        ]),
        PROBE_SECONDS,
    )?;
    let values = std::str::from_utf8(&bytes)?;
    if (status.success() || status.code() == Some(4))
        && values.lines().any(|l| l == "LoadState=not-found")
    {
        return Ok(None);
    }
    ensure!(status.success(), "cannot inspect worker scope");
    Ok(Some(
        values
            .lines()
            .find_map(|l| l.strip_prefix("InvocationID="))
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .context("missing scope invocation ID")?
            .into(),
    ))
}

/// Runs inside the assigned group/scope. Publish the process birth before exec of the harness.
pub fn exec(
    state: &Path,
    id: &str,
    expected_pgid: u32,
    scoped: bool,
    ttl: Duration,
    mut payload: Command,
) -> Result<ExitCode> {
    let pid = std::process::id();
    let clock = Snapshot::read(std::iter::once((pid, "")))?;
    let (pgid, start_time_ticks) = clock.owner(pid)?.context("worker birth unavailable")?;
    ensure!(pgid == expected_pgid, "worker process group changed");
    let cgroup_unit = scoped.then(|| unit_name(id)).transpose()?;
    let mut invocation_id = None;
    if let Some(unit) = &cgroup_unit {
        let membership = managed_fs::read_prefix(
            &Path::new("/proc").join(pid.to_string()).join("cgroup"),
            4097,
        )?;
        ensure!(
            membership.len() <= 4096
                && std::str::from_utf8(&membership)?.lines().any(|l| l
                    .strip_prefix("0::")
                    .is_some_and(|p| Path::new(p).ends_with(unit))),
            "worker outside assigned cgroup"
        );
        invocation_id = Some(invocation(unit)?.context("worker scope missing")?);
    }
    let store = Store::new(state);
    let scratch = store.scratch.join(id);
    let record = LeaseRecord {
        task_id: id.into(),
        worker_id: id.into(),
        pid,
        pgid,
        cgroup_unit,
        cgroup_invocation_id: invocation_id,
        host_boot_id: clock.boot_id,
        start_time_ticks,
        lease_expires_epoch_s: clock
            .epoch_s
            .checked_add(ttl.as_secs())
            .context("lease TTL overflow")?,
        lease_expires_boot_ns: clock
            .boot_ns
            .checked_add(u64::try_from(ttl.as_nanos())?)
            .context("lease TTL overflow")?,
        grace_secs: DEFAULT_GRACE_SECS,
        state: LeaseState::Active,
        ephemeral_dir: Some(scratch.clone()),
    };
    record.validate(&store.scratch)?;
    {
        let lock = store.lock(true)?.context("missing lease lock")?;
        let mut records = store.read()?;
        ensure!(
            !records
                .iter()
                .any(|r| r.task_id == id || (r.worker_id == id && !r.can_assign())),
            "worker already leased"
        );
        records.retain(|r| r.state != LeaseState::Reaped);
        ensure!(records.len() < MAX_RECORDS, "worker lease inventory full");
        ensure!(
            managed_fs::directory(&scratch)?.is_none(),
            "worker scratch already exists"
        );
        records.push(record.clone());
        store.save(&records, &lock)?;
        managed_fs::create_private_directory(&scratch)?;
    }
    if !scoped {
        let mut guard = python(GROUP);
        guard
            .arg("launch")
            .arg(state.join("jobs").join(id))
            .arg(fingerprint(&record))
            .arg(payload.get_program())
            .args(payload.get_args());
        if let Some(cwd) = payload.get_current_dir() {
            guard.current_dir(cwd);
        }
        for (key, value) in payload.get_envs() {
            if let Some(value) = value {
                guard.env(key, value);
            } else {
                guard.env_remove(key);
            }
        }
        payload = guard;
    }
    Err(payload
        .env("TMPDIR", &scratch)
        .env("TMP", &scratch)
        .env("TEMP", &scratch)
        .exec())
    .context("exec local worker")
}

fn scratch(store: &Store, r: &LeaseRecord, apply: bool) -> Result<()> {
    if let Some(path) = &r.ephemeral_dir {
        r.validate(&store.scratch)?;
        if managed_fs::directory(path)?.is_some() {
            process::bounded_output(
                python(SCRATCH)
                    .arg(&store.scratch)
                    .arg(&r.task_id)
                    .arg(if apply { "apply" } else { "preview" }),
                PROBE_SECONDS,
            )
            .context("unsafe or oversized worker scratch tree")?;
        }
    }
    Ok(())
}

fn teardown(state: &Path, r: &LeaseRecord, clock: &Snapshot) -> Result<()> {
    if r.host_boot_id != clock.boot_id {
        return Ok(());
    }
    if let Some(unit) = &r.cgroup_unit {
        if let Some(current) = invocation(unit)? {
            ensure!(
                Some(&current) == r.cgroup_invocation_id.as_ref(),
                "worker scope invocation changed"
            );
            let spec = CgroupScopeSpec::for_task(&r.task_id, true, ScopeLimits::default())?;
            let argv = spec.stop_argv().context("missing scope teardown")?;
            process::bounded_output(Command::new(&argv[0]).args(&argv[1..]), STOP_SECONDS)?;
        }
    } else {
        let dir = state.join("jobs").join(&r.task_id);
        managed_fs::directory(&dir)?.context("missing worker control directory")?;
        process::bounded_output(
            python(GROUP)
                .arg("stop")
                .arg(dir)
                .arg(fingerprint(r))
                .arg(r.pgid.to_string()),
            STOP_SECONDS,
        )
        .context("process group teardown unconfirmed")?;
    }
    Ok(())
}

#[derive(Serialize)]
pub struct Report {
    pub actions: Vec<ReapAction>,
    pub dry_run: bool,
    pub errors: BTreeMap<String, String>,
}

pub fn reap(state: &Path, only: Option<&str>, grace: Option<u64>, apply: bool) -> Result<Report> {
    let store = Store::new(state);
    let mut report = Report {
        dry_run: !apply,
        actions: Vec::new(),
        errors: BTreeMap::new(),
    };
    if managed_fs::directory(&store.dir)?.is_none() {
        return Ok(report);
    }
    // Serialize teardown passes. Registration only takes the shorter ledger lock.
    let _executor = apply
        .then(|| managed_fs::lock_directory(&store.dir.join("teardown"), true))
        .transpose()?;
    let lock = store
        .lock(false)?
        .context("worker lease directory disappeared")?;
    let mut records = store.read()?;
    let selected =
        |r: &LeaseRecord| r.state != LeaseState::Reaped && only.is_none_or(|id| id == r.task_id);
    if !records.iter().any(selected) {
        return Ok(report);
    }
    let clock = Snapshot::read(
        records
            .iter()
            .filter(|r| selected(r))
            .map(|r| (r.pid, r.host_boot_id.as_str())),
    )?;
    let mut views = Vec::new();
    for r in records.iter().filter(|r| selected(r)) {
        let gone = if r.host_boot_id != clock.boot_id {
            true
        } else if let Ok(birth) = clock.owner(r.pid) {
            birth.is_none_or(|(_, ticks)| ticks != r.start_time_ticks)
        } else if r.state == LeaseState::Draining {
            false // The scope incarnation or group guard still fences the retry.
        } else {
            report
                .errors
                .insert(r.task_id.clone(), "cannot observe worker birth".into());
            continue;
        };
        views.push(ObservedLease {
            record: r,
            boot_ns: clock.boot_ns,
            owner_gone: gone,
        });
    }
    report.actions = evaluate_with_grace(&views, clock.epoch_s, MAX_BATCH, grace);
    if apply && !report.actions.is_empty() {
        for action in &report.actions {
            records
                .iter_mut()
                .find(|r| r.task_id == action.task_id)
                .context("lease missing")?
                .drain(action)?;
        }
        store.save(&records, &lock)?;
    }
    drop(lock);
    for action in &mut report.actions {
        let index = records
            .iter()
            .position(|r| r.task_id == action.task_id)
            .context("lease missing")?;
        let r = &records[index];
        let result = if apply {
            teardown(state, r, &clock).and_then(|()| scratch(&store, r, true))
        } else {
            scratch(&store, r, false)
        };
        match result {
            Ok(()) if apply => {
                action.state = LeaseState::Reaped;
            }
            Ok(()) => {}
            Err(err) => {
                report.errors.insert(r.task_id.clone(), format!("{err:#}"));
            }
        }
    }
    if apply && !report.actions.is_empty() {
        let lock = store
            .lock(false)?
            .context("worker lease directory disappeared")?;
        let mut records = store.read()?;
        for action in report
            .actions
            .iter()
            .filter(|a| a.state == LeaseState::Reaped)
        {
            let r = records
                .iter_mut()
                .find(|r| r.task_id == action.task_id)
                .context("draining lease missing")?;
            r.finish_draining()?;
        }
        // A persistently uncleanable task must not starve later batches.
        records.sort_by_key(|r| report.errors.contains_key(&r.task_id));
        store.save(&records, &lock)?;
    }
    Ok(report)
}

/// The runner waits on waitpid. At TTL it uses exactly the CLI's fenced decision.
pub fn wait(
    state: &Path,
    id: &str,
    mut child: std::process::Child,
    ttl: Duration,
) -> Result<std::process::ExitStatus> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new().spawn(move || {
        let _ = tx.send(child.wait());
    })?;
    let mut remaining = ttl + Duration::from_secs(DEFAULT_GRACE_SECS);
    loop {
        match rx.recv_timeout(remaining) {
            Ok(status) => return Ok(status?),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                anyhow::bail!("worker waiter stopped")
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let report = reap(state, Some(id), None, true)?;
                ensure!(report.errors.is_empty(), "worker TTL teardown incomplete");
                // The child may have registered after the runner started its timer.
                remaining = Duration::from_secs(DEFAULT_GRACE_SECS);
            }
        }
    }
}
