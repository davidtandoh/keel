//! Project local session aggregates and matched experiments into the Method inspector.
use serde::{Deserialize, Serialize};
use std::path::Path;

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Serialize)]
pub(super) struct Impact {
    measured_utc: Option<String>,
    metrics_ms: BTreeMap<&'static str, Timing>,
    trials: Vec<Trial>,
    rejected: usize,
    partial: bool,
}

#[derive(Deserialize, Serialize)]
struct Timing {
    n: u32,
    p50: u64,
    p95: u64,
}

#[derive(Deserialize)]
struct Outcome {
    active: bool,
    passed: bool,
    ms: u32,
    tokens: u32,
}
#[derive(Deserialize)]
struct Pair {
    id: String,
    off: Outcome,
    on: Outcome,
}

#[derive(Deserialize, Serialize)]
struct Context {
    component: String,
    kind: String,
    version: String,
    model: String,
    harness: String,
    effort: String,
    task: String,
    date: String,
}

#[derive(Serialize)]
struct Trial {
    #[serde(flatten)]
    context: Context,
    pairs: i64,
    extra_passes: i64,
    off_passes: i64,
    on_passes: i64,
    ms_delta: f64,
    token_delta: f64,
    status: &'static str,
}

fn project(value: &Value) -> Option<Trial> {
    let context = Context::deserialize(value).ok()?;
    for field in [
        &context.component,
        &context.version,
        &context.model,
        &context.harness,
        &context.effort,
        &context.task,
    ] {
        super::name(field)?;
    }
    crate::utc::date_days(&context.date)?;
    if !matches!(
        context.kind.as_str(),
        "skill" | "hook" | "rule" | "tool" | "workflow"
    ) {
        return None;
    }
    let rows = value.get("pairs")?.as_array()?;
    if !(1..=64).contains(&rows.len()) {
        return None;
    }
    let pairs = i64::try_from(rows.len()).ok()?;
    let mut ids = BTreeSet::new();
    let (mut off_passes, mut on_passes, mut ms, mut tokens) = (0_i64, 0_i64, 0_i64, 0_i64);
    for row in rows {
        let Pair { id, off, on } = Pair::deserialize(row).ok()?;
        if off.active || !on.active || !ids.insert(super::name(&id)?) {
            return None;
        }
        off_passes += i64::from(off.passed);
        on_passes += i64::from(on.passed);
        ms += i64::from(on.ms) - i64::from(off.ms);
        tokens += i64::from(on.tokens) - i64::from(off.tokens);
    }
    let extra_passes = on_passes - off_passes;
    let status = if pairs < 3 {
        "Collect more pairs"
    } else if extra_passes < 0 {
        "Fewer passes"
    } else if extra_passes > 0 {
        "More passes"
    } else if on_passes == 0 {
        "Neither passed"
    } else if ms >= 0 && tokens >= 0 {
        "No measured gain"
    } else if ms > 0 || tokens > 0 {
        "Mixed costs"
    } else {
        "Lower cost"
    };
    Some(Trial {
        context,
        pairs,
        extra_passes,
        off_passes,
        on_passes,
        ms_delta: ms as f64 / pairs as f64,
        token_delta: tokens as f64 / pairs as f64,
        status,
    })
}

