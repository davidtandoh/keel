use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

fn keel_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn all_profiles_validate_against_fleet_v2_schema() -> Result<()> {
    let directory = keel_root().join("profiles");
    let entries =
        fs::read_dir(&directory).with_context(|| format!("read {}", directory.display()))?;
    let mut profiles = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "yaml")
        {
            profiles.push(path);
        }
    }
    ensure!(!profiles.is_empty(), "no fleet profiles found");
    profiles.sort();
    for path in profiles {
        keel::schema::load(&path)
            .with_context(|| format!("validate profile {}", path.display()))?;
    }
    Ok(())
}

fn production_rust_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().and_then(|s| s.to_str()) == Some("rs")
                && path.file_name().and_then(|s| s.to_str()) != Some("public_tree.rs")
            {
                out.push(path);
            }
        }
    }
    walk(&keel_root().join("src"), &mut files);
    files.sort();
    files
}

/// Strip comments, string literals, and trailing `#[cfg(test)]` modules so
/// architecture checks inspect only executable production Rust tokens.
fn production_code_only(source: &str) -> String {
    let prod = source.split("\n#[cfg(test)]").next().unwrap_or(source);
    let bytes = prod.as_bytes();
    let mut out = String::with_capacity(prod.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            let mut depth = 1usize;
            i += 2;
            out.push_str("  ");
            while i < bytes.len() && depth > 0 {
                if bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    out.push_str("  ");
                    i += 2;
                } else {
                    out.push(if bytes[i] == b'\n' { '\n' } else { ' ' });
                    i += 1;
                }
            }
            continue;
        }
        if bytes[i] == b'r' {
            let mut q = i + 1;
            while q < bytes.len() && bytes[q] == b'#' {
                q += 1;
            }
            if q < bytes.len() && bytes[q] == b'"' {
                let hashes = q - i - 1;
                let mut end_marker = Vec::with_capacity(hashes + 1);
                end_marker.push(b'"');
                end_marker.extend(std::iter::repeat_n(b'#', hashes));
                while i <= q {
                    out.push(' ');
                    i += 1;
                }
                while i < bytes.len() {
                    if bytes[i..].starts_with(&end_marker) {
                        for _ in 0..end_marker.len() {
                            out.push(' ');
                            i += 1;
                        }
                        break;
                    }
                    out.push(if bytes[i] == b'\n' { '\n' } else { ' ' });
                    i += 1;
                }
                continue;
            }
        }
        if bytes[i] == b'"' {
            out.push(' ');
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    out.push_str("  ");
                    i += 2;
                    continue;
                }
                let ch = bytes[i];
                out.push(if ch == b'\n' { '\n' } else { ' ' });
                i += 1;
                if ch == b'"' {
                    break;
                }
            }
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

#[test]
fn agents_md_stays_under_100_lines() {
    let path = keel_root().join("AGENTS.md");
    let content = fs::read_to_string(&path).unwrap();
    let lines = content.lines().count();
    assert!(
        lines <= 100,
        "keel/AGENTS.md has {lines} lines (limit: 100). Move detailed prose into linked docs."
    );
    assert!(
        content.contains("No blind sleeps"),
        "keel/AGENTS.md must record the no-blind-sleeps invariant"
    );
}

#[test]
fn no_blind_sleeps_in_production_src() {
    let forbidden = ["thread::sleep", "tokio::time::sleep", "sleep_ms("];
    for file in production_rust_files() {
        let raw = fs::read_to_string(&file).unwrap();
        let code = production_code_only(&raw);
        for pattern in forbidden {
            assert!(
                !code.contains(pattern),
                "Forbidden blind sleep `{pattern}` found in {}. Wait on an explicit process/socket/event dependency (e.g. recv_timeout on waitpid/pipe/channel) instead.",
                file.display()
            );
        }
    }
}

#[test]
fn slice1_production_src_has_no_destructive_fs_calls() {
    let forbidden = ["remove_file(", "remove_dir(", "remove_dir_all("];
    for file in production_rust_files() {
        // Worktree release and prune remove lease metadata only after an
        // explicit --apply. Their dirty-worktree guard has an integration test.
        let raw = fs::read_to_string(&file).unwrap();
        let code = production_code_only(&raw);
        for pattern in forbidden {
            if pattern == "remove_file("
                && (file.file_name().is_some_and(|name| name == "worktree.rs")
                    || file.ends_with(Path::new("context_hub/retrieval.rs")))
            {
                // `worktree.rs` removes lease metadata after explicit --apply.
                // `context_hub/retrieval.rs` prunes only expired/over-cap JSON
                // receipts inside Keel's private receipts directory.
                continue;
            }
            assert!(
                !code.contains(pattern),
                "Destructive filesystem call `{pattern}` found in read-only Slice 1 source {}.",
                file.display()
            );
        }
    }
}

#[test]
fn cargo_toml_enforces_strict_lints_and_lean_release() {
    let manifest = fs::read_to_string(keel_root().join("Cargo.toml")).unwrap();
    for required in [
        "unsafe_code = \"deny\"",
        "unwrap_used = \"deny\"",
        "expect_used = \"deny\"",
        "panic = \"deny\"",
        "lto = \"thin\"",
        "strip = true",
        "panic = \"abort\"",
    ] {
        assert!(
            manifest.contains(required),
            "keel/Cargo.toml must enforce `{required}`"
        );
    }
}
