//! Operator nudges: one literal prompt typed into a worker's terminal session,
//! with an honest delivery receipt and an append-only audit ledger.
//!
//! The HTTP layer authenticates the operator; this module validates the text,
//! makes retries idempotent by `client_message_id`, sends through the worker's
//! session backend (locally or over plain SSH), and records what is known:
//! `delivered` only with a backend acknowledgement or a matching activity
//! event, `sent` after a write without an acknowledgement, `failed` when the
//! send did not happen, and `unknown` when the outcome cannot be established.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use keel::schema::{Connection, Fleet, SessionBackendKind};
use keel::terminal_ws::{backend_preference, host_connection, parse_worker_key, shell_escape};
use keel::{input, managed_fs};

use crate::{jobs, utc};

/// The largest prompt, in UTF-8 bytes, a nudge may carry.
pub const MAX_TEXT_BYTES: usize = 4000;
const MAX_CLIENT_ID_BYTES: usize = 128;
const LEDGER_BYTES: usize = 4 * 1024 * 1024;
const RECORD_BYTES: usize = 2048;
const SENDER_OUTPUT_BYTES: u64 = 1024;
// SSH allows 5 s to connect; each tmux step then has a 4 s cap in the script.
// Past this the outcome is ambiguous, so the receipt says `unknown`.
const SEND_TIMEOUT: Duration = Duration::from_secs(20);
const SSH_CONNECT_SECONDS: u64 = 5;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NudgeInput {
    text: String,
    client_message_id: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Local,
    Ssh,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Delivered,
    Sent,
    Failed,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    BackendAck,
    ActivityMatch,
    WriteOnly,
    None,
}

