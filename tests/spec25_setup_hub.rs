use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use keel::schema;
use keel::setup_hub::{
    CustomScheduleEntry, MethodRootSetupRequest, ScheduleKindChoice, SchedulePreset,
    SchedulesSetupRequest, TracingAgent, TracingEngineChoice, TracingSetupRequest, apply_plan,
    detect_local_kit_roots, inspect_state, plan_method_root_setup, plan_schedules_setup,
    plan_tracing_setup, render_method_root_setup, render_schedule_previews, render_schedules_setup,
    render_tracing_setup,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "keel-spec25-{prefix}-{}-{stamp}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const MULTI_HOST_MANIFEST: &str = "\
schema_version: '2'
rung: 2
hosts:
  local:
    profile: laptop
    connection: {kind: local}
    capabilities: [core, hygiene]
  station:
    profile: station
    connection: {kind: ssh, identity: operator@station.example}
    capabilities: [core, hygiene, coordinator, trace-store]
knowledge:
  adapter: git-markdown-fts
  source_path: ~/workspace/kb
";

#[test]
fn detect_local_kit_roots_finds_real_kits_and_skips_symlinks() {
    let temp = TempDir::new("kit-detect");
    let home = temp.path();

    let real_kit = home.join("workspace/starter-kit");
    fs::create_dir_all(real_kit.join("skills/code-review")).unwrap();
    fs::create_dir_all(real_kit.join("skills/testing")).unwrap();
    fs::write(real_kit.join("core.md"), "# Core Method\n").unwrap();

    let nested_kit = home.join("workspace/org/team-method");
    fs::create_dir_all(nested_kit.join("global-instructions")).unwrap();
    fs::create_dir_all(nested_kit.join("skills/deploy")).unwrap();
    fs::write(nested_kit.join("global-instructions/core.md"), "# Team\n").unwrap();

    // Missing skills/ should not be detected.
    let partial_kit = home.join("workspace/only-core");
    fs::create_dir_all(&partial_kit).unwrap();
    fs::write(partial_kit.join("core.md"), "# Partial\n").unwrap();

    // Symlinked directory pointing outside home must be ignored.
    let outside = TempDir::new("kit-outside");
    let symlink_target = outside.path().join("outside-kit");
    fs::create_dir_all(symlink_target.join("skills/alpha")).unwrap();
    fs::write(symlink_target.join("core.md"), "# Outside\n").unwrap();
    symlink(&symlink_target, home.join("workspace/linked-kit")).unwrap();

    // Real dir with symlinked core.md or symlinked skills/ must be ignored.
    let linked_file_kit = home.join("workspace/linked-core-kit");
    fs::create_dir_all(linked_file_kit.join("skills/beta")).unwrap();
    symlink(real_kit.join("core.md"), linked_file_kit.join("core.md")).unwrap();

    let linked_skills_kit = home.join("workspace/linked-skills-kit");
    fs::create_dir_all(&linked_skills_kit).unwrap();
    fs::write(linked_skills_kit.join("core.md"), "# Linked skills\n").unwrap();
    symlink(real_kit.join("skills"), linked_skills_kit.join("skills")).unwrap();

    let found = detect_local_kit_roots(Some(home)).unwrap();
    let paths: Vec<PathBuf> = found.iter().map(|item| item.path.clone()).collect();
    let expected_real = fs::canonicalize(&real_kit).unwrap();
    let expected_nested = fs::canonicalize(&nested_kit).unwrap();
    assert_eq!(paths, vec![expected_nested, expected_real]);
    assert_eq!(found[0].skill_count, 1);
    assert_eq!(found[1].skill_count, 2);
}

#[test]
fn inspect_state_handles_day0_and_loaded_manifests() {
    let temp = TempDir::new("inspect-state");
    let home = temp.path();

    let day0 = inspect_state(None, Some(home)).unwrap();
    assert!(!day0.config_exists);
    assert_eq!(day0.config_digest, "missing");
    assert_eq!(day0.hosts.len(), 1);
    assert_eq!(day0.hosts[0].id, "local");
    assert!(!day0.tracing.configured);
    assert_eq!(day0.schedules.count, 0);
    assert!(!day0.method.configured);
    assert_eq!(
        day0.tracing.availability.default_loopback_endpoint,
        "http://127.0.0.1:4318"
    );
    assert_eq!(day0.tracing.availability.harness_hints.len(), 4);

    let cfg = home.join("fleet.yaml");
    fs::write(&cfg, MULTI_HOST_MANIFEST).unwrap();
    let loaded = inspect_state(Some(&cfg), Some(home)).unwrap();
    assert!(loaded.config_exists);
    assert_eq!(loaded.rung, Some(2));
    assert_eq!(loaded.hosts.len(), 2);
    assert_eq!(loaded.hosts[0].id, "local");
    assert_eq!(loaded.hosts[1].id, "station");
}

#[test]
fn tracing_plan_and_apply_preserve_hosts_and_reject_tampered_sha256() {
    let temp = TempDir::new("tracing-apply");
    let home = temp.path();
    let cfg = home.join("fleet.yaml");
    fs::write(&cfg, MULTI_HOST_MANIFEST).unwrap();

    let request = TracingSetupRequest {
        primary_host: "station".to_owned(),
        endpoint: Some("https://collector.example:4318".to_owned()),
        enabled_agents: vec![
            TracingAgent::Claude,
            TracingAgent::Codex,
            TracingAgent::Antigravity,
            TracingAgent::Kiro,
        ],
        export_from: vec!["local".to_owned()],
        engine: Some(TracingEngineChoice::Otlp),
        experiment_id: Some("exp_1".to_owned()),
        retention_max_gb: Some(15),
    };

    let plan = plan_tracing_setup(Some(&cfg), Some(home), request).unwrap();
    assert_eq!(plan.action_id, "setup.tracing");
    assert_eq!(plan.agent_previews.len(), 4);
    assert!(
        plan.agent_previews
            .iter()
            .any(|p| p.agent == TracingAgent::Antigravity
                && p.snippet.contains("keel tracing hook antigravity"))
    );

    // Reject tampered expected_yaml_sha256 before writing anything.
    let mut tampered = plan.clone();
    tampered.expected_yaml_sha256 = "0".repeat(64);
    let err = apply_plan(&tampered).unwrap_err();
    assert!(
        err.to_string().contains("expected_yaml_sha256"),
        "unexpected error: {err}"
    );
    assert_eq!(fs::read_to_string(&cfg).unwrap(), MULTI_HOST_MANIFEST);

    // Apply valid plan and confirm existing hosts + knowledge + backup are preserved.
    let receipt = apply_plan(&plan).unwrap();
    assert_eq!(receipt.action_id, "setup.tracing");
    assert!(receipt.backup_path.is_some());
    assert_ne!(receipt.new_config_digest, receipt.previous_digest);

    let updated = schema::load(&cfg).unwrap();
    assert!(updated.hosts.contains_key("local"));
    assert!(updated.hosts.contains_key("station"));
    assert_eq!(
        updated.hosts["station"].tracing_endpoint.as_deref(),
        Some("https://collector.example:4318")
    );
    assert_eq!(
        updated.knowledge.source_path.as_deref(),
        Some("~/workspace/kb")
    );
    let tracing = updated.topology.tracing.unwrap();
    assert_eq!(tracing.primary_host, "station");
    assert_eq!(tracing.port, 4318);
    assert!(tracing.export_from.contains("local"));

    // Stale plan must be rejected because fleet.yaml digest changed.
    let stale_err = apply_plan(&plan).unwrap_err();
    assert!(stale_err.to_string().contains("changed since plan"));

    // Unknown primary_host or export_from containing primary_host must fail.
    assert!(
        render_tracing_setup(
            Some(MULTI_HOST_MANIFEST),
            &TracingSetupRequest {
                primary_host: "missing-host".to_owned(),
                endpoint: None,
                enabled_agents: vec![],
                export_from: vec![],
                engine: None,
                experiment_id: None,
                retention_max_gb: None,
            },
        )
        .is_err()
    );
    assert!(
        render_tracing_setup(
            Some(MULTI_HOST_MANIFEST),
            &TracingSetupRequest {
                primary_host: "station".to_owned(),
                endpoint: None,
                enabled_agents: vec![],
                export_from: vec!["station".to_owned()],
                engine: None,
                experiment_id: None,
                retention_max_gb: None,
            },
        )
        .is_err()
    );
}

#[test]
fn schedules_presets_render_valid_yaml_and_launchd_systemd_previews() {
    let temp = TempDir::new("schedules");
    let cfg = temp.path().join("fleet.yaml");

    // Day-0 manifest (absent fleet.yaml) must seed local host, bump rung for schedules, and validate.
    let request = SchedulesSetupRequest {
        presets: vec![
            SchedulePreset::HygieneCleanup,
            SchedulePreset::BackpassReview,
            SchedulePreset::ToolDriftCheck,
        ],
        custom: vec![CustomScheduleEntry {
            id: "watch-pressure".to_owned(),
            host: "all".to_owned(),
            kind: ScheduleKindChoice::WatchResources,
            cron: None,
            interval_minutes: Some(15),
            dry_run: None,
        }],
        host: None,
        replace: false,
    };

    let plan = plan_schedules_setup(Some(&cfg), Some(temp.path()), request).unwrap();
    assert_eq!(plan.action_id, "setup.schedules");
    assert_eq!(plan.schedule_previews.len(), 4);

    let hygiene = plan
        .schedule_previews
        .iter()
        .find(|p| p.id == "hygiene-cleanup")
        .unwrap();
    assert!(
        hygiene
            .launchd_plist
            .contains("<key>Label</key><string>io.keel.hygiene-cleanup</string>")
    );
    assert!(
        hygiene
            .launchd_plist
            .contains("<key>StartCalendarInterval</key>")
    );
    assert!(hygiene.systemd_timer.contains("OnCalendar="));
    assert!(
        hygiene
            .systemd_timer
            .contains("Unit=io.keel.hygiene-cleanup.service")
    );
    assert!(hygiene.systemd_service.contains("ExecStart="));

    let watch = plan
        .schedule_previews
        .iter()
        .find(|p| p.id == "watch-pressure")
        .unwrap();
    assert_eq!(watch.cron, "*/15 * * * *");

    apply_plan(&plan).unwrap();
    let parsed = schema::load(&cfg).unwrap();
    assert_eq!(parsed.schedules.len(), 4);
    assert_eq!(parsed.rung, schema::Rung::Three);

    let state = inspect_state(Some(&cfg), Some(temp.path())).unwrap();
    assert_eq!(state.schedules.count, 4);
    assert_eq!(state.schedules.presets_configured.len(), 3);

    // Also test preview rendering directly from multi-host manifest YAML.
    let multi_yaml = render_schedules_setup(
        Some(MULTI_HOST_MANIFEST),
        &SchedulesSetupRequest {
            presets: vec![SchedulePreset::ToolDriftCheck],
            custom: vec![],
            host: Some("station".to_owned()),
            replace: false,
        },
    )
    .unwrap();
    let previews = render_schedule_previews(&multi_yaml).unwrap();
    assert_eq!(previews.len(), 1);
    assert_eq!(previews[0].host, "station");
    assert_eq!(previews[0].recommended_platform, "launchd");
}

#[test]
fn method_root_validates_paths_and_applies_cleanly() {
    let temp = TempDir::new("method-root");
    let cfg = temp.path().join("fleet.yaml");
    fs::write(&cfg, MULTI_HOST_MANIFEST).unwrap();

    // Unsafe / traversal paths must be rejected for both kit_root and skill_roots.
    for bad_path in [
        "",
        "   ",
        "../outside",
        "~/workspace/../../etc",
        "~/kit\nnewline",
        "~/$(whoami)",
        "~/${HOME}/kit",
        "~/`id`",
    ] {
        assert!(
            render_method_root_setup(
                Some(MULTI_HOST_MANIFEST),
                &MethodRootSetupRequest {
                    kit_root: Some(bad_path.to_owned()),
                    skill_roots: vec![],
                    traces_path: None,
                    playbooks_path: None,
                },
            )
            .is_err(),
            "should reject kit_root {bad_path:?}"
        );
        assert!(
            render_method_root_setup(
                Some(MULTI_HOST_MANIFEST),
                &MethodRootSetupRequest {
                    kit_root: None,
                    skill_roots: vec![bad_path.to_owned()],
                    traces_path: None,
                    playbooks_path: None,
                },
            )
            .is_err(),
            "should reject skill_roots entry {bad_path:?}"
        );
    }

    let plan = plan_method_root_setup(
        Some(&cfg),
        Some(temp.path()),
        MethodRootSetupRequest {
            kit_root: Some("~/workspace/method-kit".to_owned()),
            skill_roots: vec!["~/workspace/shared-skills".to_owned()],
            traces_path: Some("~/.keel/traces".to_owned()),
            playbooks_path: None,
        },
    )
    .unwrap();
    assert_eq!(plan.action_id, "setup.method_root");
    schema::parse(&plan.rendered_yaml).unwrap();

    apply_plan(&plan).unwrap();
    let state = inspect_state(Some(&cfg), Some(temp.path())).unwrap();
    assert!(state.method.configured);
    assert_eq!(
        state.method.kit_root.as_deref(),
        Some("~/workspace/method-kit")
    );
    assert_eq!(state.method.traces_path.as_deref(), Some("~/.keel/traces"));
}

#[test]
fn schedules_example_skips_unsupported_and_uses_target_paths() {
    let example = include_str!("../examples/fleet-v2.example.yaml");
    let baseline = render_schedule_previews(example).unwrap();
    assert!(!baseline.is_empty());
    let mixed = example.replace("knowledge:", "  - id: unsupported\n    host: all\n    kind: ci-health\n    cron: '0 2 * * *'\nknowledge:");
    let previews = render_schedule_previews(&mixed).unwrap();
    assert_eq!(previews.len(), baseline.len());
    let retro = previews
        .iter()
        .find(|preview| preview.id == "review-skills")
        .unwrap();
    assert!(retro.systemd_service.contains("/usr/local/bin/keel"));
    assert!(!retro.systemd_service.contains("--config"));
}

#[test]
fn rejects_symlinked_destination_fleet_yaml() {
    let temp = TempDir::new("symlink-fleet");
    let real_target = temp.path().join("real-fleet.yaml");
    let link_path = temp.path().join("fleet.yaml");
    fs::write(&real_target, MULTI_HOST_MANIFEST).unwrap();
    symlink(&real_target, &link_path).unwrap();

    assert!(inspect_state(Some(&link_path), Some(temp.path())).is_err());
    assert!(
        plan_tracing_setup(
            Some(&link_path),
            Some(temp.path()),
            TracingSetupRequest {
                primary_host: "local".to_owned(),
                endpoint: None,
                enabled_agents: vec![TracingAgent::Claude],
                export_from: vec![],
                engine: None,
                experiment_id: None,
                retention_max_gb: None,
            },
        )
        .is_err()
    );

    // Even if a plan was built against a regular path and then replaced by a symlink before apply,
    // apply_plan must refuse the symlink without touching the link target.
    let regular_cfg = temp.path().join("target-fleet.yaml");
    fs::write(&regular_cfg, MULTI_HOST_MANIFEST).unwrap();
    let plan = plan_tracing_setup(
        Some(&regular_cfg),
        Some(temp.path()),
        TracingSetupRequest {
            primary_host: "local".to_owned(),
            endpoint: None,
            enabled_agents: vec![TracingAgent::Antigravity],
            export_from: vec![],
            engine: None,
            experiment_id: None,
            retention_max_gb: None,
        },
    )
    .unwrap();
    fs::remove_file(&regular_cfg).unwrap();
    symlink(&real_target, &regular_cfg).unwrap();

    let err = apply_plan(&plan).unwrap_err();
    assert!(
        err.to_string().contains("symlink"),
        "expected symlink refusal, got: {err}"
    );
    assert_eq!(
        fs::read_to_string(&real_target).unwrap(),
        MULTI_HOST_MANIFEST
    );
}

#[test]
fn schedules_replace_preserves_custom_entries_and_emits_valid_commands() {
    let temp = TempDir::new("schedules-replace");
    let cfg = temp.path().join("fleet.yaml");
    fs::write(&cfg, MULTI_HOST_MANIFEST).unwrap();

    let initial = plan_schedules_setup(
        Some(&cfg),
        Some(temp.path()),
        SchedulesSetupRequest {
            presets: vec![
                SchedulePreset::HygieneCleanup,
                SchedulePreset::BackpassReview,
            ],
            custom: vec![
                CustomScheduleEntry {
                    id: "custom-backup".to_owned(),
                    host: "local".to_owned(),
                    kind: ScheduleKindChoice::StateBackup,
                    cron: Some("30 3 * * *".to_owned()),
                    interval_minutes: None,
                    dry_run: Some(true),
                },
                CustomScheduleEntry {
                    id: "custom-backpass".to_owned(),
                    host: "local".to_owned(),
                    kind: ScheduleKindChoice::Backpass,
                    cron: Some("0 5 * * *".to_owned()),
                    interval_minutes: None,
                    dry_run: Some(true),
                },
            ],
            host: Some("local".to_owned()),
            replace: false,
        },
    )
    .unwrap();
    apply_plan(&initial).unwrap();

    // Replacing presets with only HygieneCleanup must drop backpass-review while preserving custom entries.
    let replaced = plan_schedules_setup(
        Some(&cfg),
        Some(temp.path()),
        SchedulesSetupRequest {
            presets: vec![SchedulePreset::HygieneCleanup],
            custom: vec![],
            host: Some("local".to_owned()),
            replace: true,
        },
    )
    .unwrap();
    apply_plan(&replaced).unwrap();
    let loaded = schema::load(&cfg).unwrap();
    let ids: Vec<&str> = loaded.schedules.iter().map(|s| s.id.as_str()).collect();
    assert!(ids.contains(&"hygiene-cleanup"));
    assert!(ids.contains(&"custom-backup"));
    assert!(ids.contains(&"custom-backpass"));
    assert!(!ids.contains(&"backpass-review"));

    // Generated backup and backpass schedules must include valid subcommands and --config.
    let backup_preview = replaced
        .schedule_previews
        .iter()
        .find(|p| p.id == "custom-backup")
        .unwrap();
    assert!(
        backup_preview
            .systemd_service
            .contains("\"backup\" \"--config\"")
    );
    let backpass_preview = replaced
        .schedule_previews
        .iter()
        .find(|p| p.id == "custom-backpass")
        .unwrap();
    assert!(
        backpass_preview
            .systemd_service
            .contains("\"retro\" \"digest\" \"--json\"")
    );
    assert_eq!(
        backpass_preview.systemd_service.contains("--config"),
        cfg!(target_os = "linux")
    );
    assert_eq!(
        backpass_preview.launchd_plist.contains("--config"),
        cfg!(target_os = "macos")
    );
}
