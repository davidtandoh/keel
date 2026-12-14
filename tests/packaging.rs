use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let output = Command::new("mktemp")
            .arg("-d")
            .arg(std::env::temp_dir().join("keel-packaging.XXXXXXXX"))
            .output()
            .unwrap();
        assert!(output.status.success());
        Self(PathBuf::from(
            String::from_utf8(output.stdout).unwrap().trim_end(),
        ))
    }

    fn installer(&self, args: &[&str]) -> Output {
        self.installer_command().args(args).output().unwrap()
    }

    fn installer_command(&self) -> Command {
        let mut command = Command::new(root().join("packaging/install.sh"));
        command
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("TMPDIR", &self.0)
            .env_remove("KEEL_REPO");
        command
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn host_target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        _ => unreachable!("Keel packaging supports macOS and Linux on ARM64 and x86_64"),
    }
}

#[test]
fn dry_run_prints_exact_urls_and_default_path_without_writes() {
    let scratch = Scratch::new();
    let output = scratch.installer(&[
        "--dry-run",
        "--repo",
        "example-org/keel",
        "--version",
        "v0.1.0",
    ]);
    assert!(output.status.success(), "{:?}", output.stderr);

    let target = host_target();
    let base = "https://github.com/example-org/keel/releases/download/v0.1.0";
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!(
            "Download URL: {base}/keel-v0.1.0-{target}.tar.gz\nChecksum URL: {base}/SHA256SUMS\nDestination: {}\n",
            scratch.0.join(".local/bin/keel").display()
        ),
    );
    assert!(fs::read_dir(&scratch.0).unwrap().next().is_none());
}

#[test]
fn rejects_invalid_version_and_repo_before_writes() {
    let scratch = Scratch::new();
    for (repo, version) in [
        ("example-org/keel", "0.1.0"),
        ("example-org/keel", "v0.1.0/../../x"),
        ("example-org/keel", "v0.1.0\nv1.2.3"),
        ("example-org/keel", "v0.1.0;touch marker"),
        ("example-org/../keel", "v0.1.0"),
        ("example-org/..", "v0.1.0"),
        ("example-org/keel;touch marker", "v0.1.0"),
        ("example-org/keel\nexample-org/keel", "v0.1.0"),
        ("", "v0.1.0"),
    ] {
        let output = scratch.installer(&["--repo", repo, "--version", version]);
        assert!(!output.status.success(), "{repo:?} {version:?}");
        assert!(fs::read_dir(&scratch.0).unwrap().next().is_none());
    }
}

#[test]
fn installer_checks_digest_before_backing_up_and_replacing_binary() {
    let scratch = Scratch::new();
    let assets = scratch.0.join("assets");
    let tools = scratch.0.join("tools");
    let destination = scratch.0.join("install path");
    for path in [&assets, &tools, &destination] {
        fs::create_dir(path).unwrap();
    }
    let fake_curl = tools.join("curl");
    fs::write(
        &fake_curl,
        "#!/bin/sh\nset -eu\nwhile [ \"$1\" != --output ]; do shift; done\ncp \"assets/${3##*/}\" \"$2\"\n",
    )
    .unwrap();
    fs::set_permissions(&fake_curl, fs::Permissions::from_mode(0o755)).unwrap();
    let candidate = "#!/bin/sh\n[ \"$1\" = --version ] || exit 1\nprintf 'keel 0.1.0\\n'\n";
    fs::write(assets.join("keel"), candidate).unwrap();
    let asset = format!("keel-v0.1.0-{}.tar.gz", host_target());
    assert!(
        Command::new("tar")
            .current_dir(&assets)
            .env("LC_ALL", "C")
            .args(["-czf", &asset, "keel"])
            .status()
            .unwrap()
            .success()
    );
    let digest = Command::new("sh")
        .current_dir(&assets)
        .args([
            "-c",
            "if command -v shasum >/dev/null 2>&1; then shasum -a 256 \"$1\"; else sha256sum \"$1\"; fi",
            "digest",
            &asset,
        ])
        .output()
        .unwrap();
    assert!(digest.status.success(), "{:?}", digest.stderr);
    let checksum = String::from_utf8(digest.stdout).unwrap();
    let sums = assets.join("SHA256SUMS");
    let installed = destination.join("keel");
    let backup = destination.join("keel.bak");
    fs::write(&installed, "old binary").unwrap();

    let path = std::env::var_os("PATH").unwrap();
    let paths = std::iter::once(tools).chain(std::env::split_paths(&path));
    let path = std::env::join_paths(paths).unwrap();
    let run = || {
        scratch
            .installer_command()
            .env("PATH", &path)
            .env("KEEL_REPO", "example-org/keel")
            .args(["--version", "v0.1.0", "--install-dir", "install path"])
            .output()
            .unwrap()
    };
    fs::write(&sums, format!("{}  {asset}\n", "0".repeat(64))).unwrap();
    let output = run();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("SHA-256 mismatch"));
    assert_eq!(fs::read_to_string(&installed).unwrap(), "old binary");
    assert!(!backup.exists());

    fs::write(&sums, &checksum).unwrap();
    let output = run();
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(String::from_utf8_lossy(&output.stdout).contains("keel 0.1.0"));
    assert_eq!(fs::read_to_string(installed).unwrap(), candidate);
    assert_eq!(fs::read_to_string(backup).unwrap(), "old binary");
    assert_eq!(fs::read_dir(destination).unwrap().count(), 2);
}

#[test]
fn formula_and_workflow_share_release_contract() {
    let formula = include_str!("../packaging/homebrew/keel.rb.template");
    let workflow = include_str!("../packaging/workflows/keel-release.yml");
    for required in [
        "__VERSION__",
        "__REPO__",
        "license \"MIT\"",
        "bin.install \"keel\"",
        "test do",
        "--version",
        "schema",
    ] {
        assert!(formula.contains(required), "missing {required}");
    }
    for target in [
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
    ] {
        let placeholder = format!(
            "__SHA256_{}__",
            target.replace('-', "_").to_ascii_uppercase()
        );
        assert_eq!(formula.matches(&placeholder).count(), 1, "{target}");
        assert!(workflow.contains(target), "{target}");
    }

    let mut action_count = 0;
    for line in workflow.lines().filter(|line| line.contains("uses:")) {
        let (_, pin) = line.split_once('@').unwrap();
        let (sha, version) = pin.split_once(" # v").unwrap();
        assert_eq!(sha.len(), 40, "{line}");
        assert!(sha.bytes().all(|byte| byte.is_ascii_hexdigit()), "{line}");
        assert!(
            version.starts_with(|ch: char| ch.is_ascii_digit()),
            "{line}"
        );
        action_count += 1;
    }
    assert!(action_count > 0);
}