/// What one send attempt established.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SendOutcome {
    /// The backend confirmed the prompt reached the session.
    Acked,
    /// The write succeeded; no acknowledgement is available yet.
    Written,
    /// Nothing was written: refused, unreachable, or no such session.
    Failed(&'static str),
    /// A write may have happened, but its outcome cannot be established.
    Unknown(&'static str),
}

impl SendOutcome {
    fn verdict(&self) -> (Status, Evidence, Option<&'static str>) {
        match self {
            Self::Acked => (Status::Delivered, Evidence::BackendAck, None),
            Self::Written => (Status::Sent, Evidence::WriteOnly, None),
            Self::Failed(reason) => (Status::Failed, Evidence::None, Some(reason)),
            Self::Unknown(reason) => (Status::Unknown, Evidence::None, Some(reason)),
        }
    }
}

/// The receipt returned to the operator and kept in the ledger.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Receipt {
    pub message_id: String,
    pub worker_id: String,
    pub host: String,
    pub backend: SessionBackendKind,
    pub transport: Transport,
    pub status: Status,
    pub evidence: Evidence,
    pub sent_utc: String,
    pub confirmed_utc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One audit line. The prompt is kept only as a digest and a byte length.
#[derive(Deserialize, Serialize)]
struct AuditRecord {
    event: String,
    timestamp: String,
    client_message_id: String,
    text_sha256: String,
    text_bytes: usize,
    #[serde(flatten)]
    receipt: Receipt,
}

/// Where and how a worker's session is reached.
#[derive(Debug)]
pub struct Route {
    pub host: String,
    pub pid: u32,
    pub connection: Connection,
    pub backend: SessionBackendKind,
}

impl Route {
    pub fn transport(&self) -> Transport {
        match self.connection {
            Connection::Local {} => Transport::Local,
            Connection::Ssh { .. } => Transport::Ssh,
        }
    }
}

/// The session backend this module can type into for `host`, if any.
fn sender_backend(host: &str, fleet: Option<&Fleet>) -> Option<SessionBackendKind> {
    host_connection(host, fleet)?;
    matches!(
        backend_preference(host, fleet).0,
        SessionBackendKind::Auto | SessionBackendKind::Tmux
    )
    .then_some(SessionBackendKind::Tmux)
}

/// Resolve a `<host>:<pid>` worker to a route with a nudge sender.
pub fn route(worker_id: &str, fleet: Option<&Fleet>) -> Option<Route> {
    let (host, pid) = parse_worker_key(worker_id)?;
    Some(Route {
        backend: sender_backend(host, fleet)?,
        connection: host_connection(host, fleet)?,
        host: host.to_owned(),
        pid,
    })
}

/// Hosts whose workers can receive a nudge. Advertised only to operators.
pub fn hosts(fleet: Option<&Fleet>) -> Vec<String> {
    let candidates: Vec<&str> = match fleet {
        Some(fleet) => fleet.hosts.keys().map(String::as_str).collect(),
        None => vec!["local"],
    };
    candidates
        .into_iter()
        .filter(|host| sender_backend(host, fleet).is_some())
        .map(str::to_owned)
        .collect()
}

/// Why a request was refused before any send. Refusals write no receipt.
#[derive(Debug, Eq, PartialEq)]
pub enum Rejection {
    Forbidden,
    BadRequest(&'static str),
    Conflict(&'static str),
    Unavailable(&'static str),
}

/// Validate the literal prompt: trimmed, non-empty, bounded, and free of
/// control characters other than newline.
pub fn validate_text(raw: &str) -> Result<&str, Rejection> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(Rejection::BadRequest("Nudge text is empty."));
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(Rejection::BadRequest(
            "Nudge text exceeds 4000 UTF-8 bytes.",
        ));
    }
    if text.chars().any(|c| c.is_control() && c != '\n') {
        return Err(Rejection::BadRequest(
            "Nudge text contains control characters; only newlines are allowed.",
        ));
    }
    Ok(text)
}

fn valid_client_id(id: &str) -> bool {
    (1..=MAX_CLIENT_ID_BYTES).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Whitespace-normalized digest used both for audit and activity matching.
fn digest(text: &str) -> String {
    keel::dispatch::sha256(
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .as_bytes(),
    )
}

/// Sends one literal prompt into a worker's session.
pub trait Sender {
    fn send(&self, route: &Route, message_id: &str, text: &str) -> SendOutcome;
}

/// Reads a worker's recent activity events, for delivery confirmation.
pub trait Activity {
    fn events(&self, route: &Route) -> Option<Vec<Value>>;
}

/// The append-only nudge ledger under Keel's state directory.
pub struct Ledger {
    dir: PathBuf,
}

impl Ledger {
    pub fn at(state: &Path) -> Self {
        Self {
            dir: state.join("nudges"),
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.join("receipts.jsonl")
    }

    fn lock(&self) -> Result<std::fs::File> {
        managed_fs::create_private_directory(&self.dir)?;
        managed_fs::lock_directory(&self.dir, false)
    }

    /// Complete records, oldest first, and the ledger's size in bytes.
    fn read(&self) -> Result<(Vec<AuditRecord>, usize)> {
        let path = self.path();
        if managed_fs::regular_file(&path)?.is_none() {
            return Ok((Vec::new(), 0));
        }
        let bytes = managed_fs::read_prefix(&path, LEDGER_BYTES + 1)?;
        ensure!(bytes.len() <= LEDGER_BYTES, "nudge ledger too large");
        // A crash can leave one partial line; only newline-terminated lines count.
        let end = bytes.iter().rposition(|b| *b == b'\n').unwrap_or(0);
        let records = bytes[..end]
            .split(|b| *b == b'\n')
            .filter_map(|line| serde_json::from_slice(line).ok())
            .collect();
        Ok((records, bytes.len()))
    }

    fn append(&self, record: &AuditRecord) -> Result<()> {
        let mut bytes = serde_json::to_vec(record)?;
        bytes.push(b'\n');
        ensure!(bytes.len() <= RECORD_BYTES, "nudge receipt too large");
        let mut file = input::open_regular(
            &self.path(),
            std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o600),
            true,
        )?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    }

    /// Every receipt in the ledger, latest state per message, oldest first.
    #[cfg(test)]
    fn receipts(&self) -> Result<Vec<(String, usize, Receipt)>> {
        Ok(self
            .read()?
            .0
            .into_iter()
            .map(|record| (record.text_sha256, record.text_bytes, record.receipt))
            .collect())
    }
}

fn record(event: &str, client_id: &str, text: &str, receipt: Receipt) -> Result<AuditRecord> {
    Ok(AuditRecord {
        event: event.into(),
        timestamp: jobs::now()?,
        client_message_id: client_id.into(),
        text_sha256: digest(text),
        text_bytes: text.len(),
        receipt,
    })
}

/// Upgrade a `sent` or `unknown` receipt to `delivered` only when a later
/// activity event carries its message id, or is a user event whose whole
/// text equals the message. Never a substring match.
pub fn confirm_by_activity(
    receipt: &Receipt,
    text_sha256: &str,
    events: &[Value],
    now: &str,
) -> Option<Receipt> {
    if !matches!(receipt.status, Status::Sent | Status::Unknown) {
        return None;
    }
    let sent = utc::timestamp(&receipt.sent_utc)?.0;
    let matched = events.iter().any(|event| {
        let event_id = event
            .get("message_id")
            .filter(|id| !id.is_null())
            .or_else(|| event.get("nudge_id").filter(|id| !id.is_null()));
        // An explicit id takes precedence over matching text, as in Studio.
        if let Some(id) = event_id.filter(|id| id.as_str() != Some("")) {
            return id.as_str() == Some(receipt.message_id.as_str());
        }
        let later = event["timestamp"]
            .as_str()
            .and_then(utc::timestamp)
            .is_some_and(|(seconds, _)| seconds >= sent);
        later
            && event["kind"].as_str() == Some("user")
            && event["preview"]
                .as_str()
                .is_some_and(|text| digest(text) == text_sha256)
    });
    matched.then(|| Receipt {
        status: Status::Delivered,
        evidence: Evidence::ActivityMatch,
        confirmed_utc: Some(now.to_owned()),
        reason: None,
        ..receipt.clone()
    })
}

/// Handle one authenticated nudge request end to end.
pub fn handle(
    operator: bool,
    worker_id: &str,
    body: &[u8],
    route: Option<Route>,
    ledger: &Ledger,
    sender: &dyn Sender,
    activity: &dyn Activity,
) -> Result<Receipt, Rejection> {
    if !operator {
        return Err(Rejection::Forbidden);
    }
    let input: NudgeInput = serde_json::from_slice(body)
        .map_err(|_| Rejection::BadRequest("Send JSON with text and client_message_id."))?;
    let text = validate_text(&input.text)?;
    if !valid_client_id(&input.client_message_id) {
        return Err(Rejection::BadRequest(
            "client_message_id must be 1-128 letters, digits, or -_.: characters.",
        ));
    }
    let route = route.ok_or(Rejection::BadRequest(
        "No nudge sender is available for this worker's host.",
    ))?;
    let unavailable = |_| Rejection::Unavailable("The nudge ledger is unavailable.");
    let _lock = ledger.lock().map_err(unavailable)?;
    let (records, size) = ledger.read().map_err(unavailable)?;
    let client_id = input.client_message_id.as_str();
    if let Some(previous) = records.iter().rev().find(|record| {
        record.client_message_id == client_id && record.receipt.worker_id == worker_id
    }) {
        if previous.text_sha256 != digest(text) {
            return Err(Rejection::Conflict(
                "This client_message_id was already used for different text.",
            ));
        }
        // A retry never sends again. It may only gain positive evidence.
        let pending = matches!(previous.receipt.status, Status::Sent | Status::Unknown);
        let confirmed = pending
            .then(|| activity.events(&route))
            .flatten()
            .and_then(|events| {
                confirm_by_activity(
                    &previous.receipt,
                    &previous.text_sha256,
                    &events,
                    &jobs::now().ok()?,
                )
            });
        return Ok(match confirmed {
            Some(receipt) => {
                let line = record("worker.nudge.confirmed", client_id, text, receipt.clone());
                line.and_then(|line| ledger.append(&line))
                    .map_err(unavailable)?;
                receipt
            }
            None => previous.receipt.clone(),
        });
    }
    // Room for the write-ahead and the final record, checked before sending.
    if size + 2 * RECORD_BYTES > LEDGER_BYTES {
        return Err(Rejection::Unavailable("The nudge ledger is full."));
    }
    let message_id = format!("nudge-{}", jobs::new_id().map_err(unavailable)?);
    let pending = Receipt {
        message_id: message_id.clone(),
        worker_id: worker_id.to_owned(),
        host: route.host.clone(),
        backend: route.backend,
        transport: route.transport(),
        status: Status::Unknown,
        evidence: Evidence::None,
        sent_utc: jobs::now().map_err(unavailable)?,
        confirmed_utc: None,
        reason: Some("send in progress".into()),
    };
    // Write ahead: a crash mid-send leaves `unknown`, so a retry never resends.
    record("worker.nudge.pending", client_id, text, pending.clone())
        .and_then(|line| ledger.append(&line))
        .map_err(unavailable)?;
    let outcome = sender.send(&route, &message_id, text);
    let (status, evidence, reason) = outcome.verdict();
    let receipt = Receipt {
        status,
        evidence,
        confirmed_utc: (status == Status::Delivered).then(|| pending.sent_utc.clone()),
        reason: reason.map(str::to_owned),
        ..pending
    };
    record("worker.nudge", client_id, text, receipt.clone())
        .and_then(|line| ledger.append(&line))
        .map_err(unavailable)?;
    Ok(receipt)
}

/// Resolve the worker's tmux pane from its process ancestry, then type the
/// prompt from stdin with `load-buffer -` and a bracketed `paste-buffer`, so
/// the text is never part of a command line or shell word. Phase lines on
/// stdout let the caller tell "never written" from "write interrupted".
const SEND_SCRIPT: &str = r##"
import os, re, subprocess, sys
pid, message_id = int(sys.argv[1]), sys.argv[2]
text = sys.stdin.buffer.read(4001)
if not text or len(text) > 4000:
    sys.exit(6)
try:
    os.kill(pid, 0)
except ProcessLookupError:
    sys.exit(3)
except PermissionError:
    pass
def parent(cur):
    if sys.platform.startswith("linux"):
        with open(f"/proc/{cur}/stat", "rb") as fh:
            stat = fh.read(1024).decode("utf-8", "ignore")
        return int(stat[stat.rfind(")") + 2:].split()[1])
    out = subprocess.run(["ps", "-o", "ppid=", "-p", str(cur)], stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, timeout=2).stdout
    return int(out.strip() or 0)
ancestors, cur = set(), pid
while cur > 1 and cur not in ancestors and len(ancestors) < 32:
    ancestors.add(cur)
    try:
        cur = parent(cur)
    except Exception:
        break
def tmux(*args, data=None):
    return subprocess.run(["tmux", *args], input=data, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, timeout=4)
try:
    panes = tmux("list-panes", "-a", "-F", "#{pane_pid}\t#{pane_id}")
except FileNotFoundError:
    sys.exit(5)
except Exception:
    sys.exit(4)
if panes.returncode != 0:
    sys.exit(3)
target = None
for line in panes.stdout.decode("utf-8", "ignore").splitlines()[:1024]:
    fields = line.split("\t")
    if len(fields) == 2 and fields[0].isdigit() and int(fields[0]) in ancestors \
            and re.fullmatch(r"%[0-9]+", fields[1]):
        target = fields[1]
        break
if target is None:
    sys.exit(3)
buffer = "keel-" + message_id
try:
    if tmux("load-buffer", "-b", buffer, "-", data=text).returncode != 0:
        sys.exit(4)
    print("writing", flush=True)
    if tmux("paste-buffer", "-d", "-p", "-b", buffer, "-t", target).returncode != 0:
        sys.exit(4)
    if tmux("send-keys", "-t", target, "Enter").returncode != 0:
        sys.exit(4)
except Exception:
    sys.exit(4)
print("written", flush=True)
"##;

/// Map the sender's phase lines and exit code (`None` on timeout) to an outcome.
pub fn classify(transport: Transport, phases: &[String], exit: Option<i32>) -> SendOutcome {
    let saw = |phase: &str| phases.iter().any(|line| line == phase);
    if saw("acked") {
        return SendOutcome::Acked;
    }
    if saw("written") && exit == Some(0) {
        return SendOutcome::Written;
    }
    if saw("writing") || saw("written") {
        return SendOutcome::Unknown("the write began but did not finish cleanly");
    }
    match exit {
        None => SendOutcome::Unknown("timed out waiting for the session"),
        Some(3) => SendOutcome::Failed("the worker session no longer exists"),
        Some(4) => SendOutcome::Failed("the session backend refused the input"),
        Some(5) => SendOutcome::Failed("no supported session backend on the host"),
        Some(255) if transport == Transport::Ssh => SendOutcome::Failed("the host is unreachable"),
        Some(_) => SendOutcome::Failed("the sender stopped before writing"),
    }
}

/// Run a sender process: feed `text` on stdin, collect bounded phase lines,
/// and stop it at the deadline. Returns the phases and the exit code.
fn run(mut command: Command, text: &str) -> Option<(Vec<String>, Option<i32>)> {
    let mut child = command
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let group = child.id();
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    // The prompt is far below the pipe buffer; closing stdin marks its end. A
    // sender that exits before reading it reports its own exit code.
    let _ = stdin.write_all(text.as_bytes());
    drop(stdin);
    let (lines_tx, lines_rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout.take(SENDER_OUTPUT_BYTES))
            .lines()
            .map_while(std::result::Result::ok)
        {
            if lines_tx.send(Some(line)).is_err() {
                return;
            }
        }
        let code = child.wait().ok().and_then(|status| status.code());
        let _ = lines_tx.send(code.map(|code| format!("exit:{code}")));
        let _ = lines_tx.send(None);
    });
    let deadline = Instant::now() + SEND_TIMEOUT;
    let mut phases = Vec::new();
    let mut exit = None;
    loop {
        match lines_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Some(line)) => match line.strip_prefix("exit:") {
                Some(code) => exit = code.parse().ok(),
                None => phases.push(line),
            },
            Ok(None) => break,
            Err(_) => {
                let _ = keel::job_wait::signal_group(group, "-KILL");
                return Some((phases, None));
            }
        }
    }
    Some((phases, exit))
}

