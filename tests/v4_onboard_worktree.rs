use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture {
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "keel-v4-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(root.join("workspace/repo")).unwrap();
        let fixture = Self { root };
        fixture.git(&["init", "-q", "-b", "main"]);
        fs::write(fixture.repo().join("README.md"), "fixture\n").unwrap();
        fixture.git(&["add", "README.md"]);
        fixture.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "initial",
        ]);
        fixture
    }
    fn repo(&self) -> PathBuf {
        self.root.join("workspace/repo")
    }
    fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.repo())
            .env("HOME", self.root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .current_dir(&self.root)
            .env("HOME", self.root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn worktree_lease_list_refuses_dirty_release_and_releases_clean() {
    let f = Fixture::new();
    let repo = f.repo();
    let repo = repo.to_str().unwrap();
    let dry = f.json(&[
        "worktree",
        "lease",
        "--repo",
        repo,
        "--branch",
        "feature-one",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry["applied"], false);
    assert!(!f.root.join("home/.keel").exists());
    let lease = f.json(&[
        "worktree",
        "lease",
        "--repo",
        repo,
        "--branch",
        "feature-one",
        "--apply",
        "--json",
    ]);
    let id = lease["lease"]["id"].as_str().unwrap();
    let path = Path::new(lease["lease"]["path"].as_str().unwrap());
    assert!(path.starts_with(f.root.join("home/.keel/worktrees")));
    assert!(path.is_dir());
    assert_eq!(
        f.json(&["worktree", "list", "--json"])["leases"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    fs::write(path.join("uncommitted.txt"), "keep").unwrap();
    let rejected = f.run(&["worktree", "release", "--id", id, "--apply", "--json"]);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stdout).contains("1 dirty file(s)"));
    assert!(path.join("uncommitted.txt").is_file());
    fs::remove_file(path.join("uncommitted.txt")).unwrap();
    assert_eq!(
        f.json(&["worktree", "release", "--id", id, "--apply", "--json"])["applied"],
        true
    );
    assert!(!path.exists());
    assert!(
        f.json(&["worktree", "list", "--json"])["leases"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn onboard_init_discovers_local_setup_and_writes_valid_schema() {
    let f = Fixture::new();
    let output = f.root.join("fleet.yaml");
    let dry = f.json(&[
        "onboard",
        "init",
        "--workspace",
        f.root.join("workspace").to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry["applied"], false);
    assert!(!output.exists());
    assert_eq!(dry["projects"]["total_projects"], 1);
    let applied = f.json(&[
        "onboard",
        "init",
        "--workspace",
        f.root.join("workspace").to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--apply",
        "--json",
    ]);
    assert_eq!(applied["applied"], true);
    assert!(
        fs::read_to_string(&output)
            .unwrap()
            .contains("schema_version")
    );
    let doctor = f.run(&["doctor", "--config", output.to_str().unwrap(), "--json"]);
    let report: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert!(report.get("error").is_none(), "{report}");
    assert!(
        !f.run(&[
            "onboard",
            "init",
            "--output",
            output.to_str().unwrap(),
            "--apply",
            "--json"
        ])
        .status
        .success()
    );
    assert!(
        f.run(&[
            "onboard",
            "init",
            "--output",
            output.to_str().unwrap(),
            "--apply",
            "--force",
            "--json"
        ])
        .status
        .success()
    );
    let linked = f.root.join("linked.yaml");
    symlink(&output, &linked).unwrap();
    assert!(
        !f.run(&[
            "onboard",
            "init",
            "--output",
            linked.to_str().unwrap(),
            "--apply",
            "--force",
            "--json"
        ])
        .status
        .success()
    );
}
