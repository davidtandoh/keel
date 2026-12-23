use keel::canary::{Attempt, experiment_read, verification};
use serde_json::json;

#[test]
fn only_the_fresh_attempt_in_the_authenticated_experiment_passes() -> anyhow::Result<()> {
    let attempt = Attempt::new("spoke", 123, true)?;
    let payload = keel::otlp::canary_payload(&attempt)?;
    let id = u128::from_str_radix(&attempt.trace_id, 16)?.to_be_bytes();
    assert!(payload.windows(16).any(|w| w == id));
    assert!(
        payload
            .windows(8)
            .any(|w| w == 123_000_000_u64.to_le_bytes())
    );
    assert!(payload.windows(9).any(|w| w == b"host.name"));
    assert!(payload.windows(5).any(|w| w == b"spoke"));
    assert_ne!(attempt.trace_id, Attempt::new("spoke", 123, true)?.trace_id);
    let (_, listing) = experiment_read("https://hub.example", "42", 50, |url, auth| {
        assert!(auth);
        assert_eq!(
            url,
            "https://hub.example/api/2.0/mlflow/traces?experiment_ids=42&max_results=50"
        );
        Ok((
            200,
            json!({"status":"ok","traces":[
                {"trace_id":"other","timestamp_ms":124,"host":"spoke"},
                {"trace_id":attempt.trace_id,"timestamp_ms":122,"host":"spoke"},
                {"trace_id":attempt.trace_id,"host":"spoke"}
            ]}),
        ))
    })?;
    assert_eq!(verification(None, &listing)["state"], "configured");
    assert_eq!(verification(Some(&attempt), &listing)["state"], "sent");
    let mut fresh = listing;
    fresh["traces"][1]["timestamp_ms"] = json!(123);
    assert_eq!(verification(Some(&attempt), &fresh)["state"], "observed");
    fresh["traces"][1]["trace_id"] = json!(format!("tr-{}", attempt.trace_id));
    assert_eq!(verification(Some(&attempt), &fresh)["state"], "observed");
    Ok(())
}

#[test]
fn outage_does_not_confirm_delivery() -> anyhow::Result<()> {
    let down = json!({"status":"unavailable"});
    for (accepted, state) in [(false, "configured"), (true, "sent")] {
        let attempt = Attempt::new("spoke", 123, accepted)?;
        let result = verification(Some(&attempt), &down);
        assert_eq!(result["state"], state);
        assert_eq!(result["unconfirmed"], true);
        assert_eq!(
            result["reason"],
            if accepted {
                "hub_unavailable"
            } else {
                "send_failed"
            }
        );
    }
    Ok(())
}

#[test]
fn busy_experiment_reads_beyond_both_pages() -> anyhow::Result<()> {
    let attempt = Attempt::new("spoke", 123, true)?;
    let target = format!("tr-{}", attempt.trace_id);
    let mut rows: Vec<_> = (124..=184)
        .rev()
        .map(|ms| {
            json!({
                "request_id":format!("tr-{ms:032x}"),"experiment_id":"42",
                "timestamp_ms":ms.to_string(),"tags":[{"key":"host.name","value":"spoke"}]
            })
        })
        .collect();
    let mut canary = rows[0].clone();
    canary["request_id"] = json!(target);
    canary["timestamp_ms"] = json!("123");
    canary["status"] = json!("OK");
    rows.push(canary);
    let result = keel::canary::readback(&attempt, "https://hub.example", "42", |url, auth| {
        assert!(auth);
        assert_eq!(
            url,
            format!("https://hub.example/api/2.0/mlflow/traces/{target}/info")
        );
        let id = url.rsplit('/').nth(1).unwrap();
        let info = rows.iter().find(|row| row["request_id"] == id).unwrap();
        Ok((200, json!({"trace_info":info})))
    });
    assert_eq!(result["state"], "observed");
    assert_eq!(result["unconfirmed"], false);
    Ok(())
}