/// The production sender: tmux sessions reached locally or over plain SSH.
pub struct SessionSender;

impl SessionSender {
    fn command(route: &Route, message_id: &str) -> Option<Command> {
        let pid = route.pid.to_string();
        let argv = ["python3", "-IBS", "-c", SEND_SCRIPT, &pid, message_id];
        match &route.connection {
            Connection::Local {} => {
                let mut command = Command::new(argv[0]);
                command.args(&argv[1..]);
                Some(command)
            }
            Connection::Ssh { identity } => {
                let remote = argv.map(shell_escape).join(" ");
                keel::ssh::ssh_command(identity, SSH_CONNECT_SECONDS, &format!("LC_ALL=C {remote}"))
                    .ok()
            }
        }
    }
}

impl Sender for SessionSender {
    fn send(&self, route: &Route, message_id: &str, text: &str) -> SendOutcome {
        if route.backend != SessionBackendKind::Tmux {
            return SendOutcome::Failed("no supported session backend on the host");
        }
        let Some(command) = Self::command(route, message_id) else {
            return SendOutcome::Failed("the host connection is invalid");
        };
        match run(command, text) {
            Some((phases, exit)) => classify(route.transport(), &phases, exit),
            None => SendOutcome::Failed("the sender could not start"),
        }
    }
}

