//! Wait for a job that leads its own Unix process group.
use std::fmt;
use std::io;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Result, bail};

// Give the job a bounded chance to handle TERM and close its children.
pub const TERMINATION_GRACE: Duration = Duration::from_secs(2);

/// Outcome of waiting for the spawned child to be reaped after a timeout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitCleanup {
    Reaped { status: ExitStatus },
    WaitError { message: String },
    Disconnected,
    GraceExpired,
}

/// Primary timeout error paired with explicit child/group cleanup evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeoutError {
    pub cleanup: WaitCleanup,
    pub terminate_error: Option<String>,
}

impl TimeoutError {
    pub fn cleanup_confirmed(&self) -> bool {
        self.terminate_error.is_none() && matches!(self.cleanup, WaitCleanup::Reaped { .. })
    }

    pub fn cleanup_status(&self) -> &'static str {
        if self.terminate_error.is_some() {
            return "terminate_failed";
        }
        match self.cleanup {
            WaitCleanup::Reaped { .. } => "reaped",
            WaitCleanup::WaitError { .. } => "wait_error",
            WaitCleanup::Disconnected => "waiter_disconnected",
            WaitCleanup::GraceExpired => "grace_expired",
        }
    }
}

impl fmt::Display for TimeoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(error) = &self.terminate_error {
            return write!(f, "job timed out (cleanup terminate_failed: {error})");
        }
        match &self.cleanup {
            WaitCleanup::Reaped { .. } => f.write_str("job timed out"),
            WaitCleanup::WaitError { message } => {
                write!(f, "job timed out (cleanup wait_error: {message})")
            }
            WaitCleanup::Disconnected => f.write_str("job timed out (cleanup waiter_disconnected)"),
            WaitCleanup::GraceExpired => f.write_str("job timed out (cleanup grace_expired)"),
        }
    }
}

impl std::error::Error for TimeoutError {}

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

fn poll_waiter(rx: &mpsc::Receiver<io::Result<ExitStatus>>, wait: Duration) -> WaitCleanup {
    match rx.recv_timeout(wait) {
        Ok(Ok(status)) => WaitCleanup::Reaped { status },
        Ok(Err(error)) => WaitCleanup::WaitError {
            message: error.to_string(),
        },
        Err(mpsc::RecvTimeoutError::Disconnected) => WaitCleanup::Disconnected,
        Err(mpsc::RecvTimeoutError::Timeout) => WaitCleanup::GraceExpired,
    }
}

fn timed_wait_inner(
    rx: &mpsc::Receiver<io::Result<ExitStatus>>,
    timeout: Duration,
    grace: Duration,
    terminate: impl FnOnce(&mut dyn FnMut(Duration)) -> io::Result<()>,
) -> Result<ExitStatus> {
    match rx.recv_timeout(timeout) {
        Ok(status) => Ok(status?),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let mut cleanup = WaitCleanup::GraceExpired;
            let terminate_result = terminate(&mut |term_grace| {
                cleanup = poll_waiter(rx, term_grace);
            });
            if matches!(cleanup, WaitCleanup::GraceExpired) {
                cleanup = poll_waiter(rx, grace);
            }
            Err(TimeoutError {
                cleanup,
                terminate_error: terminate_result.err().map(|error| error.to_string()),
            }
            .into())
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => bail!("job waiter disconnected"),
    }
}

