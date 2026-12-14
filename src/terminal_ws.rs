//! Bounded RFC 6455 WebSocket terminal proxy for Keel Studio.
//!
//! Enforces Watch-First safety (input locked until explicit takeover), supports
//! native REx (`rex.data.terminal.v1`) WebSocket proxying, Herdr live terminal
//! observation (`herdr terminal session observe`), and a read-only ANSI
//! transcript-stream fallback for unmanaged processes.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::schema::{Connection, Fleet, SessionBackendKind};
use crate::session_backend::{FRAME_QUEUE_LIMIT, PTY_RING_BYTES, REX_DATA};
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

fn host_connection(host: &str, fleet: Option<&Fleet>) -> Option<Connection> {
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

fn backend_preference(host: &str, fleet: Option<&Fleet>) -> (SessionBackendKind, Option<String>) {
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
    let (pref, rex_url) = backend_preference(host, fleet);

    // 1. Explicit REx preference first when configured.
    if pref == SessionBackendKind::Rex
        && let Some(url) = rex_url.as_deref()
        && try_rex_proxy(url, &connection, host, pid, tx, ctrl_rx, stop)
    {
        return;
    }

    // 2. Herdr live PTY stream (default in auto or explicit herdr).
    if matches!(pref, SessionBackendKind::Auto | SessionBackendKind::Herdr)
        && let Some(pane_id) = resolve_herdr_pane(&connection, pid)
    {
        stream_herdr_pane(&connection, host, &pane_id, tx, ctrl_rx, stop);
        return;
    }

    // 3. Auto fallback to REx if rex_url is configured.
    if pref == SessionBackendKind::Auto
        && let Some(url) = rex_url.as_deref()
        && try_rex_proxy(url, &connection, host, pid, tx, ctrl_rx, stop)
    {
        return;
    }

    // 4. Unmanaged process fallback: live ANSI watch stream of worker activity.
    stream_activity_fallback(host, pid, fleet, tx, ctrl_rx, stop);
}

fn parse_loopback_rex_addr(url: &str) -> Option<(SocketAddr, String)> {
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
    Some((
        SocketAddr::from(([127, 0, 0, 1], port)),
        authority.to_owned(),
    ))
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
    let Some((addr, authority)) = parse_loopback_rex_addr(rex_url) else {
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
            let Some((remote_addr, _)) = parse_loopback_rex_addr(rex_url) else {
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
            cmd.args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=5",
                "--",
                identity,
            ]);
            let mut remote = shell_escape(program);
            for arg in args {
                remote.push(' ');
                remote.push_str(&shell_escape(arg));
            }
            cmd.arg(remote)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
        }
    }
}

fn shell_escape(value: &str) -> String {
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
