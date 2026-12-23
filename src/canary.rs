//! Evidence for the latest MLflow canary from this spoke.
use std::io::Read;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Serialize, Deserialize)]
pub struct Attempt {
    pub host: String,
    pub trace_id: String,
    pub sent_at_ms: u64,
    pub accepted: bool,
}

impl Attempt {
    pub fn valid_id(&self) -> bool {
        self.trace_id.len() == 32 && self.trace_id.bytes().all(|b| b.is_ascii_hexdigit())
    }

    pub fn new(host: &str, sent_at_ms: u64, accepted: bool) -> Result<Self> {
        let mut bytes = [0; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        Ok(Self {
            host: host.into(),
            trace_id: format!("{:032x}", u128::from_be_bytes(bytes)),
            sent_at_ms,
            accepted,
        })
    }
}

pub fn experiment_read(
    base: &str,
    experiment: &str,
    limit: usize,
    fetch: impl FnOnce(&str, bool) -> Result<(u16, Value)>,
) -> Result<(u16, Value)> {
    let url =
        format!("{base}/api/2.0/mlflow/traces?experiment_ids={experiment}&max_results={limit}");
    fetch(&url, true)
}

pub fn readback(
    attempt: &Attempt,
    base: &str,
    experiment: &str,
    mut fetch: impl FnMut(&str, bool) -> Result<(u16, Value)>,
) -> Value {
    if !attempt.accepted || !attempt.valid_id() {
        return verification(Some(attempt), &Value::Null);
    }
    let get = |prefix: &str| {
        format!(
            "{base}/api/2.0/mlflow/traces/{prefix}{}/info",
            attempt.trace_id
        )
    };
    let mut response = fetch(&get("tr-"), true);
    if matches!(response, Ok((404, _))) {
        response = fetch(&get(""), true);
    }
    let listing = match response {
        Ok((200, raw)) => {
            // A direct request is not experiment-scoped. Check the returned metadata.
            let info = &raw["trace_info"];
            let timestamp = &info["timestamp_ms"];
            let ms = timestamp
                .as_u64()
                .or_else(|| timestamp.as_str()?.parse::<u64>().ok());
            if info["experiment_id"] == experiment && info["status"] == "OK" {
                let id = info.get("request_id").unwrap_or(&info["trace_id"]);
                json!({"status":"ok","traces":[{"trace_id":id,"timestamp_ms":ms}]})
            } else {
                json!({"status":"ok","traces":[]})
            }
        }
        Ok((401 | 403, _)) => json!({"status":"auth_required"}),
        Ok((404, _)) => json!({"status":"ok","traces":[]}),
        _ => json!({"status":"unavailable"}),
    };
    verification(Some(attempt), &listing)
}

pub fn verification(attempt: Option<&Attempt>, listing: &Value) -> Value {
    let Some(attempt) = attempt else {
        return json!({"state":"configured","unconfirmed":false});
    };
    let observed = attempt.accepted
        && listing["status"] == "ok"
        && listing["traces"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                // MLflow can wrap the OTLP hex identifier in its native tr- prefix.
                row["trace_id"]
                    .as_str()
                    .is_some_and(|id| id.strip_prefix("tr-").unwrap_or(id) == attempt.trace_id)
                    && row["timestamp_ms"]
                        .as_u64()
                        .is_some_and(|ms| ms >= attempt.sent_at_ms)
            })
        });
    let state = if observed {
        "observed"
    } else if attempt.accepted {
        "sent"
    } else {
        "configured"
    };
    let mut proof = json!({"state":state,"unconfirmed":!observed,"trace_id":attempt.trace_id,
        "host":attempt.host,"sent_at_ms":attempt.sent_at_ms});
    if !observed {
        proof["reason"] = json!(if !attempt.accepted {
            "send_failed"
        } else {
            match listing["status"].as_str() {
                Some("auth_required") => "auth_required",
                Some("unconfigured") => "not_configured",
                Some("ok") => "not_found_yet",
                _ => "hub_unavailable",
            }
        });
    }
    proof
}