#[test]
fn reject_stale_mismatched_and_failed_reads() -> anyhow::Result<()> {
    let attempt = Attempt::new("spoke", 123, true)?;
    let raw = json!({"trace_info":{"request_id":attempt.trace_id,"experiment_id":"42",
        "timestamp_ms":"123","status":"OK","tags":[{"key":"host.name","value":"spoke"}]}});
    let read = |code, body: serde_json::Value| {
        keel::canary::readback(&attempt, "https://hub.example", "42", |_, auth| {
            assert!(auth);
            Ok((code, body.clone()))
        })
    };
    assert_eq!(read(200, raw.clone())["state"], "observed");
    for (key, value) in [
        ("timestamp_ms", "122"),
        ("experiment_id", "43"),
        ("request_id", "other"),
    ] {
        let mut wrong = raw.clone();
        wrong["trace_info"][key] = json!(value);
        assert_eq!(read(200, wrong)["reason"], "not_found_yet");
    }
    for (code, reason) in [
        (401, "auth_required"),
        (403, "auth_required"),
        (404, "not_found_yet"),
        (503, "hub_unavailable"),
    ] {
        let result = read(code, raw.clone());
        assert_eq!(result["state"], "sent");
        assert_eq!(result["unconfirmed"], true);
        assert_eq!(result["reason"], reason);
    }
    let down = keel::canary::readback(&attempt, "https://hub.example", "42", |_, _| {
        anyhow::bail!("offline")
    });
    assert_eq!(down["unconfirmed"], true);
    assert_eq!(down["reason"], "hub_unavailable");
    Ok(())
}

#[test]
fn method_not_allowed_leaves_delivery_unconfirmed_without_retry() -> anyhow::Result<()> {
    let attempt = Attempt::new("spoke", 123, true)?;
    let mut calls = 0;
    let proof = keel::canary::readback(&attempt, "https://hub.example", "42", |url, auth| {
        assert!(auth);
        assert_eq!(
            url,
            format!(
                "https://hub.example/api/2.0/mlflow/traces/tr-{}/info",
                attempt.trace_id
            )
        );
        calls += 1;
        Ok((405, json!({})))
    });
    assert_eq!(calls, 1);
    assert_eq!(proof["state"], "sent");
    assert_eq!(proof["unconfirmed"], true);
    assert_eq!(proof["reason"], "hub_unavailable");
    Ok(())
}

#[test]
fn only_ok_trace_status_confirms_delivery() -> anyhow::Result<()> {
    let attempt = Attempt::new("spoke", 123, true)?;
    for status in [
        Some("ERROR"),
        Some("IN_PROGRESS"),
        Some("UNSPECIFIED"),
        None,
    ] {
        let mut info =
            json!({"request_id":attempt.trace_id,"experiment_id":"42","timestamp_ms":123});
        if let Some(value) = status {
            info["status"] = json!(value);
        }
        let proof = keel::canary::readback(&attempt, "https://hub.example", "42", |_, _| {
            Ok((200, json!({"trace_info":info})))
        });
        assert_eq!(proof["state"], "sent", "{status:?}");
        assert_eq!(proof["unconfirmed"], true);
        assert_eq!(proof["reason"], "not_found_yet");
    }
    Ok(())
}

#[test]
fn missing_endpoint_is_distinct_from_an_outage() -> anyhow::Result<()> {
    let attempt = Attempt::new("spoke", 123, true)?;
    let proof = verification(Some(&attempt), &json!({"status":"unconfigured"}));
    assert_eq!(proof["reason"], "not_configured");
    Ok(())
}

#[test]
fn only_retry_missing_native_id_and_never_fetch_invalid_input() -> anyhow::Result<()> {
    let mut attempt = Attempt::new("spoke", 123, true)?;
    let mut calls = Vec::new();
    let proof = keel::canary::readback(&attempt, "https://hub.example", "42", |url, auth| {
        assert!(auth);
        calls.push(url.to_owned());
        if calls.len() == 1 {
            return Ok((404, json!({})));
        }
        Ok((
            200,
            json!({"trace_info":{"request_id":attempt.trace_id,"experiment_id":"42","timestamp_ms":124,"status":"OK"}}),
        ))
    });
    assert_eq!(proof["state"], "observed");
    assert_eq!(
        calls,
        ["tr-", ""].map(|prefix| format!(
            "https://hub.example/api/2.0/mlflow/traces/{prefix}{}/info",
            attempt.trace_id
        ))
    );
    attempt.accepted = false;
    let no_fetch = |_: &str, _: bool| panic!("unexpected request");
    assert_eq!(
        keel::canary::readback(&attempt, "https://hub.example", "42", no_fetch)["reason"],
        "send_failed"
    );
    attempt.accepted = true;
    attempt.trace_id.replace_range(..1, "/");
    assert_eq!(
        keel::canary::readback(&attempt, "https://hub.example", "42", no_fetch)["unconfirmed"],
        true
    );
    Ok(())
}
