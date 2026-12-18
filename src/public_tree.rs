use std::fs;
use std::path::Path;

// The public release coordinates share a name with a private account.
// Only the exact install and launch lines in README.md and SKILL.md are public.
fn bytes_for_scan(path: &Path, bytes: &[u8]) -> Vec<u8> {
    let mut content = bytes.to_vec();
    let owner = concat!("david", "tandoh");
    let readme_exact: &[String] = &[
        format!("brew install {owner}/tap/keel && keel ui --demo"),
        format!("[launch]: https://{owner}.com/keel"),
        format!("[film]: https://{owner}.com/videos/keel-launch.mp4"),
        format!(
            "Read https://raw.githubusercontent.com/{owner}/keel/main/SKILL.md and install Keel"
        ),
        format!(
            "curl -fsSL https://raw.githubusercontent.com/{owner}/keel/main/packaging/install.sh | sh -s -- --repo {owner}/keel --version v0.1.1"
        ),
    ];
    let skill_exact: &[String] = &[
        format!("brew install {owner}/tap/keel"),
        format!(
            "curl -fsSL https://raw.githubusercontent.com/{owner}/keel/main/packaging/install.sh | sh -s -- --repo {owner}/keel --version v0.1.1"
        ),
    ];
    let allowed = if path == Path::new("README.md") {
        Some(readme_exact)
    } else if path == Path::new("SKILL.md") {
        Some(skill_exact)
    } else {
        None
    };
    if let Some(allowed_lines) = allowed {
        for line in content.split_mut(|byte| *byte == b'\n') {
            if allowed_lines.iter().any(|exact| line == exact.as_bytes()) {
                line.fill(b' ');
            }
        }
    }
    content.make_ascii_lowercase();
    content
}

#[test]
fn release_coordinates_do_not_exempt_other_identifiers() {
    let readme = Path::new("README.md");
    let skill = Path::new("SKILL.md");
    let owner = concat!("david", "tandoh");
    let readme_input = format!(
        "brew install {owner}/tap/keel && keel ui --demo\n\
         [launch]: https://{owner}.com/keel\n\
         [film]: https://{owner}.com/videos/keel-launch.mp4\n\
         Read https://raw.githubusercontent.com/{owner}/keel/main/SKILL.md and install Keel\n"
    );
    assert!(
        bytes_for_scan(readme, readme_input.as_bytes())
            .trim_ascii()
            .is_empty()
    );
    let skill_input = format!("brew install {owner}/tap/keel\n");
    assert!(
        bytes_for_scan(skill, skill_input.as_bytes())
            .trim_ascii()
            .is_empty()
    );
    assert_eq!(
        bytes_for_scan(Path::new("docs/README.md"), readme_input.as_bytes()),
        readme_input.to_ascii_lowercase().as_bytes()
    );
    assert_eq!(
        bytes_for_scan(Path::new("docs/SKILL.md"), skill_input.as_bytes()),
        skill_input.to_ascii_lowercase().as_bytes()
    );
    let extra_suffix = format!("brew install {owner}/tap/keel --HEAD\n/Users/{owner}/work");
    let mixed = format!("{readme_input}{extra_suffix}");
    assert!(
        bytes_for_scan(readme, mixed.as_bytes())
            .ends_with(extra_suffix.to_ascii_lowercase().as_bytes())
    );
}

#[test]
fn test_no_personal_identifiers_in_keel_tree() {
    check_tree(Path::new(env!("CARGO_MANIFEST_DIR")));
}

#[test]
fn standalone_checkout_skips_git_metadata() {
    let root = std::env::temp_dir().join(format!("keel-public-tree-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".git/config"), concat!("david", "tandoh")).unwrap();
    check_tree(&root);
    fs::remove_dir_all(root).unwrap();
}

fn check_tree(root: &Path) {
    // Split the search terms so this check is part of the scanned source.
    let forbidden = [
        concat!("david", "tandoh"),
        concat!("agent-", "station"),
        concat!("david-", "k8-", "plus"),
        concat!("tail", "595c55"),
        concat!("guide", "x"),
        concat!("claude-", "gx"),
        concat!("big", "spark"),
    ];
    fn check(bytes: &[u8], path: &Path, forbidden: &[&str]) {
        let folded = bytes_for_scan(path, bytes);
        for (index, term) in forbidden.iter().enumerate() {
            assert!(
                !folded
                    .windows(term.len())
                    .any(|window| window == term.as_bytes()),
                "private identifier {} in {}",
                index + 1,
                path.display()
            );
        }
    }
    fn walk(root: &Path, path: &Path, forbidden: &[&str]) {
        for entry in fs::read_dir(root.join(path)).unwrap() {
            let entry = entry.unwrap();
            let relative = path.join(entry.file_name());
            // Cargo embeds compiler paths in ignored build output, and standalone checkouts
            // keep remote metadata under .git.
            if relative == Path::new("target") || relative == Path::new(".git") {
                continue;
            }
            check(
                relative.as_os_str().as_encoded_bytes(),
                &relative,
                forbidden,
            );
            let kind = entry.file_type().unwrap();
            assert!(
                !kind.is_symlink(),
                "unexpected symlink: {}",
                relative.display()
            );
            if kind.is_dir() {
                walk(root, &relative, forbidden);
            } else if kind.is_file() {
                check(&fs::read(entry.path()).unwrap(), &relative, forbidden);
            }
        }
    }
    walk(root, Path::new(""), &forbidden);
}