pub fn timed_wait(mut child: Child, timeout: Duration) -> Result<ExitStatus> {
    let pgid = child.id();
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    timed_wait_inner(&rx, timeout, TERMINATION_GRACE, |wait_for_exit| {
        terminate_group(pgid, wait_for_exit)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    fn timeout_err(err: anyhow::Error) -> TimeoutError {
        err.downcast::<TimeoutError>()
            .expect("expected TimeoutError")
    }

    #[test]
    fn timeout_reports_injected_wait_error_during_term_and_post_kill_grace() {
        let (tx, rx) = mpsc::sync_channel(1);
        let err = timeout_err(
            timed_wait_inner(&rx, Duration::ZERO, Duration::from_millis(50), |wait| {
                tx.send(Err(io::Error::other("waitpid failed"))).unwrap();
                wait(Duration::from_millis(50));
                Ok(())
            })
            .unwrap_err(),
        );
        assert!(!err.cleanup_confirmed());
        assert_eq!(err.cleanup_status(), "wait_error");
        assert!(matches!(
            err.cleanup,
            WaitCleanup::WaitError { ref message } if message.contains("waitpid failed")
        ));
        assert!(err.to_string().contains("job timed out"));
        assert!(err.to_string().contains("wait_error"));

        let (tx, rx) = mpsc::sync_channel(1);
        let err = timeout_err(
            timed_wait_inner(&rx, Duration::ZERO, Duration::from_millis(50), |wait| {
                wait(Duration::ZERO);
                tx.send(Err(io::Error::other("late waitpid error")))
                    .unwrap();
                Ok(())
            })
            .unwrap_err(),
        );
        assert!(!err.cleanup_confirmed());
        assert_eq!(err.cleanup_status(), "wait_error");
        assert!(matches!(
            err.cleanup,
            WaitCleanup::WaitError { ref message } if message.contains("late waitpid error")
        ));
    }

    #[test]
    fn timeout_reports_disconnected_waiter_during_term_and_post_kill_grace() {
        let (tx, rx) = mpsc::sync_channel(1);
        let err = timeout_err(
            timed_wait_inner(&rx, Duration::ZERO, Duration::from_millis(50), |wait| {
                drop(tx);
                wait(Duration::from_millis(50));
                Ok(())
            })
            .unwrap_err(),
        );
        assert!(!err.cleanup_confirmed());
        assert_eq!(err.cleanup_status(), "waiter_disconnected");
        assert_eq!(err.cleanup, WaitCleanup::Disconnected);
        assert!(err.to_string().contains("job timed out"));
        assert!(err.to_string().contains("waiter_disconnected"));

        let (tx, rx) = mpsc::sync_channel(1);
        let err = timeout_err(
            timed_wait_inner(&rx, Duration::ZERO, Duration::from_millis(50), |wait| {
                wait(Duration::ZERO);
                drop(tx);
                Ok(())
            })
            .unwrap_err(),
        );
        assert!(!err.cleanup_confirmed());
        assert_eq!(err.cleanup_status(), "waiter_disconnected");
        assert_eq!(err.cleanup, WaitCleanup::Disconnected);
    }

    #[test]
    fn timeout_reports_grace_expiry_and_terminate_error() {
        let (_tx, rx) = mpsc::sync_channel(1);
        let err = timeout_err(
            timed_wait_inner(&rx, Duration::ZERO, Duration::from_millis(10), |wait| {
                wait(Duration::from_millis(10));
                Ok(())
            })
            .unwrap_err(),
        );
        assert!(!err.cleanup_confirmed());
        assert_eq!(err.cleanup_status(), "grace_expired");
        assert_eq!(err.cleanup, WaitCleanup::GraceExpired);
        assert!(err.to_string().contains("grace_expired"));

        let (tx, rx) = mpsc::sync_channel(1);
        let err = timeout_err(
            timed_wait_inner(&rx, Duration::ZERO, Duration::from_millis(50), |_wait| {
                tx.send(Ok(ExitStatus::from_raw(0))).unwrap();
                Err(io::Error::other("kill failed"))
            })
            .unwrap_err(),
        );
        assert!(!err.cleanup_confirmed());
        assert_eq!(err.cleanup_status(), "terminate_failed");
        assert_eq!(err.terminate_error.as_deref(), Some("kill failed"));
        assert!(err.to_string().contains("job timed out"));
        assert!(err.to_string().contains("terminate_failed"));
    }

    #[test]
    fn timeout_reports_clean_reap_during_term_or_post_kill_grace() {
        let (tx, rx) = mpsc::sync_channel(1);
        let err = timeout_err(
            timed_wait_inner(&rx, Duration::ZERO, Duration::from_millis(50), |wait| {
                tx.send(Ok(ExitStatus::from_raw(0))).unwrap();
                wait(Duration::from_millis(50));
                Ok(())
            })
            .unwrap_err(),
        );
        assert!(err.cleanup_confirmed());
        assert_eq!(err.cleanup_status(), "reaped");
        assert_eq!(err.to_string(), "job timed out");

        let (tx, rx) = mpsc::sync_channel(1);
        let err = timeout_err(
            timed_wait_inner(&rx, Duration::ZERO, Duration::from_millis(50), |wait| {
                wait(Duration::ZERO);
                tx.send(Ok(ExitStatus::from_raw(0))).unwrap();
                Ok(())
            })
            .unwrap_err(),
        );
        assert!(err.cleanup_confirmed());
        assert_eq!(err.cleanup_status(), "reaped");
        assert_eq!(err.to_string(), "job timed out");
    }

    #[test]
    fn timed_wait_kills_surviving_descendant_after_leader_exits() {
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                "trap 'exit 0' TERM; (trap '' TERM; printf 'ready\\n'; exec /bin/cat) & wait",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = child.id();
        let _stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let _ = tx.send(line);
            let mut remaining = String::new();
            reader.read_to_string(&mut remaining).unwrap();
            let _ = tx.send(remaining);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "ready\n");
        let err = timeout_err(timed_wait(child, Duration::ZERO).unwrap_err());
        assert!(err.cleanup_confirmed(), "{err:?}");
        assert_eq!(err.cleanup_status(), "reaped");
        assert_eq!(err.to_string(), "job timed out");
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), "");
        assert!(!signal_group(pgid, "-0").unwrap().success());
    }
}
