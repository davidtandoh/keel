//! Leak checks shared by the public-tree scan and the Studio bundle test.
//!
//! The rules match generic shapes only. Terms that identify one maintainer belong in a
//! private file outside this tree, named by `KEEL_PRIVATE_DENYLIST`.
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde_json::Value;

const POLICY: &str = include_str!("../../scripts/generics_allowlist.json");

// Published release lines name the public repository owner. The whole line must match, and
// every such line in a file must name the same owner, before the denylist ignores it.
const README_RELEASE_LINES: &[&str] = &[
    "brew install {owner}/tap/keel && keel ui --demo",
    "[launch]: https://{owner}.com/keel",
    "[film]: https://{owner}.com/videos/keel-launch.mp4",
    "Read https://raw.githubusercontent.com/{owner}/keel/main/SKILL.md and install Keel",
    INSTALLER_LINE,
];
const SKILL_RELEASE_LINES: &[&str] = &["brew install {owner}/tap/keel", INSTALLER_LINE];
const INSTALLER_LINE: &str = "curl -fsSL https://raw.githubusercontent.com/{owner}/keel/main/packaging/install.sh | sh -s -- --repo {owner}/keel --version v{version}";

/// Return the owner when `line` is exactly one of the published release lines.
fn release_owner<'a>(line: &'a str, shape: &str) -> Option<&'a str> {
    let rest = line.get(shape.find("{owner}")?..)?;
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'));
    let owner = &rest[..end.unwrap_or(rest.len())];
    let version = line.rsplit_once(" v").map_or("", |(_, version)| version);
    let numeric = version.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let expected = shape
        .replace("{owner}", owner)
        .replace("{version}", version);
    (!owner.is_empty() && numeric && expected == line).then_some(owner)
}

/// Lowercase the bytes for the denylist scan and blank the published release lines.
pub fn denylist_text(path: &Path, bytes: &[u8]) -> Vec<u8> {
    let shapes = match path.to_str() {
        Some("README.md") => README_RELEASE_LINES,
        Some("SKILL.md") => SKILL_RELEASE_LINES,
        _ => &[],
    };
    let mut content = bytes.to_vec();
    let mut published: Option<String> = None;
    for line in content.split_mut(|byte| *byte == b'\n') {
        let owner = std::str::from_utf8(line)
            .ok()
            .and_then(|text| shapes.iter().find_map(|shape| release_owner(text, shape)))
            .map(str::to_owned);
        if let Some(owner) = owner
            && *published.get_or_insert_with(|| owner.clone()) == owner
        {
            line.fill(b' ');
        }
    }
    content.make_ascii_lowercase();
    content
}

/// Load the optional private denylist: one term per line, `#` starts a comment line.
pub fn private_denylist(root: &Path) -> Result<Vec<String>, String> {
    match std::env::var_os("KEEL_PRIVATE_DENYLIST") {
        Some(path) if !path.is_empty() => load_denylist(root, Path::new(&path)),
        _ => Ok(Vec::new()),
    }
}

pub fn load_denylist(root: &Path, path: &Path) -> Result<Vec<String>, String> {
    let resolve = |path: &Path| {
        path.canonicalize()
            .map_err(|error| format!("private denylist unavailable: {error}"))
    };
    let file = resolve(path)?;
    if file.starts_with(resolve(root)?) {
        return Err("keep the private denylist outside the Keel tree".to_owned());
    }
    let text = fs::read_to_string(file)
        .map_err(|error| format!("private denylist unreadable: {error}"))?;
    let terms: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_ascii_lowercase)
        .collect();
    if terms.is_empty() {
        return Err("the private denylist has no terms".to_owned());
    }
    Ok(terms)
}

struct Policy {
    home_users: BTreeSet<String>,
    tailnets: BTreeSet<String>,
    private_ips: BTreeSet<String>,
    key_headers: Value,
}

impl Policy {
    fn load() -> Self {
        let policy: Value = serde_json::from_str(POLICY).unwrap();
        let names = |key: &str| {
            policy["placeholders"][key]
                .as_array()
                .unwrap()
                .iter()
                .map(|name| name.as_str().unwrap().to_owned())
                .collect()
        };
        Self {
            home_users: names("home_users"),
            tailnets: names("tailnets"),
            private_ips: names("private_ips"),
            key_headers: policy["private_key_headers"].clone(),
        }
    }

    /// An entry that ends in a dot is an address prefix.
    fn allows_ip(&self, address: &str) -> bool {
        self.private_ips.iter().any(|allowed| {
            address == allowed || (allowed.ends_with('.') && address.starts_with(allowed))
        })
    }
}

fn positions<'a>(bytes: &'a [u8], needle: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    bytes
        .windows(needle.len())
        .enumerate()
        .filter(move |(_, window)| *window == needle)
        .map(|(at, _)| at)
}

/// Return the leading run of bytes that satisfy `accept`.
fn run(bytes: &[u8], accept: impl Fn(u8) -> bool) -> &str {
    let end = bytes.iter().position(|byte| !accept(*byte));
    std::str::from_utf8(&bytes[..end.unwrap_or(bytes.len())]).unwrap_or("")
}

