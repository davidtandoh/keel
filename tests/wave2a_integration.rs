#![cfg(feature = "ui")]
#![allow(dead_code)]

include!("support/interactive.rs");

#[test]
fn wave2a_setup_hub_remediation_accounts_backpass_and_release_deploy_roundtrip() {
    let f = Fixture::new();

    // Mock quota-axi so account.refresh_token succeeds without leaking raw tokens.
    f.executable(
        "quota-axi",
        r#"#!/bin/sh
printf '%s\n' '{"providers":[{"provider":"claude","state":{"status":"fresh","stale":false},"windows":[{"id":"five_hour","percentRemaining":85}],"token":"sk-should-not-leak"}]}'
"#,
    );

    // Prepare a real workspace method kit so setup.method_root & setup.state detect it.
    let kit_dir = f.root.join("workspace/starter-kit");
    fs::create_dir_all(kit_dir.join("skills/code-review")).unwrap();
    fs::write(kit_dir.join("core.md"), "# Core Method\n").unwrap();
    fs::write(
        kit_dir.join("skills/code-review/SKILL.md"),
        "---\nname: code-review\ndescription: Review code\n---\n",
    )
    .unwrap();

    // Prepare a Tier 1 cache file for housekeep.safe_reclaim.
    let cache_dir = f.root.join(".npm/_cacache");
    fs::create_dir_all(&cache_dir).unwrap();
    let cache_file = cache_dir.join("pkg.bin");
    fs::write(&cache_file, vec![b'a'; 4096]).unwrap();

    // Start Studio on Day-0 (no fleet.yaml yet).
    let (mut server, addr) = f.ui(&["--allow-tailnet-actions"], Some("tailnet-secret"));
    let secret = token(addr);

    // 1. Catalog exposes all Wave 2A action IDs.
    let catalog = request(addr, "GET", "/api/actions", &local(addr), &[], None);
    assert_eq!(catalog.code, 200);
    let action_ids: Vec<&str> = catalog
        .body
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["action_id"].as_str())
        .collect();
    for expected in [
        "housekeep.safe_reclaim",
        "host.tune_resources",
        "account.refresh_token",
        "account.guided_auth",
        "setup.tracing",
        "setup.schedules",
        "setup.method_root",
        "backpass.run",
        "fleet.deploy_self_release",
        "fleet.sync_preview",
    ] {
        assert!(
            action_ids.contains(&expected),
            "missing {expected} from /api/actions"
        );
    }

    // 2. GET /api/setup/state on Day-0 returns config_exists=false and detected starter-kit.
    let day0 = request(addr, "GET", "/api/setup/state", &local(addr), &[], None);
    assert_eq!(day0.code, 200);
    assert_eq!(day0.body["config_exists"], false);
    assert_eq!(day0.body["tracing"]["configured"], false);
    assert!(
        !day0.body["method"]["detected_kits"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 3. Tailnet forwarded requests must be rejected with 403 on setup.* actions.
    let fwd_setup = request(
        addr,
        "POST",
        "/api/actions/plan",
        "studio.example.ts.net",
        &[("Authorization", "Bearer tailnet-secret")],
        Some(&json!({
            "action_id": "setup.tracing",
            "params": {"primary_host": "local", "enabled_agents": ["antigravity"]}
        })),
    );
    assert_eq!(fwd_setup.code, 403);

    // 4. Loopback Plan -> Confirm for setup.tracing, setup.schedules, setup.method_root.
    let tracing_plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({
            "action_id": "setup.tracing",
            "params": {
                "primary_host": "local",
                "enabled_agents": ["claude", "codex", "antigravity"]
            }
        }),
    );
    assert_eq!(tracing_plan.code, 200, "{:?}", tracing_plan.body);
    assert_eq!(
        tracing_plan.body["preview"]["agent_previews"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let tracing_rcpt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id": tracing_plan.body["plan_id"]}),
    );
    assert_eq!(tracing_rcpt.code, 200, "{:?}", tracing_rcpt.body);
    assert_eq!(tracing_rcpt.body["status"], "succeeded");

    let sched_plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({
            "action_id": "setup.schedules",
            "params": {
                "presets": ["hygiene_cleanup", "backpass_review"]
            }
        }),
    );
    assert_eq!(sched_plan.code, 200, "{:?}", sched_plan.body);
    assert_eq!(
        sched_plan.body["preview"]["schedule_previews"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let sched_rcpt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id": sched_plan.body["plan_id"]}),
    );
    assert_eq!(sched_rcpt.code, 200, "{:?}", sched_rcpt.body);
    assert_eq!(sched_rcpt.body["status"], "succeeded");

    let method_plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({
            "action_id": "setup.method_root",
            "params": {
                "kit_root": "~/workspace/starter-kit",
                "skill_roots": ["~/workspace/starter-kit/skills"]
            }
        }),
    );
    assert_eq!(method_plan.code, 200, "{:?}", method_plan.body);
    let method_rcpt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id": method_plan.body["plan_id"]}),
    );
    assert_eq!(method_rcpt.code, 200, "{:?}", method_rcpt.body);
    assert_eq!(method_rcpt.body["status"], "succeeded");

    let state_after = request(addr, "GET", "/api/setup/state", &local(addr), &[], None);
    assert_eq!(state_after.code, 200);
    assert_eq!(state_after.body["config_exists"], true);
    assert_eq!(state_after.body["tracing"]["configured"], true);
    assert_eq!(state_after.body["schedules"]["count"], 2);
    assert_eq!(state_after.body["method"]["configured"], true);

    // 5. host.tune_resources Plan -> Confirm (strict loopback) and stale-plan rejection.
    let tune_plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({
            "action_id": "host.tune_resources",
            "params": {
                "host": "local",
                "cold_swap_ceiling_mb": 4096,
                "yellow_max_background_workers": 1
            }
        }),
    );
    assert_eq!(tune_plan.code, 200, "{:?}", tune_plan.body);
    let stale_tune = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({
            "action_id": "host.tune_resources",
            "params": {
                "host": "local",
                "cold_swap_ceiling_mb": 6144
            }
        }),
    );
    assert_eq!(stale_tune.code, 200);
    let tune_rcpt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id": tune_plan.body["plan_id"]}),
    );
    assert_eq!(tune_rcpt.code, 200, "{:?}", tune_rcpt.body);
    assert_eq!(tune_rcpt.body["status"], "succeeded");
    // The earlier stale plan must fail closed because fleet.yaml changed.
    let stale_rcpt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id": stale_tune.body["plan_id"]}),
    );
    assert_eq!(stale_rcpt.code, 200);
    assert_eq!(stale_rcpt.body["status"], "failed");

    // 6. account.refresh_token & account.guided_auth never leak tokens and return typed guidance.
    let refresh_plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({
            "action_id": "account.refresh_token",
            "params": {"host": "local", "provider": "claude", "profile_id": "work"}
        }),
    );
    assert_eq!(refresh_plan.code, 200, "{:?}", refresh_plan.body);
    let refresh_rcpt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id": refresh_plan.body["plan_id"]}),
    );
    assert_eq!(refresh_rcpt.code, 200, "{:?}", refresh_rcpt.body);
    assert_eq!(refresh_rcpt.body["status"], "succeeded");
    let refresh_preview = refresh_rcpt.body["output_preview"].as_str().unwrap();
    assert!(!refresh_preview.contains("should-not-leak"));
    let refresh_json: Value = serde_json::from_str(refresh_preview).unwrap();
    assert_eq!(refresh_json["auth_state"], "signed_in");
    assert_eq!(refresh_json["remaining_percent"], 85);

    let guided_plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({
            "action_id": "account.guided_auth",
            "params": {
                "host": "local",
                "profile_id": "work",
                "provider": "claude",
                "auth_state": "keychain_locked"
            }
        }),
    );
    assert_eq!(guided_plan.code, 200, "{:?}", guided_plan.body);
    assert!(
        !guided_plan.body["preview"]["steps"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let guided_rcpt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id": guided_plan.body["plan_id"]}),
    );
    assert_eq!(guided_rcpt.code, 200, "{:?}", guided_rcpt.body);
    assert_eq!(guided_rcpt.body["status"], "succeeded");

    // 7. housekeep.safe_reclaim Plan -> Confirm removes Tier 1 cache cleanly and rejects stale plans.
    let hk_plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({
            "action_id": "housekeep.safe_reclaim",
            "params": {"host": "local"}
        }),
    );
    assert_eq!(hk_plan.code, 200, "{:?}", hk_plan.body);
    assert!(cache_file.is_file());
    let hk_rcpt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id": hk_plan.body["plan_id"]}),
    );
    assert_eq!(hk_rcpt.code, 200, "{:?}", hk_rcpt.body);
    assert_eq!(hk_rcpt.body["status"], "succeeded");
    assert!(!cache_file.exists());

    // 8. backpass.run Plan -> Confirm executes cleanly.
    let bp_plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({
            "action_id": "backpass.run",
            "params": {"dry_run": true}
        }),
    );
    assert_eq!(bp_plan.code, 200, "{:?}", bp_plan.body);
    let bp_rcpt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id": bp_plan.body["plan_id"]}),
    );
    assert_eq!(bp_rcpt.code, 200, "{:?}", bp_rcpt.body);
    assert_eq!(bp_rcpt.body["status"], "succeeded");

    // 9. GET /api/adapters/health and /api/shell include live_status & detail.
    let health = request(addr, "GET", "/api/adapters/health", &local(addr), &[], None);
    assert_eq!(health.code, 200);
    assert_eq!(health.body["adapters"][0]["live_status"], "ready");
    let shell = request(addr, "GET", "/api/shell", &local(addr), &[], None);
    assert_eq!(shell.code, 200);
    assert_eq!(shell.body["adapters"][0]["live_status"], "ready");

    // 10. fleet.deploy_self_release Plan -> Confirm with explicit binary + sha256.
    f.executable(
        "uname",
        "#!/bin/sh\nif [ \"$1\" = -m ]; then echo x86_64; else echo Linux; fi\n",
    );
    let candidate_bin = f.root.join("release-keel");
    fs::write(&candidate_bin, "#!/bin/sh\necho 'keel 0.1.1-test'\n").unwrap();
    fs::set_permissions(&candidate_bin, fs::Permissions::from_mode(0o755)).unwrap();
    let install_dir = f.root.join("installed-bin");
    let shasum_out = Command::new("shasum")
        .args(["-a", "256"])
        .arg(&candidate_bin)
        .output()
        .unwrap();
    let bin_sha = String::from_utf8(shasum_out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned();
    let rel_plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({
            "action_id": "fleet.deploy_self_release",
            "params": {
                "host": "local",
                "binary": candidate_bin,
                "sha256": bin_sha,
                "install_dir": install_dir
            }
        }),
    );
    assert_eq!(rel_plan.code, 200, "{:?}", rel_plan.body);
    let rel_rcpt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id": rel_plan.body["plan_id"]}),
    );
    assert_eq!(rel_rcpt.code, 200, "{:?}", rel_rcpt.body);
    assert_eq!(rel_rcpt.body["status"], "succeeded");
    assert!(install_dir.join("keel").is_file());

    let _ = server.kill();
    let _ = server.wait();
}

