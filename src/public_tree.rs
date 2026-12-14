use std::fs;
use std::path::Path;

// The public release coordinates share a name with a private account.
// Only the explicit public coordinates in the root README are public.
fn mask_public_coordinate(content: &mut [u8], needle: &[u8]) {
    if needle.is_empty() || content.len() < needle.len() {
        return;
    }
    let mut i = 0;
    while i + needle.len() <= content.len() {
        if &content[i..i + needle.len()] == needle {
            let next_ok = match content.get(i + needle.len()) {
                None => true,
                Some(b) => !(b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_'),
            };
            if next_ok {
                content[i..i + needle.len()].fill(b' ');
                i += needle.len();
                continue;
            }
        }
        i += 1;
    }
}

fn bytes_for_scan(path: &Path, bytes: &[u8]) -> Vec<u8> {
    let mut content = bytes.to_vec();
    if path == Path::new("README.md") {
        // Ordered longest-first so suffix repos don't shadow prefixes before boundary checks.
        let allowed = [
            concat!("https://github.com/david", "tandoh/keel-adapters"),
            concat!("https://github.com/david", "tandoh/homebrew-tap"),
            concat!("https://github.com/david", "tandoh/keel-pack"),
            concat!("https://github.com/david", "tandoh/keel"),
            concat!("formula=david", "tandoh/tap/keel"),
            concat!("repo=david", "tandoh/keel"),
        ];
        for needle in allowed {
            mask_public_coordinate(&mut content, needle.as_bytes());
        }
    }
    content.make_ascii_lowercase();
    content
}

#[test]
fn release_coordinates_do_not_exempt_other_identifiers() {
    let readme = Path::new("README.md");
    let owner = concat!("david", "tandoh");
    let input = format!(
        "repo={owner}/keel\nformula={owner}/tap/keel\n[pack](https://github.com/{owner}/keel-pack)\n[adapters](https://github.com/{owner}/keel-adapters)\n"
    );
    assert!(
        !bytes_for_scan(readme, input.as_bytes())
            .windows(owner.len())
            .any(|window| window == owner.as_bytes())
    );
    assert_eq!(
        bytes_for_scan(Path::new("docs/README.md"), input.as_bytes()),
        input.to_ascii_lowercase().as_bytes()
    );
    let private_url = format!("https://github.com/{owner}/keel-private");
    assert!(
        bytes_for_scan(readme, private_url.as_bytes())
            .windows(owner.len())
            .any(|window| window == owner.as_bytes())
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