pub(super) fn collect(home: Option<&Path>) -> Impact {
    let mut impact = Impact::default();
    let Some(root) = home.and_then(|home| keel::state_dir::for_home(home).ok()) else {
        return impact;
    };
    if let Some(text) = super::read(&root.join("session-latency.json"), super::CONFIG_BYTES) {
        if let Ok(report) = serde_json::from_str::<Value>(&text) {
            impact.measured_utc = report["measured_utc"]
                .as_str()
                .and_then(crate::utc::timestamp)
                .and_then(crate::utc::format_timestamp);
            impact.partial = report["coverage"]["truncated"] == true
                || report["tail_only"] == true
                || report["sessions"].as_array().is_some_and(|rows| {
                    rows.iter().any(|s| {
                        s["tail_only"] == true
                            || s["skipped"].as_u64().unwrap_or_default() > 0
                            || s["evicted"].as_u64().unwrap_or_default() > 0
                    })
                })
                || ["skipped", "evicted"]
                    .iter()
                    .any(|key| report[key].as_u64().is_some_and(|n| n > 0))
                || report["coverage"]["errors"].as_u64().is_some_and(|n| n > 0);
            for key in [
                "first_message",
                "first_token",
                "outside_command",
                "hook_overlap",
                "compaction",
            ] {
                if let Ok(metric) = Timing::deserialize(&report["metrics_ms"][key])
                    && (1..=4096).contains(&metric.n)
                    && metric.p50 <= metric.p95
                    && metric.p95 <= 9_007_199_254_740_991
                {
                    impact.metrics_ms.insert(key, metric);
                } else if let Some(value) = report["metrics_ms"].get(key)
                    && !(value["n"] == 0 && value["p50"].is_null() && value["p95"].is_null())
                {
                    impact.partial = true;
                }
            }
        }
        if impact.metrics_ms.is_empty() {
            impact.partial = true;
        }
    }
    if let Some(text) = super::read(&root.join("method-trials.json"), super::CONFIG_BYTES) {
        let Ok(rows) = serde_json::from_str::<Vec<Value>>(&text) else {
            impact.rejected = 1;
            return impact;
        };
        impact.rejected = rows.len().saturating_sub(64);
        for row in rows.iter().take(64) {
            if let Some(trial) = project(row) {
                impact.trials.push(trial);
            } else {
                impact.rejected += 1;
            }
        }
    }
    impact
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn loads_only_valid_aggregates() -> anyhow::Result<()> {
        let home = std::env::temp_dir().join(crate::jobs::new_id()?);
        let root = home.join(".keel");
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join("session-latency.json"),json!({"metrics_ms":{"first_message":{"p50":0,"p95":25,"n":4},"first_token":{"n":3,"p50":100,"p95":2},"other":{"n":1,"p50":1,"p95":1}},"measured_utc":"2026-01-02T01:02:03Z","content":"omitted"}).to_string())?;
        std::fs::write(
            root.join("method-trials.json"),
            json!([receipt(), {}]).to_string(),
        )?;
        let impact = collect(Some(&home));
        assert_eq!(impact.metrics_ms.len(), 1);
        assert!(impact.partial && impact.measured_utc.is_some());
        std::fs::write(
            root.join("session-latency.json"),
            json!({"metrics_ms":{"first_message":{"n":1,"p50":1,"p95":1},
                "first_token":{"n":0,"p50":null,"p95":null}}})
            .to_string(),
        )?;
        assert!(!collect(Some(&home)).partial);
        assert_eq!((impact.trials.len(), impact.rejected), (1, 1));
        assert!(!serde_json::to_string(&impact)?.contains("omitted"));
        std::fs::remove_dir_all(home)?;
        Ok(())
    }

    fn receipt() -> serde_json::Value {
        json!({"kind":"hook","component":"example","version":"v1","model":"test","effort":"high","harness":"local","task":"build","date":"2026-01-02",
        "pairs":[{"id":"one","off":{"active":false,"passed":false,"ms":200,"tokens":15},"on":{"active":true,"passed":true,"ms":300,"tokens":12}}]})
    }

    #[test]
    fn requires_matched_activation_and_unique_pairs() -> anyhow::Result<()> {
        let mut row = receipt();
        assert_eq!(
            project(&row)
                .ok_or_else(|| anyhow::anyhow!("expected valid fixture"))?
                .status,
            "Collect more pairs"
        );
        let pair = row["pairs"][0].clone();
        row["pairs"] = json!([pair, pair, pair]);
        assert!(project(&row).is_none());
        row["pairs"][1]["id"] = json!("two");
        row["pairs"][2]["id"] = json!("three");
        let result = project(&row).ok_or_else(|| anyhow::anyhow!("expected valid fixture"))?;
        assert_eq!(
            (result.extra_passes, result.ms_delta, result.token_delta),
            (3, 100.0, -3.0)
        );
        row["pairs"][0]["off"]["active"] = json!(true);
        assert!(project(&row).is_none());
        Ok(())
    }

    #[test]
    fn separates_no_gain_from_missing_data() -> anyhow::Result<()> {
        let mut row = receipt();
        let pair = row["pairs"][0].clone();
        row["pairs"] = json!([pair, pair, pair]);
        row["pairs"][1]["id"] = json!("two");
        row["pairs"][2]["id"] = json!("three");
        for pair in row["pairs"]
            .as_array_mut()
            .ok_or_else(|| anyhow::anyhow!("expected valid fixture"))?
        {
            pair["off"] = json!({"active":false,"passed":true,"ms":200,"tokens":12});
        }
        assert_eq!(
            project(&row)
                .ok_or_else(|| anyhow::anyhow!("expected valid fixture"))?
                .status,
            "No measured gain"
        );
        row["model"] = json!("");
        assert!(project(&row).is_none());
        Ok(())
    }
}