#[test]
fn adhoc_worker_takeover_and_handback_allow_omitted_milestone_over_http() {
    let f = Fixture::new();
    f.executable(
        "ps",
        r#"#!/bin/sh
case "$*" in
  *"-o pid=,ppid="*)
    printf '98765 1 codex\n'
    ;;
  *"-o pid="*)
    printf '98765 S 01:00 1.5 20480 codex\n'
    ;;
  *"-o command="*)
    printf 'codex exec fix\n'
    ;;
esac
"#,
    );
    let (mut server, addr) = f.ui(&[], None);
    let secret = token(addr);

    let roster = request(addr, "GET", "/api/workers", &local(addr), &[], None);
    assert_eq!(roster.code, 200);
    assert_eq!(roster.body["workers"][0]["pid"], 98765);
    assert_eq!(roster.body["workers"][0]["has_loop_lease"], false);

    // Omitted milestone and empty reason succeed for non-loop workers.
    let takeover = local_post(
        addr,
        "/api/workers/local%3A98765/takeover",
        &secret,
        &json!({}),
    );
    assert_eq!(takeover.code, 200, "{:?}", takeover.body);
    assert_eq!(takeover.body["mode"], "takeover");
    assert_eq!(takeover.body["milestone"], "worker-local-98765");
    assert_eq!(takeover.body["receipt"]["reason"], "Operator takeover");

    // Explicit invalid milestone still fails with 400.
    let bad = local_post(
        addr,
        "/api/workers/local%3A98765/takeover",
        &secret,
        &json!({"milestone": "../escape"}),
    );
    assert_eq!(bad.code, 400);

    let handback = local_post(
        addr,
        "/api/workers/local%3A98765/handback",
        &secret,
        &json!({}),
    );
    assert_eq!(handback.code, 200, "{:?}", handback.body);
    assert_eq!(handback.body["mode"], "watch");
    assert_eq!(handback.body["milestone"], "worker-local-98765");

    let _ = server.kill();
    let _ = server.wait();
}

