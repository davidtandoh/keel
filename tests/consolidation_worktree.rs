use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, ensure};
use serde_json::Value;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "keel-consolidation-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path)?;
        Ok(Self(fs::canonicalize(path)?))
    }

    fn git(&self, repo: &Path, args: &[&str]) -> Result<()> {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
            ])
            .args(args)
            .env("HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()?;
        ensure!(
            output.status.success(),
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    fn repo(&self) -> Result<PathBuf> {
        let repo = self.0.join("repo");
        fs::create_dir(&repo)?;
        self.git(&repo, &["init", "-b", "main"])?;
        fs::write(repo.join(".gitignore"), "local/\n.worktreeinclude\n")?;
        fs::write(repo.join("shared"), "base\n")?;
        self.git(&repo, &["add", "."])?;
        self.git(&repo, &["commit", "-m", "base"])?;
        Ok(repo)
    }

    fn run(&self, args: &[&str]) -> Result<Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .env("HOME", &self.0)
            .output()?)
    }

    fn keel(&self, args: &[&str]) -> Result<Value> {
        let output = self.run(args)?;
        ensure!(
            output.status.success(),
            "keel failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn bootstrap_copies_ignored_files_into_flat_lease_path() -> Result<()> {
    let fixture = Fixture::new()?;
    let repo = fixture.repo()?;
    fs::create_dir(repo.join("local"))?;
    fs::write(repo.join("local/settings"), "fixture settings")?;
    fs::write(repo.join(".worktreeinclude"), "local/\n")?;
    let receipt = fixture.keel(&[
        "worktree",
        "lease",
        "--repo",
        utf8(&repo)?,
        "--branch",
        "feature/topic",
        "--apply",
    ])?;
    let path: PathBuf = serde_json::from_value(receipt["lease"]["path"].clone())?;
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("feature-topic")
    );
    assert_eq!(
        fs::read_to_string(path.join("local/settings"))?,
        "fixture settings"
    );
    Ok(())
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| anyhow::anyhow!("UTF-8 path required"))
}

#[path = "../src/quota_native.rs"]
mod native;
#[path = "../src/utc.rs"]
#[expect(
    dead_code,
    reason = "Shared UTC fixture only exercises quota timestamp functions"
)]
mod utc;

use keel::schema::QuotaProbeMode;
use native::{Failure, ProviderId, SnapshotCache};

#[test]
fn native_provider_fixtures_emit_only_allowlisted_quota_fields() -> Result<()> {
    let cases: [(ProviderId, &[u8], &[u8]); 4] = [
        (ProviderId::Claude, br#"{
            "five_hour":{"utilization":25,"resets_at":"2026-12-05T10:00:00Z"},
            "seven_day":{"utilization":60,"resets_at":"NOT_FOR_OUTPUT"},
            "seven_day_opus":{"utilization":90},"token":"NOT_FOR_OUTPUT"
        }"#, &[75, 40, 10]),
        (ProviderId::Codex, br#"{
            "rate_limit":{"primary_window":{"used_percent":20,"limit_window_seconds":604800,"reset_at":1796464800},
            "secondary_window":{"used_percent":70,"limit_window_seconds":18000}},
            "credits":{"balance":"12.5","unlimited":false,"account_id":"NOT_FOR_OUTPUT"}
        }"#, &[80, 30]),
        (ProviderId::Kiro, br#"{
            "nextDateReset":1796464800,"usageBreakdownList":[
            {"resourceType":"CREDIT","currentUsageWithPrecision":120.25,"usageLimitWithPrecision":500}],
            "token":"NOT_FOR_OUTPUT"
        }"#, &[76]),
        (ProviderId::Gemini, br#"{
            "buckets":[{"modelId":"gemini-NOT_FOR_OUTPUT","remainingFraction":0.6},
            {"modelId":"gemini-pro","remainingFraction":0.4,"resetTime":"2026-12-05T10:00:00Z"}]
        }"#, &[40]),
    ];
    assert_eq!(QuotaProbeMode::default(), QuotaProbeMode::Native);
    assert_eq!(ProviderId::ALL, cases.map(|(provider, _, _)| provider));
    for (id, input, expected) in cases {
        let parsed = native::parse(id, input).map_err(|failure| anyhow::anyhow!("{failure:?}"))?;
        let percentages: Vec<_> = parsed
            .windows
            .iter()
            .map(|row| row.remaining_percent)
            .collect();
        assert_eq!(percentages, expected);
        assert!(!serde_json::to_string(&parsed)?.contains("NOT_FOR_OUTPUT"));
        match id {
            ProviderId::Claude => {
                assert_eq!(
                    parsed.windows[0].resets_at.as_deref(),
                    Some("2026-12-05T10:00:00Z")
                );
                assert!(parsed.windows[1].resets_at.is_none());
                assert_eq!(parsed.windows[2].id, "seven_day_opus");
                assert_eq!(parsed.windows[2].label, "Opus");
            }
            ProviderId::Codex => {
                assert_eq!(parsed.windows[0].id, "seven_day");
                assert_eq!(
                    parsed.credits.and_then(|credits| credits.remaining),
                    Some(12.5)
                );
            }
            ProviderId::Kiro => assert_eq!(parsed.windows[0].label, "Pro"),
            ProviderId::Gemini => assert_eq!(
                parsed.windows[0].resets_at.as_deref(),
                Some("2026-12-05T10:00:00Z")
            ),
        }
    }
    assert!(matches!(
        native::parse(ProviderId::Claude, &vec![b' '; native::MAX_RESPONSE + 1]),
        Err(Failure::Unavailable)
    ));
    assert!(matches!(
        native::parse(ProviderId::Claude, b"NOT_FOR_OUTPUT"),
        Err(Failure::Unavailable)
    ));
    Ok(())
}

