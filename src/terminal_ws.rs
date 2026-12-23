//! Bounded RFC 6455 WebSocket terminal proxy for Keel Studio.
//!
//! Enforces Watch-First safety (input locked until explicit takeover), supports
//! native REx (`rex.data.terminal.v1`) WebSocket proxying, Herdr live terminal
//! observation (`herdr terminal session observe`), and a read-only ANSI
//! transcript-stream fallback for unmanaged processes.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::schema::{Connection, Fleet, SessionBackendKind};
use crate::session_backend::{
    FRAME_QUEUE_LIMIT, PTY_RING_BYTES, REX_DATA, RexDiscovery, discover_rex,
    parse_loopback_http_or_ws,
};
use crate::workers;

pub const MAX_TERMINAL_SOCKETS: usize = 8;
const MAX_WS_FRAME_BYTES: usize = 64 * 1024;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const POLL_SLICE: Duration = Duration::from_millis(60);
const ACTIVITY_POLL: Duration = Duration::from_secs(2);
const DEFAULT_COLS: u16 = 100;
const DEFAULT_ROWS: u16 = 30;

static ACTIVE_TERMINALS: AtomicUsize = AtomicUsize::new(0);

struct TerminalSlot;

impl TerminalSlot {
    fn acquire() -> Option<Self> {
        ACTIVE_TERMINALS
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < MAX_TERMINAL_SOCKETS).then_some(count + 1)
            })
            .ok()?;
        Some(Self)
    }
}

impl Drop for TerminalSlot {
    fn drop(&mut self) {
        ACTIVE_TERMINALS.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum WsFrame {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

#[derive(Debug)]
enum BackendEvent {
    Mode {
        write_enabled: bool,
        backend: &'static str,
        detail: String,
    },
    Output(Vec<u8>),
    Closed(String),
}

#[derive(Debug)]
enum ControlEvent {
    Resize { cols: u16, rows: u16 },
    Shutdown,
}

/// Compute the RFC 6455 `Sec-WebSocket-Accept` header value from a client key.
pub fn websocket_accept(key: &str) -> String {
    let mut input = Vec::with_capacity(key.len() + WS_GUID.len());
    input.extend_from_slice(key.trim().as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    base64_encode(&sha1(&input))
}

/// Pure safe SHA-1 implementation (RFC 3174), used solely for RFC 6455 handshake.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (index, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[index] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (slot, word) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([h0, h1, h2, h3, h4])
    {
        *slot = word.to_be_bytes();
    }
    out
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(B64_TABLE[((triple >> 18) & 0x3F) as usize]));
        out.push(char::from(B64_TABLE[((triple >> 12) & 0x3F) as usize]));
        if chunk.len() > 1 {
            out.push(char::from(B64_TABLE[((triple >> 6) & 0x3F) as usize]));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(B64_TABLE[(triple & 0x3F) as usize]));
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let v0 = b64_val(chunk[0])?;
        let v1 = b64_val(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        if pad2 && !pad3 {
            return None;
        }
        let v2 = if pad2 { 0 } else { b64_val(chunk[2])? };
        let v3 = if pad3 { 0 } else { b64_val(chunk[3])? };
        out.push((v0 << 2) | (v1 >> 4));
        if !pad2 {
            out.push((v1 << 4) | (v2 >> 2));
        }
        if !pad3 {
            out.push((v2 << 6) | v3);
        }
    }
    Some(out)
}

fn b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub fn write_ws_frame(
    stream: &mut impl Write,
    opcode: u8,
    payload: &[u8],
    mask: Option<[u8; 4]>,
) -> io::Result<()> {
    let mut header = Vec::with_capacity(14);
    header.push(0x80 | (opcode & 0x0F));
    let mask_bit = if mask.is_some() { 0x80u8 } else { 0x00u8 };
    if payload.len() < 126 {
        header.push(mask_bit | (payload.len() as u8));
    } else if payload.len() <= u16::MAX as usize {
        header.push(mask_bit | 126);
        header.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        header.push(mask_bit | 127);
        header.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    if let Some(key) = mask {
        header.extend_from_slice(&key);
        stream.write_all(&header)?;
        let masked: Vec<u8> = payload
            .iter()
            .enumerate()
            .map(|(i, byte)| byte ^ key[i % 4])
            .collect();
        stream.write_all(&masked)?;
    } else {
        stream.write_all(&header)?;
        stream.write_all(payload)?;
    }
    stream.flush()
}

pub fn read_ws_frame(stream: &mut impl Read, require_masked: bool) -> io::Result<Option<WsFrame>> {
    let mut first = [0u8; 2];
    match stream.read_exact(&mut first) {
        Ok(()) => {}
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            return Ok(None);
        }
        Err(err) => return Err(err),
    }
    let opcode = first[0] & 0x0F;
    let masked = (first[1] & 0x80) != 0;
    if require_masked && !masked {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "client WebSocket frame must be masked",
        ));
    }
    let len = match first[1] & 0x7F {
        n @ 0..=125 => usize::from(n),
        126 => {
            let mut ext = [0u8; 2];
            stream.read_exact(&mut ext)?;
            usize::from(u16::from_be_bytes(ext))
        }
        _ => {
            let mut ext = [0u8; 8];
            stream.read_exact(&mut ext)?;
            let raw = u64::from_be_bytes(ext);
            usize::try_from(raw).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "WebSocket payload too large")
            })?
        }
    };
    if len > MAX_WS_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "WebSocket frame exceeds 64 KiB cap",
        ));
    }
    let mask_key = if masked {
        let mut key = [0u8; 4];
        stream.read_exact(&mut key)?;
        Some(key)
    } else {
        None
    };
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut payload)?;
    }
    if let Some(key) = mask_key {
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= key[i % 4];
        }
    }
    let frame = match opcode {
        0x1 => WsFrame::Text(
            String::from_utf8(payload)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 frame"))?,
        ),
        0x2 => WsFrame::Binary(payload),
        0x8 => WsFrame::Close,
        0x9 => WsFrame::Ping(payload),
        0xA => WsFrame::Pong(payload),
        _ => WsFrame::Close,
    };
    Ok(Some(frame))
}

