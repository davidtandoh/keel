use std::fs::{self, hard_link};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

static NEXT: AtomicUsize = AtomicUsize::new(0);
const CLAUDE: &str = "before\r\n\r\n<!-- agent-kit:claude-global:begin -->\r\nold Claude\r\n<!-- agent-kit:claude-global:end -->\r\n\r\nafter";
const CODEX: &str = "start\n<!-- agent-kit:codex-global:begin -->\nold Codex\n<!-- agent-kit:codex-global:end -->\nend\n\n";
const RULE: &str = "---\npaths: ['**/*.rs']\ncodex: global\n---\n\n# Rust rule\n";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "keel-v4-method-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root.canonicalize().unwrap());
        fixture.write("method/global-instructions/core.md", "# Shared core\n");
        fixture.write("method/global-instructions/rules/rust.md", RULE);
        fs::create_dir(fixture.0.join("home")).unwrap();
        fixture
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_keel"))
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env_remove("KEEL_TEST_HOME")
            .args(["method", "sync", "--source", "method", "--json"])
            .args(args)
            .output()
            .unwrap()
    }

    fn sync(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn reject(&self, args: &[&str], expected: &str) {
        let output = self.run(args);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(expected),
            "{output:?}"
        );
    }

    fn mode(&self, path: &str) -> u32 {
        fs::metadata(self.0.join(path))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(path)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn file<'a>(report: &'a Value, suffix: &str) -> &'a Value {
    report["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"].as_str().unwrap().ends_with(suffix))
        .unwrap()
}

#[test]
fn method_sync_dry_run_and_apply_preserves_user_notes_and_credentials() {
    let fixture = Fixture::new();
    fixture.write("home/.claude/CLAUDE.md", CLAUDE);
    fixture.write("home/.codex/AGENTS.md", CODEX);
    fixture.write("home/.claude-work/CLAUDE.md", "profile notes");
    let credentials = [
        "home/.claude.json",
        "home/.claude/settings.json",
        "home/.claude/.credentials.json",
        "home/.codex/auth.json",
        "home/.codex/config.toml",
    ];
    for path in credentials {
        fixture.write(path, "sentinel\0\r\n");
    }

    let preview = fixture.sync(&[]);
    assert_eq!(preview, fixture.sync(&["--dry-run"]));
    assert_eq!(preview["status"], "planned");
    assert_eq!(file(&preview, ".claude/CLAUDE.md")["status"], "updated");
    assert_eq!(file(&preview, ".claude/rules/rust.md")["status"], "created");
    assert_eq!(fixture.read("home/.claude/CLAUDE.md"), CLAUDE);
    assert_eq!(fixture.read("home/.codex/AGENTS.md"), CODEX);
    assert!(!fixture.0.join("home/.claude/rules").exists());
    assert!(!fixture.0.join("home/.gemini").exists());
    assert!(!fixture.0.join("home/.keel").exists());

    let applied = fixture.sync(&["--apply"]);
    assert_eq!(applied["status"], "applied");
    assert_eq!(applied["files"], preview["files"]);
    let receipt = Path::new(applied["receipt_path"].as_str().unwrap());
    assert!(receipt.starts_with(fixture.0.join("home/.keel/receipts")));
    assert_eq!(
        receipt.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(receipt).unwrap()).unwrap(),
        applied
    );

    let claude = fixture.read("home/.claude/CLAUDE.md");
    assert!(claude.starts_with("before\r\n\r\n<!-- keel:method:claude-global:begin -->"));
    assert!(claude.ends_with("<!-- keel:method:claude-global:end -->\r\n\r\nafter"));
    assert!(claude.contains("# Shared core"));
    assert!(!claude.contains("old Claude"));
    let codex = fixture.read("home/.codex/AGENTS.md");
    assert!(codex.starts_with("start\n<!-- keel:method:codex-global:begin -->"));
    assert!(codex.ends_with("<!-- keel:method:codex-global:end -->\nend\n\n"));
    assert!(codex.contains("# Shared core"));
    assert!(codex.contains("Rust rule"));
    assert!(
        fixture
            .read("home/.claude-work/CLAUDE.md")
            .starts_with("profile notes\n\n")
    );
    assert!(
        fixture
            .read("home/.gemini/GEMINI.md")
            .contains("# Shared core")
    );
    assert_eq!(fixture.read("home/.claude/rules/rust.md"), RULE);
    assert_eq!(fixture.read("home/.claude-work/rules/rust.md"), RULE);
    assert_eq!(fixture.mode("home/.claude"), 0o700);
    assert_eq!(fixture.mode("home/.claude/rules"), 0o700);
    assert_eq!(fixture.mode("home/.claude/rules/rust.md"), 0o600);
    assert_eq!(fixture.mode("home/.codex/AGENTS.md"), 0o600);
    for path in credentials {
        assert_eq!(fs::read(fixture.0.join(path)).unwrap(), b"sentinel\0\r\n");
    }
    let second = fixture.sync(&["--apply"]);
    for row in second["files"].as_array().unwrap() {
        assert_eq!(row["status"], "unchanged");
        assert_eq!(row["before_sha256"], row["after_sha256"]);
        assert_eq!(row["after_sha256"].as_str().unwrap().len(), 64);
    }
    assert_eq!(
        file(&applied, ".claude/rules/rust.md")["after_sha256"],
        file(&second, ".claude/rules/rust.md")["after_sha256"]
    );

    symlink(fixture.0.join("home/.claude"), fixture.0.join("linked")).unwrap();
    fixture.reject(
        &["--harness", "claude", "--target-dir", "linked", "--apply"],
        "symlink",
    );
    let aliased = fixture.0.join("home/.claude/rules/rust.md");
    fs::remove_file(&aliased).unwrap();
    hard_link(fixture.0.join("home/.claude.json"), &aliased).unwrap();
    fixture.reject(&["--harness", "claude", "--apply"], "hard links");
    assert_eq!(fs::read(&aliased).unwrap(), b"sentinel\0\r\n");
    let core = fixture.0.join("method/global-instructions/core.md");
    fs::remove_file(&core).unwrap();
    symlink(fixture.0.join("home/.claude.json"), core).unwrap();
    fixture.reject(
        &["--harness", "codex", "--target-dir", "new", "--apply"],
        "symlink",
    );
    assert!(!fixture.0.join("new").exists());
}

