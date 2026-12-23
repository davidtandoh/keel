include!("../src/main.rs");

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::process::Command as ProcessCommand;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

include!("support/fixture_disk.rs");

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "keel-spec24-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(base.join("home")).unwrap();
        fs::create_dir_all(base.join("bin")).unwrap();
        fs::create_dir_all(base.join("state")).unwrap();
        let root = base.canonicalize().unwrap();
        let home = root.join("home");
        let state = root.join("state");
        Self { root, home, state }
    }

    fn write_home(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = self.home.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, bytes).unwrap();
        path
    }

    fn write_bin(&self, name: &str, body: &str) -> PathBuf {
        let path = self.root.join("bin").join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn keel_cmd(&self) -> ProcessCommand {
        let mut cmd = ProcessCommand::new(env!("CARGO_BIN_EXE_keel"));
        let path = format!(
            "{}:{}",
            self.root.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        // Inherited variables such as Cargo's CARGO_HOME relocate caches to the host.
        cmd.current_dir(&self.root)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", path);
        cmd
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn init_repo_and_worktree(repo_dir: &Path, wt_dir: &Path, branch: &str) {
    fs::create_dir_all(repo_dir).unwrap();
    if let Some(parent) = wt_dir.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let git = |cwd: &Path, args: &[&str]| {
        let out = ProcessCommand::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out);
    };
    git(repo_dir, &["init", "-b", "main"]);
    git(repo_dir, &["config", "user.name", "Keel Test"]);
    git(repo_dir, &["config", "user.email", "keel@example.com"]);
    fs::write(repo_dir.join("README.md"), b"fixture\n").unwrap();
    git(repo_dir, &["add", "README.md"]);
    git(repo_dir, &["commit", "-m", "init"]);
    git(
        repo_dir,
        &[
            "worktree",
            "add",
            "-b",
            branch,
            wt_dir.to_str().unwrap(),
            "main",
        ],
    );
}

#[test]
fn quota_cli_probe_preserves_tmpdir_and_parses_agy_windows_via_provider_fallback() {
    let fixture = Fixture::new("quota-agy");
    let tmp_log = fixture.root.join("tmpdir.log");
    fixture.write_bin(
        "quota-axi",
        &format!(
            r#"#!/bin/sh
printf '%s\n' "${{TMPDIR:-unset}}" >> {}
if [ "${{TMPDIR:-}}" = "/dev/null" ]; then
  exit 2
fi
case "$*" in
  *"--provider agy"*)
    printf '%s\n' '{{"providers":[{{"provider":"agy","status":"ok","windows":[{{"id":"gemini_5h","percentRemaining":81}},{{"id":"gemini_weekly","percentRemaining":63}},{{"id":"claude_gpt_5h","percentRemaining":92}},{{"id":"claude_gpt_weekly","percentRemaining":44}}]}}]}}'
    ;;
  *)
    printf '%s\n' '{{"providers":[{{"provider":"agy","status":"ok","windows":[{{"id":"model_placeholder_1","percentRemaining":100}}]}}]}}'
    ;;
esac
"#,
            tmp_log.display()
        ),
    );
    let out = fixture
        .keel_cmd()
        .env("KEEL_QUOTA_PROBE_MODE", "cli_only")
        .env("KEEL_QUOTA_CMD", "quota-axi")
        .args(["advise", "--operator-evidence", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let advise: Value = serde_json::from_slice(&out.stdout).unwrap();
    let summary = &advise["fleet_health"]["quota"];
    let logged = fs::read_to_string(&tmp_log).unwrap();
    assert!(!logged.lines().any(|line| line == "/dev/null"), "{logged}");

    let agy = summary["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["provider"] == "agy")
        .unwrap();
    assert_eq!(agy["status"], "ok");
    assert_eq!(agy["remaining_percent"], 44);
    let windows: Vec<(&str, u64)> = agy["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| {
            (
                w["id"].as_str().unwrap(),
                w["remaining_percent"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        windows,
        vec![
            ("gemini_5h", 81),
            ("gemini_weekly", 63),
            ("claude_gpt_5h", 92),
            ("claude_gpt_weekly", 44),
        ]
    );
}

#[test]
fn accounts_do_not_flag_trace_aligned_false_when_tracing_unconfigured_or_host_unreachable() {
    let fixture = Fixture::new("trace-align");
    fixture.write_bin(
        "quota-axi",
        r#"#!/bin/sh
printf '%s\n' '{"providers":[{"provider":"claude","state":{"status":"fresh","stale":false},"windows":[{"id":"five_hour","percentRemaining":88}]}]}'
"#,
    );
    fixture.write_bin("ssh", "#!/bin/sh\nexit 1\n");
    fixture.write_home(".claude-work/CLAUDE.md", b"local notes");
    fixture.write_home(".claude-work/settings.json", b"{}");

    let manifest_unconfigured = fixture.root.join("fleet-no-tracing.yaml");
    fs::write(
        &manifest_unconfigured,
        "schema_version: '2'\nrung: 3\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n  offline: {profile: linux-worker, connection: {kind: ssh, identity: offline.example}}\nagent_profiles:\n  - {id: work, harness: claude, label: Work, config_dir: '~/.claude-work'}\n",
    )
    .unwrap();
    let out = fixture
        .keel_cmd()
        .args([
            "accounts",
            "--config",
            manifest_unconfigured.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = report["profiles"].as_array().unwrap();
    let local_row = rows.iter().find(|r| r["host"] == "local").unwrap();
    assert_eq!(local_row["auth_state"], "signed_in");
    assert_eq!(local_row["trace_aligned"], true);
    assert_eq!(local_row["needs_attention"], false);

    let offline_row = rows.iter().find(|r| r["host"] == "offline").unwrap();
    assert_eq!(offline_row["auth_state"], "unavailable");
    assert_eq!(offline_row["trace_aligned"], true);
    assert_eq!(offline_row["needs_attention"], true);

    let manifest_with_tracing = fixture.root.join("fleet-tracing.yaml");
    fs::write(
        &manifest_with_tracing,
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\ntopology:\n  tracing: {primary_host: local, port: 5000, bind_mode: loopback}\nagent_profiles:\n  - {id: work, harness: claude, label: Work, config_dir: '~/.claude-work'}\n",
    )
    .unwrap();
    let out_traced = fixture
        .keel_cmd()
        .args([
            "accounts",
            "--config",
            manifest_with_tracing.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out_traced.status.success());
    let traced_report: Value = serde_json::from_slice(&out_traced.stdout).unwrap();
    let traced_row = &traced_report["profiles"][0];
    assert_eq!(traced_row["trace_aligned"], false);
    assert_eq!(traced_row["needs_attention"], true);
}

#[test]
fn decisions_why_precedence_and_action_bindings_match_spec24() {
    let profile = |id: &str, auth_state: &str, pak_drifted: bool, trace_aligned: bool| {
        accounts::ProfileCheck {
            host: "local".into(),
            id: id.into(),
            harness: "claude".into(),
            label: format!("Profile {id}"),
            config_dir: Some(format!("~/.claude-{id}")),
            exists: auth_state != "missing_profile",
            rules_md_count: 1,
            instruction_bytes: 512,
            trace_aligned,
            alternate_dirs: Vec::new(),
            path_drift: false,
            pak_drifted,
            auth_state: auth_state.into(),
            remaining_percent: None,
            windows: Vec::new(),
            floor_untrusted: auth_state == "stale",
            needs_attention: true,
            recovery_command: None,
            remediation: None,
        }
    };
    let acc = accounts::Report {
        generated_utc: "2026-12-15T00:00:00Z".into(),
        summary: accounts::Summary::default(),
        profiles: vec![
            profile("locked", "keychain_locked", true, false),
            profile("signin", "sign_in_required", true, false),
            profile("refresh", "expired_refreshable", true, false),
            profile("pak", "signed_in", true, false),
            profile("trace", "signed_in", false, false),
        ],
        hosts: vec![accounts::HostCheck {
            host: "local".into(),
            reachable: true,
        }],
    };
    let mut rep = decisions::Report {
        generated_utc: "2026-12-15T00:00:00Z".into(),
        total: 0,
        urgent: 0,
        warnings: 0,
        items: Vec::new(),
        mcp_pending: Some(0),
        attention_budget: Value::Null,
        pressure_coverage: Vec::new(),
        account_evidence: "unavailable",
        coordinator_evidence: "unavailable",
    };
    decisions::add_operator_evidence(&mut rep, Some(&acc), None);

    let find = |id: &str| {
        rep.items
            .iter()
            .find(|item| item.id == format!("account:local:{id}"))
            .unwrap()
    };
    let locked = find("locked");
    assert_eq!(
        locked.why,
        "Profile sign-in is locked behind macOS Keychain — unlock or allow keychain access."
    );
    assert_eq!(locked.action_id.as_deref(), Some("account.guided_auth"));
    assert_eq!(locked.action_params["profile_id"], "locked");
    assert_eq!(locked.action_params["provider"], "claude");

    let signin = find("signin");
    assert!(signin.why.contains("sign-in is required"));
    assert_eq!(signin.action_id.as_deref(), Some("account.guided_auth"));

    let refresh = find("refresh");
    assert!(refresh.why.contains("OAuth token needs refresh"));
    assert_eq!(refresh.action_id.as_deref(), Some("account.refresh_token"));
    assert_eq!(refresh.action_params["config_dir"], "~/.claude-refresh");

    let pak = find("pak");
    assert_eq!(pak.why, "Method instructions are missing or drifted.");
    assert_eq!(pak.action_id.as_deref(), Some("fleet.sync_preview"));

    let trace = find("trace");
    assert_eq!(trace.why, "Tracing configuration is not aligned.");

    let policy = keel::schema::Resources::default();
    let cold_metrics = probe::Metrics {
        swap_used_bytes: Some(2 * keel::schema::GIB),
        swap_attribution: Some(probe::SwapAttribution {
            cause: "cold_process_swap",
            summary: "Low active pressure; sampled holders: Browser (PID 100, 1.50 GiB)".into(),
            psi_some_avg10: None,
            memory_free_percent: Some(60),
            shmem_bytes: None,
            tmpfs_tmp_bytes: None,
            process_swap_bytes: None,
            compressor_stored_bytes: Some(2 * keel::schema::GIB),
            top_processes: vec![probe::SwapProcess {
                pid: 100,
                command: "Browser".into(),
                bytes: 1536 * keel::schema::MIB,
            }],
        }),
        ..probe::Metrics::default()
    };
    let mut reclaim_map = std::collections::BTreeMap::new();
    reclaim_map.insert("local".to_owned(), 4096_u64);
    let with_reclaim = decisions::host_pressure_items_with_reclaim(
        &[("local", &cold_metrics, &policy)],
        None,
        &reclaim_map,
    );
    assert_eq!(
        with_reclaim[0].action_id.as_deref(),
        Some("housekeep.safe_reclaim")
    );
    assert!(
        !with_reclaim[0]
            .command_hint
            .as_deref()
            .unwrap()
            .contains('`')
    );

    let without_reclaim = decisions::host_pressure_items_with_reclaim(
        &[("local", &cold_metrics, &policy)],
        None,
        &std::collections::BTreeMap::new(),
    );
    assert_eq!(
        without_reclaim[0].action_id.as_deref(),
        Some("host.tune_resources")
    );
    assert!(
        !without_reclaim[0]
            .command_hint
            .as_deref()
            .unwrap()
            .contains('`')
    );
}

#[test]
fn housekeep_unifies_dev_cache_broken_worktree_and_dead_codex_projects() {
    let fixture = Fixture::new("unified-reclaim");
    fixture.write_home(".npm/_cacache/pkg.bin", &vec![b'a'; 4096]);
    fixture.write_home(".cache/uv/wheel.bin", &vec![b'b'; 2048]);

    let clean_wt = fixture.home.join("pool/clean-wt");
    init_repo_and_worktree(&fixture.root.join("origin-clean"), &clean_wt, "wt-clean");

    let broken_wt = fixture.home.join("pool/broken-wt");
    fs::create_dir_all(&broken_wt).unwrap();
    fs::write(
        broken_wt.join(".git"),
        format!(
            "gitdir: {}\n",
            fixture
                .root
                .join("deleted-repo/.git/worktrees/broken-wt")
                .display()
        ),
    )
    .unwrap();
    fs::write(broken_wt.join("artifact.bin"), vec![b'z'; 1024]).unwrap();
    fs::write(broken_wt.join("draft.md"), b"uncommitted draft\n").unwrap();

    let live_proj = fixture.root.join("live-project");
    fs::create_dir_all(&live_proj).unwrap();
    let dead_proj = fixture.root.join("missing-project");
    let codex_cfg = fixture.write_home(
        ".codex/config.toml",
        format!(
            "model = \"gpt-5\"\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
            live_proj.display(),
            dead_proj.display(),
        )
        .as_bytes(),
    );

    let root_str = fixture.home.to_str().unwrap().to_owned();
    let state_str = fixture.state.to_str().unwrap().to_owned();
    let preview_out = fixture
        .keel_cmd()
        .args([
            "housekeep",
            "--root",
            &root_str,
            "--state-dir",
            &state_str,
            "--worktree-root",
            "~/pool",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(preview_out.status.success());
    let preview: Value = serde_json::from_slice(&preview_out.stdout).unwrap();
    let candidates = preview["candidates"].as_array().unwrap();
    assert!(!candidates.iter().any(|c| {
        c["path"] == broken_wt.to_str().unwrap() && c["action"] == "tier1_safe_reclaim"
    }));
    assert!(
        candidates.iter().any(|c| {
            c["path"] == broken_wt.to_str().unwrap() && c["action"] == "tier2_propose"
        })
    );
    assert!(
        preview["tier2_proposals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["category"] == "uncertain_git_status"
                && p["requires_owner_approval"] == true
                && p["automatic_execution_allowed"] == false)
    );
    assert!(candidates.iter().any(|c| {
        c["category"] == "dead_codex_projects" && c["path"] == dead_proj.to_str().unwrap()
    }));
    assert!(preview["estimated_reclaimable_bytes"].as_u64().unwrap() >= 6144);

    // Apply Tier 1 safe reclaim: caches removed; dead_proj pruned; clean_wt kept for approval;
    // broken_wt (with draft.md) refused and preserved; live_proj kept.
    let apply_out = fixture
        .keel_cmd()
        .args([
            "housekeep",
            "--root",
            &root_str,
            "--state-dir",
            &state_str,
            "--apply",
            "--tier",
            "safe",
            "--worktree-root",
            "~/pool",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(apply_out.status.success());
    let applied: Value = serde_json::from_slice(&apply_out.stdout).unwrap();
    assert!(applied["reclaimed_bytes"].as_u64().unwrap() >= 6144);
    assert!(
        applied["refusals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["path"] == broken_wt.to_str().unwrap()
                && r["reason"] == "git_status_uncertain")
    );
    assert!(!fixture.home.join(".npm/_cacache").exists());
    assert!(!fixture.home.join(".cache/uv").exists());
    assert!(clean_wt.exists());
    assert_eq!(
        applied["worktree_buckets"]["merged_clean"][0]["path"],
        clean_wt.to_str().unwrap()
    );
    assert!(broken_wt.exists());
    assert_eq!(
        fs::read_to_string(broken_wt.join("draft.md")).unwrap(),
        "uncommitted draft\n"
    );
    let updated_codex = fs::read_to_string(&codex_cfg).unwrap();
    assert!(updated_codex.contains(live_proj.to_str().unwrap()));
    assert!(!updated_codex.contains(dead_proj.to_str().unwrap()));
    assert!(fixture.home.join(".codex/config.toml.bak").is_file());
}

#[test]
fn remote_housekeep_over_ssh_and_tune_resources_roundtrip() {
    let fixture = Fixture::new("remote-tune");
    fixture.write_bin(
        "ssh",
        r#"#!/bin/sh
for arg in "$@"; do remote=$arg; done
case "$remote" in
  *"housekeep"*)
    printf '%s\n' '{"mode":"dry_run","tier":"observe","coverage":"complete","elapsed_ms":12,"estimated_reclaimable_bytes":9000,"reclaimed_bytes":0,"pressure_cause":"normal","categories":[],"candidates":[],"refusals":[],"tier2_proposals":[]}'
    ;;
  *)
    exit 1
    ;;
esac
"#,
    );
    let fleet_path = fixture.root.join("fleet.yaml");
    fs::write(
        &fleet_path,
        "schema_version: '2'\nrung: 3\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n  worker: {profile: linux-worker, connection: {kind: ssh, identity: worker.example}}\n",
    )
    .unwrap();
    let out = fixture
        .keel_cmd()
        .args([
            "housekeep",
            "--config",
            fleet_path.to_str().unwrap(),
            "--host",
            "worker",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let fleet_report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(fleet_report["total_estimated_reclaimable_bytes"], 9000);
    assert_eq!(fleet_report["hosts"][0]["host_id"], "worker");
    assert_eq!(fleet_report["hosts"][0]["status"], "ok");

    // Verify invalid threshold fails schema validation in preview_tune_resources
    assert!(
        housekeep::preview_tune_resources(
            &fleet_path,
            &housekeep::TuneResourcesRequest {
                host_id: "local".into(),
                cold_swap_ceiling_mb: Some(512), // below default max_swap_mb (1024)
                yellow_max_background_workers: None,
            },
        )
        .is_err()
    );

    let plan = housekeep::preview_tune_resources(
        &fleet_path,
        &housekeep::TuneResourcesRequest {
            host_id: "local".into(),
            cold_swap_ceiling_mb: Some(4096),
            yellow_max_background_workers: Some(1),
        },
    )
    .unwrap();
    let receipt = housekeep::apply_tune_resources(&plan).unwrap();
    assert_eq!(receipt.status, "applied");
    assert_eq!(receipt.cold_swap_ceiling_mb, Some(4096));
    assert_eq!(receipt.yellow_max_background_workers, 1);
    assert!(fixture.root.join("fleet.yaml.bak").is_file());
    // Re-applying stale plan must fail closed on prior_config_sha256 mismatch
    assert!(housekeep::apply_tune_resources(&plan).is_err());
}

#[test]
fn housekeep_reclaim_python_revalidates_active_leases_and_dirty_worktrees() {
    let fixture = Fixture::new("reclaim-py");
    let wt = fixture.home.join("pool/leased-wt");
    init_repo_and_worktree(&fixture.root.join("origin-lease"), &wt, "wt-leased");
    let leases_dir = fixture.state.join("worktrees/.leases");
    fs::create_dir_all(&leases_dir).unwrap();
    fs::write(
        leases_dir.join("active.json"),
        serde_json::to_vec(&serde_json::json!({ "path": wt })).unwrap(),
    )
    .unwrap();

    let policy = serde_json::json!({
        "kind": "clean_worktree",
        "state_dir": fixture.state.to_str().unwrap(),
        "lease_dirs": [leases_dir.to_str().unwrap()],
    })
    .to_string();
    let py = ProcessCommand::new("python3")
        .args([
            "-IBS",
            "-c",
            include_str!("../src/housekeep_reclaim.py"),
            fixture.home.to_str().unwrap(),
            wt.to_str().unwrap(),
            "4096",
            "6",
            "apply",
            &policy,
        ])
        .output()
        .unwrap();
    assert!(!py.status.success());
    assert!(wt.exists());

    // Broken worktree with uncertain git status must also be refused by housekeep_reclaim.py.
    let broken_wt = fixture.home.join("pool/broken-wt");
    fs::create_dir_all(&broken_wt).unwrap();
    fs::write(
        broken_wt.join(".git"),
        format!(
            "gitdir: {}\n",
            fixture
                .root
                .join("missing-origin/.git/worktrees/broken-wt")
                .display()
        ),
    )
    .unwrap();
    fs::write(broken_wt.join("draft.md"), b"important draft\n").unwrap();
    let broken_policy = serde_json::json!({
        "kind": "broken_worktree",
        "state_dir": fixture.state.to_str().unwrap(),
        "lease_dirs": [leases_dir.to_str().unwrap()],
    })
    .to_string();
    let py_broken = ProcessCommand::new("python3")
        .args([
            "-IBS",
            "-c",
            include_str!("../src/housekeep_reclaim.py"),
            fixture.home.to_str().unwrap(),
            broken_wt.to_str().unwrap(),
            "4096",
            "6",
            "apply",
            &broken_policy,
        ])
        .output()
        .unwrap();
    assert!(!py_broken.status.success());
    assert!(broken_wt.join("draft.md").is_file());
}

#[test]
fn inspect_and_housekeep_align_reclaimable_bytes_and_accounts_include_auth_state() {
    let fixture = Fixture::new("parity-auth");
    confine_disk_probes(&fixture.root.join("bin"));
    fixture.write_home(".npm/_cacache/a.bin", b"1");
    fixture.write_home(".npm/_logs/2026.log", b"1234567890");
    fixture.write_home(".cache/uv/wheel.whl", b"12345");

    let root_str = fixture.home.to_str().unwrap().to_owned();
    let state_str = fixture.state.to_str().unwrap().to_owned();
    let hk_out = fixture
        .keel_cmd()
        .args([
            "housekeep",
            "--root",
            &root_str,
            "--state-dir",
            &state_str,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(hk_out.status.success());
    let hk: Value = serde_json::from_slice(&hk_out.stdout).unwrap();

    let inspect_out = fixture
        .keel_cmd()
        .args(["inspect", "--json"])
        .output()
        .unwrap();
    assert!(inspect_out.status.success());
    let inspect_json: Value = serde_json::from_slice(&inspect_out.stdout).unwrap();
    let inspect_bytes = inspect_json["hosts"][0]["data"]["estimated_reclaimable_bytes"]
        .as_u64()
        .unwrap();
    let hk_bytes = hk["estimated_reclaimable_bytes"].as_u64().unwrap();
    assert_eq!(inspect_bytes, 16);
    assert_eq!(hk_bytes, 16);

    // Guided account remediation must forward auth_state in action_params.
    let profile = accounts::ProfileCheck {
        host: "local".into(),
        id: "locked".into(),
        harness: "claude".into(),
        label: "Locked".into(),
        config_dir: Some("~/.claude-locked".into()),
        exists: true,
        rules_md_count: 1,
        instruction_bytes: 64,
        trace_aligned: true,
        alternate_dirs: Vec::new(),
        path_drift: false,
        pak_drifted: false,
        auth_state: "keychain_locked".into(),
        remaining_percent: None,
        windows: Vec::new(),
        floor_untrusted: false,
        needs_attention: true,
        recovery_command: None,
        remediation: None,
    };
    let params = accounts::action_params_for_profile(&profile);
    assert_eq!(params["auth_state"], "keychain_locked");
    let rem = accounts::remediation_for_profile(&profile).unwrap();
    assert_eq!(rem.action_id, "account.guided_auth");
    assert_eq!(rem.action_params["auth_state"], "keychain_locked");
    let plan = actions::plan_action(
        None,
        actions::Request {
            action_id: rem.action_id,
            params: rem.action_params,
        },
        &fixture.state,
    )
    .unwrap();
    let receipt = actions::confirm_action(&plan.plan_id, &fixture.state).unwrap();
    assert_eq!(receipt.status, "succeeded");
    assert!(receipt.output_preview.contains("Keychain Access"));
}
