use std::fs;
use std::path::{Path, PathBuf};

#[path = "../tests/support/public_leaks.rs"]
mod leaks;

use leaks::{denylist_text, load_denylist, private_denylist, tree_leaks};

/// A temporary tree that is removed even when an assertion fails.
struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("keel-public-tree-{name}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Assemble the shapes at run time because this file is part of the scanned tree.
fn home_path(user: &str) -> String {
    ["", "home", user, "work"].join("/")
}

#[test]
fn release_coordinates_do_not_exempt_other_identifiers() {
    let owner = "acme-labs";
    let readme = format!(
        "brew install {owner}/tap/keel && keel ui --demo\n\
         [launch]: https://{owner}.com/keel\n\
         [film]: https://{owner}.com/videos/keel-launch.mp4\n\
         Read https://raw.githubusercontent.com/{owner}/keel/main/SKILL.md and install Keel\n\
         curl -fsSL https://raw.githubusercontent.com/{owner}/keel/main/packaging/install.sh | sh -s -- --repo {owner}/keel --version v1.2.3\n"
    );
    let skill = format!("brew install {owner}/tap/keel\n");
    let text = |path: &str, input: &str| {
        String::from_utf8(denylist_text(Path::new(path), input.as_bytes())).unwrap()
    };
    assert_eq!(text("README.md", &readme).trim(), "");
    assert_eq!(text("SKILL.md", &skill).trim(), "");
    assert_eq!(text("docs/README.md", &readme), readme.to_lowercase());
    assert_eq!(text("docs/SKILL.md", &skill), skill.to_lowercase());

    // A suffix, a second owner or a mixed-owner line keeps the whole line in the scan.
    for extra in [
        format!("brew install {owner}/tap/keel && keel ui --demo --host {owner}-box"),
        "[launch]: https://other-owner.com/keel".to_owned(),
        format!(
            "curl -fsSL https://raw.githubusercontent.com/{owner}/keel/main/packaging/install.sh | sh -s -- --repo other-owner/keel --version v1.2.3"
        ),
        format!("Contact {owner}"),
    ] {
        let scanned = text("README.md", &format!("{readme}{extra}"));
        assert_eq!(scanned.trim(), extra.to_lowercase());
    }
}

#[test]
fn test_no_personal_identifiers_in_keel_tree() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let leaks = tree_leaks(root, "", &private_denylist(root).unwrap());
    assert!(leaks.is_empty(), "{leaks:#?}");
}

#[test]
fn standalone_checkout_skips_git_metadata() {
    let tree = Tree::new("git");
    tree.write(".git/config", &home_path("someone"));
    assert_eq!(tree_leaks(&tree.0, "", &[]), Vec::<String>::new());
}

#[test]
fn structural_leaks_are_found_without_a_denylist() {
    let tree = Tree::new("structural");
    let octets = |parts: [&str; 4]| parts.join(".");
    let key = |label: &str| format!("-----BEGIN {label}{} KEY-----", "PRIVATE");
    for (index, (rule, text)) in [
        ("personal home path", home_path("someone")),
        (
            "personal home path",
            home_path("someone").replace("home", "Users"),
        ),
        (
            "private tailnet name",
            ["Box.Real-Net", "ts", "net"].join("."),
        ),
        ("private tailnet id", ["tail", "0a1b2c"].concat()),
        ("private IP address", octets(["10", "9", "8", "7"])),
        ("private IP address", octets(["172", "20", "8", "7"])),
        ("private IP address", octets(["192", "168", "8", "7"])),
        ("private IP address", octets(["100", "99", "8", "7"])),
        ("private key header", key("")),
        ("private key header", key("OPENSSH ")),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("leak-{index}.txt");
        let file = tree.write(&name, &format!("first line\nvalue={text}\n"));
        assert_eq!(
            tree_leaks(&tree.0, "", &[]),
            [format!("{rule} in {name}:2")]
        );
        fs::remove_file(file).unwrap();
    }
    tree.write(
        "clean.txt",
        "/home/example/work /Users/<name>/x $HOME/x box.example.ts.net *.ts.net 8.8.8.8 100.200.1.1 tailed",
    );
    assert_eq!(tree_leaks(&tree.0, "", &[]), Vec::<String>::new());
}

#[test]
fn private_denylist_stays_outside_the_tree_and_ignores_case() {
    let tree = Tree::new("denylist");
    let outside = Tree::new("denylist-terms");
    tree.write("docs/guide.md", "Run it on the ACME-Box.\n");
    let list = outside.write("terms.txt", "# hosts\n\nunused-term\n  Acme-box \n");
    let terms = load_denylist(&tree.0, &list).unwrap();
    assert_eq!(terms, ["unused-term", "acme-box"]);
    assert_eq!(
        tree_leaks(&tree.0, "", &terms),
        ["private denylist term 2 in docs/guide.md"]
    );

    let inside = tree.write("terms.txt", "acme-box\n");
    let error = load_denylist(&tree.0, &inside).unwrap_err();
    assert!(error.contains("outside the Keel tree"), "{error}");
    assert!(load_denylist(&tree.0, &outside.0.join("missing")).is_err());
    let empty = outside.write("empty.txt", "# only a comment\n");
    assert!(load_denylist(&tree.0, &empty).is_err());
}
