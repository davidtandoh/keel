use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "keel-v4-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        fs::create_dir(dir.join("bin")).unwrap();
        fs::create_dir(dir.join(".claude-test")).unwrap();
        fs::create_dir(dir.join(".codex-test")).unwrap();
        fs::write(dir.join("fleet.yaml"), "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}, resources: {min_free_disk_gb: 20, red_free_disk_gb: 1, max_swap_mb: 65535, max_ram_used_percent: 90, red_ram_used_percent: 99, max_concurrent_workers: 64}}\nagent_profiles:\n  - {id: claude-test, harness: claude, label: Claude Test, config_dir: '~/.claude-test'}\n  - {id: codex-test, harness: codex, label: Codex Test, config_dir: '~/.codex-test'}\n").unwrap();
        let quota = dir.join("bin/quota-axi");
        fs::write(&quota, "#!/bin/sh\nprintf '{\"providers\":[{\"provider\":\"%s\",\"state\":{\"status\":\"fresh\"},\"windows\":[{\"percentRemaining\":80}]}]}\\n' \"$2\"\n").unwrap();
        fs::set_permissions(quota, fs::Permissions::from_mode(0o755)).unwrap();
        // Route against fixed host evidence even on a loaded developer machine.
        let fixture = Self(dir);
        fixture.script(
            "bin/sh",
            r#"case "${2:-}" in
*active_workers*) cat "$HOME/metrics" ;;
*) exec /bin/sh "$@" ;;
esac"#,
        );
        fixture.metrics(0, Some(0));
        fixture
    }
    fn metrics(&self, swap: u64, workers: Option<u32>) {
        let count = workers.map_or_else(String::new, |n| format!("active_workers\t{n}\n"));
        fs::write(self.0.join("metrics"), format!("hostname\tfixture\nos\tLinux\narch\tx86_64\nram_total_bytes\t17179869184\nram_used_bytes\t8589934592\nfree_disk_bytes\t1073741824000\nload_1m\t0.1\ncpu_cores\t8\nswap_used_bytes\t{swap}\n{count}")).unwrap();
    }
    fn cmd(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("KEEL_TEST_HOME", &self.0)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.0.join("bin").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .output()
            .unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        let output = self.cmd(args);
        assert!(
            output.status.success(),
            "stdout: {} stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
    fn repo(&self) -> PathBuf {
        let repo = self.0.join("repo");
        fs::create_dir(&repo).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Test"],
            vec!["config", "user.email", "test@localhost"],
        ] {
            let output = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(output.status.success());
        }
        fs::write(repo.join("initial.txt"), "base\n").unwrap();
        for args in [vec!["add", "initial.txt"], vec!["commit", "-qm", "Initial"]] {
            let output = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(output.status.success());
        }
        repo
    }
    fn start(&self, name: &str, repo: &Path) {
        self.json(&[
            "loop",
            "start",
            name,
            "--repo",
            repo.to_str().unwrap(),
            "--charter",
            "Build bounded increments",
            "--quota-floor",
            "10",
            "--max-iterations",
            "3",
            "--json",
        ]);
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn fleet_deploy_self_dry_run_and_apply_verifies_sha256_and_refuses_symlinks() {
    let fixture = Fixture::new();
    let binary = fixture.script("source-keel", "printf 'keel 0.1.0\\n'");
    let install = fixture.0.join("install");
    let args = [
        "fleet",
        "deploy-self",
        "--config",
        "fleet.yaml",
        "--binary",
        binary.to_str().unwrap(),
        "--install-dir",
        install.to_str().unwrap(),
        "--json",
    ];
    let plan = fixture.json(&args);
    assert_eq!(plan["status"], "planned");
    assert_eq!(plan["hosts"][0]["strategy"], "copy_verified_binary");
    assert!(!install.exists());
    let applied = fixture.json(&[&args[..], &["--apply"]].concat());
    assert_eq!(applied["status"], "applied");
    assert_eq!(
        fs::read(install.join("keel")).unwrap(),
        fs::read(&binary).unwrap()
    );
    let output = Command::new("shasum")
        .args(["-a", "256"])
        .arg(install.join("keel"))
        .output()
        .unwrap();
    let digest = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        applied["hosts"][0]["after_sha256"],
        digest.split_whitespace().next().unwrap()
    );
    assert!(Path::new(applied["receipt_path"].as_str().unwrap()).is_file());
    fs::remove_file(install.join("keel")).unwrap();
    symlink(&binary, install.join("keel")).unwrap();
    assert!(
        !fixture
            .cmd(&[&args[..], &["--apply"]].concat())
            .status
            .success()
    );
    fs::remove_file(install.join("keel")).unwrap();
    fs::remove_dir(&install).unwrap();
    symlink(&fixture.0, &install).unwrap();
    assert!(!fixture.cmd(&args).status.success());
}

#[test]
fn loop_run_executes_bounded_ticks_with_opposite_vendor_reviewer_verdict() {
    let fixture = Fixture::new();
    let repo = fixture.repo();
    fixture.start("sample", &repo);
    let preview = fixture.json(&[
        "loop",
        "run",
        "--config",
        "fleet.yaml",
        "--milestone",
        "sample",
        "--json",
    ]);
    assert_eq!(preview["status"], "planned");
    assert_eq!(preview["current_iteration"], 1);
    assert_eq!(preview["would_execute"], true);
    let coder = fixture.script(
        "coder",
        "printf '%s\\n' \"$KEEL_LOOP_ITERATION\" >> increment.txt",
    );
    let reviewer = fixture.script(
        "reviewer",
        "printf '{\"verdict\":\"pass\",\"blockers\":[],\"summary\":\"ok\"}\\n'",
    );
    let result = fixture.json(&[
        "loop",
        "run",
        "--config",
        "fleet.yaml",
        "--milestone",
        "sample",
        "--max-ticks",
        "2",
        "--coder-cmd",
        coder.to_str().unwrap(),
        "--reviewer-cmd",
        reviewer.to_str().unwrap(),
        "--apply",
        "--json",
    ]);
    assert_eq!(result["ticks_executed"], 2);
    assert_eq!(result["final_state"]["completed_iterations"], 2);
    assert!(Path::new(result["receipt_path"].as_str().unwrap()).is_file());
    assert!(
        fixture
            .0
            .join(".keel/milestones/sample/events.jsonl")
            .is_file()
    );
    let head = Command::new("git")
        .args([
            "-C",
            repo.to_str().unwrap(),
            "rev-parse",
            "keel/milestone/sample",
        ])
        .output()
        .unwrap();
    assert!(head.status.success());
}

#[test]
fn loop_run_halts_on_reviewer_three_strikes_and_never_exceeds_max_ticks() {
    let fixture = Fixture::new();
    let repo = fixture.repo();
    fixture.start("strikes", &repo);
    let coder = fixture.script("coder", "printf 'change\\n' >> increment.txt");
    let reviewer = fixture.script("reviewer", "printf '%s\\n' '{\"verdict\":\"fail\",\"blockers\":[\"missing regression test\"],\"summary\":\"blocked\"}'");
    let result = fixture.json(&[
        "loop",
        "run",
        "--config",
        "fleet.yaml",
        "--milestone",
        "strikes",
        "--max-ticks",
        "5",
        "--coder-cmd",
        coder.to_str().unwrap(),
        "--reviewer-cmd",
        reviewer.to_str().unwrap(),
        "--apply",
        "--json",
    ]);
    assert_eq!(result["ticks_executed"], 3);
    assert_eq!(result["halt_reason"], "circuit_breaker");
    assert_eq!(result["final_state"]["phase"]["kind"], "awaiting_human");
    assert_eq!(
        result["final_state"]["phase"]["category"],
        "circuit_breaker"
    );
    assert_eq!(result["final_state"]["completed_iterations"], 0);
    assert_eq!(json!(result["ticks_executed"].as_u64().unwrap() <= 5), true);
}

#[test]
fn loop_run_halts_before_mutation_when_quota_is_below_floor() {
    let fixture = Fixture::new();
    let repo = fixture.repo();
    fixture.start("low-quota", &repo);
    let quota = fixture.0.join("bin/quota-axi");
    fs::write(&quota, "#!/bin/sh\nprintf '{\"providers\":[{\"provider\":\"%s\",\"state\":{\"status\":\"fresh\"},\"windows\":[{\"percentRemaining\":5}]}]}\\n' \"$2\"\n").unwrap();
    fs::set_permissions(&quota, fs::Permissions::from_mode(0o755)).unwrap();
    let preview = fixture.json(&[
        "loop",
        "run",
        "--config",
        "fleet.yaml",
        "--milestone",
        "low-quota",
        "--json",
    ]);
    assert_eq!(preview["would_execute"], false);
    assert_eq!(preview["halt_reason"], "no_eligible_host");
    let coder = fixture.script("coder", "printf 'change\\n' >> increment.txt");
    let reviewer = fixture.script(
        "reviewer",
        "printf '%s\\n' '{\"verdict\":\"pass\",\"blockers\":[],\"summary\":\"ok\"}'",
    );
    let report = fixture.json(&[
        "loop",
        "run",
        "--config",
        "fleet.yaml",
        "--milestone",
        "low-quota",
        "--coder-cmd",
        coder.to_str().unwrap(),
        "--reviewer-cmd",
        reviewer.to_str().unwrap(),
        "--apply",
        "--json",
    ]);
    assert_eq!(report["ticks_executed"], 0);
    assert_eq!(report["halt_reason"], "no_eligible_host");
    assert_eq!(report["final_state"]["revision"], 0);
}

#[test]
fn milestone_rechecks_advisory_selection_before_creating_worktrees_or_running_commands() {
    let f = Fixture::new();
    let repo = f.repo();
    f.start("admission", &repo);
    let args = [
        "loop",
        "run",
        "--config",
        "fleet.yaml",
        "--milestone",
        "admission",
        "--host",
        "local",
        "--json",
    ];
    let plan = f.json(&args);
    assert_eq!(plan["would_execute"], true);
    assert_eq!(plan["selected_host"], "local");

    let milestone = f.0.join(".keel/milestones/admission");
    for (swap, workers) in [(65535 * 1024 * 1024_u64 + 1, Some(0)), (0, None)] {
        f.metrics(swap, workers);
        let result = f.json(
            &[
                args.as_slice(),
                &[
                    "--apply",
                    "--coder-cmd",
                    "touch \"$HOME/coder-started\"",
                    "--reviewer-cmd",
                    "touch \"$HOME/reviewer-started\"",
                ],
            ]
            .concat(),
        );
        assert_eq!(result["halt_reason"], "no_eligible_host");
        assert_eq!(result["ticks_executed"], 0);
        assert!(result["selected_host"].is_null());
        assert_eq!(result["final_state"]["revision"], 0);
        assert!(!milestone.join("worktree").exists());
        assert!(!milestone.join("milestone-worktree").exists());
        assert!(!f.0.join("coder-started").exists());
        assert!(!f.0.join("reviewer-started").exists());
    }
    f.metrics(0, Some(63));
    assert_eq!(f.json(&args)["would_execute"], true);
}

#[test]
fn milestone_reviewer_checks_use_the_fresh_background_verdict() {
    let f = Fixture::new();
    let repo = f.repo();
    f.start("review-check", &repo);
    fs::copy(f.0.join("metrics"), f.0.join("green")).unwrap();
    f.metrics(65535 * 1024 * 1024_u64 + 1, Some(0));
    f.script(
        "bin/sh",
        r#"
case "${2:-}" in
    *active_workers*)
        read -r green < "$HOME/green-probes-left"
        if [ "$green" -gt 0 ]; then
            echo "$((green - 1))" > "$HOME/green-probes-left"
            cat "$HOME/green"
        else
            cat "$HOME/metrics"
        fi ;;
    *) exec /bin/sh "$@" ;;
esac"#,
    );
    // Turn Yellow at the reviewer probe in the initial plan, then inside the first tick.
    for (green, ticks) in [(1, 0), (3, 1)] {
        fs::write(f.0.join("green-probes-left"), format!("{green}\n")).unwrap();
        let result = f.json(&[
            "loop",
            "run",
            "--config",
            "fleet.yaml",
            "--milestone",
            "review-check",
            "--apply",
            "--coder-cmd",
            "touch \"$HOME/started\"",
            "--reviewer-cmd",
            "touch \"$HOME/started\"",
            "--json",
        ]);
        assert_eq!(result["ticks_executed"], ticks);
        assert_eq!(result["halt_reason"], "no_eligible_host");
        assert_eq!(result["final_state"]["phase"]["kind"], "planning");
        assert!(!f.0.join("started").exists());
        assert!(!repo.join(".git/worktrees").exists());
    }
}

#[test]
fn loop_respects_ci_preemption_before_launch() {
    let f = Fixture::new();
    let repo = f.repo();
    f.start("budget", &repo);
    let fleet = f.0.join("fleet.yaml");
    let config = fs::read_to_string(&fleet).unwrap();
    fs::write(
        &fleet,
        format!("{config}ci_budget: {{skip_ci_active: true}}\n"),
    )
    .unwrap();
    let args = [
        "loop",
        "run",
        "--config",
        "fleet.yaml",
        "--milestone",
        "budget",
        "--json",
    ];
    let plan = f.json(&args);
    assert_eq!(plan["would_execute"], false);
    assert_eq!(plan["halt_reason"], "preempted_ci_budget");
    let applied = f.json(
        &[
            &args[..],
            &[
                "--apply",
                "--coder-cmd",
                "touch \"$HOME/started\"",
                "--reviewer-cmd",
                "false",
            ],
        ]
        .concat(),
    );
    assert_eq!(applied["ticks_executed"], 0);
    assert!(!f.0.join("started").exists());
}
