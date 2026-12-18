#![cfg(feature = "ui")]
#![expect(
    dead_code,
    reason = "shared Studio fixture includes an unused CLI stub"
)]

include!("support/interactive.rs");

use keel::discover::parse_tailscale_status;

fn get(addr: SocketAddr, path: &str) -> Value {
    let reply = request(addr, "GET", path, &local(addr), &[], None);
    assert_eq!(reply.code, 200, "{path}: {}", reply.body);
    reply.body
}

fn stop(mut server: Child) {
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
}

#[test]
fn health_exposes_only_classified_paths() {
    let status = json!({"Peer":{
        "one":{"HostName":"alpha","Online":true,"CurAddr":"192.0.2.1:1234","PeerRelay":"relay-peer","Relay":"region","LastSeen":"2026-12-16T05:30:00Z"},
        "two":{"HostName":"beta","Online":false,"CurAddr":"","PeerRelay":"relay-peer","Relay":"region"},
        "three":{"HostName":"gamma","Relay":"region","KeyExpiry":"invalid"},
        "four":{"HostName":"delta","Relay":null}
    }});
    let peers = parse_tailscale_status(status.to_string().as_bytes(), "operator").unwrap();
    let rows = serde_json::to_value(peers).unwrap();
    for (id, path) in [
        ("alpha", "direct"),
        ("beta", "peer_relay"),
        ("gamma", "derp"),
        ("delta", "unknown"),
    ] {
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap();
        let health = &row["tailscale_health"];
        assert_eq!(health["path_kind"], path);
        assert_eq!(health["online"], id == "alpha");
        assert_eq!(health["key_expiring_soon"], false);
        if id == "alpha" {
            assert_eq!(health["last_seen"], "2026-12-16T05:30:00Z");
        }
    }
    for private in ["192.0.2.1", "relay-peer", "region"] {
        assert!(!rows.to_string().contains(private));
    }
}

fn demo_events(addr: SocketAddr) -> impl Iterator<Item = String> {
    let mut socket = TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        socket,
        "GET /api/events HTTP/1.1\r\nHost: {}\r\n\r\n",
        local(addr)
    )
    .unwrap();
    let mut lines = BufReader::new(socket).lines().map(Result::unwrap);
    assert!(lines.any(|line| line == ": connected"));
    lines.filter(|line| line.starts_with("data: "))
}