/// Parse one NDJSON output line emitted by `herdr terminal session observe`.
pub fn parse_herdr_observe_line(line: &str) -> Option<Vec<u8>> {
    let value: Value = serde_json::from_str(line).ok()?;
    let encoded = value.get("bytes")?.as_str()?;
    base64_decode(encoded)
}

/// Parse a worker key (`<host>:<pid>`) into validated `(host, pid)`.
pub fn parse_worker_key(worker_id: &str) -> Option<(&str, u32)> {
    let (host, pid_str) = worker_id.split_once(':')?;
    if host.is_empty()
        || host.len() > 64
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    let pid = pid_str.parse::<u32>().ok()?;
    (pid > 0).then_some((host, pid))
}

/// Serve an upgraded RFC 6455 WebSocket terminal session for `worker_id`.
pub fn serve<S: Read + Write>(
    stream: &mut S,
    ws_key: &str,
    worker_id: &str,
    fleet: Option<&Fleet>,
    set_read_timeout: impl Fn(&S, Option<Duration>) -> io::Result<()>,
) -> io::Result<()> {
    let Some(_slot) = TerminalSlot::acquire() else {
        stream.write_all(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nContent-Length: 26\r\nConnection: close\r\n\r\nToo many terminal sessions",
        )?;
        return stream.flush();
    };
    let Some((host, pid)) = parse_worker_key(worker_id) else {
        stream.write_all(
            b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\nContent-Length: 17\r\nConnection: close\r\n\r\nInvalid worker ID",
        )?;
        return stream.flush();
    };

    let accept = websocket_accept(ws_key);
    write!(
        stream,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    )?;
    stream.flush()?;

    // Enforce Watch-First safety immediately upon open.
    let init_mode = json!({
        "type": "mode_change",
        "write_enabled": false,
        "detail": "connecting · input locked",
    })
    .to_string();
    write_ws_frame(stream, 0x1, init_mode.as_bytes(), None)?;

    let (tx, rx): (SyncSender<BackendEvent>, Receiver<BackendEvent>) =
        mpsc::sync_channel(FRAME_QUEUE_LIMIT);
    let (ctrl_tx, ctrl_rx): (SyncSender<ControlEvent>, Receiver<ControlEvent>) =
        mpsc::sync_channel(16);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    thread::scope(|scope| -> io::Result<()> {
        let worker_thread = scope.spawn(move || {
            run_backend(host, pid, fleet, &tx, &ctrl_rx, &stop_bg);
        });

        let _ = set_read_timeout(stream, Some(POLL_SLICE));
        let write_enabled = false;
        let mut closed = false;

        while !closed {
            loop {
                match rx.try_recv() {
                    Ok(BackendEvent::Mode {
                        write_enabled: mode_write,
                        backend,
                        detail,
                    }) => {
                        let msg = json!({
                            "type": "mode_change",
                            "write_enabled": mode_write,
                            "backend": backend,
                            "detail": detail,
                        })
                        .to_string();
                        if write_ws_frame(stream, 0x1, msg.as_bytes(), None).is_err() {
                            closed = true;
                            break;
                        }
                    }
                    Ok(BackendEvent::Output(bytes)) => {
                        if !bytes.is_empty() && write_ws_frame(stream, 0x2, &bytes, None).is_err() {
                            closed = true;
                            break;
                        }
                    }
                    Ok(BackendEvent::Closed(reason)) => {
                        let msg = json!({
                            "type": "mode_change",
                            "write_enabled": false,
                            "detail": reason,
                        })
                        .to_string();
                        let _ = write_ws_frame(stream, 0x1, msg.as_bytes(), None);
                        closed = true;
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        closed = true;
                        break;
                    }
                }
            }
            if closed {
                break;
            }
            match read_ws_frame(stream, true) {
                Ok(None) => {}
                Ok(Some(WsFrame::Ping(payload))) => {
                    if write_ws_frame(stream, 0xA, &payload, None).is_err() {
                        break;
                    }
                }
                Ok(Some(WsFrame::Pong(_))) => {}
                Ok(Some(WsFrame::Close)) => {
                    let _ = write_ws_frame(stream, 0x8, &[], None);
                    break;
                }
                Ok(Some(WsFrame::Binary(_))) => {
                    if !write_enabled {
                        let err_msg = json!({
                            "type": "error",
                            "code": "watch_mode_read_only",
                            "message": "Watch Mode · input locked (read-only)",
                        })
                        .to_string();
                        if write_ws_frame(stream, 0x1, err_msg.as_bytes(), None).is_err() {
                            break;
                        }
                    }
                }
                Ok(Some(WsFrame::Text(text))) => {
                    if let Ok(value) = serde_json::from_str::<Value>(&text) {
                        match value.get("type").and_then(Value::as_str) {
                            Some("resize") => {
                                let cols = value
                                    .get("cols")
                                    .and_then(Value::as_u64)
                                    .and_then(|v| u16::try_from(v).ok())
                                    .unwrap_or(DEFAULT_COLS)
                                    .clamp(20, 300);
                                let rows = value
                                    .get("rows")
                                    .and_then(Value::as_u64)
                                    .and_then(|v| u16::try_from(v).ok())
                                    .unwrap_or(DEFAULT_ROWS)
                                    .clamp(5, 120);
                                let _ = ctrl_tx.try_send(ControlEvent::Resize { cols, rows });
                            }
                            Some("stdin") if !write_enabled => {
                                let err_msg = json!({
                                    "type": "error",
                                    "code": "watch_mode_read_only",
                                    "message": "Watch Mode · input locked (read-only)",
                                })
                                .to_string();
                                if write_ws_frame(stream, 0x1, err_msg.as_bytes(), None).is_err() {
                                    break;
                                }
                            }
                            Some("ping") => {
                                let _ = write_ws_frame(stream, 0x1, br#"{"type":"pong"}"#, None);
                            }
                            _ => {}
                        }
                    }
                }
                Err(_) => break,
            }
        }

        stop.store(true, Ordering::Release);
        let _ = ctrl_tx.try_send(ControlEvent::Shutdown);
        drop(rx);
        let _ = worker_thread.join();
        Ok(())
    })
}

/// Resolve how Keel reaches `host`: the fleet entry, or this machine without a fleet.
pub fn host_connection(host: &str, fleet: Option<&Fleet>) -> Option<Connection> {
    if let Some(fleet) = fleet {
        return fleet.hosts.get(host).map(|entry| match &entry.connection {
            Connection::Local {} => Connection::Local {},
            Connection::Ssh { identity } => Connection::Ssh {
                identity: identity.clone(),
            },
        });
    }
    (host == "local" || host == "laptop").then_some(Connection::Local {})
}

/// The configured session backend for `host` (host entry, then fleet default) and its REx URL.
pub fn backend_preference(
    host: &str,
    fleet: Option<&Fleet>,
) -> (SessionBackendKind, Option<String>) {
    let Some(fleet) = fleet else {
        return (SessionBackendKind::Auto, None);
    };
    let host_cfg = fleet
        .hosts
        .get(host)
        .and_then(|entry| entry.session_backend.as_ref());
    let fleet_cfg = fleet.session_backend.as_ref();
    let kind = host_cfg
        .map(|cfg| cfg.default)
        .or_else(|| fleet_cfg.map(|cfg| cfg.default))
        .unwrap_or(SessionBackendKind::Auto);
    let rex_url = host_cfg
        .and_then(|cfg| cfg.rex_url.clone())
        .or_else(|| fleet_cfg.and_then(|cfg| cfg.rex_url.clone()));
    (kind, rex_url)
}

struct BackendSession<'a> {
    connection: &'a Connection,
    host: &'a str,
    pid: u32,
    tx: &'a SyncSender<BackendEvent>,
    ctrl_rx: &'a Receiver<ControlEvent>,
    stop: &'a Arc<AtomicBool>,
}

