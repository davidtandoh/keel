//! Wait for a job that leads its own Unix process group.
use std::io;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Result, bail};

// Give the job a bounded chance to handle TERM and close its children.
const TERMINATION_GRACE: Duration = Duration::from_secs(2);

pub fn signal_group(pgid: u32, signal: &str) -> io::Result<ExitStatus> {
    if pgid == 0 || pgid > i32::MAX as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid process group",
        ));
    }
    Command::new("/bin/kill")
        .args([signal, "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
}

pub fn terminate_group(pgid: u32, wait_for_exit: impl FnOnce(Duration)) -> io::Result<()> {
    signal_group(pgid, "-TERM")?;
    wait_for_exit(TERMINATION_GRACE);
    // The leader can exit before a child that ignored TERM. Check the group.
    if signal_group(pgid, "-0")?.success() {
        let killed = signal_group(pgid, "-KILL")?;
        if !killed.success() && signal_group(pgid, "-0")?.success() {
            return Err(io::Error::other("could not terminate job group"));
        }
    }
    Ok(())
}

pub fn timed_wait(mut child: Child, timeout: Duration) -> Result<ExitStatus> {
    let pgid = child.id();
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    match rx.recv_timeout(timeout) {
        Ok(status) => Ok(status?),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let mut reaped = false;
            terminate_group(pgid, |grace| {
                reaped = rx.recv_timeout(grace).is_ok();
            })?;
            if !reaped {
                let _ = rx.recv_timeout(TERMINATION_GRACE);
            }
            bail!("job timed out")
        }
        Err(error) => Err(error.into()),
    }
}
