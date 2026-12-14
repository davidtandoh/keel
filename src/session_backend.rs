//! Session adapter contracts and bounded terminal buffering.

use std::collections::VecDeque;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

pub use crate::schema::SessionBackendKind;
use crate::takeover::TakeoverLease;

const HERDR_STATE_JSON_BYTES: usize = 262_144;

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct BackendAvailability {
    pub herdr: bool,
    pub rex: bool,
    pub tmux: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct ResolvedBackend {
    pub configured: SessionBackendKind,
    pub kind: SessionBackendKind,
}

pub fn resolve_backend(
    configured: SessionBackendKind,
    availability: &BackendAvailability,
) -> ResolvedBackend {
    use SessionBackendKind::{Auto, Herdr, None, Rex, Tmux};
    let kind = match configured {
        Auto | Herdr if availability.herdr => Herdr,
        Auto | Rex if availability.rex => Rex,
        Auto | Tmux if availability.tmux => Tmux,
        _ => None,
    };
    ResolvedBackend { configured, kind }
}

pub trait SessionBackend {
    fn kind(&self) -> SessionBackendKind;

    fn can_takeover(&self) -> bool {
        matches!(
            self.kind(),
            SessionBackendKind::Herdr | SessionBackendKind::Rex | SessionBackendKind::Tmux
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum PaneState {
    Working,
    Blocked,
    Idle,
    Unknown,
}

fn safe_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
}

fn managed_name(name: &str) -> bool {
    name.strip_prefix("keel-")
        .is_some_and(|suffix| safe_id(suffix) && !suffix.contains(':'))
}

fn argv(program: &str, args: &[&str]) -> Vec<String> {
    std::iter::once(program)
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect()
}

pub struct HerdrBackend {
    pub bin: String,
}

impl SessionBackend for HerdrBackend {
    fn kind(&self) -> SessionBackendKind {
        SessionBackendKind::Herdr
    }
}

impl HerdrBackend {
    pub fn list(&self) -> Vec<String> {
        argv(&self.bin, &["pane", "list"])
    }

    pub fn state(&self, pane: &str) -> Result<Vec<String>> {
        ensure!(safe_id(pane), "invalid Herdr pane ID");
        Ok(argv(&self.bin, &["pane", "get", pane]))
    }

    pub fn spawn(&self, workspace: &str, name: &str, cwd: &str) -> Result<Vec<String>> {
        ensure!(
            safe_id(workspace) && managed_name(name),
            "invalid Herdr target"
        );
        ensure!(
            cwd.starts_with('/') && crate::schema::valid_factory_path(cwd),
            "invalid Herdr working directory"
        );
        Ok(argv(
            &self.bin,
            &[
                "tab",
                "create",
                "--workspace",
                workspace,
                "--label",
                name,
                "--cwd",
                cwd,
            ],
        ))
    }

    pub fn attach_watch(&self, pane: &str) -> Result<Vec<String>> {
        ensure!(safe_id(pane), "invalid Herdr pane ID");
        Ok(argv(&self.bin, &["terminal", "session", "observe", pane]))
    }

    pub fn attach_rw(&self, _lease: &TakeoverLease, terminal: &str) -> Result<Vec<String>> {
        ensure!(safe_id(terminal), "invalid Herdr terminal ID");
        Ok(argv(&self.bin, &["terminal", "attach", terminal]))
    }

    pub fn parse_state(output: &[u8]) -> Result<PaneState> {
        ensure!(
            output.len() <= HERDR_STATE_JSON_BYTES,
            "Herdr response too large"
        );
        let value: serde_json::Value = serde_json::from_slice(output)?;
        let result = value.get("result").context("missing Herdr result")?;
        let pane = result.get("pane").unwrap_or(result);
        let state = pane
            .get("agent_status")
            .or_else(|| pane.get("state"))
            .and_then(serde_json::Value::as_str);
        Ok(match state {
            Some("working") => PaneState::Working,
            Some("blocked") => PaneState::Blocked,
            Some("idle" | "done") => PaneState::Idle,
            _ => PaneState::Unknown,
        })
    }
}

pub struct RexBackend;

pub const REX_CONTROL: (&str, &str) = ("/api/control", "rex.control.v1");
pub const REX_DATA: (&str, &str) = ("/api/data", "rex.data.terminal.v1");

impl SessionBackend for RexBackend {
    fn kind(&self) -> SessionBackendKind {
        SessionBackendKind::Rex
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum RexOsc<'a> {
    Status(PaneState),
    /// Restart metadata is descriptive. It must never be executed.
    RestartMetadata(&'a str),
}

impl RexBackend {
    /// Parse one complete OSC sequence terminated with BEL or ST.
    pub fn parse_osc(frame: &str) -> Option<RexOsc<'_>> {
        if frame.len() > 4096 {
            return None;
        }
        let frame = frame.strip_prefix("\x1b]")?;
        let (code, payload) = frame
            .strip_suffix('\x07')
            .or_else(|| frame.strip_suffix("\x1b\\"))?
            .split_once(';')?;
        if payload.chars().any(char::is_control) {
            return None;
        }
        match code {
            "7501" => {
                let status = payload.split(':').rev().find_map(|field| {
                    let (key, value) = field.split_once('=')?;
                    (key.trim() == "state").then(|| value.trim())
                })?;
                Some(RexOsc::Status(match status {
                    "working" => PaneState::Working,
                    "blocked" => PaneState::Blocked,
                    "idle" | "done" => PaneState::Idle,
                    _ => PaneState::Unknown,
                }))
            }
            "7577" => Some(RexOsc::RestartMetadata(payload)),
            _ => None,
        }
    }
}

pub struct TmuxBackend;

impl SessionBackend for TmuxBackend {
    fn kind(&self) -> SessionBackendKind {
        SessionBackendKind::Tmux
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct TmuxPane<'a> {
    pub session: &'a str,
    pub pane: &'a str,
    pub active: bool,
}

impl TmuxBackend {
    pub fn list(&self) -> Vec<String> {
        argv(
            "tmux",
            &[
                "list-panes",
                "-a",
                "-f",
                "#{m:keel-*,#{session_name}}",
                "-F",
                "#{session_name}\t#{pane_id}\t#{pane_active}",
            ],
        )
    }

    pub fn parse_panes(output: &str) -> Result<Vec<TmuxPane<'_>>> {
        ensure!(output.len() <= PTY_RING_BYTES, "tmux response too large");
        let mut panes = Vec::new();
        for line in output.lines() {
            let mut fields = line.split('\t');
            let session = fields.next().context("missing tmux session")?;
            if !managed_name(session) {
                continue;
            }
            let pane = fields.next().context("missing tmux pane")?;
            ensure!(
                pane.strip_prefix('%')
                    .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())),
                "invalid tmux pane"
            );
            let active = match fields.next() {
                Some("1") => true,
                Some("0") => false,
                _ => anyhow::bail!("invalid tmux activity flag"),
            };
            ensure!(fields.next().is_none(), "unexpected tmux fields");
            panes.push(TmuxPane {
                session,
                pane,
                active,
            });
        }
        Ok(panes)
    }

    pub fn attach_watch(&self, session: &str) -> Result<Vec<String>> {
        self.attach(session, true)
    }

    pub fn attach_rw(&self, _lease: &TakeoverLease, session: &str) -> Result<Vec<String>> {
        self.attach(session, false)
    }

    fn attach(&self, session: &str, read_only: bool) -> Result<Vec<String>> {
        ensure!(managed_name(session), "invalid managed tmux session");
        let target = format!("={session}");
        let mut args = argv("tmux", &["attach-session", "-t", &target]);
        if read_only {
            args.push("-r".into());
        }
        Ok(args)
    }

    pub fn resize(&self, session: &str, columns: u16, rows: u16) -> Result<Vec<String>> {
        ensure!(managed_name(session), "invalid managed tmux session");
        ensure!(columns != 0 && rows != 0, "invalid terminal dimensions");
        Ok(argv(
            "tmux",
            &[
                "resize-window",
                "-t",
                &format!("={session}:"),
                "-x",
                &columns.to_string(),
                "-y",
                &rows.to_string(),
            ],
        ))
    }
}

pub struct NoneBackend;

impl SessionBackend for NoneBackend {
    fn kind(&self) -> SessionBackendKind {
        SessionBackendKind::None
    }
}

pub const PTY_RING_BYTES: usize = 262_144;
pub const FRAME_QUEUE_LIMIT: usize = 64;

pub struct PtyRingBuffer(VecDeque<u8>);

impl Default for PtyRingBuffer {
    fn default() -> Self {
        Self(VecDeque::with_capacity(PTY_RING_BYTES))
    }
}

impl PtyRingBuffer {
    pub fn push(&mut self, bytes: &[u8]) {
        let bytes = &bytes[bytes.len().saturating_sub(PTY_RING_BYTES)..];
        let overflow = (self.0.len() + bytes.len()).saturating_sub(PTY_RING_BYTES);
        self.0.drain(..overflow);
        self.0.extend(bytes.iter().copied());
    }

    pub fn snapshot(&self) -> Vec<u8> {
        self.0.iter().copied().collect()
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct QueueFull;

impl std::fmt::Display for QueueFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("terminal frame queue is full")
    }
}

impl std::error::Error for QueueFull {}

pub struct BoundedFrameQueue<T>(VecDeque<T>);

impl<T> Default for BoundedFrameQueue<T> {
    fn default() -> Self {
        Self(VecDeque::with_capacity(FRAME_QUEUE_LIMIT))
    }
}

impl<T> BoundedFrameQueue<T> {
    pub fn push(&mut self, frame: T) -> Result<(), QueueFull> {
        if self.0.len() == FRAME_QUEUE_LIMIT {
            return Err(QueueFull);
        }
        self.0.push_back(frame);
        Ok(())
    }

    pub fn pop(&mut self) -> Option<T> {
        self.0.pop_front()
    }
}

pub fn build_ssh_loopback_forward(
    identity: &str,
    local_port: u16,
    remote_port: u16,
) -> Result<Vec<String>> {
    ensure!(
        crate::schema::valid_ssh(identity),
        "invalid SSH destination"
    );
    ensure!(local_port != 0 && remote_port != 0, "invalid tunnel port");
    Ok(argv(
        "ssh",
        &[
            "-F",
            "/dev/null",
            "-N",
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ExitOnForwardFailure=yes",
            "-L",
            &format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}"),
            "--",
            identity,
        ],
    ))
}