fn try_discovered_rex_proxy(
    configured_url: Option<&str>,
    rex_target: &RexTarget,
    discovered: Option<&RexDiscovery>,
    session: &BackendSession<'_>,
) -> bool {
    let env_server = matches!(session.connection, Connection::Local {})
        .then(|| std::env::var("REX_SERVER").ok())
        .flatten();
    let candidates = [
        configured_url,
        rex_target.server_url.as_deref(),
        discovered.and_then(RexDiscovery::loopback_url),
        env_server.as_deref(),
    ];
    for url in candidates.into_iter().flatten() {
        if try_rex_proxy(
            url,
            session.connection,
            session.host,
            session.pid,
            session.tx,
            session.ctrl_rx,
            session.stop,
        ) {
            return true;
        }
    }
    false
}

fn run_backend(
    host: &str,
    pid: u32,
    fleet: Option<&Fleet>,
    tx: &SyncSender<BackendEvent>,
    ctrl_rx: &Receiver<ControlEvent>,
    stop: &Arc<AtomicBool>,
) {
    let Some(connection) = host_connection(host, fleet) else {
        let _ = tx.send(BackendEvent::Closed(format!("unknown host '{host}'")));
        return;
    };
    let session = BackendSession {
        connection: &connection,
        host,
        pid,
        tx,
        ctrl_rx,
        stop,
    };
    let (pref, rex_url) = backend_preference(host, fleet);
    let rex_target = if matches!(pref, SessionBackendKind::Rex | SessionBackendKind::Auto) {
        resolve_rex_target(&connection, pid)
    } else {
        RexTarget::default()
    };
    let has_worker_rex = rex_target.has_rex_origin
        && (rex_target.block_id.is_some() || rex_target.session_id.is_some());

    // 1. Explicit REx preference or Auto mode when the worker itself runs inside an identified REx block/session.
    if matches!(pref, SessionBackendKind::Rex | SessionBackendKind::Auto) && has_worker_rex {
        let discovered = discover_rex(&connection);
        if try_discovered_rex_proxy(
            rex_url.as_deref(),
            &rex_target,
            discovered.as_ref(),
            &session,
        ) {
            return;
        }
        if stream_rex_capture(&session, &rex_target, discovered.as_ref()) {
            return;
        }
    }

    // 2. Herdr live PTY stream (default in auto or explicit herdr).
    if matches!(pref, SessionBackendKind::Auto | SessionBackendKind::Herdr)
        && let Some(pane_id) = resolve_herdr_pane(&connection, pid)
    {
        stream_herdr_pane(&connection, host, &pane_id, tx, ctrl_rx, stop);
        return;
    }

    // 3. Unmanaged process fallback: live ANSI watch stream of worker activity.
    stream_activity_fallback(host, pid, fleet, tx, ctrl_rx, stop);
}