#[test]
fn method_sync_replaces_neutral_blocks_and_rejects_mixed_markers() {
    let fixture = Fixture::new();
    let neutral = CODEX.replace("agent-kit:", "keel:method:");
    fixture.write("home/.codex/AGENTS.md", &neutral);
    fixture.sync(&["--harness", "codex", "--apply"]);
    let codex = fixture.read("home/.codex/AGENTS.md");
    assert_eq!(codex.matches("codex-global:begin").count(), 1);
    assert!(!codex.contains("old Codex"));

    fixture.write("home/.codex/AGENTS.md", &format!("{neutral}{CODEX}"));
    fixture.reject(
        &["--harness", "codex", "--apply"],
        "malformed managed block",
    );
}

#[test]
fn method_sync_preflights_every_file_before_mutating() {
    let fixture = Fixture::new();
    fixture.write(
        "home/.codex/AGENTS.md",
        "<!-- agent-kit:codex-global:end -->\n",
    );
    fixture.reject(&["--apply"], "malformed managed block");
    assert!(!fixture.0.join("home/.claude").exists());
    assert!(!fixture.0.join("home/.keel").exists());

    fs::remove_file(fixture.0.join("method/global-instructions/core.md")).unwrap();
    fixture.write("method/AGENTS.md", "fallback\n");
    let report = fixture.sync(&[
        "--harness",
        "codex",
        "--target-dir",
        "nested/config",
        "--apply",
    ]);
    assert_eq!(
        file(&report, "nested/config/AGENTS.md")["status"],
        "created"
    );
    assert!(fixture.read("nested/config/AGENTS.md").contains("fallback"));
    assert_eq!(fixture.mode("nested"), 0o700);
    assert_eq!(fixture.mode("nested/config"), 0o700);
    assert!(!fixture.0.join("nested/config/CLAUDE.md").exists());

    fixture.write(
        "method/global-instructions/core.md",
        &"x".repeat(128 * 1024 + 1),
    );
    fixture.reject(&["--harness", "claude"], "exceeds");
    fs::remove_file(fixture.0.join("method/global-instructions/core.md")).unwrap();
    fixture.write(
        "method/global-instructions/rules/rust.md",
        &"x".repeat(64 * 1024 + 1),
    );
    fixture.reject(&["--harness", "claude"], "exceeds");
    fixture.write("method/global-instructions/rules/rust.md", RULE);
    for i in 0..32 {
        fixture.write(
            &format!("method/global-instructions/rules/rule-{i}.md"),
            "rule",
        );
    }
    fixture.reject(&["--harness", "claude"], "32");
}
