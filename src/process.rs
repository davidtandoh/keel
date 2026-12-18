use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

// Give waitpid time to reap a probe after terminating its process group.
pub(crate) const REAP_GRACE: Duration = Duration::from_secs(1);
const MAX_OUTPUT: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy)]
pub struct Target<'a> {
    ssh_identity: Option<&'a str>,
    deadline: Option<Instant>,
}

impl<'a> Target<'a> {
    pub fn local() -> Self {
        Self {
            ssh_identity: None,
            deadline: None,
        }
    }

    pub fn ssh(identity: &'a str) -> Self {
        Self {
            ssh_identity: Some(identity),
            deadline: None,
        }
    }

    pub(crate) fn until(self, deadline: Instant) -> Self {
        Self {
            deadline: Some(deadline),
            ..self
        }
    }

    pub(crate) fn deadline(self) -> Option<Instant> {
        self.deadline
    }

    fn remaining_seconds(self, limit: u64) -> Result<u64> {
        let seconds = self.deadline.map_or(limit, |deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .saturating_sub(REAP_GRACE)
                .as_secs()
                .min(limit)
        });
        if seconds == 0 {
            return Err(ProbeTimeout(0).into());
        }
        Ok(seconds)
    }

    pub fn is_local(self) -> bool {
        self.ssh_identity.is_none()
    }

    pub fn shell(self, script: &str, args: &[&str], seconds: u64) -> Result<Vec<u8>> {
        let (status, output) = self.shell_status(script, args, seconds)?;
        ensure!(status.success(), "probe command exited with {status}");
        Ok(output)
    }

    pub fn shell_status(
        self,
        script: &str,
        args: &[&str],
        seconds: u64,
    ) -> Result<(ExitStatus, Vec<u8>)> {
        let mut argv = vec!["sh", "-c", script, "keel-probe"];
        argv.extend_from_slice(args);
        let mut command = self.command(&argv)?;
        bounded_output_status(&mut command, self.remaining_seconds(seconds)?)
    }

    pub fn shell_input(
        self,
        script: &str,
        args: &[&str],
        input: std::fs::File,
        seconds: u64,
    ) -> Result<Vec<u8>> {
        let mut argv = vec!["sh", "-c", script, "keel-probe"];
        argv.extend_from_slice(args);
        let mut command = self.command(&argv)?;
        let (status, output) = bounded_output_status_with_stdin(
            &mut command,
            Stdio::from(input),
            self.remaining_seconds(seconds)?,
        )?;
        ensure!(status.success(), "remote install exited with {status}");
        Ok(output)
    }

    fn command(self, argv: &[&str]) -> Result<Command> {
        let command = match self.ssh_identity {
            None => {
                let mut command = Command::new("sh");
                command.args(&argv[1..]).env("LC_ALL", "C");
                command
            }
            Some(identity) => keel::ssh::ssh_command(identity, 5, &remote_command(argv))?,
        };
        Ok(command)
    }
}

fn remote_command(argv: &[&str]) -> String {
    let words = argv
        .iter()
        .map(|arg| shell_word(arg))
        .collect::<Vec<_>>()
        .join(" ");
    format!("LC_ALL=C {words}")
}

pub fn shell_word(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

pub fn display_command(argv: &[String]) -> String {
    let command = argv
        .iter()
        .map(|arg| shell_word(arg))
        .collect::<Vec<_>>()
        .join(" ");
    crate::terminal(&command)
}

pub(crate) fn git_command(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .args(["-c", "core.fsmonitor=false"])
        .env("GIT_OPTIONAL_LOCKS", "0");
    for key in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
    ] {
        command.env_remove(key);
    }
    command
}

#[derive(Debug)]
pub(crate) struct ProbeTimeout(pub(crate) u64);

impl std::fmt::Display for ProbeTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "probe timed out after {}s", self.0)
    }
}

impl std::error::Error for ProbeTimeout {}

pub fn bounded_output(command: &mut Command, seconds: u64) -> Result<Vec<u8>> {
    let (status, output) = bounded_output_status(command, seconds)?;
    ensure!(status.success(), "probe command exited with {status}");
    Ok(output)
}

pub fn bounded_output_status(command: &mut Command, seconds: u64) -> Result<(ExitStatus, Vec<u8>)> {
    bounded_output_status_with_stdin(command, Stdio::null(), seconds)
}

fn bounded_output_status_with_stdin(
    command: &mut Command,
    stdin: Stdio,
    seconds: u64,
) -> Result<(ExitStatus, Vec<u8>)> {
    let (status, output, _) = capture_output(command, stdin, seconds, false)?;
    Ok((status, output))
}

#[cfg(target_os = "macos")]
pub fn bounded_output_with_diagnostic(
    command: &mut Command,
    seconds: u64,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    capture_output(command, Stdio::null(), seconds, true)
}

pub fn bounded_output_with_stderr(
    command: &mut Command,
    seconds: u64,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    capture_output(command, Stdio::null(), seconds, true)
}