/// Connect to a loopback REx WebSocket server (`rex.data.terminal.v1`) and relay
/// read-only Watch Mode output frames to the browser.
fn proxy_rex_loopback(
    rex_url: &str,
    host: &str,
    pid: u32,
    tx: &SyncSender<BackendEvent>,
    ctrl_rx: &Receiver<ControlEvent>,
    stop: &Arc<AtomicBool>,
) -> bool {
    let Some((addr, authority)) = parse_loopback_http_or_ws(rex_url) else {
        return false;
    };
    let Ok(mut upstream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return false;
    };
    let _ = upstream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = upstream.set_write_timeout(Some(Duration::from_secs(2)));

    let client_key = base64_encode(&[
        0x4b, 0x65, 0x65, 0x6c, 0x52, 0x45, 0x78, 0x57, 0x61, 0x74, 0x63, 0x68, 0x30, 0x30, 0x30,
        0x31,
    ]);
    let (data_path, subprotocol) = REX_DATA;
    let req = format!(
        "GET {data_path}?host={host}&pid={pid} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {client_key}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: {subprotocol}\r\n\r\n"
    );
    if upstream.write_all(req.as_bytes()).is_err() || upstream.flush().is_err() {
        return false;
    }

    let mut head = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while head.len() < 4096 {
        if upstream.read_exact(&mut byte).is_err() {
            return false;
        }
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header_str = String::from_utf8_lossy(&head);
    if !header_str.starts_with("HTTP/1.1 101") {
        return false;
    }
    let expected_accept = websocket_accept(&client_key);
    let accept_ok = header_str.lines().any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("sec-websocket-accept") && v.trim() == expected_accept
        })
    });
    if !accept_ok {
        return false;
    }

    let _ = tx.send(BackendEvent::Mode {
        write_enabled: false,
        backend: "rex",
        detail: format!("REx PTY ({host}/{pid}) · input locked"),
    });
    let _ = upstream.set_read_timeout(Some(POLL_SLICE));

    while !stop.load(Ordering::Acquire) {
        while let Ok(ctrl) = ctrl_rx.try_recv() {
            match ctrl {
                ControlEvent::Resize { cols, rows } => {
                    let msg = json!({"type": "resize", "cols": cols, "rows": rows}).to_string();
                    let _ =
                        write_ws_frame(&mut upstream, 0x1, msg.as_bytes(), Some([11, 22, 33, 44]));
                }
                ControlEvent::Shutdown => return true,
            }
        }
        match read_ws_frame(&mut upstream, false) {
            Ok(None) => {}
            Ok(Some(WsFrame::Binary(bytes))) => {
                if tx.send(BackendEvent::Output(bytes)).is_err() {
                    break;
                }
            }
            Ok(Some(WsFrame::Text(text))) => {
                if tx.send(BackendEvent::Output(text.into_bytes())).is_err() {
                    break;
                }
            }
            Ok(Some(WsFrame::Ping(payload))) => {
                let _ = write_ws_frame(&mut upstream, 0xA, &payload, Some([11, 22, 33, 44]));
            }
            Ok(Some(WsFrame::Pong(_))) => {}
            Ok(Some(WsFrame::Close)) | Err(_) => {
                let _ = tx.send(BackendEvent::Closed("REx stream closed".into()));
                break;
            }
        }
    }
    true
}

fn try_rex_proxy(
    rex_url: &str,
    connection: &Connection,
    host: &str,
    pid: u32,
    tx: &SyncSender<BackendEvent>,
    ctrl_rx: &Receiver<ControlEvent>,
    stop: &Arc<AtomicBool>,
) -> bool {
    match connection {
        Connection::Local {} => proxy_rex_loopback(rex_url, host, pid, tx, ctrl_rx, stop),
        Connection::Ssh { identity } => {
            let Some((remote_addr, _)) = parse_loopback_http_or_ws(rex_url) else {
                return false;
            };
            let Ok(probe_listener) = std::net::TcpListener::bind("127.0.0.1:0") else {
                return false;
            };
            let Ok(local_port) = probe_listener.local_addr().map(|a| a.port()) else {
                return false;
            };
            drop(probe_listener);
            let Ok(argv) = crate::session_backend::build_ssh_loopback_forward(
                identity,
                local_port,
                remote_addr.port(),
            ) else {
                return false;
            };
            let Some((program, args)) = argv.split_first() else {
                return false;
            };
            let Ok(mut tunnel) = Command::new(program)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                return false;
            };
            let local_url = format!("http://127.0.0.1:{local_port}");
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut connected = false;
            while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
                if proxy_rex_loopback(&local_url, host, pid, tx, ctrl_rx, stop) {
                    connected = true;
                    break;
                }
                if matches!(tunnel.try_wait(), Ok(Some(_)) | Err(_)) {
                    break;
                }
                match ctrl_rx.recv_timeout(Duration::from_millis(120)) {
                    Ok(ControlEvent::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                    Ok(ControlEvent::Resize { .. }) | Err(RecvTimeoutError::Timeout) => {}
                }
            }
            let _ = tunnel.kill();
            let _ = tunnel.wait();
            connected
        }
    }
}

const RESOLVE_HERDR_PANE_PY: &str = r#"
import json, os, pathlib, re, subprocess, sys

pid = int(sys.argv[1])
try:
    raw = subprocess.check_output(["herdr", "api", "snapshot"], stderr=subprocess.DEVNULL, timeout=2.5)
except Exception:
    sys.exit(1)
if len(raw) > 512 * 1024:
    sys.exit(1)
snap = (json.loads(raw).get("result") or {}).get("snapshot") or {}

resume_id = None
try:
    args = subprocess.check_output(["ps", "-p", str(pid), "-o", "args="], stderr=subprocess.DEVNULL, timeout=1.0).decode("utf-8", "replace")
    m = re.search(r"--resume\s+([0-9a-fA-F-]{8,64})", args)
    if m:
        resume_id = m.group(1)
except Exception:
    pass

cwd = None
if sys.platform == "linux":
    try:
        cwd = os.readlink(f"/proc/{pid}/cwd")
    except OSError:
        pass
