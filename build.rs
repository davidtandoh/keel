use std::env;
use std::path::PathBuf;
use std::process::Command;

fn valid_hex_sha(raw: &str) -> bool {
    let trimmed = raw.trim();
    (7..=40).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git_output(dir: &PathBuf, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn emit_git_rerun_hints(manifest_dir: &PathBuf) {
    if let Some(head_rel) = git_output(manifest_dir, &["rev-parse", "--git-path", "HEAD"]) {
        let head_path = manifest_dir.join(&head_rel);
        if head_path.exists() {
            println!("cargo:rerun-if-changed={}", head_path.display());
            if let Ok(head_contents) = std::fs::read_to_string(&head_path)
                && let Some(ref_name) = head_contents.trim().strip_prefix("ref: ")
                && let Some(ref_rel) =
                    git_output(manifest_dir, &["rev-parse", "--git-path", ref_name])
            {
                let ref_path = manifest_dir.join(ref_rel);
                if ref_path.exists() {
                    println!("cargo:rerun-if-changed={}", ref_path.display());
                }
            }
        }
    }
    if let Some(packed_rel) = git_output(manifest_dir, &["rev-parse", "--git-path", "packed-refs"])
    {
        let packed_path = manifest_dir.join(packed_rel);
        if packed_path.exists() {
            println!("cargo:rerun-if-changed={}", packed_path.display());
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=KEEL_GIT_SHA");
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let manifest_dir = env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    if let Some(dir) = manifest_dir.as_ref() {
        emit_git_rerun_hints(dir);
    }
    let sha = env::var("KEEL_GIT_SHA")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| valid_hex_sha(s))
        .map(|s| s[..s.len().min(7)].to_owned())
        .or_else(|| {
            manifest_dir
                .as_ref()
                .and_then(|dir| git_output(dir, &["rev-parse", "--short=7", "HEAD"]))
                .map(|s| s.to_ascii_lowercase())
                .filter(|s| valid_hex_sha(s))
        });
    match sha {
        Some(short) => println!("cargo:rustc-env=KEEL_BUILD_VERSION={version}+{short}"),
        None => println!("cargo:rustc-env=KEEL_BUILD_VERSION={version}"),
    }
}