#[test]
fn cli_method_telemetry_without_local_and_housekeep_host_all_work() {
    let f = Fixture::new();
    let fleet_path = f.root.join("fleet.yaml");
    fs::write(
        &fleet_path,
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n",
    )
    .unwrap();

    // `keel method telemetry --json` (used by remote SSH collectors) must not require `--local`.
    let out = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args([
            "method",
            "telemetry",
            "--config",
            fleet_path.to_str().unwrap(),
            "--json",
        ])
        .env("HOME", &f.root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let telemetry: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(telemetry["snapshot"]["events"].is_array());
    assert!(telemetry["usage"].is_object());

    // `keel housekeep --config fleet.yaml --host all --json` must resolve cleanly.
    let hk = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args([
            "housekeep",
            "--config",
            fleet_path.to_str().unwrap(),
            "--host",
            "all",
            "--json",
        ])
        .env("HOME", &f.root)
        .output()
        .unwrap();
    assert!(
        hk.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&hk.stderr)
    );
    let hk_json: Value = serde_json::from_slice(&hk.stdout).unwrap();
    assert_eq!(hk_json["hosts"][0]["host_id"], "local");
    assert_eq!(hk_json["hosts"][0]["status"], "ok");

    // `keel fleet deploy-self` supports `--sha256` and `--signature` flags.
    let bin = f.root.join("cli-keel");
    fs::write(&bin, "#!/bin/sh\necho 'keel 0.1.1-cli'\n").unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let shasum_out = Command::new("shasum")
        .args(["-a", "256"])
        .arg(&bin)
        .output()
        .unwrap();
    let bin_sha = String::from_utf8(shasum_out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned();
    let deploy_out = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args([
            "fleet",
            "deploy-self",
            "--config",
            fleet_path.to_str().unwrap(),
            "--host",
            "local",
            "--binary",
            bin.to_str().unwrap(),
            "--sha256",
            &bin_sha,
            "--dry-run",
            "--json",
        ])
        .env("HOME", &f.root)
        .output()
        .unwrap();
    assert!(
        deploy_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&deploy_out.stderr)
    );
    let deploy_json: Value = serde_json::from_slice(&deploy_out.stdout).unwrap();
    assert_eq!(deploy_json["status"], "planned");
    assert_eq!(deploy_json["hosts"][0]["artifact_sha256"], bin_sha);
}