else:
    try:
        out = subprocess.check_output(["/usr/sbin/lsof", "-nP", "-a", "-p", str(pid), "-d", "cwd", "-Fn"], stderr=subprocess.DEVNULL, timeout=1.5).decode("utf-8", "replace")
        for line in out.splitlines():
            if line.startswith("n/"):
                cwd = line[1:]
                break
    except Exception:
        pass

agents = snap.get("agents") or []
panes = snap.get("panes") or []
if resume_id:
    for a in agents:
        sess = a.get("agent_session") or {}
        if sess.get("value") == resume_id and a.get("pane_id"):
            print(a["pane_id"])
            sys.exit(0)
if cwd:
    norm = str(pathlib.Path(cwd).resolve())
    for group in (agents, panes):
        for item in group:
            for key in ("foreground_cwd", "cwd"):
                cand = item.get(key)
                if cand:
                    try:
                        if str(pathlib.Path(cand).resolve()) == norm and item.get("pane_id"):
                            print(item["pane_id"])
                            sys.exit(0)
                    except OSError:
                        pass
sys.exit(1)
"#;

fn valid_pane_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_'))
}

fn spawn_remote_or_local(
    connection: &Connection,
    program: &str,
    args: &[&str],
) -> io::Result<Child> {
    match connection {
        Connection::Local {} => Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn(),
        Connection::Ssh { identity } => {
            let mut cmd = Command::new("ssh");
            crate::ssh::apply_strict_options_for(&mut cmd, 5, true, Some(identity));
            let mut remote = shell_escape(program);
            for arg in args {
                remote.push(' ');
                remote.push_str(&shell_escape(arg));
            }
            cmd.args(["--", identity, &remote])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
        }
    }
}

/// Quote one argument for a POSIX shell; the value is never interpreted.
pub fn shell_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn resolve_herdr_pane(connection: &Connection, pid: u32) -> Option<String> {
    let pid_str = pid.to_string();
    let mut child = spawn_remote_or_local(
        connection,
        "python3",
        &["-c", RESOLVE_HERDR_PANE_PY, &pid_str],
    )
    .ok()?;
    let stdout = child.stdout.take()?;
    let child_pid = child.id();
    let (out_tx, out_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut buf = String::new();
        let res = stdout.take(128).read_to_string(&mut buf).map(|_| buf);
        let _ = out_tx.send(res);
    });
    let (exit_tx, exit_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = exit_tx.send(child.wait());
    });
    let deadline = Instant::now() + Duration::from_secs(4);
    let output = match out_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(buf)) => buf,
        _ => {
            let _ = crate::job_wait::signal_group(child_pid, "-KILL");
            let _ = exit_rx.recv_timeout(Duration::from_millis(250));
            return None;
        }
    };
    let status = match exit_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(status)) => status,
        _ => {
            let _ = crate::job_wait::signal_group(child_pid, "-KILL");
            let _ = exit_rx.recv_timeout(Duration::from_millis(250));
            return None;
        }
    };
    if !status.success() {
        return None;
    }
    let pane = output.trim();
    valid_pane_id(pane).then(|| pane.to_owned())
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RexTarget {
    pub has_rex_origin: bool,
    pub block_id: Option<String>,
    pub session_id: Option<String>,
    pub server_url: Option<String>,
}

const RESOLVE_REX_TARGET_PY: &str = concat!(
    include_str!("session_adapters.py"),
    r#"
import json, os, selectors, subprocess, sys, time

pid = int(sys.argv[1])
result = {"has_rex_origin": False, "block_id": None, "session_id": None, "server_url": None}
safe_id = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_:-]{0,127}$")
safe_url = re.compile(r"^(?:https?|wss?)://[A-Za-z0-9.\[\]:-]{1,128}$")
MAX_PS_BYTES = 32768
env = {}
chain = []
WANTED = SESSION_ENV_KEYS + ("REX_SERVER",)

def checked(pattern, key):
    value = env.get(key, "")
    return value if pattern.match(value) else None

def read_ps_bounded(args, timeout_s):
    proc = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    sel = selectors.DefaultSelector()
    buf = bytearray()
    deadline = time.monotonic() + timeout_s
    try:
        sel.register(proc.stdout, selectors.EVENT_READ)
        while len(buf) < MAX_PS_BYTES:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                proc.kill()
                return ""
            events = sel.select(remaining)
            if not events:
                proc.kill()
                return ""
            chunk = os.read(proc.stdout.fileno(), MAX_PS_BYTES - len(buf))
            if not chunk:
                break
            buf.extend(chunk)
        if len(buf) >= MAX_PS_BYTES:
            proc.kill()
        proc.wait(timeout=0.2)
        return buf.decode("utf-8", "ignore")
    except Exception:
        try:
            proc.kill()
        except Exception:
            pass
        return ""
    finally:
        sel.close()
        if proc.stdout is not None:
            try:
                proc.stdout.close()
            except Exception:
                pass

if sys.platform.startswith("linux"):
    try:
        with open(f"/proc/{pid}/environ", "rb") as fh:
            raw = fh.read(32768)
        for item in raw.split(b"\0"):
            if b"=" in item:
                k, v = item.split(b"=", 1)
                ks = k.decode("ascii", "ignore")
                if ks in WANTED and v:
                    env[ks] = v.decode("utf-8", "ignore")
    except OSError:
        pass
    cur = pid
    for _ in range(6):
        try:
            with open(f"/proc/{cur}/stat", "rb") as fh:
                stat_txt = fh.read(1024).decode("utf-8", "ignore")
            rparen = stat_txt.rfind(")")
            if rparen < 0:
                break
            comm = stat_txt[stat_txt.find("(") + 1:rparen]
            after = stat_txt[rparen + 2:].split()
            ppid = int(after[1]) if len(after) > 1 else 0
            with open(f"/proc/{cur}/cmdline", "rb") as fh:
                words = [w.decode("utf-8", "ignore") for w in fh.read(1024).split(b"\0") if w]
            chain.append((cur, comm, words))
            if ppid <= 1 or ppid == cur:
                break
            cur = ppid
        except Exception:
            break
