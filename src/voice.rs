//! Server-side SDP exchange with a fixed visual-confirm session policy.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_SDP_BYTES: usize = 16 * 1024;
// A stalled provider must release one of the UI's eight request slots promptly.
const PROVIDER_DEADLINE: Duration = Duration::from_secs(8);
const DEFAULT_ENDPOINT: &str = "https://api.openai.com/v1/realtime/calls";
const TOOLS: [&str; 3] = ["fleet_status", "open_decisions", "queue_request"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    sdp_offer: String,
    model: Option<String>,
}

fn curl_value(value: &str) -> Result<String> {
    ensure!(
        !value
            .chars()
            .any(|c| c == '\0' || c.is_control() && c != '\n' && c != '\r' && c != '\t'),
        "invalid request field"
    );
    Ok(format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t")
    ))
}

fn endpoint() -> Result<String> {
    let value = std::env::var("KEEL_VOICE_ENDPOINT").unwrap_or_else(|_| DEFAULT_ENDPOINT.into());
    let approved = if let Some(rest) = value.strip_prefix("https://") {
        !rest.is_empty() && !rest.starts_with('/') && !rest.contains('@')
    } else if let Some(rest) = value.strip_prefix("http://") {
        ["localhost", "127.0.0.1", "[::1]"].iter().any(|host| {
            rest == *host
                || rest.starts_with(&format!("{host}:"))
                || rest.starts_with(&format!("{host}/"))
        })
    } else {
        false
    };
    ensure!(
        approved && !value.contains(['\n', '\r', '\0', '@', ' ', '\t']),
        "voice endpoint must be HTTPS or loopback HTTP"
    );
    Ok(value)
}

fn session(model: &str) -> Value {
    json!({
        "type":"realtime", "model":model,
        "instructions":"Speak concisely. Use only fleet_status, open_decisions, and queue_request. Tier2Policy::VisualConfirm is mandatory: never execute or call actions/confirm. For every Tier 2 action, summarize the request, queue a plan_id card, and wait for a separate visual tap in Keel UI. A voice utterance is never confirmation.",
        "tools":[
            {"type":"function","name":"fleet_status","description":"Read aggregate fleet status only; no credentials or logs.","parameters":{"type":"object","properties":{},"additionalProperties":false}},
            {"type":"function","name":"open_decisions","description":"Read open decision summaries only.","parameters":{"type":"object","properties":{},"additionalProperties":false}},
            {"type":"function","name":"queue_request","description":"Queue a request for a visual plan card; never confirm or execute it.","parameters":{"type":"object","properties":{"summary":{"type":"string"}},"required":["summary"],"additionalProperties":false}}
        ]
    })
}

pub fn exchange(offer: Offer) -> Result<Value> {
    ensure!(
        offer.sdp_offer.starts_with("v=0") && offer.sdp_offer.len() <= MAX_SDP_BYTES,
        "invalid SDP offer"
    );
    let model = offer.model.as_deref().unwrap_or("gpt-realtime-2.1");
    ensure!(
        matches!(
            model,
            "gpt-realtime-2.1" | "gpt-realtime-2.1-mini" | "gpt-realtime" | "gpt-realtime-mini"
        ),
        "unsupported voice model"
    );
    let key = std::env::var("KEEL_VOICE_API_KEY").or_else(|_| std::env::var("OPENAI_API_KEY"))?;
    ensure!(
        !key.is_empty() && key.len() <= 4096,
        "voice API key unavailable"
    );
    let url = endpoint()?;
    let definition = session(model).to_string();
    let config = format!(
        "url = {}\nheader = {}\nheader = \"Accept: application/sdp\"\nform-string = {}\nform-string = {}\n",
        curl_value(&url)?,
        curl_value(&format!("Authorization: Bearer {key}"))?,
        curl_value(&format!("sdp={}", offer.sdp_offer))?,
        curl_value(&format!("session={definition}"))?
    );
    let mut child = Command::new("curl")
        .args([
            "--silent",
            "--fail",
            "--max-time",
            "8",
            "--max-filesize",
            "16384",
            "--noproxy",
            "*",
            "--proto",
            "=http,https",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let Some(mut stdin) = child.stdin.take() else {
        bail!("voice transport unavailable")
    };
    let Some(stdout) = child.stdout.take() else {
        bail!("voice transport unavailable")
    };
    let (write_tx, write_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = write_tx.send(stdin.write_all(config.as_bytes()));
    });
    let (read_tx, read_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut answer = Vec::new();
        let result = stdout
            .take(MAX_SDP_BYTES as u64 + 1)
            .read_to_end(&mut answer)
            .map(|_| answer);
        let _ = read_tx.send(result);
    });
    let (wait_tx, wait_rx) = mpsc::channel();
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = wait_tx.send(child.wait());
    });
    let deadline = Instant::now() + PROVIDER_DEADLINE;
    let result = (|| {
        write_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        let bytes = read_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        ensure!(bytes.len() <= MAX_SDP_BYTES, "voice answer too large");
        let status = wait_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        ensure!(status.success(), "voice provider rejected offer ({status})");
        let answer = String::from_utf8(bytes)?;
        ensure!(
            answer.starts_with("v=0") && !answer.contains(&key),
            "invalid voice answer"
        );
        Ok::<_, anyhow::Error>(
            json!({"sdp_answer":answer,"tools":TOOLS,"visual_confirm_required":true}),
        )
    })();
    if result.is_err() {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    result
}
