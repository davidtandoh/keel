#![cfg(feature = "ui")]
#![allow(dead_code)]

use std::path::Path;

include!("support/interactive.rs");

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out);
    };
    run(&["init", "--quiet", "--template=", "--initial-branch=main"]);
    run(&["config", "user.name", "Keel Test"]);
    run(&["config", "user.email", "keel@example.com"]);
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"sample\"\n").unwrap();
    run(&["add", "Cargo.toml"]);
    run(&["commit", "--quiet", "-m", "init"]);
}

#[test]
fn spec39_doctor_and_catalog_metadata() {
    let fixture = Fixture::new();
    let (mut child, addr) = fixture.ui(&[], None);
    let host = local(addr);

    let doctor = request(addr, "GET", "/api/doctor", &host, &[], None);
    assert_eq!(doctor.code, 200);
    assert!(doctor.body["checks"].is_array());
    assert!(matches!(
        doctor.body["outcome"].as_str(),
        Some("pass" | "warn" | "fail")
    ));
    let post_doctor = request(addr, "POST", "/api/doctor", &host, &[], Some(&json!({})));
    assert_eq!(post_doctor.code, 405);

    let catalog = request(addr, "GET", "/api/actions", &host, &[], None);
    assert_eq!(catalog.code, 200);
    let actions = catalog.body.as_array().unwrap();
    for required in ["fleet.init", "catalog.init", "tracing.auth_init"] {
        let entry = actions
            .iter()
            .find(|item| item["action_id"] == required)
            .unwrap_or_else(|| panic!("missing {required}"));
        assert_eq!(entry["tier"], "preview");
        assert!(
            entry["confirm_label"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn spec39_fleet_init_plans_creates_0600_config_and_refuses_overwrite() {
    let fixture = Fixture::new();
    let xdg = fixture.root.join("xdg");
    fs::create_dir_all(&xdg).unwrap();
    fs::set_permissions(&xdg, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&fixture.root, fs::Permissions::from_mode(0o700)).unwrap();

    let mut cmd = fixture.command();
    cmd.env("XDG_CONFIG_HOME", &xdg);
    let (mut child, addr) = Fixture::start_ui(cmd, &[]);
    let csrf = token(addr);

    let plan = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({"action_id": "fleet.init", "params": {"profile": "laptop"}}),
    );
    assert_eq!(plan.code, 200, "plan failed: {:?}", plan.body);
    assert_eq!(plan.body["tier"], "preview");
    assert_eq!(plan.body["confirm_label"], "Create fleet config");
    assert!(
        plan.body["preview"]["rendered_yaml"]
            .as_str()
            .is_some_and(|s| s.contains("schema_version"))
    );
    let target = xdg.join("keel/fleet.yaml");
    assert!(!target.exists(), "preview must not create fleet.yaml");

    let confirm = local_post(
        addr,
        "/api/actions/confirm",
        &csrf,
        &json!({"plan_id": plan.body["plan_id"]}),
    );
    assert_eq!(confirm.code, 200, "confirm failed: {:?}", confirm.body);
    assert_eq!(confirm.body["status"], "succeeded");
    assert!(target.exists(), "confirm must create fleet.yaml");
    let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    // Second plan must fail closed because fleet.yaml already exists.
    let second = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({"action_id": "fleet.init", "params": {"profile": "laptop"}}),
    );
    assert_eq!(second.code, 400);
    assert!(
        second.body["error"]
            .as_str()
            .is_some_and(|s| s.contains("already exists"))
    );

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn spec39_catalog_init_creates_descriptor_and_blocks_traversal_and_overwrite() {
    let fixture = Fixture::new();
    let repo = fixture.root.join("workspace/sample-app");
    init_git_repo(&repo);

    let (mut child, addr) = fixture.ui(&[], None);
    let csrf = token(addr);

    // Path traversal must be rejected.
    let bad = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({"action_id": "catalog.init", "params": {"project": "../escape"}}),
    );
    assert_eq!(bad.code, 400);

    // Valid project plans cleanly without writing yet.
    let plan = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({"action_id": "catalog.init", "params": {"project": "sample-app", "lifecycle": "experimental"}}),
    );
    assert_eq!(plan.code, 200, "plan failed: {:?}", plan.body);
    assert_eq!(plan.body["tier"], "preview");
    assert_eq!(plan.body["confirm_label"], "Create catalog entry");
    assert_eq!(plan.body["preview"]["stack"], "rust");
    assert!(!repo.join("catalog-info.yaml").exists());

    // Confirm creates catalog-info.yaml.
    let confirm = local_post(
        addr,
        "/api/actions/confirm",
        &csrf,
        &json!({"plan_id": plan.body["plan_id"]}),
    );
    assert_eq!(confirm.code, 200, "confirm failed: {:?}", confirm.body);
    assert_eq!(confirm.body["status"], "succeeded");
    let created = fs::read_to_string(repo.join("catalog-info.yaml")).unwrap();
    assert!(created.contains("sample-app"));

    // Second plan fails closed because catalog-info.yaml exists.
    let second = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({"action_id": "catalog.init", "params": {"project": "sample-app"}}),
    );
    assert_eq!(second.code, 400);

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn spec39_tracing_auth_init_guides_safely_without_tty_or_secrets() {
    let fixture = Fixture::new();
    let cfg = fixture.root.join("fleet.yaml");
    fs::write(
        &cfg,
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\ntopology:\n  tracing: {primary_host: local, bind_mode: loopback, port: 5000}\n",
    )
    .unwrap();
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();

    let mut cmd = fixture.command();
    cmd.env_remove("KEEL_MLFLOW_ADMIN_PASSWORD")
        .env_remove("KEEL_MLFLOW_INIT_PASSWORD");
    let (mut child, addr) = Fixture::start_ui(cmd, &["--config", cfg.to_str().unwrap()]);
    let csrf = token(addr);

    let plan = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({"action_id": "tracing.auth_init", "params": {"username": "keel-reader", "provision": true}}),
    );
    assert_eq!(plan.code, 200, "plan failed: {:?}", plan.body);
    assert_eq!(plan.body["tier"], "preview");
    assert_eq!(plan.body["confirm_label"], "Set up trace sign-in");
    assert_eq!(plan.body["preview"]["env_ready"], false);

    let confirm = local_post(
        addr,
        "/api/actions/confirm",
        &csrf,
        &json!({"plan_id": plan.body["plan_id"]}),
    );
    assert_eq!(confirm.code, 200, "confirm failed: {:?}", confirm.body);
    assert_eq!(confirm.body["status"], "succeeded");
    let output = confirm.body["output_preview"].as_str().unwrap();
    assert!(output.contains("\"status\":\"guided\""));
    assert!(output.contains("keel tracing auth init"));

    let _ = child.kill();
    let _ = child.wait();
}
