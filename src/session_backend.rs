//! Session adapter contracts and bounded terminal buffering.

use std::collections::VecDeque;
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

pub use crate::schema::SessionBackendKind;
use crate::takeover::TakeoverLease;

const HERDR_STATE_JSON_BYTES: usize = 262_144;
const MAX_REX_DISCOVERY_BYTES: usize = 64 * 1024;
pub const REX_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(2);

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

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RexDiscovery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

impl RexDiscovery {
    pub fn is_empty(&self) -> bool {
        self.https_url.is_none()
            && self.session_id.is_none()
            && self.window_id.is_none()
            && self.block_id.is_none()
            && self.endpoint.is_none()
    }

    pub fn loopback_url(&self) -> Option<&str> {
        self.endpoint
            .as_deref()
            .filter(|url| is_loopback_http_or_ws(url))
            .or_else(|| {
                self.https_url
                    .as_deref()
                    .filter(|url| is_loopback_http_or_ws(url))
            })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RexSessionSummary {
    pub label: String,
    pub id: String,
}

fn valid_rex_url_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value.contains('@')
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
}

fn valid_rex_https_url(value: &str) -> bool {
    (value.starts_with("https://") || value.starts_with("http://")) && valid_rex_url_value(value)
}

fn valid_rex_endpoint(value: &str) -> bool {
    (value.starts_with("unix://")
        || value.starts_with("http://")
        || value.starts_with("https://")
        || value.starts_with("ws://")
        || value.starts_with("wss://"))
        && valid_rex_url_value(value)
}

pub fn parse_loopback_http_or_ws(url: &str) -> Option<(SocketAddr, String)> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("ws://"))?;
    let authority = rest.split('/').next()?;
    if let Ok(addr) = authority.parse::<SocketAddr>() {
        return addr
            .ip()
            .is_loopback()
            .then(|| (addr, authority.to_owned()));
    }
    let (host, port_str) = authority.rsplit_once(':')?;
    if host != "localhost" {
        return None;
    }
    let port = port_str.parse::<u16>().ok()?;
    (port != 0).then(|| {
        (
            SocketAddr::from(([127, 0, 0, 1], port)),
            authority.to_owned(),
        )
    })
}

fn is_loopback_http_or_ws(url: &str) -> bool {
    parse_loopback_http_or_ws(url).is_some()
}

/// Parse `rex whoami` output into structured discovery metadata.
pub fn parse_rex_whoami(stdout: &str) -> RexDiscovery {
    let mut discovery = RexDiscovery::default();
    let bounded = if stdout.len() > MAX_REX_DISCOVERY_BYTES {
        &stdout[..stdout.floor_char_boundary(MAX_REX_DISCOVERY_BYTES)]
    } else {
        stdout
    };
    for line in bounded.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("https:") {
            let value = rest.trim();
            if valid_rex_https_url(value) {
                discovery.https_url = Some(value.to_owned());
            }
        } else if let Some(rest) = trimmed.strip_prefix("endpoint:") {
            let value = rest.trim();
            if valid_rex_endpoint(value) {
                discovery.endpoint = Some(value.to_owned());
            }
        } else if let Some(rest) = trimmed.strip_prefix("session:") {
            let value = rest.trim();
            if safe_id(value) {
                discovery.session_id = Some(value.to_owned());
            }
        } else if let Some(rest) = trimmed.strip_prefix("window:") {
            let value = rest.trim();
            if safe_id(value) {
                discovery.window_id = Some(value.to_owned());
            }
        } else if let Some(rest) = trimmed.strip_prefix("block:") {
            let value = rest.trim();
            if safe_id(value) {
                discovery.block_id = Some(value.to_owned());
            }
        }
    }
    discovery
}

/// Parse `rex ls` tabular output (`LABEL       ID\n<label>  <id>`) into summaries.
pub fn parse_rex_ls(stdout: &str) -> Vec<RexSessionSummary> {
    let bounded = if stdout.len() > MAX_REX_DISCOVERY_BYTES {
        &stdout[..stdout.floor_char_boundary(MAX_REX_DISCOVERY_BYTES)]
    } else {
        stdout
    };
    let mut sessions = Vec::new();
    let mut saw_header = false;
    for raw_line in bounded.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let header_tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if header_tokens == ["LABEL", "ID"] {
            saw_header = true;
            continue;
        }
        let has_wide_gap = trimmed.contains('\t') || trimmed.contains("  ");
        if !saw_header && !has_wide_gap {
            continue;
        }
        if let Some((left, right)) = trimmed.rsplit_once(char::is_whitespace) {
            let label = left.trim();
            let id = right.trim();
            if safe_id(id) && label.len() <= 128 && !label.chars().any(char::is_control) {
                sessions.push(RexSessionSummary {
                    label: label.to_owned(),
                    id: id.to_owned(),
                });
            }
        } else if saw_header && safe_id(trimmed) {
            sessions.push(RexSessionSummary {
                label: String::new(),
                id: trimmed.to_owned(),
            });
        }
        if sessions.len() >= 64 {
            break;
        }
    }
    sessions
}