/// Confirmation from the worker's live activity probe.
pub struct ProbeActivity<'a>(pub Option<&'a Fleet>);

impl Activity for ProbeActivity<'_> {
    fn events(&self, route: &Route) -> Option<Vec<Value>> {
        let activity = keel::workers::activity(self.0, &route.host, route.pid).ok()?;
        serde_json::to_value(activity.events)
            .ok()
            .and_then(|value| match value {
                Value::Array(events) => Some(events),
                _ => None,
            })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use serde_json::json;

    use super::*;

    struct Fixture {
        outcome: SendOutcome,
        sent: RefCell<Vec<(String, String)>>,
    }

    impl Fixture {
        fn new(outcome: SendOutcome) -> Self {
            Self {
                outcome,
                sent: RefCell::new(Vec::new()),
            }
        }
    }

    impl Sender for Fixture {
        fn send(&self, _: &Route, message_id: &str, text: &str) -> SendOutcome {
            self.sent
                .borrow_mut()
                .push((message_id.to_owned(), text.to_owned()));
            self.outcome.clone()
        }
    }

    struct Events(Option<Vec<Value>>);

    impl Activity for Events {
        fn events(&self, _: &Route) -> Option<Vec<Value>> {
            self.0.clone()
        }
    }

    fn scratch() -> Result<PathBuf> {
        let dir = std::env::temp_dir()
            .canonicalize()?
            .join(format!("keel-nudge-{}", jobs::new_id()?));
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn local_route() -> Route {
        Route {
            host: "local".into(),
            pid: 42,
            connection: Connection::Local {},
            backend: SessionBackendKind::Tmux,
        }
    }

    fn ssh_route() -> Route {
        Route {
            host: "remote-box".into(),
            pid: 42,
            connection: Connection::Ssh {
                identity: "worker@remote-box".into(),
            },
            backend: SessionBackendKind::Tmux,
        }
    }

    fn body(text: &str, id: &str) -> Vec<u8> {
        json!({"text": text, "client_message_id": id})
            .to_string()
            .into_bytes()
    }

    fn nudge(
        ledger: &Ledger,
        route: Route,
        sender: &dyn Sender,
        text: &str,
        id: &str,
    ) -> Result<Receipt, Rejection> {
        handle(
            true,
            &format!("{}:{}", route.host, route.pid),
            &body(text, id),
            Some(route),
            ledger,
            sender,
            &Events(None),
        )
    }

    #[test]
    fn outcomes_map_to_honest_receipts_for_local_and_ssh() -> Result<()> {
        let dir = scratch()?;
        let ledger = Ledger::at(&dir);
        let cases = [
            (SendOutcome::Acked, Status::Delivered, Evidence::BackendAck),
            (SendOutcome::Written, Status::Sent, Evidence::WriteOnly),
            (SendOutcome::Failed("gone"), Status::Failed, Evidence::None),
            (
                SendOutcome::Unknown("dropped"),
                Status::Unknown,
                Evidence::None,
            ),
        ];
        for (index, (outcome, status, evidence)) in cases.into_iter().enumerate() {
            for route in [local_route(), ssh_route()] {
                let transport = route.transport();
                let sender = Fixture::new(outcome.clone());
                let receipt = nudge(
                    &ledger,
                    route,
                    &sender,
                    " go on ",
                    &format!("c{index}{transport:?}"),
                )
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                assert_eq!((receipt.status, receipt.evidence), (status, evidence));
                assert_eq!(receipt.transport, transport);
                assert_eq!(receipt.backend, SessionBackendKind::Tmux);
                assert_eq!(receipt.confirmed_utc.is_some(), status == Status::Delivered);
                assert_eq!(
                    receipt.reason.is_some(),
                    matches!(status, Status::Failed | Status::Unknown)
                );
                // The literal trimmed text is what reaches the backend.
                assert_eq!(sender.sent.borrow()[0].1, "go on");
            }
        }
        // Every nudge left a write-ahead and a final audit line holding only
        // a digest and a byte length.
        let rows = ledger.receipts()?;
        assert_eq!(rows.len(), 16);
        let raw = std::fs::read_to_string(ledger.path())?;
        assert!(!raw.contains("go on"));
        assert!(
            rows.iter()
                .all(|(sha, bytes, _)| sha == &digest("go on") && *bytes == 5)
        );
        let value: Value = serde_json::from_str(raw.lines().nth(1).unwrap_or_default())?;
        for key in [
            "timestamp",
            "worker_id",
            "host",
            "backend",
            "transport",
            "status",
            "evidence",
            "message_id",
        ] {
            assert!(value.get(key).is_some(), "{key}");
        }
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn retries_with_the_same_client_id_never_send_twice() -> Result<()> {
        let dir = scratch()?;
        let ledger = Ledger::at(&dir);
        let sender = Fixture::new(SendOutcome::Written);
        let first = nudge(&ledger, local_route(), &sender, "go", "retry-1")
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        let again = nudge(&ledger, local_route(), &sender, "go", "retry-1")
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(first, again);
        assert_eq!(sender.sent.borrow().len(), 1);
        assert_eq!(
            nudge(&ledger, local_route(), &sender, "other", "retry-1"),
            Err(Rejection::Conflict(
                "This client_message_id was already used for different text."
            ))
        );
        // A failed send is not retried by replay either.
        let failing = Fixture::new(SendOutcome::Failed("gone"));
        let failed = nudge(&ledger, local_route(), &failing, "go", "retry-2")
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(
            nudge(&ledger, local_route(), &failing, "go", "retry-2"),
            Ok(failed)
        );
        assert_eq!(failing.sent.borrow().len(), 1);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn a_crash_mid_send_replays_as_unknown_without_resending() -> Result<()> {
        let dir = scratch()?;
        let ledger = Ledger::at(&dir);
        struct Crash;
        impl Sender for Crash {
            fn send(&self, _: &Route, _: &str, _: &str) -> SendOutcome {
                unreachable!("replay must not send")
            }
        }
        let pending = Receipt {
            message_id: "nudge-abc".into(),
            worker_id: "local:42".into(),
            host: "local".into(),
            backend: SessionBackendKind::Tmux,
            transport: Transport::Local,
            status: Status::Unknown,
            evidence: Evidence::None,
            sent_utc: jobs::now()?,
            confirmed_utc: None,
            reason: Some("send in progress".into()),
        };
        ledger.lock()?;
        ledger.append(&record(
            "worker.nudge.pending",
            "crash-1",
            "go",
            pending.clone(),
        )?)?;
        // A torn trailing line is ignored.
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(ledger.path())?;
        file.write_all(br#"{"event":"worker.nu"#)?;
        assert_eq!(
            nudge(&ledger, local_route(), &Crash, "go", "crash-1"),
            Ok(pending)
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn activity_match_is_the_only_upgrade_for_sent_and_unknown() -> Result<()> {
        let dir = scratch()?;
        let ledger = Ledger::at(&dir);
        let sender = Fixture::new(SendOutcome::Written);
        let sent = nudge(&ledger, local_route(), &sender, "run the tests", "act-1")
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        let later = "2999-01-01T00:00:00Z";
        let hash = digest("run the tests");
        let event = |kind: &str, preview: &str, ts: &str| json!({"kind": kind, "preview": preview, "timestamp": ts});
        // Substrings, assistant echoes, earlier events and bad timestamps never confirm.
        for events in [
            vec![event("user", "run the tests now", later)],
            vec![event("output", "run the tests", later)],
            vec![event("user", "run the tests", "2000-01-01T00:00:00Z")],
            vec![event("user", "run the tests", "soon")],
            vec![
                json!({"kind": "user", "preview": "run the tests", "timestamp": later,
                        "message_id": "another-nudge"}),
            ],
        ] {
            assert_eq!(confirm_by_activity(&sent, &hash, &events, later), None);
        }
        let whole = [event("user", "  run   the tests ", later)];
        let delivered = confirm_by_activity(&sent, &hash, &whole, later);
        assert_eq!(
            delivered.as_ref().map(|r| (r.status, r.evidence)),
            Some((Status::Delivered, Evidence::ActivityMatch))
        );
        let by_id = [json!({"kind": "status", "message_id": sent.message_id})];
        assert!(confirm_by_activity(&sent, &hash, &by_id, later).is_some());
        // Failed receipts are never upgraded.
        let failed = Receipt {
            status: Status::Failed,
            ..sent
        };
        assert_eq!(confirm_by_activity(&failed, &hash, &whole, later), None);
        // A retry gains the confirmation and records it without resending.
        let confirmed = handle(
            true,
            "local:42",
            &body("run the tests", "act-1"),
            Some(local_route()),
            &ledger,
            &sender,
            &Events(Some(whole.to_vec())),
        )
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(confirmed.evidence, Evidence::ActivityMatch);
        assert_eq!(sender.sent.borrow().len(), 1);
        assert_eq!(
            ledger.receipts()?.last().map(|row| row.2.status),
            Some(Status::Delivered)
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn refused_and_invalid_requests_write_no_receipt() -> Result<()> {
        let dir = scratch()?;
        let ledger = Ledger::at(&dir);
        let sender = Fixture::new(SendOutcome::Written);
        let call = |operator: bool, body: &[u8], route: Option<Route>| {
            handle(
                operator,
                "local:42",
                body,
                route,
                &ledger,
                &sender,
                &Events(None),
            )
        };
        assert_eq!(
            call(false, &body("go", "a"), Some(local_route())),
            Err(Rejection::Forbidden)
        );
        let long = "é".repeat(2001);
        for (text, id) in [
            ("   ", "a"),
            (long.as_str(), "a"),
            ("go\u{7}", "a"),
            ("go\r\nnow", "a"),
            ("go\u{1b}[2J", "a"),
            ("go\u{85}now", "a"),
            ("go", ""),
            ("go", "bad id"),
        ] {
            assert!(matches!(
                call(true, &body(text, id), Some(local_route())),
                Err(Rejection::BadRequest(_))
            ));
        }
        assert!(matches!(
            call(true, b"{}", Some(local_route())),
            Err(Rejection::BadRequest(_))
        ));
        assert!(matches!(
            call(true, &body("go", "a"), None),
            Err(Rejection::BadRequest(_))
        ));
        assert!(sender.sent.borrow().is_empty());
        assert!(!ledger.path().exists());
        // Exactly 4000 bytes and inner newlines are accepted.
        assert!(validate_text(&"a".repeat(4000)).is_ok());
        assert_eq!(validate_text(" one\ntwo \n"), Ok("one\ntwo"));
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn classify_separates_never_written_from_ambiguous() {
        let lines = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        use SendOutcome::{Acked, Failed, Unknown, Written};
        assert_eq!(
            classify(Transport::Local, &lines(&["writing", "written"]), Some(0)),
            Written
        );
        assert_eq!(classify(Transport::Ssh, &lines(&["acked"]), Some(0)), Acked);
        assert!(matches!(
            classify(Transport::Ssh, &lines(&["writing"]), Some(255)),
            Unknown(_)
        ));
        assert!(matches!(
            classify(Transport::Ssh, &lines(&["writing"]), None),
            Unknown(_)
        ));
        assert!(matches!(classify(Transport::Ssh, &[], None), Unknown(_)));
        assert_eq!(
            classify(Transport::Ssh, &[], Some(255)),
            Failed("the host is unreachable")
        );
        assert_eq!(
            classify(Transport::Local, &[], Some(3)),
            Failed("the worker session no longer exists")
        );
        assert!(matches!(
            classify(Transport::Local, &[], Some(4)),
            Failed(_)
        ));
        assert!(matches!(
            classify(Transport::Local, &[], Some(5)),
            Failed(_)
        ));
        assert!(matches!(
            classify(Transport::Local, &[], Some(255)),
            Failed(_)
        ));
    }

    #[test]
    fn routes_and_capabilities_follow_host_backends() -> Result<()> {
        assert_eq!(hosts(None), vec!["local".to_owned()]);
        assert!(route("local:42", None).is_some());
        assert!(route("remote-box:42", None).is_none());
        assert!(route("local:0", None).is_none());
        let fleet = keel::schema::parse(
            r#"schema_version: '2'
rung: 3
hosts:
  host-a:
    profile: laptop
    connection: {kind: local}
  remote-box:
    profile: linux-worker
    connection: {kind: ssh, identity: remote-box}
  herdr-box:
    profile: linux-worker
    connection: {kind: ssh, identity: herdr-box}
    session_backend: {default: herdr}
"#,
        )?;
        assert_eq!(
            hosts(Some(&fleet)),
            vec!["host-a".to_owned(), "remote-box".to_owned()]
        );
        assert_eq!(
            route("remote-box:7", Some(&fleet)).map(|r| r.transport()),
            Some(Transport::Ssh)
        );
        assert!(route("herdr-box:7", Some(&fleet)).is_none());
        Ok(())
    }

    #[test]
    fn sender_types_stdin_literally_through_tmux() -> Result<()> {
        // A fixture tmux records its argv and stdin; the worker is this test
        // process, which the fixture reports as the pane's process.
        let dir = scratch()?;
        let log = dir.join("log");
        let tmux = dir.join("tmux");
        std::fs::write(
            &tmux,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\ncase \"$1\" in\n  list-panes) printf '%s\\t%%7\\n' {pid} ;;\n  load-buffer) cat >> '{log}'; printf '\\n' >> '{log}' ;;\nesac\n",
                log = log.display(),
                pid = std::process::id()
            ),
        )?;
        std::fs::set_permissions(&tmux, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        let path = format!(
            "{}:{}",
            dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let route = Route {
            pid: std::process::id(),
            ..local_route()
        };
        let text = "say \"hi\"; $(rm -rf /) `x`\nsecond line";
        let mut command = SessionSender::command(&route, "nudge-1")
            .ok_or_else(|| anyhow::anyhow!("no command"))?;
        command.env("PATH", &path);
        let (phases, exit) = run(command, text).ok_or_else(|| anyhow::anyhow!("no run"))?;
        assert_eq!(
            classify(Transport::Local, &phases, exit),
            SendOutcome::Written
        );
        let recorded = std::fs::read_to_string(&log)?;
        assert!(
            recorded.contains(&format!("load-buffer -b keel-nudge-1 -\n{text}\n")),
            "{recorded}"
        );
        assert!(recorded.contains("paste-buffer -d -p -b keel-nudge-1 -t %7"));
        assert!(recorded.contains("send-keys -t %7 Enter"));
        // A pane list without the worker means its session is gone.
        std::fs::write(
            &tmux,
            "#!/bin/sh\n[ \"$1\" = list-panes ] && printf '1\\t%%1\\n'\n",
        )?;
        let mut command = SessionSender::command(&route, "nudge-2")
            .ok_or_else(|| anyhow::anyhow!("no command"))?;
        command.env("PATH", &path);
        let (phases, exit) = run(command, "go").ok_or_else(|| anyhow::anyhow!("no run"))?;
        assert_eq!(
            classify(Transport::Local, &phases, exit),
            SendOutcome::Failed("the worker session no longer exists")
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn ssh_sender_passes_the_prompt_on_stdin_not_argv() -> Result<()> {
        let command = SessionSender::command(&ssh_route(), "nudge-1")
            .ok_or_else(|| anyhow::anyhow!("no command"))?;
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(command.get_program(), "ssh");
        assert!(args.contains(&"BatchMode=yes".to_owned()));
        let remote = args.last().cloned().unwrap_or_default();
        assert!(remote.starts_with("LC_ALL=C 'python3' '-IBS' '-c' "));
        assert!(remote.ends_with(" '42' 'nudge-1'"));
        Ok(())
    }
}