pub fn bounded_output_with_stdin_bytes(
    command: &mut Command,
    input: &[u8],
    seconds: u64,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .context("start probe command")?;
    let pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let stdout = child.stdout.take().context("probe stdout handle missing")?;
    let out_rx = read_pipe(stdout);
    let err_rx = child.stderr.take().map(read_pipe);
    let stdin = child.stdin.take();
    let (exit_tx, exit_rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = exit_tx.send(child.wait());
    });
    if let Some(mut stdin) = stdin {
        let input = input.to_vec();
        thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let result = (|| {
        let (status, output) = wait_for_probe(deadline, seconds, &out_rx, &exit_rx)?;
        let diagnostic = match err_rx {
            Some(rx) => rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .context("wait for probe stderr")??,
            None => Vec::new(),
        };
        ensure!(diagnostic.len() <= MAX_OUTPUT, "probe stderr exceeds 4 MiB");
        Ok((status, output, diagnostic))
    })();
    match result {
        Ok(result) => Ok(result),
        Err(error) => {
            let _ = keel::job_wait::signal_group(pid, "-KILL");
            let _ = exit_rx.recv_timeout(REAP_GRACE);
            Err(error)
        }
    }
}

fn capture_output(
    command: &mut Command,
    stdin: Stdio,
    seconds: u64,
    capture_stderr: bool,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut child = command
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(if capture_stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .process_group(0)
        .spawn()
        .context("start probe command")?;
    let pid = child.id();
    let stdout = child.stdout.take().context("probe stdout handle missing")?;
    let out_rx = read_pipe(stdout);
    let err_rx = child.stderr.take().map(read_pipe);
    let (exit_tx, exit_rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = exit_tx.send(child.wait());
    });
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let result = (|| {
        let (status, output) = wait_for_probe(deadline, seconds, &out_rx, &exit_rx)?;
        let diagnostic = match err_rx {
            Some(rx) => rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .context("wait for probe stderr")??,
            None => Vec::new(),
        };
        ensure!(diagnostic.len() <= MAX_OUTPUT, "probe stderr exceeds 4 MiB");
        Ok((status, output, diagnostic))
    })();
    match result {
        Ok(result) => Ok(result),
        Err(error) => {
            let _ = keel::job_wait::signal_group(pid, "-KILL");
            // Wait briefly for the kernel waitpid thread to reap the killed group.
            let _ = exit_rx.recv_timeout(REAP_GRACE);
            Err(error)
        }
    }
}

fn read_pipe(pipe: impl Read + Send + 'static) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = pipe
            .take(MAX_OUTPUT as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(result);
    });
    rx
}

fn wait_for_probe(
    deadline: Instant,
    seconds: u64,
    out_rx: &mpsc::Receiver<std::io::Result<Vec<u8>>>,
    exit_rx: &mpsc::Receiver<std::io::Result<ExitStatus>>,
) -> Result<(ExitStatus, Vec<u8>)> {
    let remaining_out = deadline.saturating_duration_since(Instant::now());
    let output = match out_rx.recv_timeout(remaining_out) {
        Ok(read) => read.context("read probe stdout")?,
        Err(RecvTimeoutError::Timeout) => return Err(ProbeTimeout(seconds).into()),
        Err(RecvTimeoutError::Disconnected) => bail!("probe output reader stopped"),
    };
    ensure!(output.len() <= MAX_OUTPUT, "probe output exceeds 4 MiB");
    let remaining_exit = deadline.saturating_duration_since(Instant::now());
    let status = match exit_rx.recv_timeout(remaining_exit) {
        Ok(waited) => waited.context("wait for probe process")?,
        Err(RecvTimeoutError::Timeout) => return Err(ProbeTimeout(seconds).into()),
        Err(RecvTimeoutError::Disconnected) => bail!("probe waiter stopped"),
    };
    Ok((status, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_stderr_stays_separate_from_stdout() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf '{}'; printf 'fixture notice' >&2"]);
        let (status, stdout, stderr) =
            capture_output(&mut command, Stdio::null(), 3, true).unwrap();
        assert!(status.success());
        assert_eq!(stdout, b"{}");
        assert_eq!(stderr, b"fixture notice");
    }

    #[test]
    fn remote_shell_preserves_literal_arguments() {
        let hostile_as_data = "path with 'quotes', `echo wrong`, and $(echo wrong)";
        let command = remote_command(&["printf", "%s", hostile_as_data]);
        let output = Target::local().shell(&command, &[], 3).unwrap();
        assert_eq!(output, hostile_as_data.as_bytes());
    }

    #[test]
    fn bounded_output_with_stdin_bytes_honors_timeout_when_child_stalls() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 5"]);
        let payload = vec![b'x'; 256 * 1024];
        let started = Instant::now();
        let err = bounded_output_with_stdin_bytes(&mut command, &payload, 1).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(err.to_string().contains("timed out"), "{err:#}");
    }
}