fn run_bounded_probe(mut command: Command, timeout: Duration, max_bytes: usize) -> Option<String> {
    let deadline = Instant::now() + timeout;
    let mut child = command
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let pgid = child.id();
    let stdout = child.stdout.take()?;
    let (out_tx, out_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let res = stdout
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = out_tx.send(res);
    });
    let (exit_tx, exit_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = exit_tx.send(child.wait());
    });
    let bytes = match out_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(bytes)) if bytes.len() <= max_bytes => bytes,
        _ => {
            let _ = crate::job_wait::signal_group(pgid, "-KILL");
            let _ = exit_rx.recv_timeout(Duration::from_millis(200));
            return None;
        }
    };
    let status = match exit_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(status)) => status,
        _ => {
            let _ = crate::job_wait::signal_group(pgid, "-KILL");
            let _ = exit_rx.recv_timeout(Duration::from_millis(200));
            return None;
        }
    };
    status
        .success()
        .then(|| String::from_utf8(bytes).ok())
        .flatten()
}

fn local_rex_command(subcommand: &[&str]) -> Command {
    let mut cmd = Command::new("rex");
    cmd.args(subcommand);
    cmd
}

fn run_local_rex(subcommand: &[&str]) -> Option<String> {
    if let Some(out) = run_bounded_probe(
        local_rex_command(subcommand),
        REX_DISCOVERY_TIMEOUT,
        MAX_REX_DISCOVERY_BYTES,
    ) {
        return Some(out);
    }
    for fallback in ["/opt/homebrew/bin/rex", "/usr/local/bin/rex"] {
        if std::path::Path::new(fallback).is_file() {
            let mut cmd = Command::new(fallback);
            cmd.args(subcommand);
            if let Some(out) =
                run_bounded_probe(cmd, REX_DISCOVERY_TIMEOUT, MAX_REX_DISCOVERY_BYTES)
            {
                return Some(out);
            }
        }
    }
    None
}

fn run_remote_rex(identity: &str, subcommand: &[&str]) -> Option<String> {
    let joined = subcommand.join(" ");
    let remote = format!(
        "PATH=\"$PATH:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin\" LC_ALL=C rex {joined}"
    );
    let cmd = crate::ssh::ssh_command(identity, 2, &remote).ok()?;
    run_bounded_probe(cmd, REX_DISCOVERY_TIMEOUT, MAX_REX_DISCOVERY_BYTES)
}

/// Discover a running local REx instance using `rex whoami --autostart=false` (2s cap).
pub fn discover_local_rex() -> Option<RexDiscovery> {
    let stdout = run_local_rex(&["whoami", "--autostart=false"])?;
    let parsed = parse_rex_whoami(&stdout);
    (!parsed.is_empty()).then_some(parsed)
}

/// Discover a running remote REx instance over SSH using `rex whoami --autostart=false` (2s cap).
pub fn discover_remote_rex(identity: &str) -> Option<RexDiscovery> {
    let stdout = run_remote_rex(identity, &["whoami", "--autostart=false"])?;
    let parsed = parse_rex_whoami(&stdout);
    (!parsed.is_empty()).then_some(parsed)
}

/// Discover REx on a local or SSH connection without starting a stopped daemon.
pub fn discover_rex(connection: &crate::schema::Connection) -> Option<RexDiscovery> {
    match connection {
        crate::schema::Connection::Local {} => discover_local_rex(),
        crate::schema::Connection::Ssh { identity } => discover_remote_rex(identity),
    }
}

/// List active REx sessions on a local or SSH connection (`rex ls --autostart=false`, 2s cap).
pub fn discover_rex_sessions(connection: &crate::schema::Connection) -> Vec<RexSessionSummary> {
    let stdout = match connection {
        crate::schema::Connection::Local {} => run_local_rex(&["ls", "--autostart=false"]),
        crate::schema::Connection::Ssh { identity } => {
            run_remote_rex(identity, &["ls", "--autostart=false"])
        }
    };
    stdout.map_or_else(Vec::new, |text| parse_rex_ls(&text))
}

/// Check whether a loopback REx HTTP/WS endpoint accepts the `rex.data.terminal.v1` handshake on `/api/data`.
pub fn check_rex_data_endpoint(rex_url: &str) -> bool {
    use std::io::Write;

    let Some((addr, authority)) = parse_loopback_http_or_ws(rex_url) else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, REX_DISCOVERY_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(REX_DISCOVERY_TIMEOUT));
    let _ = stream.set_write_timeout(Some(REX_DISCOVERY_TIMEOUT));
    let (data_path, subprotocol) = REX_DATA;
    let req = format!(
        "GET {data_path} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: {subprotocol}\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() || stream.flush().is_err() {
        return false;
    }
    let mut buf = [0u8; 512];
    let Ok(n) = stream.read(&mut buf) else {
        return false;
    };
    let head = String::from_utf8_lossy(&buf[..n]);
    head.starts_with("HTTP/1.1 101")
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
    let mut flags = vec![
        "-N",
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "UpdateHostKeys=no",
        "-o",
        "ControlPath=none",
        "-o",
        "PermitLocalCommand=no",
        "-o",
        "ForwardAgent=no",
        "-o",
        "ProxyCommand=none",
        "-o",
        "ProxyJump=none",
        "-o",
        "RemoteCommand=none",
        "-o",
        "ExitOnForwardFailure=yes",
    ];
    let kh = crate::ssh::known_hosts_option_for(Some(identity));
    if let Some(option) = kh.as_deref() {
        flags.push("-o");
        flags.push(option);
    }
    let forward = format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}");
    flags.extend(["-L", &forward, "--", identity]);
    Ok(argv("ssh", &flags))
}
