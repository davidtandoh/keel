//! Read only PAK's metadata projection. Approval and transfer stay outside Keel.
use std::collections::BTreeSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MAX_BYTES: usize = 64 * 1024;
const MAX_ITEMS: usize = 256;
// An operator refreshes this report on demand. Show its age after one day.
const FRESH_SECONDS: u64 = 86_400;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: String,
    decision: String,
    sync: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    version: u8,
    checked_at: u64,
    mode: String,
    partial: bool,
    items: Vec<Item>,
}

#[derive(Default, Serialize)]
#[serde(tag = "state", content = "snapshot", rename_all = "lowercase")]
pub(super) enum Observation {
    #[default]
    Missing,
    Invalid,
    Current(Snapshot),
    Stale(Snapshot),
}

fn valid_id(id: &str) -> bool {
    let Some((day, suffix)) = id.strip_prefix("kbp-").and_then(|s| s.split_once('-')) else {
        return false;
    };
    day.len() == 8
        && day.bytes().all(|b| b.is_ascii_digit())
        && suffix.len() == 8
        && suffix
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn parse(text: &str, now: u64) -> Observation {
    let Ok(snapshot) = serde_json::from_str::<Snapshot>(text) else {
        return Observation::Invalid;
    };
    let mut seen = BTreeSet::new();
    if snapshot.version != 1
        || snapshot.checked_at == 0
        || snapshot.checked_at > now
        || !matches!(snapshot.mode.as_str(), "local" | "shared" | "unavailable")
        || snapshot.items.len() > MAX_ITEMS
        || !snapshot.items.iter().all(|item| {
            valid_id(&item.id)
                && seen.insert(&item.id)
                && matches!(
                    item.decision.as_str(),
                    "approved" | "pending" | "invalid" | "absent"
                )
                && matches!(
                    item.sync.as_str(),
                    "matched" | "local" | "incoming" | "unshared" | "conflict" | "error"
                )
        })
    {
        return Observation::Invalid;
    }
    if now - snapshot.checked_at > FRESH_SECONDS {
        Observation::Stale(snapshot)
    } else {
        Observation::Current(snapshot)
    }
}

pub(super) fn collect(home: Option<&Path>) -> Observation {
    let Some(home) = home else {
        return Observation::Missing;
    };
    let Ok(path) = keel::state_dir::for_home(home)
        .and_then(|state| super::absolute(&state.join("kb-proposals.json")))
    else {
        return Observation::Invalid;
    };
    match super::regular_file(&path) {
        Ok(None) => return Observation::Missing,
        Err(_) => return Observation::Invalid,
        Ok(Some(_)) => {}
    }
    match (
        super::read_text(&path, MAX_BYTES),
        SystemTime::now().duration_since(UNIX_EPOCH),
    ) {
        (Ok(text), Ok(now)) => parse(&text, now.as_secs()),
        _ => Observation::Invalid,
    }
}

impl Observation {
    pub(super) fn summary(&self) -> String {
        let report = match self {
            Self::Missing => return "no PAK snapshot".to_owned(),
            Self::Invalid => return "invalid PAK snapshot".to_owned(),
            Self::Stale(s) | Self::Current(s) => s,
        };
        let stale = matches!(self, Self::Stale(_));
        let incomplete = stale || report.partial || report.mode == "unavailable";
        let age = if stale {
            "stale "
        } else if incomplete {
            ""
        } else {
            "current "
        };
        let partial = if report.partial { " (partial)" } else { "" };
        if incomplete && report.items.is_empty() {
            return format!("{age}{}{partial}  totals unknown", report.mode);
        }
        let qualifier = if incomplete { "observed: " } else { "" };
        let count = |name: &str| report.items.iter().filter(|r| r.decision == name).count();
        let attention = report
            .items
            .iter()
            .filter(|r| !matches!(r.sync.as_str(), "local" | "matched"))
            .count();
        format!(
            "{age}{}{partial}  {qualifier}{} pending  {} approved  {attention} need attention",
            report.mode,
            count("pending"),
            count("approved")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_complete_current_scan_can_confirm_zero() {
        for (mode, partial, now, warning) in [
            ("shared", false, 10, ""),
            ("local", false, 11 + FRESH_SECONDS, "stale"),
            ("shared", true, 10, "partial"),
            ("unavailable", false, 10, "unavailable"),
        ] {
            let data =
                json!({"version":1,"mode":mode,"checked_at":10,"partial":partial,"items":[]});
            let summary = parse(&data.to_string(), now).summary();
            if warning.is_empty() {
                assert_eq!(
                    summary,
                    "current shared  0 pending  0 approved  0 need attention"
                );
            } else {
                assert!(
                    summary.contains(warning) && summary.ends_with("totals unknown"),
                    "{summary}"
                );
                assert!(!summary.contains('0') && !summary.contains("current"));
            }
        }
    }

    #[test]
    fn separates_decisions_from_transfer_and_rejects_bad_snapshots() {
        let mut data = json!({"version":1,"mode":"shared","checked_at":10,"partial":true,"items":[
          {"id":"kbp-20261213-1234abcd","decision":"approved","sync":"matched"},
          {"id":"kbp-20261213-1234abce","decision":"pending","sync":"conflict"}]});
        let observe = |value: &serde_json::Value| parse(&value.to_string(), 11);
        assert_eq!(
            observe(&data).summary(),
            "shared (partial)  observed: 1 pending  1 approved  1 need attention"
        );
        assert!(matches!(
            parse(&data.to_string(), 100_000),
            Observation::Stale(_)
        ));
        assert!(matches!(parse(&data.to_string(), 1), Observation::Invalid));
        for field in ["id", "decision", "sync", "title"] {
            let mut private = data.clone();
            private["items"][0][field] = json!("private content");
            assert!(matches!(observe(&private), Observation::Invalid));
        }
        data["items"][1] = data["items"][0].clone();
        assert!(matches!(observe(&data), Observation::Invalid));
        assert!(matches!(parse("{", 10), Observation::Invalid));
    }

    #[test]
    fn missing_valid_linked_and_oversize_are_distinct() -> anyhow::Result<()> {
        let home = std::env::temp_dir().join(crate::jobs::new_id()?);
        std::fs::create_dir_all(home.join(".keel"))?;
        assert!(matches!(collect(Some(&home)), Observation::Missing));
        std::fs::write(
            home.join(".keel/kb-proposals.json"),
            " ".repeat(MAX_BYTES + 1),
        )?;
        assert!(matches!(collect(Some(&home)), Observation::Invalid));
        let file = home.join(".keel/kb-proposals.json");
        std::fs::write(
            &file,
            r#"{"version":1,"mode":"local","checked_at":1,"partial":false,"items":[]}"#,
        )?;
        assert!(matches!(collect(Some(&home)), Observation::Stale(_)));
        let target = home.join("valid.json");
        std::fs::rename(&file, &target)?;
        std::os::unix::fs::symlink(target, file)?;
        assert!(matches!(collect(Some(&home)), Observation::Invalid));
        std::fs::remove_dir_all(home)?;
        Ok(())
    }
}