#[test]
fn remote_inspect_clean_and_xdg_setup_hub_route_to_exact_targets() {
    let f = Fixture::new();

    // 1. Remote inspect.clean must execute over SSH and never touch controller's local ~/.codex/config.toml.
    let local_codex_dir = f.root.join(".codex");
    fs::create_dir_all(&local_codex_dir).unwrap();
    let local_codex = local_codex_dir.join("config.toml");
    let local_codex_body = "[projects.\"/missing/local-only\"]\ntrust_level = \"trusted\"\n";
    fs::write(&local_codex, local_codex_body).unwrap();

    let remote_marker = f.root.join("remote-inspect.log");
    f.executable(
        "ssh",
        &format!(
            r#"#!/bin/sh
set -eu
while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
shift
host=$1
shift
printf '%s:%s\n' "$host" "$*" >> "{}"
case "$*" in
  *"--apply"*)
    printf '%s\n' '{{"kind":"cleanup","status":"applied","bytes_reclaimed":0,"plan":{{"status":"planned","estimated_reclaimable_bytes":0,"actions":[],"skipped":[]}},"results":[]}}'
    ;;
  *)
    printf '%s\n' '{{"status":"planned","estimated_reclaimable_bytes":0,"actions":[{{"kind":"prune_codex_projects","path":"/remote/.codex/config.toml","backup":"/remote/.codex/config.toml.bak","removed":["/remote/dead"]}}],"skipped":[]}}'
    ;;
esac
"#,
            remote_marker.display()
        ),
    );
    let fleet_path = f.root.join("fleet.yaml");
    fs::write(
        &fleet_path,
        "schema_version: '2'\nrung: 3\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n  worker: {profile: linux-worker, connection: {kind: ssh, identity: worker.example}}\n",
    )
    .unwrap();

    let (mut server, addr) = f.ui(&["--config", fleet_path.to_str().unwrap()], None);
    let secret = token(addr);

    let bad_plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({"action_id": "inspect.clean", "params": {"host": "missing"}}),
    );
    assert_ne!(bad_plan.code, 200);

    let plan = local_post(
        addr,
        "/api/actions/plan",
        &secret,
        &json!({"action_id": "inspect.clean", "params": {"host": "worker"}}),
    );
    assert_eq!(plan.code, 200, "{:?}", plan.body);
    assert!(
        plan.body["command_preview"]
            .as_str()
            .unwrap()
            .contains("ssh 'worker'"),
        "{:?}",
        plan.body
    );
    let receipt = local_post(
        addr,
        "/api/actions/confirm",
        &secret,
        &json!({"plan_id": plan.body["plan_id"]}),
    );
    assert_eq!(receipt.code, 200, "{:?}", receipt.body);
    assert_eq!(receipt.body["status"], "succeeded");
    let log = fs::read_to_string(&remote_marker).unwrap();
    assert!(log.contains("worker.example:"));
    assert!(log.contains("inspect --clean --apply --json"));
    assert_eq!(fs::read_to_string(&local_codex).unwrap(), local_codex_body);
    drop(server.stdin.take());
    let _ = server.wait();

    // 2. Setup Hub without --config must honor XDG_CONFIG_HOME when present.
    let xdg = f.root.join("custom-xdg");
    fs::create_dir_all(xdg.join("keel")).unwrap();
    let xdg_cfg = xdg.join("keel/fleet.yaml");
    fs::write(
        &xdg_cfg,
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n",
    )
    .unwrap();
    let mut xdg_cmd = f.command();
    xdg_cmd.env("XDG_CONFIG_HOME", &xdg);
    let (mut xdg_server, xdg_addr) = Fixture::start_ui(xdg_cmd, &[]);
    let xdg_secret = token(xdg_addr);

    let state = request(
        xdg_addr,
        "GET",
        "/api/setup/state",
        &local(xdg_addr),
        &[],
        None,
    );
    assert_eq!(state.code, 200);
    assert_eq!(state.body["config_exists"], true);
    let xdg_plan = local_post(
        xdg_addr,
        "/api/actions/plan",
        &xdg_secret,
        &json!({"action_id": "setup.tracing", "params": {"primary_host": "local"}}),
    );
    assert_eq!(xdg_plan.code, 200, "{:?}", xdg_plan.body);
    assert_eq!(
        xdg_plan.body["affected_paths"][0].as_str().unwrap(),
        fs::canonicalize(&xdg_cfg).unwrap().to_str().unwrap()
    );
    assert!(!f.root.join(".config/keel/fleet.yaml").exists());
    drop(xdg_server.stdin.take());
    let _ = xdg_server.wait();
}