#[test]
fn snapshot_cache_keeps_last_good_on_transient_failure_and_clears_on_auth_loss() -> Result<()> {
    use std::time::{Duration, Instant};
    let id = ProviderId::Claude;
    let profile = Path::new("first");
    let now = Instant::now();
    let later = now + Duration::from_secs(90);
    let mut cache = SnapshotCache::default();
    let payload = br#"{"five_hour":{"utilization":24}}"#;
    assert!(
        cache
            .record(id, profile, now, native::parse(id, payload))
            .is_ok()
    );
    assert!(cache.fresh(id, profile, now).is_some());
    assert!(cache.fresh(id, profile, later).is_none());
    assert!(cache.fresh(id, Path::new("other"), now).is_none());
    let stale = cache
        .record(id, profile, later, Err(Failure::Unavailable))
        .map_err(|failure| anyhow::anyhow!("{failure:?}"))?;
    assert!(stale.stale);
    assert_eq!(stale.windows[0].remaining_percent, 76);
    let expired = cache
        .record(id, profile, later, Err(Failure::RefreshRequired))
        .map_err(|failure| anyhow::anyhow!("{failure:?}"))?;
    assert!(expired.stale && expired.refresh_required);
    assert_eq!(expired.windows[0].remaining_percent, 76);
    assert_eq!(
        cache
            .record(id, profile, later, Err(Failure::NotConfigured))
            .unwrap_err(),
        Failure::NotConfigured
    );
    assert!(native::token_expired(
        &serde_json::json!(1_700_000_000_000_i64),
        1_700_000_000
    ));
    for (code, detail, expected) in [
        (
            Some(44),
            b"NOT_FOR_OUTPUT".as_slice(),
            Failure::SignInRequired,
        ),
        (
            Some(1),
            b"The specified item could not be found in the keychain.",
            Failure::SignInRequired,
        ),
        (
            Some(1),
            b"User interaction is not allowed.",
            Failure::KeychainLocked,
        ),
        (Some(1), b"NOT_FOR_OUTPUT", Failure::Unavailable),
    ] {
        let failure = native::credential_failure(code, detail);
        assert_eq!(failure, expected);
        assert!(!serde_json::to_string(&failure)?.contains("NOT_FOR_OUTPUT"));
    }
    assert!(matches!(
        cache.record(id, profile, later, Err(Failure::SignInRequired)),
        Err(Failure::SignInRequired)
    ));
    assert!(matches!(
        cache.record(id, profile, later, Err(Failure::Unavailable)),
        Err(Failure::Unavailable)
    ));
    Ok(())
}

#[test]
fn bootstrap_rejects_traversal_symlinks_and_tracked_files_before_checkout() -> Result<()> {
    let fixture = Fixture::new()?;
    let repo = fixture.repo()?;
    fs::create_dir(repo.join("local"))?;
    fs::write(fixture.0.join("outside"), "outside")?;
    std::os::unix::fs::symlink(fixture.0.join("outside"), repo.join("local/link"))?;
    let repo_arg = utf8(&repo)?;
    for entry in [
        "../outside",
        "local/link",
        "shared",
        "/outside",
        "local/../shared",
    ] {
        fs::write(repo.join(".worktreeinclude"), entry)?;
        let output = fixture.run(&[
            "worktree",
            "lease",
            "--repo",
            repo_arg,
            "--branch",
            "feature/rejected",
            "--apply",
        ])?;
        assert!(!output.status.success(), "{entry}");
    }
    for branch in ["-bad", "../outside", "feature//bad"] {
        let output = fixture.run(&[
            "worktree",
            "lease",
            "--repo",
            repo_arg,
            &format!("--branch={branch}"),
            "--apply",
        ])?;
        assert!(!output.status.success(), "{branch}");
    }
    assert!(!fixture.0.join(".keel").exists());
    assert_eq!(fs::read_to_string(fixture.0.join("outside"))?, "outside");
    Ok(())
}

