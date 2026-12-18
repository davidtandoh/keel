#[path = "../src/mcp_oversight.rs"]
mod mcp_oversight;
use anyhow::Result;
use keel::workers::{LifecycleState, Roster};
use mcp_oversight::*;
use serde_json::json;

#[test]
fn lifecycle_round_trip_and_fail_closed() {
    for name in [
        "starting",
        "working",
        "waiting",
        "needs_captain",
        "recovering",
        "stopping",
        "stopped",
        "unknown",
    ] {
        let state = LifecycleState::parse_fail_closed(Some(name));
        assert_eq!(state.as_str(), name);
        assert_eq!(state.is_dispatch_safe_known(), name != "unknown");
        assert_eq!(serde_json::to_value(state).unwrap(), name);
    }
    for raw in [None, Some("WORKING"), Some(" working"), Some("future")] {
        assert_eq!(
            LifecycleState::parse_fail_closed(raw),
            LifecycleState::default()
        );
    }
}
#[test]
fn read_band_contract_and_privacy() -> Result<()> {
    let ctx = ReadContext {
        workspace_root: Some(std::path::Path::new(".")),
        projects: Box::new(|root| {
            assert!(root.is_some());
            Ok(json!(vec![json!({"name":"sample"}); 101]))
        }),
        skills: Box::new(|_| Ok(json!([]))),
        workers: Box::new(|_, _| Ok(Roster::default())),
        traces_list: Box::new(|_, limit, _| {
            assert_eq!(limit, 20);
            Ok(json!([]))
        }),
        traces_show: Box::new(|_, id| Ok(json!({"id":id,"transcript":"private"}))),
        health_summary: Box::new(|_| Ok(json!({"status":"unknown"}))),
    };
    for tool in tool_definitions() {
        let name = tool["name"].as_str().unwrap();
        assert!(handles(name));
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        let args = if name == "keel_traces_show" {
            json!({"id":"run-1"})
        } else {
            json!({})
        };
        let value = dispatch(&ctx, None, name, &args)?;
        assert!(!value.to_string().contains("private"));
    }
    assert!(!handles("unknown"));
    assert!(dispatch(&ctx, None, "keel_traces_show", &json!({"id":"../bad"})).is_err());
    assert_eq!(
        dispatch(&ctx, None, "keel_projects", &json!({"limit":1}))?
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        project_workers_enriched(&Roster::default())["hosts_unavailable_count"],
        0
    );
    let mut value = json!({"safe":"Bearer secret", "transcript":"private"});
    redact_value(&mut value);
    assert_eq!(value, json!({"safe":"[REDACTED]"}));
    Ok(())
}

#[test]
fn worker_evidence_and_projection_are_fail_closed() -> Result<()> {
    use keel::workers::{collect, parse_host_workers, parse_worker_activity};
    let base = json!({"pid":123,"harness":"codex","elapsed":"00:20","cpu_percent":0.0,"rss_mb":12,"glass_kind":"cli","project":"sample"});
    for (extra, expected) in [
        (json!({}), "unknown"),
        (json!({"recently_active":false}), "waiting"),
        (json!({"cpu_percent":1.0}), "working"),
        (json!({"lifecycle":"WORKING"}), "unknown"),
        (
            json!({"lifecycle":"working","probe_complete":false}),
            "unknown",
        ),
        (json!({"harness":"other","recently_active":true}), "unknown"),
        (
            json!({"lifecycle":"needs_captain","probe_complete":true}),
            "needs_captain",
        ),
    ] {
        let mut row = base.clone();
        for (key, value) in extra.as_object().unwrap() {
            row[key] = value.clone();
        }
        let raw = json!([row]).to_string();
        let workers = parse_host_workers("local", &raw);
        assert_eq!(workers.len(), 1);
        assert_eq!(workers[0].lifecycle.as_str(), expected);
        assert_eq!(workers[0].project.as_deref(), Some("sample"));
        let roster = collect(None, None, |_| Ok(raw.as_bytes().to_vec()))?;
        assert_eq!(roster.lifecycle_counts[expected], 1);
        let projection = project_workers_enriched(&roster);
        assert!(projection["workers"][0].get("pid").is_none());
        assert_eq!(projection["workers"][0]["lifecycle"], expected);
    }
    let activity = parse_worker_activity("local", 123, &json!({"pid":123,"harness":"codex","state":"idle","lifecycle":"waiting","probe_complete":false,"events":[],"source":"process"}).to_string())?;
    assert_eq!(activity.lifecycle, LifecycleState::Unknown);
    Ok(())
}

#[test]
fn redact_value_preserves_200_skills_without_truncating_to_null() -> Result<()> {
    let skills: Vec<_> = (0..200)
        .map(|i| {
            json!({
                "name": format!("skill-{i:03}"),
                "harness": "claude",
                "scope": "global",
                "status": "active",
                "l0_lines": 12,
                "sessions": i,
                "failures": 0
            })
        })
        .collect();
    let ctx = ReadContext {
        workspace_root: None,
        projects: Box::new(|_| Ok(json!([]))),
        skills: Box::new(move |_| Ok(json!({"skills": skills, "summary_counts": {"total": 200}}))),
        workers: Box::new(|_, _| Ok(Roster::default())),
        traces_list: Box::new(|_, _, _| Ok(json!([]))),
        traces_show: Box::new(|_, _| Ok(json!({}))),
        health_summary: Box::new(|_| Ok(json!({}))),
    };
    let result = dispatch(&ctx, None, "keel_skills", &json!({"limit": 200}))?;
    let rows = result["skills"].as_array().unwrap();
    assert_eq!(rows.len(), 200);
    assert_eq!(rows[199]["name"], "skill-199");
    assert!(!rows[199].is_null());
    assert_eq!(result["summary_counts"]["total"], 200);
    Ok(())
}
