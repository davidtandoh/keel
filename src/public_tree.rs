use std::fs;
use std::path::Path;

// The public release coordinates share a name with a private account.
// Only the two complete install assignments in the root README are public.
fn bytes_for_scan(path: &Path, bytes: &[u8]) -> Vec<u8> {
    let mut content = bytes.to_vec();
    if path == Path::new("README.md") {
        for line in content.split_mut(|byte| *byte == b'\n') {
            if line == concat!("repo=david", "tandoh/keel").as_bytes()
                || line == concat!("formula=david", "tandoh/tap/keel").as_bytes()
            {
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
    let owner = concat!("david", "tandoh");
    let input = format!("repo={owner}/keel\nformula={owner}/tap/keel\n");
    assert!(
        bytes_for_scan(readme, input.as_bytes())
            .trim_ascii()
            .is_empty()
    );
    assert_eq!(
        bytes_for_scan(Path::new("docs/README.md"), input.as_bytes()),
        input.as_bytes()
    );
    let private = format!("repo={owner}/keel-private\n/Users/{owner}/work");
    let mixed = format!("{input}{private}");
    assert!(
        bytes_for_scan(readme, mixed.as_bytes()).ends_with(private.to_ascii_lowercase().as_bytes())
    );
}

#[test]
fn test_no_personal_identifiers_in_keel_tree() {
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
    walk(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        Path::new(""),
        &forbidden,
    );
}
