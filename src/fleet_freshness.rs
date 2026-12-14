//! Read producer observations without probing checkouts or remote repositories.
use crate::{jobs, local_file, managed_fs, utc};
use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::path::Path;

const LIMIT: usize = 1024 * 1024;
const ROWS: usize = 500;

#[derive(Deserialize)]
struct Export {
    version: u8,
    snapshots: Vec<Observation>,
}

#[derive(Deserialize, Serialize)]
struct Observation {
    worker: String,
    repository: String,
    branch: String,
    // Missing keys must fail even though an explicitly unknown revision is valid.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    local_head: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    remote_head: Option<String>,
    expected: Option<String>,
    // Only an absent field may default to None. Explicit null is malformed.
    #[serde(default, deserialize_with = "present")]
    verified: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    reason: Option<Reason>,
    dirty: bool,
    state: String,
    observed_utc: String,
    elapsed_ms: u64,
    blocking_ms: u64,
    operation: String,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

#[derive(Serialize)]
struct Reason(&'static str);

impl<'de> Deserialize<'de> for Reason {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let code = String::deserialize(input)?;
        Ok(Self(match code.as_str() {
            "verified" => "Revision verified",
            "local_edits" => "Local edits",
            "pinned_revision" => "Pinned revision",
            "unexpected_revision" => "Expected revision differs",
            "unavailable" => "Check unavailable",
            "wrong_destination" => "Wrong destination",
            "invalid_response" => "Invalid remote response",
            "checkout_moved" => "Checkout moved during check",
            "unverified_publication" => "Publication unverified",
            "published_with_local_edits" => "Published with local edits",
            "wrong_branch" => "Wrong branch",
            "unsafe_resume" => "Unsafe to resume",
            "missing_remote_branch" => "Remote branch missing",
            "remote_mismatch" => "Remote revision differs",
            "baseline_changed" => "Write baseline changed",
            _ => "Other reason",
        }))
    }
}

fn identifier(value: &str) -> bool {
    value.len() <= 256
        && !value.starts_with('/')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
        && !value.split('/').any(|part| part == "..")
        && local_file::reject_secrets(value).is_ok()
        && !value.starts_with("github_pat_")
}

fn parse(text: &str) -> Result<Value> {
    let mut export: Export = serde_json::from_str(text)
        .map_err(|_| anyhow::anyhow!("invalid fleet freshness export"))?;
    ensure!(export.version == 1 && export.snapshots.len() <= ROWS);
    for row in &export.snapshots {
        ensure!(
            [&row.worker, &row.repository, &row.branch, &row.operation]
                .into_iter()
                .all(|s| identifier(s))
        );
        ensure!(row.verified.is_some() == row.reason.is_some());
        for sha in [&row.local_head, &row.remote_head, &row.expected]
            .into_iter()
            .flatten()
        {
            ensure!(matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        ensure!(matches!(
            row.state.as_str(),
            "synced" | "stale" | "unpublished" | "failed" | "diverged" | "unknown"
        ));
        ensure!(
            (row.observed_utc.ends_with(['Z', 'z']) || row.observed_utc.ends_with("+00:00"))
                && utc::timestamp(&row.observed_utc).is_some()
        );
        ensure!(row.blocking_ms <= row.elapsed_ms && row.elapsed_ms < 1 << 53);
    }
    export
        .snapshots
        .sort_by_cached_key(|row| std::cmp::Reverse(utc::timestamp(&row.observed_utc)));
    Ok(json!({"status":"ready","snapshots":export.snapshots}))
}

fn read(state: &Path) -> Result<Value> {
    let path = state.join("fleet-freshness.json");
    if managed_fs::regular_file(&path)?.is_none() {
        return Ok(json!({"status":"missing"}));
    }
    let text = local_file::read_text(&path, LIMIT)?;
    Ok(parse(&text).unwrap_or_else(|_| json!({"status":"invalid"})))
}

pub fn report() -> Value {
    jobs::state_dir()
        .and_then(|state| read(&state))
        .unwrap_or_else(|_| json!({"status":"unavailable"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;
    use serde_json::json;

    fn row() -> Value {
        json!({"worker":"west","repository":"team/core","branch":"feat/docs",
            "local_head":"a".repeat(40),"remote_head":null,"dirty":true,
            "state":"unpublished","observed_utc":"2026-12-12T13:45:00.123Z",
            "elapsed_ms":100,"blocking_ms":20,"operation":"read","extra":"private"})
    }

    fn observation(fields: Value) -> Value {
        let mut base = row();
        for (key, value) in fields.as_object().into_iter().flatten() {
            base[key] = value.clone();
        }
        base
    }

    #[test]
    fn keeps_handoff_verdict_independent_of_sync_and_retains_refused_delays() -> Result<()> {
        let tip = "A".repeat(40);
        let other = "b".repeat(40);
        let cases = [
            (
                json!({"state":"synced","dirty":true,"operation":"read","local_head":tip,"remote_head":tip,
                    "expected":tip,"verified":false,"reason":"local_edits"}),
                "Local edits",
            ),
            (
                json!({"state":"stale","dirty":false,"operation":"read","local_head":tip,"remote_head":other,
                    "expected":tip,"verified":true,"reason":"pinned_revision"}),
                "Pinned revision",
            ),
            (
                json!({"state":"unknown","dirty":false,"operation":"resume","local_head":tip,"remote_head":other,
                    "expected":other,"verified":false,"reason":"unexpected_revision"}),
                "Expected revision differs",
            ),
            (
                json!({"state":"failed","dirty":false,"operation":"read","local_head":null,"remote_head":null,
                    "expected":null,"verified":false,"reason":"unavailable","elapsed_ms":2000,"blocking_ms":1900}),
                "Check unavailable",
            ),
            (
                json!({"state":"synced","dirty":false,"operation":"resume","local_head":tip,"remote_head":tip,
                    "expected":tip,"verified":true,"reason":"verified"}),
                "Revision verified",
            ),
        ];
        let mut snapshots = Vec::new();
        let mut expected = Vec::new();
        for (fields, label) in cases {
            let mut check = observation(fields);
            snapshots.push(check.clone());
            check
                .as_object_mut()
                .context("fixture object")?
                .remove("extra");
            check["reason"] = json!(label);
            expected.push(check);
        }
        let result = parse(&json!({"version":1,"snapshots":snapshots}).to_string())?;
        assert_eq!(result, json!({"status":"ready","snapshots":expected}));
        Ok(())
    }

    #[test]
    fn legacy_or_expected_alone_never_claims_a_verdict() -> Result<()> {
        let tip = "A".repeat(40);
        for fields in [
            json!({}),
            json!({"expected":null}),
            json!({"expected":"F".repeat(64)}),
        ] {
            let mut check = observation(fields.clone());
            check["local_head"] = json!(tip);
            check["remote_head"] = json!(tip);
            check["state"] = json!("synced");
            let result = parse(&json!({"version":1,"snapshots":[check]}).to_string())?;
            let row = &result["snapshots"][0];
            assert_eq!(row.get("verified"), Some(&Value::Null));
            assert_eq!(row["expected"], fields["expected"]);
            assert!(row["reason"].is_null());
        }
        Ok(())
    }

    #[test]
    fn projects_only_known_fields_and_discards_raw_reasons() -> Result<()> {
        let secret = concat!("gh", "p_", "synthetic_test_credential");
        for verified in [true, false] {
            let check = observation(json!({"verified":verified,"reason":secret,
                "coverage":secret,"phase":secret,"paths":[secret],"prompt":secret,
                "branch_url":format!("https://example.invalid/{secret}"),
                "credentials":secret,"baseline":secret,"error":secret}));
            let result = parse(&json!({"version":1,"snapshots":[check]}).to_string())?;
            let check = &result["snapshots"][0];
            assert_eq!(check["verified"], verified);
            assert_eq!(check["reason"], "Other reason");
            assert!(check.get("extra").is_none());
            assert!(!result.to_string().contains(secret));
        }
        Ok(())
    }

    #[test]
    fn malformed_verification_invalidates_the_whole_export_without_echoing_input() -> Result<()> {
        let state = std::env::temp_dir().canonicalize()?.join(jobs::new_id()?);
        std::fs::create_dir(&state)?;
        for fields in [
            json!({"verified":true}),
            json!({"reason":"verified"}),
            json!({"verified":null}),
            json!({"reason":null}),
            json!({"verified":null,"reason":"verified"}),
            json!({"verified":"private-fixture-marker","reason":"verified"}),
            json!({"verified":0,"reason":"verified"}),
            json!({"verified":false,"reason":null}),
            json!({"verified":true,"reason":7}),
            json!({"verified":true,"reason":{"verified":null}}),
            json!({"expected":"a".repeat(39)}),
            json!({"expected":"a".repeat(41)}),
            json!({"expected":"a".repeat(63)}),
            json!({"expected":"a".repeat(65)}),
            json!({"expected":"z".repeat(40)}),
            json!({"expected":true}),
        ] {
            let text = json!({"version":1,"snapshots":[row(),observation(fields)]}).to_string();
            std::fs::write(state.join("fleet-freshness.json"), &text)?;
            assert_eq!(read(&state)?, json!({"status":"invalid"}));
            let error = parse(&text)
                .err()
                .context("malformed export was accepted")?;
            assert!(!error.to_string().contains("private-fixture-marker"));
        }
        std::fs::remove_dir_all(state)?;
        Ok(())
    }

    #[test]
    fn export_version_and_row_count_are_checked() -> Result<()> {
        assert!(parse(&json!({"version":1,"snapshots":vec![row();501]}).to_string()).is_err());
        assert!(parse(r#"{"version":2,"snapshots":[]}"#).is_err());
        assert_eq!(
            parse(r#"{"version":1,"snapshots":[]}"#)?["snapshots"],
            json!([])
        );
        Ok(())
    }

    #[expect(
        unsafe_code,
        reason = "measure the isolated reader's peak resident memory"
    )]
    fn peak_rss_bytes() -> Result<u64> {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: getrusage initializes the supplied struct on success.
        let peak = unsafe {
            if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            u64::try_from(usage.assume_init().ru_maxrss)?
        };
        Ok(if cfg!(target_os = "macos") {
            peak
        } else {
            peak * 1024
        })
    }

    #[test]
    fn full_export_fits_read_budget() -> Result<()> {
        // Keep fixture generation and other tests outside the measured process.
        const FIXTURE: &str = "KEEL_FRESHNESS_BUDGET_FIXTURE";
        if let Some(state) = std::env::var_os(FIXTURE) {
            let baseline = peak_rss_bytes()?;
            let start = std::time::Instant::now();
            let result = read(Path::new(&state))?;
            let elapsed = start.elapsed();
            let extra = peak_rss_bytes()?.saturating_sub(baseline);
            assert_eq!(result["snapshots"].as_array().map(Vec::len), Some(ROWS));
            assert_eq!(result["snapshots"][ROWS - 1]["reason"], "Pinned revision");
            eprintln!("500 rows, 1 MiB: {elapsed:?}, {extra} extra peak RSS bytes");
            assert!(
                elapsed <= std::time::Duration::from_millis(100),
                "{elapsed:?}"
            );
            assert!(extra <= 16 * 1024 * 1024, "{extra} bytes");
            return Ok(());
        }
        let state = std::env::temp_dir().canonicalize()?.join(jobs::new_id()?);
        std::fs::create_dir(&state)?;
        let full = observation(json!({
            "worker":"w".repeat(256),"repository":"r".repeat(256),"branch":"b".repeat(256),
            "operation":"o".repeat(256),"local_head":"a".repeat(64),"remote_head":"b".repeat(64),
            "expected":"a".repeat(64),"state":"stale","dirty":false,"verified":true,"reason":"pinned_revision"
        }));
        let mut text = json!({"version":1,"snapshots":vec![full;ROWS]}).to_string();
        text.extend(std::iter::repeat_n(' ', LIMIT - text.len()));
        std::fs::write(state.join("fleet-freshness.json"), text)?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "fleet_freshness::tests::full_export_fits_read_budget",
                "--nocapture",
            ])
            .env(FIXTURE, &state)
            .status()?;
        std::fs::remove_dir_all(state)?;
        ensure!(
            status.success(),
            "full-bound reader exceeded its budget or failed"
        );
        Ok(())
    }

    #[test]
    fn file_limits_and_links_are_checked_before_parsing() -> Result<()> {
        let state = std::env::temp_dir().canonicalize()?.join(jobs::new_id()?);
        assert_eq!(read(&state)?["status"], "missing");
        assert!(!state.exists());
        std::fs::create_dir(&state)?;
        let path = state.join("fleet-freshness.json");
        std::fs::write(&path, "{")?;
        assert_eq!(read(&state)?["status"], "invalid");
        let mut text = json!({"version":1,"snapshots":[row()]}).to_string();
        text.extend(std::iter::repeat_n(' ', LIMIT - text.len()));
        std::fs::write(&path, &text)?;
        assert_eq!(read(&state)?["status"], "ready");
        text.push(' ');
        std::fs::write(&path, text)?;
        assert!(read(&state).is_err());
        let linked = state.join("linked");
        std::os::unix::fs::symlink(&state, &linked)?;
        assert!(read(&linked).is_err());
        Ok(())
    }

    #[test]
    fn invalid_observations_cannot_be_reported_as_success() {
        for (key, value) in [
            ("state", json!("fine")),
            ("local_head", json!("abcd")),
            ("worker", json!("/private/path")),
            ("repository", json!("https://example.org")),
            ("observed_utc", json!("2026-02-30T02:00:00Z")),
            ("blocking_ms", json!(-1)),
            ("elapsed_ms", json!(1.5)),
            ("dirty", json!(0)),
        ] {
            let mut bad = row();
            bad[key] = value;
            assert!(
                parse(&json!({"version":1,"snapshots":[bad]}).to_string()).is_err(),
                "{key}"
            );
        }
        let mut missing = row();
        if let Some(fields) = missing.as_object_mut() {
            fields.remove("remote_head");
        }
        assert!(parse(&json!({"version":1,"snapshots":[missing]}).to_string()).is_err());
    }
}