else:
    raw_env = read_ps_bounded(["ps", "eww", "-p", str(pid), "-o", "command="], 0.4)
    for m in re.finditer(r"\b(" + "|".join(WANTED) + r")=([^\s]+)", raw_env):
        env[m.group(1)] = m.group(2)
    cur = pid
    for _ in range(6):
        out = read_ps_bounded(["ps", "-p", str(cur), "-o", "ppid=,ucomm=,command="], 0.3).strip()
        parts = out.split(None, 2)
        if len(parts) < 2:
            break
        try:
            ppid = int(parts[0])
        except ValueError:
            break
        chain.append((cur, parts[1], split_command(parts[2]) if len(parts) > 2 else []))
        if ppid <= 1 or ppid == cur:
            break
        cur = ppid

kind, _ = classify_session(env, chain, lambda value: value if safe_id.match(value) else None)
result["server_url"] = checked(safe_url, "REX_SERVER")
if kind == "rex":
    result["has_rex_origin"] = True
    result["block_id"] = checked(safe_id, "REX_BLOCK")
    result["session_id"] = checked(safe_id, "REX_SESSION")

print(json.dumps(result))
"#
);

fn valid_rex_target_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
}

pub fn parse_rex_target_output(raw: &str) -> RexTarget {
    let Ok(val) = serde_json::from_str::<Value>(raw.trim()) else {
        return RexTarget::default();
    };
    RexTarget {
        has_rex_origin: val
            .get("has_rex_origin")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        block_id: val
            .get("block_id")
            .and_then(Value::as_str)
            .filter(|id| valid_rex_target_id(id))
            .map(str::to_owned),
        session_id: val
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|id| valid_rex_target_id(id))
            .map(str::to_owned),
        server_url: val
            .get("server_url")
            .and_then(Value::as_str)
            .filter(|url| parse_loopback_http_or_ws(url).is_some())
            .map(str::to_owned),
    }
}

pub fn build_rex_capture_args(target: &RexTarget, discovery: Option<&RexDiscovery>) -> Vec<String> {
    let mut args = vec!["capture".to_owned()];
    if let Some(block) = target.block_id.as_deref() {
        args.push("-b".to_owned());
        args.push(block.to_owned());
    } else if let Some(session) = target.session_id.as_deref() {
        args.push("-s".to_owned());
        args.push(session.to_owned());
    } else if let Some(block) = discovery.and_then(|d| d.block_id.as_deref()) {
        args.push("-b".to_owned());
        args.push(block.to_owned());
    } else if let Some(session) = discovery.and_then(|d| d.session_id.as_deref()) {
        args.push("-s".to_owned());
        args.push(session.to_owned());
    }
    args.extend([
        "--format=vt".to_owned(),
        "--trim".to_owned(),
        "--autostart=false".to_owned(),
    ]);
    args
}

fn read_bounded_child(mut child: Child, timeout: Duration, max_bytes: usize) -> Option<Vec<u8>> {
    let stdout = child.stdout.take()?;
    let child_pid = child.id();
    let (out_tx, out_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut buf = Vec::new();
        let res = stdout
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut buf)
            .map(|_| buf);
        let _ = out_tx.send(res);
    });
    let (exit_tx, exit_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = exit_tx.send(child.wait());
    });
    let deadline = Instant::now() + timeout;
    let output = match out_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(buf)) if buf.len() <= max_bytes => buf,
        _ => {
            let _ = crate::job_wait::signal_group(child_pid, "-KILL");
            let _ = exit_rx.recv_timeout(Duration::from_millis(200));
            return None;
        }
    };
    let status = match exit_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(status)) => status,
        _ => {
            let _ = crate::job_wait::signal_group(child_pid, "-KILL");
            let _ = exit_rx.recv_timeout(Duration::from_millis(200));
            return None;
        }
    };
    status.success().then_some(output)
}

fn resolve_rex_target(connection: &Connection, pid: u32) -> RexTarget {
    let pid_str = pid.to_string();
    let Ok(child) = spawn_remote_or_local(
        connection,
        "python3",
        &["-IBS", "-c", RESOLVE_REX_TARGET_PY, &pid_str],
    ) else {
        return RexTarget::default();
    };
    let Some(bytes) = read_bounded_child(child, Duration::from_secs(2), 2048) else {
        return RexTarget::default();
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return RexTarget::default();
    };
    parse_rex_target_output(text)
}

fn capture_rex_frame(connection: &Connection, args: &[&str]) -> Option<Vec<u8>> {
    if let Ok(child) = spawn_remote_or_local(connection, "rex", args)
        && let Some(bytes) = read_bounded_child(child, Duration::from_secs(2), PTY_RING_BYTES)
    {
        return Some(bytes);
    }
    if matches!(connection, Connection::Local {}) {
        for fallback in ["/opt/homebrew/bin/rex", "/usr/local/bin/rex"] {
            if std::path::Path::new(fallback).is_file()
                && let Ok(child) = spawn_remote_or_local(connection, fallback, args)
                && let Some(bytes) =
                    read_bounded_child(child, Duration::from_secs(2), PTY_RING_BYTES)
            {
                return Some(bytes);
            }
        }
    }
    None
}