#[test]
fn merge_prediction_reports_exact_paths_without_touching_worktrees() -> Result<()> {
    let fixture = Fixture::new()?;
    let repo = fixture.repo()?;
    for (branch, file) in [
        ("left", "shared"),
        ("right", "shared"),
        ("disjoint", "independent"),
    ] {
        let path = fixture.0.join(branch);
        fixture.git(&repo, &["worktree", "add", "-b", branch, utf8(&path)?])?;
        fs::write(path.join(file), branch)?;
        fixture.git(&path, &["add", file])?;
        fixture.git(&path, &["commit", "-m", branch])?;
    }
    fs::write(fixture.0.join("left/untracked"), "preserve")?;
    let result = fixture.keel(&[
        "worktree",
        "conflicts",
        "--repo",
        utf8(&repo)?,
        "--lane",
        "left",
        "right",
        "disjoint",
    ])?;
    assert_eq!(
        result,
        serde_json::json!([
            {"left":"left","right":"right","conflict_paths":["shared"]},
            {"left":"left","right":"disjoint","conflict_paths":[]},
            {"left":"right","right":"disjoint","conflict_paths":[]}
        ])
    );
    for (branch, file) in [
        ("left", "shared"),
        ("right", "shared"),
        ("disjoint", "independent"),
    ] {
        assert_eq!(
            fs::read_to_string(fixture.0.join(branch).join(file))?,
            branch
        );
    }
    assert_eq!(
        fs::read_to_string(fixture.0.join("left/untracked"))?,
        "preserve"
    );
    Ok(())
}