#[test]
fn demo_incident_links_decision_trace_lease_and_transcript() {
    let f = Fixture::new();
    let (mut server, addr) = f.ui(&["--demo"], None);
    let key = token(addr);
    let decisions = get(addr, "/api/decisions");
    assert_eq!(decisions["items"].as_array().unwrap().len(), 1);
    let item = &decisions["items"][0];
    assert_eq!(item["title"], "Same test failing · linux-box · 3 retries");
    assert_eq!(item["worker_id"], "linux-box:3101");
    assert_eq!(item["trace_id"], "trace-loop-01");
    assert_eq!(get(addr, "/api/overview")["decisions"], decisions);
    let worker = || {
        get(addr, "/api/workers")["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["id"] == item["worker_id"])
            .unwrap()
            .clone()
    };
    let before = worker();
    assert_eq!(before["trace_id"], item["trace_id"]);
    assert_eq!(before["milestone"], "demo-linux-loop");
    assert_eq!(before["needs_attention"], true);
    assert_eq!(before["elapsed"], "40m");
    let trace = get(addr, "/api/traces/trace-loop-01");
    assert_eq!(trace["loop_fingerprint"]["kind"], "alternating_cycle");
    assert_eq!(trace["worker_id"], before["id"]);
    let control = |action: &str| {
        local_post(
            addr,
            &format!("/api/workers/linux-box%3A3101/{action}"),
            &key,
            &json!({"milestone":"demo-linux-loop","host":"linux-box"}),
        )
    };
    let activity = || {
        get(addr, "/api/workers/activity?host=linux-box&pid=3101")["events"]
            .as_array()
            .unwrap()
            .clone()
    };
    let transcript = || {
        get(addr, "/api/sessions/session-3101")["turns"]
            .as_array()
            .unwrap()
            .clone()
    };
    let mut revisions = demo_events(addr);
    let initial_events = activity();
    let initial_turns = transcript();
    assert_eq!(control("handback").code, 409);
    let takeover = control("takeover");
    assert_eq!(takeover.code, 200);
    assert_eq!(revisions.next().unwrap(), r#"data: {"revision":1}"#);
    assert_eq!(takeover.body["mode"], "takeover");
    assert_eq!(takeover.body["write_enabled"], false);
    assert_eq!(control("takeover").code, 409);
    let active = worker();
    assert_eq!(active["controlled"], true);
    assert_eq!(active["lease_holder"], "operator");
    assert_eq!(active["status"], "Operator lease active");
    assert_eq!(get(addr, "/api/decisions")["items"], json!([]));
    assert_eq!(activity().len(), initial_events.len() + 1);
    assert_eq!(transcript().len(), initial_turns.len() + 1);
    assert!(
        activity().last().unwrap()["preview"]
            .as_str()
            .unwrap()
            .contains("Operator")
    );
    assert_eq!(
        transcript().last().unwrap()["text"],
        activity().last().unwrap()["preview"]
    );
    assert_eq!(control("handback").body["mode"], "watch");
    assert_eq!(revisions.next().unwrap(), r#"data: {"revision":2}"#);
    drop(revisions);
    assert_eq!(worker()["controlled"], false);
    assert!(worker()["lease_holder"].is_null());
    assert_eq!(activity().len(), initial_events.len() + 2);
    assert_eq!(transcript().len(), initial_turns.len() + 2);
    assert_eq!(get(addr, "/api/decisions"), decisions);
    assert!(!f.root.join(".keel").exists());
    // A graceful close waits for the event-stream heartbeat after disconnect.
    server.kill().unwrap();
    server.wait().unwrap();
}

// Public test vectors. The reference fingerprints were produced by ssh-keygen -lf.
const ED: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINdamAGCsQq31Uv+08lkBzoO4XLz2qYjJa8CGmj3B1Ea";
const OLD: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAID1AF8PoQ4lakrcKp00bfrycmCzPLsSWjMDNVfEq9GYM";
const EC: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBGsX0fLhLEJH+Lzm5WOkQPJ3A32BLeszoPShOUXYmMKWT+NC4v4af5uO5+tKfA+eFivOM1drMV7Oy7ZAaDe/UfU=";
const ED_FP: &str = "SHA256:bbXpuKG6zhzdmnxq256TlqzFBzRl2f6OOg722cYNbU8";
const OLD_FP: &str = "SHA256:F34nin7tcaYH6WR5LSWSfj6weFBPfBpuyUUoPFP9YjA";
const HOST: &str = "builder.example.ts.net";

#[test]
fn coordination_prefers_valid_keys_and_hashes_the_binary_wire_blob() {
    use keel::discover::{HostKeyOffer, parse_coordination_ssh_keys};
    let mut blob =
        b"\x00\x00\x00\x07ssh-rsa\x00\x00\x00\x03\x01\x00\x01\x00\x00\x00\x81\x00".to_vec();
    blob.extend([0x9b; 128]);
    let rsa = format!("ssh-rsa {}", keel::terminal_ws::base64_encode(&blob));
    let keys = [rsa.as_str(), EC, ED];
    for (i, expected) in [
        "SHA256:S+HMr91irakq5Szec0KUpgrTclC0qAWsekY3CMP5hSA",
        "SHA256:SFMVDOrhOSBssOVH9hIcK/Z2XVf1oSVMjNCL8u2aICY",
        ED_FP,
    ]
    .iter()
    .enumerate()
    {
        let offer = parse_coordination_ssh_keys(HOST, &keys[..=i]).unwrap();
        assert_eq!(offer.key_line, format!("{HOST} {}", keys[i]));
        assert_eq!(offer.fingerprint, *expected);
        assert_eq!(offer.source.as_deref(), Some("tailscale_coordination"));
        assert!(!offer.conflict_detected && !offer.rotation_detected);
    }
    for invalid in [
        "ssh-ed25519 /===",
        "ssh-ed25519 AAAA",
        "ssh-rsa AAA!",
        "ssh-dss AAAA",
        "ssh-ed25519 AAA=AAAA",
        &ED.replace("ssh-ed25519", "ssh-rsa"),
        &format!("{ED}\nother {ED}"),
    ] {
        assert!(parse_coordination_ssh_keys(HOST, &[invalid]).is_none());
        assert_eq!(
            parse_coordination_ssh_keys(HOST, &[invalid, EC])
                .unwrap()
                .key_line,
            format!("{HOST} {EC}")
        );
    }
    assert!(parse_coordination_ssh_keys("target,other", &[ED]).is_none());
    let old: HostKeyOffer = serde_json::from_value(
        json!({"host":HOST,"key_line":ED,"verify_command":"","fingerprint":ED_FP}),
    )
    .unwrap();
    assert!(!old.rotation_detected && !old.conflict_detected && old.source.is_none());
}

#[test]
fn expiry_has_an_exclusive_seven_day_utc_boundary() {
    use keel::discover::parse_tailscale_status_at;
    use std::time::UNIX_EPOCH;
    for (expiry, soon) in [
        ("2026-12-16T07:59:59Z", false),
        ("2026-12-23T07:59:59.999999999Z", true),
        ("2026-12-23T08:00:00Z", false),
        ("2026-12-23T08:00:00+01:00", true),
        ("2026-12-31T00:00:00Z", false),
        ("bad timestamp", false),
    ] {
        let status = json!({"Peer":{"p":{"HostName":"machine","KeyExpiry":expiry}}});
        let rows = parse_tailscale_status_at(
            status.to_string().as_bytes(),
            "operator",
            UNIX_EPOCH + Duration::from_secs(1797408000),
        )
        .unwrap();
        let health = rows[0].tailscale_health.as_ref().unwrap();
        assert_eq!(health.key_expiry.as_deref(), Some(expiry));
        assert_eq!(health.key_expiring_soon, soon, "{expiry}");
    }
}

fn set_scanned(f: &Fixture, key: &str) {
    f.executable(
        "ssh-keyscan",
        &format!("#!/bin/sh\nprintf '%s\\n' '{HOST} {key}'\n"),
    );
}

fn peers(scanned: &str) -> Fixture {
    let f = Fixture::new();
    let data = json!({"BackendState":"Running","Peer":{"one":{
        "DNSName":format!("{HOST}."),"HostName":"builder","TailscaleIPs":["100.64.0.8"],
        "Online":true,"Relay":"private-region","sshHostKeys":[EC,ED]
    }}});
    f.executable(
        "tailscale",
        &format!("#!/bin/sh\nprintf '%s\\n' '{data}'\n"),
    );
    f.executable(
        "ssh",
        "#!/bin/sh\necho 'Host key verification failed.' >&2\nexit 255\n",
    );
    set_scanned(&f, scanned);
    f
}

fn params() -> Value {
    json!({"id":"build","identity":format!("operator@{HOST}"),"profile":"linux-worker"})
}

fn plan(addr: SocketAddr, key: &str, params: &Value) -> Response {
    local_post(
        addr,
        "/api/actions/plan",
        key,
        &json!({"action_id":"host.onboard","params":params}),
    )
}

fn confirm(addr: SocketAddr, key: &str, plan: &Response) -> Response {
    assert_eq!(plan.code, 200, "{}", plan.body);
    local_post(
        addr,
        "/api/actions/confirm",
        key,
        &json!({"plan_id":plan.body["plan_id"]}),
    )
}

#[test]
fn clean_onboarding_uses_coordination_without_a_client_pin_and_enriches_inventory() {
    let f = peers(ED);
    let (server, addr) = f.ui(&[], None);
    let key = token(addr);
    let catalog = get(addr, "/api/actions");
    let schema = &catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["action_id"] == "host.onboard")
        .unwrap()["schema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["confirm_key_rotation"]["type"],
        "boolean"
    );
    let discovery = get(addr, "/api/hosts/discover");
    assert!(!discovery.to_string().contains("private-region"));
    assert!(!discovery.to_string().contains(ED));
    let probe = local_post(addr, "/api/hosts/probe", &key, &params());
    assert_eq!(probe.code, 200, "{}", probe.body);
    let report = &probe.body["probe"];
    assert_eq!(report["status"], "unknown_host_key");
    assert_eq!(report["tailscale_health"]["path_kind"], "derp");
    let offer = &report["host_key"];
    assert_eq!(offer["fingerprint"], ED_FP);
    assert_eq!(offer["source"], "tailscale_coordination");
    assert_eq!(offer["rotation_detected"], false);
    assert_eq!(offer["conflict_detected"], false);
    let mut forged = params();
    forged["pin_host_key"] = json!(format!("{HOST},other {ED}"));
    assert_eq!(plan(addr, &key, &forged).code, 400);
    forged["pin_host_key"] = json!(format!("{HOST} {OLD}"));
    forged["confirm_key_rotation"] = json!(true);
    assert_eq!(plan(addr, &key, &forged).code, 400);
    let reviewed = plan(addr, &key, &params());
    assert_eq!(reviewed.body["preview"], *offer);
    let path = f.root.join(".config/keel/known_hosts");
    assert!(!path.exists());
    assert_eq!(confirm(addr, &key, &reviewed).body["status"], "succeeded");
    assert_eq!(fs::read_to_string(&path).unwrap(), format!("{HOST} {ED}\n"));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(confirm(addr, &key, &reviewed).code, 409);
    let status = get(addr, "/api/status");
    for name in ["list", "probe"] {
        let output = f.command().args(["host", name, "--json"]).output().unwrap();
        let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
        for rows in [&cli["hosts"], &status["status"]["hosts"]] {
            let rows = rows.as_array().unwrap();
            let remote = rows.iter().find(|row| row["id"] == "build").unwrap();
            assert_eq!(remote["tailscale_health"], report["tailscale_health"]);
            assert!(
                rows.iter()
                    .find(|row| row["id"] == "local")
                    .unwrap()
                    .get("tailscale_health")
                    .is_none()
            );
        }
    }
    stop(server);
}

#[test]
fn rotation_requires_explicit_consent_and_preserves_shared_aliases() {
    let f = peers(ED);
    let dir = f.root.join(".config/keel");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("known_hosts");
    let before = format!("# retained\n{HOST},other {OLD} comment\n{HOST} {OLD}\n");
    fs::write(&path, &before).unwrap();
    let (server, addr) = f.ui(&[], None);
    let key = token(addr);
    let mut input = params();
    let probe = local_post(addr, "/api/hosts/probe", &key, &input);
    assert_eq!(probe.body["probe"]["status"], "host_key_changed");
    let offer = &probe.body["probe"]["host_key"];
    assert_eq!(offer["previous_fingerprint"], OLD_FP);
    assert_eq!(offer["rotation_detected"], true);
    assert_eq!(offer["conflict_detected"], false);
    assert_eq!(plan(addr, &key, &input).code, 400);
    input["pin_host_key"] = offer["key_line"].clone();
    input["confirm_key_rotation"] = json!(false);
    assert_eq!(plan(addr, &key, &input).code, 400);
    input["confirm_key_rotation"] = json!(true);
    let reviewed = plan(addr, &key, &input);
    assert_eq!(reviewed.body["preview"], *offer);
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    assert_eq!(confirm(addr, &key, &reviewed).body["status"], "succeeded");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("# retained\nother {OLD} comment\n{HOST} {ED}\n")
    );
    assert_eq!(
        fs::read_to_string(dir.join("known_hosts.bak")).unwrap(),
        before
    );
    stop(server);
}

#[test]
fn live_conflict_even_after_success_requires_consent_and_pins_only_coordination() {
    let f = peers(OLD);
    f.executable("ssh", "#!/bin/sh\nprintf 'Linux\\nx86_64\\noperator\\n'\n");
    let (server, addr) = f.ui(&[], None);
    let key = token(addr);
    let mut input = params();
    let probe = local_post(addr, "/api/hosts/probe", &key, &input);
    let offer = &probe.body["probe"]["host_key"];
    assert_eq!(offer["conflict_detected"], true);
    assert_eq!(offer["previous_fingerprint"], OLD_FP);
    assert!(offer["note"].as_str().unwrap().contains("OpenSSH"));
    assert_eq!(plan(addr, &key, &input).code, 400);
    input["confirm_key_rotation"] = json!(true);
    let reviewed = plan(addr, &key, &input);
    assert_eq!(reviewed.body["preview"], *offer);
    assert_eq!(confirm(addr, &key, &reviewed).body["status"], "succeeded");
    assert_eq!(
        fs::read_to_string(f.root.join(".config/keel/known_hosts")).unwrap(),
        format!("{HOST} {ED}\n")
    );
    stop(server);
}

#[test]
fn confirmation_rejects_a_new_conflict_file_drift_and_link_substitution() {
    let f = peers(ED);
    let dir = f.root.join(".config/keel");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("known_hosts");
    let (server, addr) = f.ui(&[], None);
    let key = token(addr);
    let mut input = params();
    input["confirm_key_rotation"] = json!(true);
    let clean = plan(addr, &key, &input);
    set_scanned(&f, OLD);
    assert_eq!(confirm(addr, &key, &clean).code, 400);
    assert!(!path.exists());
    set_scanned(&f, ED);
    let reviewed = plan(addr, &key, &input);
    let current = format!("{HOST} {OLD}\n");
    fs::write(&path, &current).unwrap();
    assert_eq!(confirm(addr, &key, &reviewed).code, 400);
    assert_eq!(fs::read_to_string(&path).unwrap(), current);
    let rotation = plan(addr, &key, &input);
    let target = f.root.join("untouched");
    fs::rename(&path, &target).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert_eq!(confirm(addr, &key, &rotation).code, 400);
    assert_eq!(fs::read_to_string(&target).unwrap(), current);
    assert!(path.is_symlink());
    assert!(!dir.join("fleet.yaml").exists());
    stop(server);
}

#[test]
fn peer_matching_rejects_ambiguous_short_names_and_colliding_display_ids() {
    use keel::discover::matching_peer;
    let data = json!({"Peer":{
        "a":{"DNSName":"build.alpha.ts.net.","HostName":"named","TailscaleIPs":["100.64.0.10"]},
        "b":{"DNSName":"build.beta.ts.net.","HostName":"named","TailscaleIPs":["100.64.0.11"]}
    }});
    let rows = parse_tailscale_status(data.to_string().as_bytes(), "operator").unwrap();
    assert!(matching_peer(&rows, "build").is_none());
    assert!(matching_peer(&rows, "named").is_none());
    let index = matching_peer(&rows, "BUILD.ALPHA.TS.NET").unwrap();
    assert_eq!(matching_peer(&rows, "100.64.0.10"), Some(index));
}

#[test]
fn alias_uses_its_resolved_destination_and_cannot_substitute_a_peer() {
    let f = peers(EC);
    fs::create_dir(f.root.join(".ssh")).unwrap();
    fs::write(
        f.root.join(".ssh/config"),
        format!("Host build-alias\n  HostName {HOST}\n  HostKeyAlias key-alias\n"),
    )
    .unwrap();
    let (server, addr) = f.ui(&[], None);
    let key = token(addr);
    let mut input = params();
    input["identity"] = json!("build-alias");
    input["host"] = json!("other.example.ts.net");
    assert_eq!(local_post(addr, "/api/hosts/probe", &key, &input).code, 400);
    input["host"] = json!(HOST);
    let probe = local_post(addr, "/api/hosts/probe", &key, &input);
    let offer = &probe.body["probe"]["host_key"];
    assert_eq!(offer["key_line"], format!("{HOST},key-alias {ED}"));
    assert_eq!(offer["conflict_detected"], false);
    input.as_object_mut().unwrap().remove("host");
    let reviewed = plan(addr, &key, &input);
    assert_eq!(confirm(addr, &key, &reviewed).body["status"], "succeeded");
    assert_eq!(
        fs::read_to_string(f.root.join(".config/keel/known_hosts")).unwrap(),
        format!("{HOST},key-alias {ED}\n")
    );
    stop(server);
}

#[test]
fn ssh_and_partial_scans_cannot_hide_conflict() {
    let f = peers(ED);
    let (server, addr) = f.ui(&[], None);
    let key = token(addr);
    f.executable(
        "ssh-keyscan",
        &format!("#!/bin/sh\necho '{HOST} {ED}'\necho '{HOST} {OLD}'\nexit 1\n"),
    );
    let partial = local_post(addr, "/api/hosts/probe", &key, &params());
    assert_eq!(
        partial.body["probe"]["host_key"]["previous_fingerprint"],
        OLD_FP
    );
    assert_eq!(plan(addr, &key, &params()).code, 400);
    f.executable("ssh-keyscan", "#!/bin/sh\nexit 1\n");
    let no_scan = local_post(addr, "/api/hosts/probe", &key, &params());
    assert_eq!(no_scan.body["probe"]["host_key"]["fingerprint"], ED_FP);
    assert!(no_scan.body["probe"]["host_key"]["note"].is_string());
    f.executable(
        "ssh",
        &format!("#!/bin/sh\necho 'REMOTE HOST IDENTIFICATION HAS CHANGED!\nThe fingerprint is\n{OLD_FP}.' >&2\nexit 255\n"),
    );
    let reported = local_post(addr, "/api/hosts/probe", &key, &params());
    assert_eq!(
        reported.body["probe"]["host_key"]["conflict_detected"],
        true
    );
    assert_eq!(
        reported.body["probe"]["host_key"]["previous_fingerprint"],
        OLD_FP
    );
    assert_eq!(plan(addr, &key, &params()).code, 400);
    stop(server);
}

#[test]
fn demo_control_is_local_only_and_rejects_unknown_workers() {
    let f = Fixture::new();
    let path = "/api/workers/linux-box:3101/takeover";
    let (server, addr) = f.ui(&["--demo"], None);
    let key = token(addr);
    assert_eq!(
        request(addr, "POST", path, &local(addr), &[], Some(&json!({}))).code,
        403
    );
    assert_eq!(
        local_post(
            addr,
            "/api/workers/linux-box:9999/takeover",
            &key,
            &json!({})
        )
        .code,
        400
    );
    assert_eq!(
        local_post(addr, path, &key, &json!({"host":"wrong"})).code,
        400
    );
    assert_eq!(
        local_post(addr, path, &key, &json!({"milestone":"../outside"})).code,
        400
    );
    assert_eq!(get(addr, "/api/receipts")["receipts"], json!([]));
    stop(server);
    let (server, addr) = f.ui(&["--demo", "--read-only"], None);
    assert_eq!(
        request(addr, "POST", path, &local(addr), &[], Some(&json!({}))).code,
        405
    );
    stop(server);
}
