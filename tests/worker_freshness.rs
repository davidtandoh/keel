use anyhow::Result;
use keel::schema::{Connection, parse};
use keel::workers::collect;
use serde_json::json;

#[test]
fn partial_roster_keeps_the_healthy_peer() -> Result<()> {
    let fleet = parse(
        "schema_version: '2'
rung: 3
hosts:
  desk: {profile: laptop, connection: {kind: local}}
  peer: {profile: laptop, connection: {kind: ssh, identity: reachable}}
  offline: {profile: laptop, connection: {kind: ssh, identity: offline}}
",
    )?;
    let roster = collect(Some(&fleet), None, |connection| match connection {
        Connection::Local {} => Ok(b"[]".to_vec()),
        Connection::Ssh { identity } if identity == "reachable" => Ok(
            br#"[{"pid":42,"harness":"codex","elapsed":"00:10","cpu_percent":1,"rss_mb":12}]"#
                .to_vec(),
        ),
        _ => anyhow::bail!("connection failed"),
    })?;
    let report = json!(roster);
    assert_eq!(report["workers"][0]["host"], "peer");
    assert_eq!(report["hosts_unavailable"], json!(["offline"]));
    assert_eq!(report["host_failures"], json!({"offline":"unreachable"}));
    assert_eq!(report["partial"], true);
    assert_eq!(report["stale"], false);
    assert!(report["as_of"].as_u64().is_some_and(|time| time > 0));
    assert_eq!(
        report["last_seen"],
        json!({"desk":report["as_of"],"peer":report["as_of"]})
    );
    let previous = json!({"last_seen":{"offline":12},"workers":[{"host":"offline"}]});
    let partial = keel::workers::studio_roster(Ok(roster), Some(&previous));
    assert_eq!(partial["last_seen"]["offline"], 12);
    assert_eq!(partial["workers"], report["workers"]);
    assert_eq!(partial["stale"], false);
    Ok(())
}