#[test]
fn import_previews_then_leases_only_clean_unlocked_idle_worktrees() -> Result<()> {
    let fixture = Fixture::new()?;
    let repo = fixture.repo()?;
    let trees = fixture.0.join("trees");
    fs::create_dir(&trees)?;
    for name in ["clean", "dirty", "locked", "merging"] {
        let tree = trees.join(name);
        fixture.git(&repo, &["worktree", "add", "-b", name, utf8(&tree)?])?;
    }
    fixture.git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            utf8(&trees.join("detached"))?,
        ],
    )?;
    fs::write(trees.join("dirty/shared"), "local change")?;
    fixture.git(&repo, &["worktree", "lock", utf8(&trees.join("locked"))?])?;
    fs::write(repo.join(".git/worktrees/merging/MERGE_HEAD"), "")?;
    let command = ["worktree", "import", "--repo", utf8(&repo)?];
    let preview = fixture.keel(&command)?;
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["candidates"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        preview["candidates"][0]["path"],
        utf8(&trees.join("clean"))?
    );
    let mut reasons: Vec<_> = preview["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|warning| warning["reason"].as_str())
        .collect();
    reasons.sort_unstable();
    assert_eq!(
        reasons,
        [
            "active_worktree",
            "detached_worktree",
            "dirty_worktree",
            "locked_worktree"
        ]
    );
    assert!(!fixture.0.join(".keel").exists());

    let apply = [command.as_slice(), &["--apply"]].concat();
    assert_eq!(fixture.keel(&apply)?["applied"], true);
    let status = fixture.keel(&["worktree", "status"])?;
    assert_eq!(status["leases"].as_array().map(Vec::len), Some(1));
    assert_eq!(status["leases"][0]["path"], utf8(&trees.join("clean"))?);
    assert_eq!(
        fs::read_to_string(trees.join("dirty/shared"))?,
        "local change"
    );
    assert_eq!(fixture.keel(&apply)?["candidates"], serde_json::json!([]));
    // Release forgets an imported lease. It does not delete the worktree.
    let id = status["leases"][0]["id"].as_str().unwrap_or_default();
    fixture.keel(&["worktree", "release", "--id", id, "--apply"])?;
    assert!(trees.join("clean/shared").exists());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn import_refuses_a_worktree_with_a_running_process() -> Result<()> {
    let fixture = Fixture::new()?;
    let repo = fixture.repo()?;
    let tree = fixture.0.join("busy");
    fixture.git(&repo, &["worktree", "add", "-b", "busy", utf8(&tree)?])?;
    let mut child = Command::new("cat")
        .current_dir(&tree)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()?;
    let plan = fixture.keel(&["worktree", "import", "--repo", utf8(&repo)?]);
    drop(child.stdin.take());
    child.wait()?;
    let plan = plan?;
    assert_eq!(plan["candidates"], serde_json::json!([]));
    assert_eq!(plan["warnings"][0]["reason"], "active_worktree");
    Ok(())
}

#[test]
fn all_completion_scripts_are_repeatable_and_cover_cli_choices() -> Result<()> {
    let fixture = Fixture::new()?;
    for (shell, marker) in [
        ("bash", "complete -F"),
        ("zsh", "#compdef keel"),
        ("fish", "complete -c keel"),
    ] {
        let args = ["completions", shell];
        let first = fixture.run(&args)?;
        let second = fixture.run(&args)?;
        assert_eq!(
            first.stdout,
            fixture.run(&["worktree", "completions", shell])?.stdout
        );
        assert!(first.status.success());
        assert_eq!(first.stdout, second.stdout);
        let script = std::str::from_utf8(&first.stdout)?;
        for choice in [marker, "worktree", "doctor", "import", "schema", "config"] {
            assert!(script.contains(choice), "missing {choice} in {shell}");
        }
        let path = fixture.0.join(shell);
        fs::write(&path, first.stdout)?;
        match Command::new(shell).arg("-n").arg(&path).output() {
            Ok(result) => ensure!(
                result.status.success(),
                "{shell} syntax check failed: {}",
                String::from_utf8_lossy(&result.stderr)
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[test]
fn import_without_linked_worktrees_has_an_empty_plan() -> Result<()> {
    let fixture = Fixture::new()?;
    let repo = fixture.repo()?;
    assert_eq!(
        fixture.keel(&["worktree", "import", "--repo", utf8(&repo)?, "--json"])?,
        serde_json::json!({"applied":false,"candidates":[],"warnings":[]})
    );
    Ok(())
}

#[test]
fn top_level_catalog_and_local_telemetry_are_wired() -> Result<()> {
    let fixture = Fixture::new()?;
    let repo = fixture.repo()?;
    let preview = fixture.run(&["catalog", "init", "--repo", utf8(&repo)?])?;
    assert!(preview.status.success());
    assert!(!repo.join("catalog-info.yaml").exists());
    let applied = fixture.keel(&["catalog", "init", "--repo", utf8(&repo)?, "--apply"])?;
    assert_eq!(applied["applied"], true);
    assert_eq!(preview.stdout, fs::read(repo.join("catalog-info.yaml"))?);
    let config = fixture.0.join("fleet.yaml");
    fs::write(
        &config,
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\nfactories:\n  - {id: fixture, label: fixture, repos: [repo]}\nquota: {}\nhost_tools: [just]\n",
    )?;
    let audit = fixture.keel(&["catalog", "audit", "--config", utf8(&config)?, "--json"])?;
    assert_eq!(audit["coverage_percent"], 100.0);
    let telemetry = fixture.keel(&["method", "telemetry", "--local", "--json"])?;
    assert_eq!(telemetry["dormant_after_days"], 30);
    assert!(telemetry["snapshot"].is_object());
    assert!(telemetry["usage"].is_object());
    Ok(())
}

#[test]
fn failed_bootstrap_removes_new_empty_branch() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new()?;
    let repo = fixture.repo()?;
    fs::create_dir(repo.join("local"))?;
    fs::write(repo.join("local/settings"), "fixture settings")?;
    fs::write(repo.join(".worktreeinclude"), "local/settings\n")?;
    let bin = fixture.0.join("bin");
    fs::create_dir(&bin)?;
    let cp = bin.join("cp");
    // Simulate a bootstrap copy failure after Git has created the lease.
    fs::write(&cp, "#!/bin/sh\n/bin/rm -- \"$4\"\nexit 1\n")?;
    fs::set_permissions(cp, fs::Permissions::from_mode(0o700))?;
    let current_path = std::env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(bin).chain(std::env::split_paths(&current_path));
    let output = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args([
            "worktree",
            "lease",
            "--repo",
            utf8(&repo)?,
            "--branch",
            "feature/rollback",
            "--apply",
        ])
        .env("HOME", &fixture.0)
        .env("PATH", std::env::join_paths(paths)?)
        .output()?;
    assert!(!output.status.success());
    assert_eq!(
        fixture.keel(&["worktree", "list", "--json"])?["leases"],
        serde_json::json!([])
    );
    let branch = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            "refs/heads/feature/rollback",
        ])
        .status()?;
    assert_eq!(branch.code(), Some(1));
    Ok(())
}