fn stream_rex_capture(
    session: &BackendSession<'_>,
    target: &RexTarget,
    discovery: Option<&RexDiscovery>,
) -> bool {
    // Only use the worker's own REx target (`block_id`/`session_id`), never a global `discovery` session.
    let owned_args = build_rex_capture_args(target, None);
    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let Some(first_frame) = capture_rex_frame(session.connection, &arg_refs) else {
        return false;
    };

    let detail = discovery.and_then(|d| d.https_url.as_deref()).map_or_else(
        || {
            format!(
                "REx capture ({}/{}) · input locked",
                session.host, session.pid
            )
        },
        |url| {
            format!(
                "REx capture ({}/{} · {url}) · input locked",
                session.host, session.pid
            )
        },
    );
    if session
        .tx
        .send(BackendEvent::Mode {
            write_enabled: false,
            backend: "rex",
            detail,
        })
        .is_err()
    {
        return true;
    }

    let mut last_frame = first_frame;
    let mut initial_out = Vec::with_capacity(last_frame.len() + 16);
    initial_out.extend_from_slice(b"\x1b[2J\x1b[H");
    initial_out.extend_from_slice(&last_frame);
    for chunk in initial_out.chunks(16 * 1024) {
        if session
            .tx
            .send(BackendEvent::Output(chunk.to_vec()))
            .is_err()
        {
            return true;
        }
    }

    let mut last_poll = Instant::now();
    while !session.stop.load(Ordering::Acquire) {
        if last_poll.elapsed() >= ACTIVITY_POLL {
            last_poll = Instant::now();
            if let Some(frame) = capture_rex_frame(session.connection, &arg_refs)
                && frame != last_frame
            {
                last_frame = frame;
                let mut payload = Vec::with_capacity(last_frame.len() + 16);
                payload.extend_from_slice(b"\x1b[2J\x1b[H");
                payload.extend_from_slice(&last_frame);
                for chunk in payload.chunks(16 * 1024) {
                    if session
                        .tx
                        .send(BackendEvent::Output(chunk.to_vec()))
                        .is_err()
                    {
                        return true;
                    }
                }
            }
        }
        let remaining = ACTIVITY_POLL.saturating_sub(last_poll.elapsed());
        match session.ctrl_rx.recv_timeout(remaining) {
            Ok(ControlEvent::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(ControlEvent::Resize { .. }) | Err(RecvTimeoutError::Timeout) => {}
        }
    }
    true
}

fn stream_herdr_pane(
    connection: &Connection,
    host: &str,
    pane_id: &str,
    tx: &SyncSender<BackendEvent>,
    ctrl_rx: &Receiver<ControlEvent>,
    stop: &Arc<AtomicBool>,
) {
    let (mut cols, mut rows) = (DEFAULT_COLS, DEFAULT_ROWS);
    while let Ok(ctrl) = ctrl_rx.try_recv() {
        match ctrl {
            ControlEvent::Resize { cols: c, rows: r } => {
                cols = c;
                rows = r;
            }
            ControlEvent::Shutdown => return,
        }
    }
    let cols_s = cols.to_string();
    let rows_s = rows.to_string();
    let Ok(mut child) = spawn_remote_or_local(
        connection,
        "herdr",
        &[
            "terminal", "session", "observe", pane_id, "--cols", &cols_s, "--rows", &rows_s,
        ],
    ) else {
        let _ = tx.send(BackendEvent::Closed(
            "failed to start Herdr observer".into(),
        ));
        return;
    };

    let _ = tx.send(BackendEvent::Mode {
        write_enabled: false,
        backend: "herdr",
        detail: format!("Herdr PTY ({host} · {pane_id}) · input locked"),
    });

    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };

    let stop_reader = Arc::clone(stop);
    let tx_reader = tx.clone();
    let (eof_tx, eof_rx) = mpsc::sync_channel::<()>(1);
    let reader = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut total_bytes: usize = 0;
        while !stop_reader.load(Ordering::Acquire) {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if line.len() > PTY_RING_BYTES * 2 {
                        continue;
                    }
                    if let Some(decoded) = parse_herdr_observe_line(&line) {
                        total_bytes = total_bytes.saturating_add(decoded.len());
                        for chunk in decoded.chunks(16 * 1024) {
                            if tx_reader
                                .send(BackendEvent::Output(chunk.to_vec()))
                                .is_err()
                            {
                                let _ = eof_tx.try_send(());
                                return;
                            }
                        }
                    }
                }
                Err(_) => break,
            }
        }
        let _ = total_bytes;
        let _ = eof_tx.try_send(());
    });

    while !stop.load(Ordering::Acquire) {
        if eof_rx.try_recv().is_ok() || matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
            break;
        }
        match ctrl_rx.recv_timeout(POLL_SLICE) {
            Ok(ControlEvent::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(ControlEvent::Resize { .. }) | Err(RecvTimeoutError::Timeout) => {}
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    let _ = tx.send(BackendEvent::Closed("Herdr observer detached".into()));
}

fn stream_activity_fallback(
    host: &str,
    pid: u32,
    fleet: Option<&Fleet>,
    tx: &SyncSender<BackendEvent>,
    ctrl_rx: &Receiver<ControlEvent>,
    stop: &Arc<AtomicBool>,
) {
    let _ = tx.send(BackendEvent::Mode {
        write_enabled: false,
        backend: "activity",
        detail: format!("live activity stream ({host}/{pid}) · input locked"),
    });

    let header = format!(
        "\x1b[2J\x1b[H\x1b[1;36mKeel Watch Mode\x1b[0m \x1b[90m· {host} / PID {pid}\x1b[0m\r\n\
         \x1b[90mNo live PTY backend (Herdr/REx) attached to this PID; streaming structured activity.\x1b[0m\r\n\
         \x1b[90m────────────────────────────────────────────────────────────────────────\x1b[0m\r\n"
    );
    if tx.send(BackendEvent::Output(header.into_bytes())).is_err() {
        return;
    }

    let mut seen_events: usize = 0;
    let mut last_poll = Instant::now()
        .checked_sub(ACTIVITY_POLL)
        .unwrap_or_else(Instant::now);

    while !stop.load(Ordering::Acquire) {
        if last_poll.elapsed() >= ACTIVITY_POLL {
            last_poll = Instant::now();
            if let Ok(activity) = workers::activity(fleet, host, pid) {
                let mut out = String::new();
                if seen_events == 0 && activity.events.is_empty() {
                    out.push_str(&format!(
                        "\x1b[90m[state: {} · {}]\x1b[0m\r\n",
                        activity.state,
                        activity
                            .current_action
                            .as_deref()
                            .unwrap_or("Waiting for activity")
                    ));
                    seen_events = 1;
                } else if activity.events.len() > seen_events {
                    for ev in &activity.events[seen_events..] {
                        let ts = ev.timestamp.as_deref().unwrap_or("--:--:--");
                        out.push_str(&format!(
                            "\r\n\x1b[90m{ts}\x1b[0m \x1b[1;33m[{}]\x1b[0m \x1b[1m{}\x1b[0m\r\n",
                            ev.kind, ev.label
                        ));
                        if !ev.preview.is_empty() {
                            for pline in ev.preview.lines() {
                                out.push_str("  ");
                                out.push_str(pline);
                                out.push_str("\r\n");
                            }
                        }
                    }
                    seen_events = activity.events.len();
                }
                if !out.is_empty() && tx.send(BackendEvent::Output(out.into_bytes())).is_err() {
                    return;
                }
            }
        }
        let remaining = ACTIVITY_POLL.saturating_sub(last_poll.elapsed());
        match ctrl_rx.recv_timeout(remaining) {
            Ok(ControlEvent::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(ControlEvent::Resize { .. }) | Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::net::TcpListener;

    #[cfg(target_os = "linux")]
    #[test]
    fn rex_target_uses_the_shared_session_descriptors() {
        let target = |env: &[(&str, &str)]| {
            let mut child = Command::new("cat")
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .envs(env.iter().copied())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let found = resolve_rex_target(&Connection::Local {}, child.id());
            drop(child.stdin.take());
            child.wait().unwrap();
            found
        };
        let rex = target(&[
            ("REX_BLOCK", "block:1"),
            ("REX_SESSION", "session:2"),
            ("REX_SERVER", "http://127.0.0.1:9000"),
        ]);
        assert!(rex.has_rex_origin);
        assert_eq!(rex.block_id.as_deref(), Some("block:1"));
        assert_eq!(rex.session_id.as_deref(), Some("session:2"));
        assert_eq!(rex.server_url.as_deref(), Some("http://127.0.0.1:9000"));
        // An adapter with higher precedence owns the worker.
        let nested = target(&[("OMNIGENT_SESSION", "om-1"), ("REX_BLOCK", "block:1")]);
        assert!(!nested.has_rex_origin);
        assert_eq!(nested.block_id, None);
    }

    #[test]
    fn websocket_accept_matches_rfc6455_example() {
        assert_eq!(
            websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn herdr_observe_ndjson_line_decodes_ansi_bytes() {
        let line = r#"{"bytes":"G1szMm1oZWxsbxtbMG0="}"#;
        let decoded = parse_herdr_observe_line(line);
        assert_eq!(decoded.as_deref(), Some(b"\x1b[32mhello\x1b[0m".as_slice()));
    }

    #[test]
    fn ws_frame_roundtrip_handles_masked_client_frames() {
        let mut wire = Vec::new();
        write_ws_frame(
            &mut wire,
            0x1,
            b"hello keel",
            Some([0x12, 0x34, 0x56, 0x78]),
        )
        .ok();
        let mut cursor = Cursor::new(wire);
        let parsed = read_ws_frame(&mut cursor, true).ok().flatten();
        assert_eq!(parsed, Some(WsFrame::Text("hello keel".into())));
    }

    #[test]
    fn rex_proxy_streams_binary_frames_from_mock_rex_server() {
        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(l) => l,
            Err(err) => {
                assert!(err.to_string().is_empty(), "bind failed: {err}");
                return;
            }
        };
        let port = match listener.local_addr() {
            Ok(addr) => addr.port(),
            Err(_) => return,
        };
        let server = thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 2048];
            let Ok(n) = stream.read(&mut buf) else {
                return;
            };
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.contains("GET /api/data"));
            assert!(req.contains("rex.data.terminal.v1"));
            let key = req
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim().to_owned())
                })
                .unwrap_or_default();
            let accept = websocket_accept(&key);
            let _ = write!(
                stream,
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: rex.data.terminal.v1\r\n\r\n"
            );
            let _ = write_ws_frame(&mut stream, 0x2, b"\x1b[32mREx live\x1b[0m", None);
            let _ = write_ws_frame(&mut stream, 0x8, &[], None);
        });

        let (tx, rx) = mpsc::sync_channel(16);
        let (_ctrl_tx, ctrl_rx) = mpsc::sync_channel(4);
        let stop = Arc::new(AtomicBool::new(false));
        let ok = proxy_rex_loopback(
            &format!("http://127.0.0.1:{port}"),
            "laptop",
            42,
            &tx,
            &ctrl_rx,
            &stop,
        );
        assert!(ok);
        let events: Vec<BackendEvent> = rx.try_iter().collect();
        assert!(events.iter().any(|ev| matches!(
            ev,
            BackendEvent::Mode {
                write_enabled: false,
                backend: "rex",
                ..
            }
        )));
        assert!(events.iter().any(|ev| matches!(
            ev,
            BackendEvent::Output(bytes) if bytes == b"\x1b[32mREx live\x1b[0m"
        )));
        let _ = server.join();
    }
}