/// Parse a dotted IPv4 address in a private or carrier-grade NAT range.
fn private_ip(bytes: &[u8], at: usize) -> Option<&str> {
    if at > 0 && (bytes[at - 1].is_ascii_digit() || bytes[at - 1] == b'.') {
        return None;
    }
    let text = run(&bytes[at..], |b| b.is_ascii_digit() || b == b'.').trim_end_matches('.');
    let address: std::net::Ipv4Addr = text.parse().ok()?;
    let [first, second, ..] = address.octets();
    let shared = first == 100 && (64..128).contains(&second);
    (address.is_private() || shared).then_some(text)
}

/// Describe each structural leak by rule and line, without repeating the value.
fn structural_leaks(path: &Path, bytes: &[u8], policy: &Policy) -> Vec<String> {
    let mut leaks = Vec::new();
    let mut report = |rule: &str, at: usize| {
        let line = bytes[..at].iter().filter(|byte| **byte == b'\n').count() + 1;
        leaks.push(format!("{rule} in {}:{line}", path.display()));
    };
    for prefix in ["/home/", "/Users/"] {
        for at in positions(bytes, prefix.as_bytes()) {
            let name = run(&bytes[at + prefix.len()..], |b| {
                b.is_ascii_alphanumeric() || b"._-".contains(&b)
            });
            // Dot directories, `<name>`, `{name}` and `$USER` are not account names.
            let name = if name.starts_with('.') { "" } else { name };
            let name = name.trim_end_matches(['.', '_', '-']);
            if !name.is_empty() && !policy.home_users.contains(name) {
                report("personal home path", at);
            }
        }
    }
    let folded = bytes.to_ascii_lowercase();
    let suffix = b".ts.net";
    for at in positions(&folded, suffix) {
        let next = folded.get(at + suffix.len());
        if next.is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-') {
            continue;
        }
        let start = folded[..at]
            .iter()
            .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'-'))
            .map_or(0, |before| before + 1);
        let tailnet = String::from_utf8_lossy(&folded[start..at]);
        if !tailnet.is_empty() && !policy.tailnets.contains(tailnet.as_ref()) {
            report("private tailnet name", at);
        }
    }
    for at in positions(&folded, b"tail") {
        let token = run(&folded[at..], |b| b.is_ascii_alphanumeric());
        let id = &token[token.len().min(4)..];
        let starts_word = at == 0 || !folded[at - 1].is_ascii_alphanumeric();
        if starts_word
            && (4..=8).contains(&id.len())
            && id.bytes().all(|b| b.is_ascii_hexdigit())
            && id.bytes().any(|b| b.is_ascii_digit())
            && !policy.tailnets.contains(token)
        {
            report("private tailnet id", at);
        }
    }
    for at in (0..bytes.len()).filter(|at| bytes[*at] == b'1') {
        if private_ip(bytes, at).is_some_and(|address| !policy.allows_ip(address)) {
            report("private IP address", at);
        }
    }
    let marker = b"PRIVATE KEY-----";
    let headers: Vec<usize> = positions(bytes, b"-----BEGIN ")
        .filter(|at| {
            let label = run(&bytes[at + 11..], |b| {
                b.is_ascii_uppercase() || b.is_ascii_digit() || b" -".contains(&b)
            });
            positions(label.as_bytes(), marker).next().is_some()
        })
        .collect();
    let allowed = path
        .to_str()
        .and_then(|path| policy.key_headers[path].as_u64())
        .unwrap_or(0);
    if headers.len() as u64 > allowed {
        report("private key header", headers[headers.len() - 1]);
    }
    leaks
}

/// Scan every regular file below `root/start` and return a description of each leak.
pub fn tree_leaks(root: &Path, start: &str, denylist: &[String]) -> Vec<String> {
    let policy = Policy::load();
    let mut leaks = Vec::new();
    let mut pending = vec![Path::new(start).to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(root.join(&dir)).unwrap() {
            let entry = entry.unwrap();
            let relative = dir.join(entry.file_name());
            // Cargo embeds compiler paths in ignored build output, standalone checkouts keep
            // remote metadata under .git, and the exporter rejects installed packages.
            if relative == Path::new("target")
                || relative == Path::new(".git")
                || entry.file_name() == "node_modules"
            {
                continue;
            }
            let mut check = |bytes: &[u8]| {
                leaks.extend(structural_leaks(&relative, bytes, &policy));
                let text = denylist_text(&relative, bytes);
                for (index, term) in denylist.iter().enumerate() {
                    if positions(&text, term.as_bytes()).next().is_some() {
                        let number = index + 1;
                        leaks.push(format!(
                            "private denylist term {number} in {}",
                            relative.display()
                        ));
                    }
                }
            };
            check(relative.as_os_str().as_encoded_bytes());
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                pending.push(relative);
            } else if kind.is_file() {
                check(&fs::read(entry.path()).unwrap());
            } else {
                leaks.push(format!("unexpected special file {}", relative.display()));
            }
        }
    }
    leaks
}
