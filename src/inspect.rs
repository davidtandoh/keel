use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::housekeep::caches::{self, CacheSet, Cleaner};
use crate::managed_paths::{self, EXPAND_SH, Template};
use crate::process::{Target, bounded_output};
use crate::workspace_settings::{self, Settings};
use crate::{exit, json, ops_files, terminal};

const MAX_CODEX_BYTES: usize = 1024 * 1024;
#[derive(Debug, Serialize)]
pub struct Finding {
    pub kind: &'static str,
    pub path: String,
    pub detail: String,
    pub estimated_reclaimable_bytes: Option<u64>,
}

impl Finding {
    fn new(kind: &'static str, path: String, detail: &str) -> Self {
        Self {
            kind,
            path,
            detail: detail.into(),
            estimated_reclaimable_bytes: None,
        }
    }

    fn sized(kind: &'static str, path: String, detail: &str, bytes: u64) -> Self {
        Self {
            estimated_reclaimable_bytes: Some(bytes),
            ..Self::new(kind, path, detail)
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct FindingGroup {
    pub count: usize,
    pub estimated_reclaimable_bytes: u64,
    pub sample_paths: Vec<String>,
}

const MAX_FALLBACK_BYTES: usize = 512 * 1024;
const MAX_FALLBACK_FINDINGS: usize = 256;
const PATH_SAMPLES_PER_KIND: usize = 8;

#[derive(Default, Serialize)]
pub struct Audit {
    pub estimated_reclaimable_bytes: u64,
    pub findings: Vec<Finding>,
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmpfs_coverage: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keel_installed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finding_groups: Option<BTreeMap<&'static str, FindingGroup>>,
}

/// Group inspection findings by kind matching the Studio `/api/inspect` schema.
pub fn group_findings(findings: &[Finding]) -> BTreeMap<&'static str, FindingGroup> {
    let mut groups = BTreeMap::<&'static str, FindingGroup>::new();
    for finding in findings {
        let group = groups.entry(finding.kind).or_default();
        group.count += 1;
        if let Some(bytes) = finding.estimated_reclaimable_bytes {
            group.estimated_reclaimable_bytes =
                group.estimated_reclaimable_bytes.saturating_add(bytes);
        }
        if group.sample_paths.len() < PATH_SAMPLES_PER_KIND {
            group.sample_paths.push(finding.path.clone());
        }
    }
    groups
}

/// Classify a host inspection failure into `"ssh_unreachable"`, `"keel_not_installed"`, or `"probe_failed"`.
pub fn classify_unavailable_reason(
    is_ssh: bool,
    exit_code: Option<i32>,
    detail: &str,
) -> &'static str {
    if !is_ssh {
        return "probe_failed";
    }
    let folded = detail.to_ascii_lowercase();
    if exit_code == Some(255)
        || [
            "ssh_unreachable",
            "exit status: 255",
            "status: 255",
            "connection refused",
            "connection timed out",
            "operation timed out",
            "could not resolve",
            "no route to host",
            "network is unreachable",
            "permission denied",
            "host key verification failed",
            "connection closed",
            "connection reset",
            "broken pipe",
            "banner exchange",
        ]
        .iter()
        .any(|needle| folded.contains(needle))
    {
        return "ssh_unreachable";
    }
    if exit_code == Some(127)
        || [
            "keel_not_installed",
            "keel: not found",
            "keel: command not found",
            "not found: keel",
        ]
        .iter()
        .any(|needle| folded.contains(needle))
    {
        return "keel_not_installed";
    }
    "probe_failed"
}

const REMOTE_KEEL_CHECK: &str = r#"
if command -v keel >/dev/null 2>&1 || [ -x "$HOME/.local/bin/keel" ] || [ -x /usr/local/bin/keel ] || [ -x /opt/homebrew/bin/keel ]; then
  printf 'present\n'
else
  printf 'missing\n'
fi
"#;

/// Check whether `keel` is installed on a target host without mutating it.
pub fn remote_keel_installed(target: Target<'_>) -> Result<bool> {
    if target.is_local() {
        return Ok(true);
    }
    let (status, output) = target.shell_status(REMOTE_KEEL_CHECK, &[], 5)?;
    if status.code() == Some(255) {
        anyhow::bail!("ssh_unreachable: remote SSH exited with 255");
    }
    ensure!(
        status.success(),
        "probe_failed: remote keel check exited with {status}"
    );
    Ok(std::str::from_utf8(&output)?.trim() == "present")
}

/// Determine an actionable unavailability reason for a failed target probe.
pub fn probe_unavailable_reason(target: Target<'_>, error: &anyhow::Error) -> &'static str {
    let text = format!("{error:#}");
    let classified = classify_unavailable_reason(!target.is_local(), None, &text);
    if target.is_local() || classified != "probe_failed" {
        return classified;
    }
    match remote_keel_installed(target) {
        Ok(false) => "keel_not_installed",
        Ok(true) => "probe_failed",
        Err(check_err) => classify_unavailable_reason(true, None, &format!("{check_err:#}")),
    }
}

pub fn audit(target: Target<'_>, check_spotlight: bool, detailed: bool) -> Result<Audit> {
    let mut audit = Audit::default();
    let marker_mode = if check_spotlight {
        "markers"
    } else {
        "no-markers"
    };
    let settings = workspace_settings::load(None)?;
    std::thread::scope(|scope| -> Result<()> {
        let inventory = scope.spawn(|| inventory(target, &settings, "sizes", marker_mode));
        let worktrees = scope.spawn(|| worktrees(target, &settings));
        let codex = scope.spawn(|| dead_codex_projects(target));
        let observation = scope.spawn(|| observation_generations(target));
        let tmpfs =
            (detailed && target.is_local()).then(|| scope.spawn(|| stale_tmpfs_dirs(target)));
        let inventory = inventory.join();
        let additional = [
            ("Git worktrees", worktrees.join()),
            ("Codex config", codex.join()),
            ("observation generations", observation.join()),
        ];

        let Inventory {
            findings,
            keel_installed,
            ..
        } = inventory
            .map_err(|_| anyhow::anyhow!("inventory worker failed"))?
            .context("probe managed directories")?;
        audit.findings = findings;
        if target.is_local() {
            audit.keel_installed = Some(true);
        } else if let Some(installed) = keel_installed {
            audit.keel_installed = Some(installed);
            if !installed {
                audit.unavailable_reason = Some("keel_not_installed");
            }
        }
        for (label, result) in additional {
            match result {
                Ok(Ok(findings)) => audit.findings.extend(findings),
                Ok(Err(error)) => audit.errors.push(format!("{label}: {error:#}")),
                Err(_) => audit.errors.push(format!("{label}: probe worker failed")),
            }
        }
        if let Some(worker) = tmpfs {
            match worker.join() {
                Ok(Ok((findings, status))) => {
                    audit.findings.extend(findings);
                    audit.tmpfs_coverage = Some(status);
                    if status == "partial" {
                        audit.errors.push("tmpfs /tmp: partial inventory".into());
                    }
                }
                _ => {
                    audit.tmpfs_coverage = Some("unavailable");
                    audit
                        .errors
                        .push("tmpfs /tmp: inventory unavailable".into());
                }
            }
        }
        Ok(())
    })?;
    summarize(&mut audit);
    Ok(audit)
}

fn summarize(audit: &mut Audit) {
    audit
        .findings
        .sort_by(|first, second| (&first.kind, &first.path).cmp(&(&second.kind, &second.path)));
    audit.estimated_reclaimable_bytes = audit
        .findings
        .iter()
        .filter_map(|finding| finding.estimated_reclaimable_bytes)
        .fold(0, u64::saturating_add);
}

// Run one transport at a time in a diagnostic host slot. Each read inherits
// the same fleet deadline. The explicit full audit retains parallel reads.
pub(crate) fn diagnostic_audit(target: Target<'_>, check_spotlight: bool) -> Result<Audit> {
    let marker_mode = if check_spotlight {
        "markers"
    } else {
        "no-markers"
    };
    let settings = workspace_settings::load(None)?;
    let Inventory {
        findings: inventory_findings,
        keel_installed,
        ..
    } = match inventory(target, &settings, "sizes", marker_mode) {
        Ok(res) => res,
        Err(err) => {
            if !target.is_local() {
                let reason = probe_unavailable_reason(target, &err);
                if reason == "ssh_unreachable" {
                    return Err(err.context("ssh_unreachable"));
                }
                if let Ok(mut fallback) = ssh_python_fallback(target, &settings) {
                    if reason == "keel_not_installed" {
                        fallback.unavailable_reason = Some("keel_not_installed");
                        fallback.keel_installed = Some(false);
                    } else if reason == "probe_failed" {
                        fallback.keel_installed = Some(true);
                    }
                    return Ok(fallback);
                }
                return Err(err.context(reason));
            }
            return Err(err);
        }
    };
    let mut audit = Audit {
        findings: inventory_findings,
        keel_installed: if target.is_local() {
            Some(true)
        } else {
            keel_installed
        },
        unavailable_reason: if !target.is_local() && keel_installed == Some(false) {
            Some("keel_not_installed")
        } else {
            None
        },
        ..Audit::default()
    };
    for (label, probe) in [
        (
            "Git worktrees",
            &(|| worktrees(target, &settings)) as &dyn Fn() -> Result<Vec<Finding>>,
        ),
        ("Codex config", &|| dead_codex_projects(target)),
        ("observation generations", &|| {
            observation_generations(target)
        }),
    ] {
        match probe() {
            Ok(findings) => audit.findings.extend(findings),
            Err(error) => audit.errors.push(format!("{label}: {error:#}")),
        }
    }
    if target.is_local() {
        match stale_tmpfs_dirs(target) {
            Ok((findings, status)) => {
                audit.findings.extend(findings);
                audit.tmpfs_coverage = Some(status);
                if status == "partial" {
                    audit.errors.push("tmpfs /tmp: partial inventory".into());
                }
            }
            Err(_) => {
                audit.tmpfs_coverage = Some("unavailable");
                audit
                    .errors
                    .push("tmpfs /tmp: inventory unavailable".into());
            }
        }
    }
    summarize(&mut audit);
    Ok(audit)
}

const SSH_PYTHON_FALLBACK: &str = r#"
import json, os, re, stat, sys, tempfile, time
from pathlib import Path

DEADLINE = time.monotonic() + 4.0
MAX_ENTRIES = 8192
findings = []
errors = []

def dir_stats(root):
    total_bytes = 0
    file_count = 0
    visited = 0
    try:
        st = root.lstat()
    except OSError:
        return None
    if not stat.S_ISDIR(st.st_mode):
        return None
    dev = st.st_dev
    stack = [root]
    while stack and visited < MAX_ENTRIES and time.monotonic() < DEADLINE:
        cur = stack.pop()
        try:
            with os.scandir(cur) as entries:
                for entry in entries:
                    visited += 1
                    if visited > MAX_ENTRIES or time.monotonic() >= DEADLINE:
                        break
                    try:
                        est = entry.stat(follow_symlinks=False)
                    except OSError:
                        continue
                    if stat.S_ISLNK(est.st_mode) or est.st_dev != dev:
                        continue
                    if stat.S_ISDIR(est.st_mode):
                        stack.append(Path(entry.path))
                    elif stat.S_ISREG(est.st_mode):
                        file_count += 1
                        total_bytes += est.st_size
        except OSError:
            continue
    return total_bytes, file_count

def safe_dir(path):
    try:
        cur = path
        home = Path.home()
        if not cur.exists() or cur.is_symlink():
            return False
        if not stat.S_ISDIR(cur.lstat().st_mode):
            return False
        while cur != home and cur != cur.parent:
            if cur.is_symlink():
                return False
            cur = cur.parent
        return True
    except OSError:
        return False

home = Path.home()
inventory = json.loads(sys.argv[1])

# Mirror Template::expand in managed_paths.rs on this host.
def expand(alternatives):
    for name, sub in alternatives:
        if not name:
            return Path(sub)
        value = Path(home if name == "HOME" else os.environ.get(name, ""))
        if name == "HOME" or (value.is_absolute() and value != home and value not in home.parents):
            return value / sub
    return None

# 1. Allowlisted cache and temp build directories (aligned with housekeep.rs logical sizes).
seen = set()
for cache in inventory["caches"]:
    root = expand(cache["root"])
    if root is None or root in seen:
        continue
    seen.add(root)
    present = [root / sub for sub in cache["subdirs"] if safe_dir(root / sub)]
    if not present and cache["whole_root"] and safe_dir(root):
        present = [root]
    for candidate in present:
        stats = dir_stats(candidate)
        if stats is not None:
            findings.append({
                "kind": "dev_cache",
                "path": str(candidate),
                "detail": "logical cache size, before any cleanup policy",
                "estimated_reclaimable_bytes": stats[0],
            })

uid = os.getuid()
tmp_root = Path(tempfile.gettempdir())
try:
    if tmp_root.is_dir() and not tmp_root.is_symlink():
        with os.scandir(tmp_root) as entries:
            for idx, entry in enumerate(entries):
                if idx >= 64 or time.monotonic() >= DEADLINE:
                    break
                if not entry.name.startswith(("keel-build-", "cargo-target-", "uv-cache-")):
                    continue
                try:
                    est = entry.stat(follow_symlinks=False)
                except OSError:
                    continue
                if stat.S_ISDIR(est.st_mode) and est.st_uid == uid:
                    stats = dir_stats(Path(entry.path))
                    if stats is not None:
                        findings.append({
                            "kind": "dev_cache",
                            "path": entry.path,
                            "detail": "allowlisted temporary build/cache directory",
                            "estimated_reclaimable_bytes": stats[0],
                        })
except OSError:
    pass

# 2. ~/.codex/sessions and stale ~/.codex/config.toml project entries.
codex_sessions = home / ".codex/sessions"
if safe_dir(codex_sessions):
    stats = dir_stats(codex_sessions)
    if stats is not None and (stats[0] > 0 or stats[1] > 0):
        findings.append({
            "kind": "codex_sessions",
            "path": str(codex_sessions),
            "detail": f"Codex session store ({stats[1]} files, {stats[0]} bytes); protected from auto-cleanup",
            "estimated_reclaimable_bytes": None,
        })

codex_cfg = home / ".codex/config.toml"
try:
    if codex_cfg.exists() and not codex_cfg.is_symlink() and stat.S_ISREG(codex_cfg.lstat().st_mode):
        fd = os.open(codex_cfg, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as fh:
            raw = fh.read(1024 * 1024 + 1)
        if len(raw) <= 1024 * 1024:
            text = raw.decode("utf-8", "replace")
            for m in re.finditer(r'^\s*\[projects\.(?:"([^"]+)"|\'([^\']+)\')\]', text, re.M):
                proj = m.group(1) or m.group(2)
                if proj and proj.startswith("/") and ".." not in proj.split("/"):
                    p = Path(proj)
                    if not p.exists() and not p.is_symlink():
                        findings.append({
                            "kind": "dead_codex_project",
                            "path": proj,
                            "detail": "path in the Codex projects table no longer exists",
                            "estimated_reclaimable_bytes": None,
                        })
except OSError:
    pass

# 3. Linked worktrees below hidden home directories and managed roots.
def check_worktree(wt):
    kind = detail = None
    try:
        fd = os.open(wt / ".git", os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as fh:
            ptr = fh.read(4096).decode("utf-8", "replace").strip()
        if not ptr.startswith("gitdir: "):
            kind, detail = "broken_git_worktree", "Git worktree .git pointer is invalid"
        else:
            target = Path(ptr[8:].strip())
            if not target.is_absolute():
                target = (wt / target).resolve()
            if not target.exists():
                kind, detail = "prunable_git_worktree", "Git worktree metadata target is missing"
    except OSError:
        kind, detail = "broken_git_worktree", "Git worktree metadata could not be read"
    if kind:
        findings.append({
            "kind": kind,
            "path": str(wt),
            "detail": detail,
            "estimated_reclaimable_bytes": None,
        })

skipped = {home / name for name in inventory["skip"]}
level = [(root, 0) for root in map(expand, inventory["worktree_roots"]) if root and safe_dir(root)]
try:
    with os.scandir(home) as entries:
        for entry in entries:
            path = Path(entry.path)
            if entry.name.startswith(".") and entry.is_dir(follow_symlinks=False) and path not in skipped:
                level.append((path, 0))
except OSError as exc:
    errors.append(f"worktrees: {exc}")
visited = 0
# Breadth first, so shallow pools are found before the entry budget ends.
while level and visited < MAX_ENTRIES and time.monotonic() < DEADLINE:
    following = []
    for directory, depth in level:
        try:
            with os.scandir(directory) as entries:
                for entry in entries:
                    visited += 1
                    if visited >= MAX_ENTRIES or time.monotonic() >= DEADLINE:
                        break
                    if entry.name == ".git" and entry.is_file(follow_symlinks=False):
                        check_worktree(directory)
                    elif (depth < 4 and entry.name not in (".git", "node_modules", ".venv")
                            and entry.is_dir(follow_symlinks=False)):
                        following.append((Path(entry.path), depth + 1))
        except OSError:
            continue
        if visited >= MAX_ENTRIES or time.monotonic() >= DEADLINE:
            break
    level = following
if level:
    errors.append("worktrees: scan stopped at its budget")

print(json.dumps({"findings": findings[:256], "errors": errors[:32]}))
"#;

#[derive(Deserialize)]
struct FallbackPayload {
    #[serde(default)]
    findings: Vec<FallbackFinding>,
    #[serde(default)]
    errors: Vec<String>,
}

#[derive(Deserialize)]
struct FallbackFinding {
    kind: String,
    path: String,
    detail: String,
    estimated_reclaimable_bytes: Option<u64>,
}

fn static_fallback_kind(kind: &str) -> Result<&'static str> {
    match kind {
        "dev_cache" => Ok("dev_cache"),
        "codex_sessions" => Ok("codex_sessions"),
        "dead_codex_project" => Ok("dead_codex_project"),
        "prunable_git_worktree" => Ok("prunable_git_worktree"),
        "broken_git_worktree" => Ok("broken_git_worktree"),
        "stale_tmpfs_dir" => Ok("stale_tmpfs_dir"),
        "inspection_unavailable" => Ok("inspection_unavailable"),
        _ => anyhow::bail!("unsupported fallback finding kind: {kind}"),
    }
}

/// Parse JSON output from the read-only Python SSH hygiene fallback probe.
pub fn parse_ssh_python_fallback(raw_json: &[u8]) -> Result<Audit> {
    ensure!(
        raw_json.len() <= MAX_FALLBACK_BYTES,
        "python fallback response exceeds limit"
    );
    let payload: FallbackPayload = serde_json::from_slice(raw_json)?;
    ensure!(
        payload.findings.len() <= MAX_FALLBACK_FINDINGS,
        "python fallback finding count exceeds limit"
    );
    let mut audit = Audit::default();
    for item in payload.findings {
        let kind = static_fallback_kind(&item.kind)?;
        let path = Path::new(&item.path);
        ensure!(
            absolute_without_traversal(path) && !item.path.contains('\0'),
            "invalid fallback finding path"
        );
        let detail: String = item
            .detail
            .chars()
            .filter(|c| !c.is_control())
            .take(240)
            .collect();
        audit.findings.push(Finding {
            kind,
            path: item.path,
            detail,
            estimated_reclaimable_bytes: item.estimated_reclaimable_bytes,
        });
    }
    audit.errors = payload
        .errors
        .into_iter()
        .take(32)
        .map(|err| err.chars().filter(|c| !c.is_control()).take(200).collect())
        .collect();
    summarize(&mut audit);
    audit.source = Some("ssh_python_fallback");
    audit.finding_groups = Some(group_findings(&audit.findings));
    Ok(audit)
}

/// Run the bounded read-only Python 3 inline hygiene probe over SSH when `keel` is missing remotely.
pub(crate) fn ssh_python_fallback(target: Target<'_>, settings: &Settings) -> Result<Audit> {
    let inventory = managed_paths::python_inventory(settings);
    let output = target.shell(
        "exec python3 -IBS -c \"$1\" \"$2\"",
        &[SSH_PYTHON_FALLBACK, &inventory],
        15,
    )?;
    parse_ssh_python_fallback(&output)
}

/// Managed directories that exist and lack an index marker (macOS only).
pub fn spotlight(target: Target<'_>) -> Result<Vec<Finding>> {
    let settings = workspace_settings::load(None)?;
    Ok(inventory(target, &settings, "no-sizes", "markers")?
        .findings
        .into_iter()
        .filter(|finding| finding.kind == MISSING_MARKER)
        .collect())
}

/// Every managed directory on this host, and whether its marker is missing.
pub(crate) fn local_markers(settings: &Settings) -> Result<Vec<(PathBuf, bool)>> {
    Ok(inventory(Target::local(), settings, "no-sizes", "markers")?.markers)
}

/// Arguments for `INVENTORY`. `g` starts a cache root and holds its template,
/// `c` is a directory below it, `f` is the root itself when no `c` was found,
/// `m` is the template of a directory that needs a marker, and `s` is a hidden
/// home directory that holds no worktrees.
fn inventory_args(settings: &Settings, sizes: &str, markers: &str) -> Vec<String> {
    let mut args = vec![sizes.to_owned(), markers.to_owned()];
    for cache in caches::cache_roots() {
        let root = format!("g:{}", cache.root.encode());
        match sizes {
            "sizes" => {
                args.push(root);
                args.extend(cache.subdirs.iter().map(|sub| format!("c:{sub}")));
                if cache.whole_root {
                    args.push("f:".into());
                }
            }
            "cleanable" if cache.cleaner.is_some() => args.extend([root, "c:".into()]),
            _ => {}
        }
    }
    if markers == "markers" {
        args.extend(
            managed_paths::marker_dirs(settings)
                .iter()
                .map(|dir| format!("m:{}", dir.encode())),
        );
        args.extend(
            managed_paths::skipped_names()
                .iter()
                .map(|name| format!("s:{name}")),
        );
    }
    args
}

#[derive(Default)]
struct Inventory {
    findings: Vec<Finding>,
    keel_installed: Option<bool>,
    markers: Vec<(PathBuf, bool)>,
}

fn inventory(
    target: Target<'_>,
    settings: &Settings,
    sizes: &str,
    markers: &str,
) -> Result<Inventory> {
    let args = inventory_args(settings, sizes, markers);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let bytes = target.shell(&INVENTORY.replace("@EXPAND@", EXPAND_SH), &args, 35)?;
    let mut inventory = Inventory::default();
    let mut fields = null_fields(std::str::from_utf8(&bytes)?);
    while let Some(kind) = fields.next() {
        let path = fields
            .next()
            .context("incomplete inspection record")?
            .to_owned();
        let value = fields.next().context("incomplete inspection record")?;
        if kind == "keel_installed" {
            inventory.keel_installed = Some(value == "1");
            continue;
        }
        if matches!(kind, "metadata_present" | "metadata_never_index") {
            let missing = kind == "metadata_never_index";
            inventory.markers.push((PathBuf::from(&path), missing));
            if !missing {
                continue;
            }
        }
        let finding = match kind {
            "metadata_never_index" => Finding::new(
                MISSING_MARKER,
                path,
                "managed directory has no regular .metadata_never_index marker",
            ),
            "cache" => Finding::sized(
                "dev_cache",
                path,
                "logical cache size, before any cleanup policy",
                value.parse()?,
            ),
            "linux_generation" => Finding::sized(
                "unreferenced_generation",
                path,
                "unselected by current/previous/rollback links, newest inactive retained",
                value.parse()?,
            ),
            "unavailable" => Finding::new("inspection_unavailable", path, value),
            _ => anyhow::bail!("unknown inspection record"),
        };
        inventory.findings.push(finding);
    }
    Ok(inventory)
}

pub const MISSING_MARKER: &str = "missing_metadata_never_index";

fn null_fields(text: &str) -> impl Iterator<Item = &str> {
    text.split_terminator('\0')
}

// du reports allocated KiB, does not follow symlinks by default, and stays on
// one file system. Keep linked and newest inactive Linux generations.
const INVENTORY: &str = r#"
set -eu
sizes=$1
markers=$2
shift 2
base="${HOME:?HOME is not set}"
os=$(uname -s)
@EXPAND@
record() { printf '%s\0%s\0%s\0' "$1" "$2" "$3"; }
managed_directory() {
  [ -d "$1" ] || return 1
  candidate=$1
  # A relocated directory sits outside the home directory, so also stop at /.
  while [ -n "$candidate" ] && [ "$candidate" != "$base" ]; do
    [ ! -L "$candidate" ] || return 1
    candidate=${candidate%/*}
  done
}
size() {
  if usage=$(du -skx "$2"); then
    bytes=$(printf '%s\n' "$usage" | awk 'NR == 1 && $1 ~ /^[0-9]+$/ {printf "%.0f", $1 * 1024}')
    if [ -n "$bytes" ]; then record "$1" "$2" "$bytes"; return; fi
  fi
  record unavailable "$2" "allocated size could not be measured"
}
# GNU find prints sizes itself, which is several times faster than ls.
if find / -maxdepth 0 -printf '' >/dev/null 2>&1; then gnu_find=1; else gnu_find=0; fi
file_sizes() {
  if [ "$gnu_find" = 1 ]; then
    find "$1" -xdev -type f -printf '%s\n' 2>/dev/null
  else
    find "$1" -xdev -type f -exec ls -ln {} + 2>/dev/null | awk '{print $5}'
  fi
}
logical_size() {
  if bytes=$(file_sizes "$2" | awk '{sum += $1} END {printf "%.0f", sum + 0}'); then
    record "$1" "$2" "$bytes"
    return
  fi
  record unavailable "$2" "logical size could not be measured"
}

if [ "$sizes" = sizes ]; then
  if command -v keel >/dev/null 2>&1 || [ -x "$base/.local/bin/keel" ] || [ -x /usr/local/bin/keel ] || [ -x /opt/homebrew/bin/keel ]; then
    record keel_installed "" "1"
  else
    record keel_installed "" "0"
  fi
fi

# Start no further size reads after this many seconds, so one large cache does
# not cost the whole inventory. The caller still bounds the complete probe.
size_seconds=20
started=$(date +%s)
found=0
root=
seen=$newline
marked=$newline
skips=
marker() {
  # Report each existing directory once, whatever names it.
  case "$marked" in *"$newline$1$newline"*) return 0 ;; esac
  marked=$marked$1$newline
  managed_directory "$1" || return 0
  if [ ! -f "$1/.metadata_never_index" ] || [ -L "$1/.metadata_never_index" ]; then
    record metadata_never_index "$1" ""
  else
    record metadata_present "$1" ""
  fi
}
for entry do
  value=${entry#?:}
  case "$entry" in
    g:*)
      found=0
      expand "$value" || root=
      case "$seen" in *"$newline$root$newline"*) root= ;; esac
      seen=$seen$root$newline
      continue ;;
    c:*) path=$root${value:+/$value} ;;
    f:*) [ "$found" = 0 ] || continue; path=$root ;;
    m:*)
      if [ "$os" = Darwin ] && expand "$value"; then marker "$root"; fi
      continue ;;
    s:*) skips="$skips $value"; continue ;;
    *) continue ;;
  esac
  if [ -z "$root" ] || ! managed_directory "$path"; then continue; fi
  found=1
  if [ $(($(date +%s) - started)) -ge "$size_seconds" ]; then
    record unavailable "$path" "size skipped at the inventory time budget"
  else
    logical_size cache "$path"
  fi
done

# Mark one worktree pool per hidden home directory: the deepest directory that
# contains every linked worktree below it. Skipped names never contain spaces.
if [ "$markers" = markers ] && [ "$os" = Darwin ]; then
  hidden_roots $skips | while IFS= read -r hidden; do
    find "$hidden" -maxdepth 5 \( -name node_modules -o -name .venv \) -prune -o \
      -name .git -type f -print 2>/dev/null | {
      pool=
      while IFS= read -r git_file; do
        parent=${git_file%/.git}
        parent=${parent%/*}
        if [ "$parent" = "$base" ]; then continue; fi
        [ -n "$pool" ] || pool=$parent
        while [ -n "$pool" ]; do
          case "$parent/" in "$pool"/*) break ;; esac
          pool=${pool%/*}
        done
      done
      if [ -n "$pool" ] && [ "$pool" != "$base" ]; then marker "$pool"; fi
    }
  done
fi

if [ "$sizes" = sizes ] && [ "$os" = Linux ] && [ -d /opt/omnigent ]; then
  root=$(cd -P /opt/omnigent && pwd -P)
  active=$(cd -P "$root/current" && pwd -P) || active=
  if [ "${active%/*}" != "$root" ]; then
    record unavailable "$root" "cannot resolve the current Omnigent generation"
    exit 0
  fi
  case "$active" in
    "$root"/gen-*) ;;
    *) record unavailable "$root" "current does not select a gen-* directory"; exit 0 ;;
  esac
  previous=$(cd -P "$root/previous" && pwd -P) || previous=
  rollback=$(cd -P "$root/rollback" && pwd -P) || rollback=
  for link in previous rollback; do
    if [ -L "$root/$link" ] && [ ! -d "$root/$link" ]; then
      record unavailable "$root/$link" "cannot resolve a retained Omnigent generation"
      exit 0
    fi
  done
  processes=$(ps -axww -o command=) || {
    record unavailable "$root" "cannot read process commands"
    exit 0
  }

  newest=
  for path in "$root"/gen-*; do
    if [ ! -d "$path" ] || [ -L "$path" ] || [ "$path" = "$active" ]; then continue; fi
    if [ -z "$newest" ] || [ "$path" -nt "$newest" ]; then newest=$path; fi
  done
  for path in "$root"/gen-*; do
    if [ ! -d "$path" ] || [ -L "$path" ]; then continue; fi
    case "$path" in "$active"|"$previous"|"$rollback"|"$newest") continue ;; esac
    if [ -n "$previous" ] && [ "${previous#"$path"/}" != "$previous" ]; then continue; fi
    if [ -n "$rollback" ] && [ "${rollback#"$path"/}" != "$rollback" ]; then continue; fi
    case "$processes" in *"$path"*) continue ;; esac
    size linux_generation "$path"
  done
fi
"#;

// Time for the local filesystem probe and candidate sizing. Reserve the
// subprocess reap allowance when deciding whether another size read can start.
const TMPFS_BUDGET_SECONDS: u64 = 3;
const TMPFS_ENTRY_LIMIT: usize = 40;
const TMPFS_SIZE_LIMIT: usize = 20;
const TMPFS_PROBE: &str = r#"
set -eu
[ "$(uname -s)" = Linux ] || { printf 'not_applicable\n'; exit 0; }
fs=$(df -PkT /tmp)
set -- $(printf '%s\n' "$fs" | awk 'NR == 2 && $4 ~ /^[0-9]+$/ { print $2, $4 }')
[ "$#" -eq 2 ] || exit 1
[ "$1" = tmpfs ] || { printf 'not_applicable\n'; exit 0; }
[ "$2" -ge 524288 ] || { printf 'below_threshold\n'; exit 0; }
id -u
"#;

fn stale_tmpfs_dirs(target: Target<'_>) -> Result<(Vec<Finding>, &'static str)> {
    let local_limit = Instant::now() + Duration::from_secs(TMPFS_BUDGET_SECONDS);
    let deadline = target
        .deadline()
        .map_or(local_limit, |deadline| deadline.min(local_limit));
    let output = target.shell(TMPFS_PROBE, &[], 1)?;
    let label = std::str::from_utf8(&output)?.trim();
    let uid = match label {
        "not_applicable" => return Ok((Vec::new(), "not_applicable")),
        "below_threshold" => return Ok((Vec::new(), "below_threshold")),
        uid => uid.parse::<u32>()?,
    };
    scan_tmpfs(Path::new("/tmp"), uid, deadline, |path| {
        let output = bounded_output(Command::new("du").args(["-skx", "--"]).arg(path), 1).ok()?;
        let kib = std::str::from_utf8(&output)
            .ok()?
            .split_whitespace()
            .next()?;
        kib.parse::<u64>().ok()?.checked_mul(1024)
    })
}

fn scan_tmpfs(
    root: &Path,
    uid: u32,
    deadline: Instant,
    mut size: impl FnMut(&Path) -> Option<u64>,
) -> Result<(Vec<Finding>, &'static str)> {
    let mut findings = Vec::new();
    let mut status = "complete";
    let mut sized = 0;
    for (index, entry) in fs::read_dir(root)?.enumerate() {
        if index == TMPFS_ENTRY_LIMIT || Instant::now() >= deadline {
            status = "partial";
            break;
        }
        let Ok(entry) = entry else {
            status = "partial";
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            status = "partial";
            continue;
        };
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            status = "partial";
            continue;
        };
        if !meta.is_dir()
            || meta.uid() != uid
            || matches!(
                name,
                ".X11-unix"
                    | ".ICE-unix"
                    | ".Test-unix"
                    | ".font-unix"
                    | ".XIM-unix"
                    | "node-compile-cache"
            )
            || [
                "systemd-private-",
                "ssh-",
                "tmux-",
                "claude-",
                "omnigent-",
                "runner-specs-",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            status = "partial";
            continue;
        };
        if !modified
            .elapsed()
            .is_ok_and(|age| age >= Duration::from_secs(86400))
        {
            continue;
        }
        if sized == TMPFS_SIZE_LIMIT
            || deadline.saturating_duration_since(Instant::now())
                < Duration::from_secs(1) + crate::process::REAP_GRACE
        {
            status = "partial";
            break;
        }
        sized += 1;
        match size(&path) {
            Some(bytes) if bytes >= 64 * crate::schema::MIB => findings.push(Finding::new(
                "stale_tmpfs_dir",
                path.to_string_lossy().into_owned(),
                &format!("Old directory on tmpfs /tmp ({bytes} bytes). Activity and reclaimability are unknown."),
            )),
            Some(_) => {}
            None => status = "partial",
        }
    }
    Ok((findings, status))
}

fn worktrees(target: Target<'_>, settings: &Settings) -> Result<Vec<Finding>> {
    let roots: Vec<_> = managed_paths::worktree_roots(settings)
        .iter()
        .map(Template::encode)
        .collect();
    let count = roots.len().to_string();
    let mut args = vec![count.as_str()];
    args.extend(roots.iter().map(String::as_str));
    args.extend(managed_paths::skipped_names());
    let script = WORKTREES.replace("@EXPAND@", EXPAND_SH);
    let output = target.shell(&script, &args, 35)?;
    ensure!(output != b"symlink\0", "symlinked managed worktree path");
    Ok(parse_worktree_records(std::str::from_utf8(&output)?))
}

/// Live worktrees in the shared cleanup buckets, so `keel inspect --clean`
/// and `keel cleanup` classify every worktree the same way.
fn live_worktree_findings(
    home: &Path,
    settings: &Settings,
    fleet: Option<&crate::schema::Fleet>,
) -> Result<Vec<Finding>> {
    let buckets = crate::housekeep::live_worktree_buckets(home, settings, fleet)?;
    Ok(buckets
        .all()
        .map(|worktree| {
            let (kind, detail) = match worktree.bucket {
                "merged_clean" => (
                    "merged_clean",
                    "merged and clean; remove with keel cleanup --apply --tier safe --approve-merged-worktrees".to_owned(),
                ),
                "unmerged_clean" => (
                    "unmerged_clean",
                    "unmerged but clean; remove only with --approve-unmerged-worktrees".to_owned(),
                ),
                "prunable" => (
                    "prunable_git_worktree",
                    "Git marked worktree metadata as prunable".to_owned(),
                ),
                _ => (
                    "dirty_or_active",
                    format!("protected: {}", worktree.reasons.join(", ")),
                ),
            };
            Finding::sized(kind, worktree.path.clone(), &detail, worktree.bytes)
        })
        .collect())
}

const WORKTREES: &str = r#"
set -eu
base="${HOME:?HOME is not set}"
count=$1
shift
@EXPAND@
# Collect the managed roots, one per line.
roots=
while [ "$count" -gt 0 ]; do
  template=$1
  shift
  count=$((count - 1))
  expand "$template" || continue
  candidate=$root
  while [ -n "$candidate" ] && [ "$candidate" != "$base" ]; do
    if [ -L "$candidate" ]; then printf 'symlink\0'; exit 0; fi
    candidate=${candidate%/*}
  done
  roots="$roots$root$newline"
done
roots="$roots$(hidden_roots "$@")"
printf '%s\n' "$roots" | while IFS= read -r root; do
  if [ -n "$root" ] && [ -d "$root" ]; then
    printf 'managed %s\0\0' "$(cd -P "$root" && pwd -P)"
  fi
done
if ! command -v git >/dev/null 2>&1; then
  printf 'unavailable Git is required to enumerate worktrees\0\0'
  exit 0
fi
if git rev-parse --git-dir >/dev/null 2>&1; then
  git --no-optional-locks worktree list --porcelain -z --expire now || :
fi
printf '%s\n' "$roots" | while IFS= read -r root; do
  if [ -z "$root" ] || [ ! -d "$root" ]; then continue; fi
  root=$(cd -P "$root" && pwd -P)
  if ! find "$root" -maxdepth 5 \( -name node_modules -o -name .venv \) -prune -o \
      -name .git -type f -exec sh -c '
        for metadata do
          repo=${metadata%/.git}
          git --no-optional-locks -C "$repo" worktree list --porcelain -z --expire now ||
            printf "broken %s\0\0" "$repo"
        done
      ' keel-git {} +; then
    printf 'unavailable managed Git worktree scan incomplete\0\0'
  fi
done
"#;

fn parse_worktree_records(text: &str) -> Vec<Finding> {
    let mut managed_roots = Vec::new();
    let mut candidates = BTreeMap::new();
    let mut findings = Vec::new();
    let mut record = Vec::new();
    for field in null_fields(text).chain(std::iter::once("")) {
        if !field.is_empty() {
            record.push(field);
            continue;
        }
        if let Some(header) = record.first().copied() {
            if let Some(root) = header.strip_prefix("managed ") {
                managed_roots.push(Path::new(root));
            } else if let Some(path) = header.strip_prefix("broken ") {
                candidates.insert(
                    path,
                    (
                        "broken_git_worktree",
                        "Git could not read worktree metadata",
                    ),
                );
            } else if let Some(detail) = header.strip_prefix("unavailable ") {
                findings.push(Finding::new(
                    "inspection_unavailable",
                    String::new(),
                    detail,
                ));
            } else if let Some(path) = header.strip_prefix("worktree ") {
                let prunable = record
                    .iter()
                    .any(|field| *field == "prunable" || field.starts_with("prunable "));
                let locked = record
                    .iter()
                    .any(|field| *field == "locked" || field.starts_with("locked "));
                if prunable && !locked {
                    candidates.insert(
                        path,
                        (
                            "prunable_git_worktree",
                            "Git marked worktree metadata as prunable",
                        ),
                    );
                }
            }
        }
        record.clear();
    }
    findings.extend(candidates.into_iter().filter_map(|(path, (kind, detail))| {
        let path = Path::new(path);
        (absolute_without_traversal(path)
            && managed_roots.iter().any(|root| {
                absolute_without_traversal(root) && path != *root && path.starts_with(root)
            }))
        .then(|| Finding::new(kind, path.to_string_lossy().into_owned(), detail))
    }));
    findings
}

#[derive(Deserialize)]
struct CodexConfig {
    #[serde(default)]
    projects: BTreeMap<String, toml::Table>,
}

fn absolute_without_traversal(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|part| part == Component::ParentDir)
}

fn codex_projects(body: &str) -> Result<Vec<String>> {
    let config: CodexConfig =
        toml::from_str(body).map_err(|_| anyhow::anyhow!("invalid Codex TOML"))?;
    Ok(config
        .projects
        .into_keys()
        .filter(|key| {
            let path = Path::new(key);
            absolute_without_traversal(path)
                && path.parent().is_some()
                && key.len() <= 4096
                && !key.contains('\0')
        })
        .collect())
}

fn dead_codex_projects(target: Target<'_>) -> Result<Vec<Finding>> {
    let read_limit = (MAX_CODEX_BYTES + 1).to_string();
    let bytes = target.shell(
        r#"
        dir="${HOME:?HOME is not set}/.codex"
        path="$dir/config.toml"
        if [ -L "$dir" ] || [ -L "$path" ]; then printf L; exit 0; fi
        if [ -f "$path" ]; then
          printf F
          head -c "$1" "$path"
        elif [ -e "$path" ]; then
          exit 1
        fi
        "#,
        &[&read_limit],
        12,
    )?;
    let bytes = match bytes.as_slice() {
        [] => return Ok(Vec::new()),
        [b'L'] => anyhow::bail!("symlinked Codex config path"),
        [b'F', body @ ..] => body,
        _ => anyhow::bail!("invalid Codex config probe response"),
    };
    ensure!(bytes.len() <= MAX_CODEX_BYTES, "Codex config exceeds 1 MiB");
    let projects = codex_projects(std::str::from_utf8(bytes)?)?;
    let mut findings = Vec::new();
    for batch in projects.chunks(16) {
        let args: Vec<_> = batch.iter().map(String::as_str).collect();
        let missing = target.shell(MISSING_PATHS, &args, 12)?;
        for path in null_fields(std::str::from_utf8(&missing)?) {
            ensure!(
                args.contains(&path),
                "unexpected path in Codex probe output"
            );
            findings.push(Finding::new(
                "dead_codex_project",
                path.into(),
                "path in the Codex projects table no longer exists",
            ));
        }
    }
    Ok(findings)
}

const MISSING_PATHS: &str = r#"
set -eu
for path do
  if [ -e "$path" ] || [ -L "$path" ]; then continue; fi
  parent=${path%/*}
  while [ -n "$parent" ] && [ ! -d "$parent" ]; do parent=${parent%/*}; done
  if [ -x "${parent:-/}" ]; then printf '%s\0' "$path"; fi
done
"#;

#[derive(Deserialize)]
struct ObservationPlan {
    status: String,
    #[serde(default)]
    prune: Vec<ObservationCandidate>,
    #[serde(default)]
    blockers: Vec<String>,
}

#[derive(Deserialize)]
struct ObservationCandidate {
    generation: String,
    bytes: u64,
}

fn observation_generations(target: Target<'_>) -> Result<Vec<Finding>> {
    let bytes = target.shell(
        r#"
        state="${HOME:?HOME is not set}/.agents/state/observation"
        base="$state/serve/generations"
        if [ ! -d "$base" ]; then exit 0; fi
        printf '%s\0' "$base"
        if command -v agent-kit >/dev/null 2>&1; then
          agent-kit observe --state-dir "$state" serve generations --json
        fi
        "#,
        &[],
        45,
    )?;
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let output = std::str::from_utf8(&bytes)?;
    let (base, json) = output
        .split_once('\0')
        .context("incomplete observation plan")?;
    if json.is_empty() {
        return Ok(vec![Finding::new(
            "inspection_unavailable",
            base.into(),
            "agent-kit is required to check generation references",
        )]);
    }
    let plan: ObservationPlan = serde_json::from_str(json)?;
    ensure!(
        plan.status == "planned",
        "observation owner did not return a generation plan"
    );
    if !plan.blockers.is_empty() {
        return Ok(vec![Finding::new(
            "inspection_unavailable",
            base.into(),
            "observation owner reported retention blockers",
        )]);
    }
    let mut seen = BTreeSet::new();
    let mut findings = Vec::new();
    for candidate in plan.prune {
        ensure!(
            candidate.generation.len() == 32
                && candidate
                    .generation
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                && seen.insert(candidate.generation.clone()),
            "invalid generation ID in observation plan"
        );
        let path = Path::new(base)
            .join(candidate.generation)
            .to_string_lossy()
            .into_owned();
        findings.push(Finding::sized(
            "unreferenced_generation",
            path,
            "observation owner reports no references or retention blockers",
            candidate.bytes,
        ));
    }
    Ok(findings)
}

#[derive(Serialize)]
struct CleanupPlan {
    status: &'static str,
    estimated_reclaimable_bytes: u64,
    actions: Vec<CleanupAction>,
    skipped: Vec<Finding>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CleanupAction {
    AddSpotlightMarker {
        path: PathBuf,
    },
    PruneCodexProjects {
        path: PathBuf,
        backup: PathBuf,
        projects: Vec<String>,
        #[serde(skip)]
        original: Vec<u8>,
        #[serde(skip)]
        updated: Vec<u8>,
    },
    CleanCache {
        path: PathBuf,
        argv: Vec<String>,
        estimated_bytes: u64,
    },
}

#[derive(Serialize)]
struct ActionResult {
    index: usize,
    status: &'static str,
    detail: Option<String>,
}

#[derive(Serialize)]
struct CleanupReceipt {
    kind: &'static str,
    status: &'static str,
    bytes_reclaimed: u64,
    plan: CleanupPlan,
    results: Vec<ActionResult>,
}

pub fn clean(
    fleet: Option<&crate::schema::Fleet>,
    apply: bool,
    machine_output: bool,
    out: &mut impl Write,
) -> Result<std::process::ExitCode> {
    let home = std::env::var_os("HOME").context("HOME is required")?;
    ensure!(Path::new(&home).is_absolute(), "HOME must be absolute");
    let home = ops_files::checked_path(Path::new(&home))?;
    ensure!(home.is_dir(), "HOME must be a directory");

    let local = super::local_host(fleet);
    let check_markers = local
        .model
        .is_none_or(|host| host.resources.spotlight_exclude_managed_dirs);
    let mut plan = cleanup_plan(&home, check_markers, fleet)?;
    if let Some(fleet) = fleet {
        for (id, host) in &fleet.hosts {
            if matches!(host.connection, crate::schema::Connection::Ssh { .. }) {
                plan.skipped.push(Finding::new(
                    "remote_host",
                    id.clone(),
                    "cleanup is local-only",
                ));
            }
        }
    }

    if !apply {
        output_plan(out, &plan, machine_output)?;
        return Ok(exit(false));
    }

    let mut receipt = CleanupReceipt {
        kind: "cleanup",
        status: "applied",
        bytes_reclaimed: 0,
        results: Vec::new(),
        plan,
    };
    for (index, action) in receipt.plan.actions.iter().enumerate() {
        let result = match receipt.status {
            "applied" => apply_cleanup(action, &home),
            _ => {
                receipt.results.push(ActionResult {
                    index,
                    status: "skipped",
                    detail: Some("earlier action failed".into()),
                });
                continue;
            }
        };
        let (status, detail) = match result {
            Ok(Some(bytes)) => {
                receipt.bytes_reclaimed = receipt.bytes_reclaimed.saturating_add(bytes);
                ("applied", None)
            }
            Ok(None) => (
                "skipped",
                Some("managed marker directory is now absent".into()),
            ),
            Err(error) => {
                receipt.status = "failed";
                ("failed", Some(format!("{error:#}")))
            }
        };
        receipt.results.push(ActionResult {
            index,
            status,
            detail,
        });
    }
    if machine_output {
        json(out, &receipt)?;
    } else {
        output_plan(out, &receipt.plan, false)?;
        writeln!(
            out,
            "{}: {} bytes reclaimed",
            receipt.status, receipt.bytes_reclaimed
        )?;
        for result in receipt.results {
            writeln!(
                out,
                "Action {}: {} {}",
                result.index,
                result.status,
                terminal(result.detail.as_deref().unwrap_or_default())
            )?;
        }
    }
    Ok(exit(receipt.status == "failed"))
}

fn output_plan(out: &mut impl Write, plan: &CleanupPlan, machine_output: bool) -> Result<()> {
    if machine_output {
        return json(out, plan);
    }
    writeln!(
        out,
        "Cleanup plan · {} estimated reclaimable bytes",
        plan.estimated_reclaimable_bytes
    )?;
    for action in &plan.actions {
        writeln!(out, "{}", serde_json::to_string(action)?)?;
    }
    for finding in &plan.skipped {
        writeln!(
            out,
            "Skip {}: {}",
            terminal(&finding.path),
            terminal(&finding.detail)
        )?;
    }
    Ok(())
}

fn cleanup_plan(
    home: &Path,
    check_markers: bool,
    fleet: Option<&crate::schema::Fleet>,
) -> Result<CleanupPlan> {
    let mut plan = CleanupPlan {
        status: "planned",
        estimated_reclaimable_bytes: 0,
        actions: Vec::new(),
        skipped: Vec::new(),
    };
    let marker_mode = if check_markers {
        "markers"
    } else {
        "no-markers"
    };
    let settings = workspace_settings::load(None)?;
    let env = |name: &str| std::env::var_os(name);
    let sets = caches::cache_sets(home, env);
    let inventory = inventory(Target::local(), &settings, "cleanable", marker_mode)?;
    for finding in inventory.findings {
        let path = Path::new(&finding.path);
        let set = sets.iter().find(|set| set.root == path);
        match (finding.kind, set) {
            (MISSING_MARKER, _) => {
                let candidate =
                    ops_files::checked_path(path).map(|path| path.join(".metadata_never_index"));
                if let Ok(marker) = candidate
                    && ops_files::require_outside_checkout(&marker).is_ok()
                    && matches!(fs::symlink_metadata(&marker), Err(e) if e.kind() == io::ErrorKind::NotFound)
                {
                    plan.actions
                        .push(CleanupAction::AddSpotlightMarker { path: marker });
                } else {
                    plan.skipped.push(Finding::new(
                        "protected_path",
                        finding.path,
                        "marker or parent is not safe to create",
                    ));
                }
            }
            ("dev_cache", Some(set)) => {
                if let Some(action) = plan_cache(set)? {
                    if let CleanupAction::CleanCache {
                        estimated_bytes, ..
                    } = &action
                    {
                        plan.estimated_reclaimable_bytes = plan
                            .estimated_reclaimable_bytes
                            .saturating_add(*estimated_bytes);
                    }
                    plan.actions.push(action);
                } else {
                    plan.skipped.push(Finding::new(
                        "protected_path",
                        finding.path,
                        "cleanup tool or safe cache directory unavailable",
                    ));
                }
            }
            _ => plan.skipped.push(Finding::new(
                "protected_path",
                finding.path,
                "outside the cleanup allowlist",
            )),
        }
    }
    let protected = managed_paths::worktree_roots(&settings)
        .iter()
        .filter_map(|root| root.expand(home, env))
        .chain([
            keel::state_dir::for_home(home)?,
            home.join(".codex/sessions"),
        ])
        .collect::<BTreeSet<_>>();
    for path in protected {
        if fs::symlink_metadata(&path).is_ok() {
            plan.skipped.push(Finding::new("protected_state", path.display().to_string(), "all Git worktrees (including dirty worktrees) and active session state are preserved"));
        }
    }
    match worktrees(Target::local(), &settings) {
        Ok(findings) => plan.skipped.extend(findings),
        Err(error) => plan.skipped.push(Finding::new(
            "inspection_unavailable",
            String::new(),
            &format!("Git worktree inventory: {error:#}"),
        )),
    }
    plan.skipped
        .extend(live_worktree_findings(home, &settings, fleet)?);
    let config_home =
        std::env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
    ensure!(config_home.is_absolute(), "CODEX_HOME must be absolute");
    if let Some(action) = plan_codex(&config_home.join("config.toml"), &mut plan.skipped)? {
        plan.actions.push(action);
    }
    Ok(plan)
}

fn plan_cache(set: &CacheSet) -> Result<Option<CleanupAction>> {
    let Some(Cleaner { tool, args }) = set.cleaner else {
        return Ok(None);
    };
    let Ok(root) = ops_files::checked_path(&set.root) else {
        return Ok(None);
    };
    let root_text = root.to_str().context("cache path must be UTF-8")?;
    let measured = set
        .paths
        .first()
        .and_then(|path| path.strip_prefix(&set.root).ok())
        .map_or_else(|| root.clone(), |sub| root.join(sub));
    let Some(tool) = find_tool(tool) else {
        return Ok(None);
    };
    if cache_is_safe(&measured).is_err() {
        return Ok(None);
    }
    let estimated_bytes = usage(&measured)?;
    let mut argv = vec![tool];
    argv.extend(args.iter().map(|arg| arg.replace("{root}", root_text)));
    Ok(Some(CleanupAction::CleanCache {
        path: measured,
        argv,
        estimated_bytes,
    }))
}

fn find_tool(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| {
            let executable = dir.join(name);
            let meta = fs::metadata(&executable).ok()?;
            (meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                .then(|| executable.to_str().map(str::to_owned))
                .flatten()
        })
}

fn cache_is_safe(path: &Path) -> Result<()> {
    let path = ops_files::checked_path(path)?;
    ops_files::require_outside_checkout(&path)?;
    let root = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    ensure!(root.is_dir(), "cache root must be a directory");
    let root_device = std::os::unix::fs::MetadataExt::dev(&root);
    let mut dirs = vec![path];
    let mut entries = 0;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            entries += 1;
            ensure!(
                entries <= 200_000,
                "cache safety scan exceeds 200000 entries"
            );
            let meta = fs::symlink_metadata(entry.path())?;
            ensure!(
                entry.file_name() != ".git"
                    && (meta.is_file() || meta.is_dir())
                    && std::os::unix::fs::MetadataExt::dev(&meta) == root_device,
                "cache contains protected Git, linked or special entries"
            );
            if meta.is_dir() {
                dirs.push(entry.path());
            }
        }
    }
    Ok(())
}

fn usage(path: &Path) -> Result<u64> {
    ops_files::checked_path(path)?;
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        other => ensure!(other?.is_dir(), "cache path must be a directory"),
    }
    let bytes = bounded_output(Command::new("/usr/bin/du").args(["-skx"]).arg(path), 35)?;
    let size = std::str::from_utf8(&bytes)?
        .split_ascii_whitespace()
        .next()
        .context("missing cache size")?;
    Ok(size.parse::<u64>()?.saturating_mul(1024))
}

fn plan_codex(path: &Path, skipped: &mut Vec<Finding>) -> Result<Option<CleanupAction>> {
    let path = ops_files::checked_path(path)?;
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => ensure!(other?.is_file(), "Codex config must be a regular file"),
    }
    ops_files::require_outside_checkout(&path)?;
    let config = ops_files::open_regular(&path)?;
    let original = ops_files::read_bounded(&config, MAX_CODEX_BYTES)?;
    let body = std::str::from_utf8(&original)?;
    let mut projects = Vec::new();
    for key in codex_projects(body)? {
        if is_missing(Path::new(&key)) {
            projects.push(key);
        } else {
            skipped.push(Finding::new(
                "protected_project",
                key,
                "live or cannot prove absent",
            ));
        }
    }
    if projects.is_empty() {
        return Ok(None);
    }

    let expected = without_projects(body, &projects)?;
    // Keep all original TOML bytes outside removable project sections.
    let mut updated = String::with_capacity(body.len());
    let mut omit = false;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            omit = toml::from_str::<toml::Table>(trimmed)
                .ok()
                .and_then(|mut table| table.remove("projects"))
                .and_then(|value| {
                    value
                        .as_table()
                        .and_then(|table| table.keys().next().cloned())
                })
                .is_some_and(|key| projects.contains(&key));
        }
        if !omit || trimmed.is_empty() || trimmed.starts_with('#') {
            updated.push_str(line);
        }
    }
    ensure!(
        toml::from_str::<toml::Table>(&updated).is_ok_and(|actual| actual == expected),
        "cannot prune this TOML layout without changing other settings"
    );
    let backup = ops_files::backup_path(&path, &original, MAX_CODEX_BYTES)?;
    Ok(Some(CleanupAction::PruneCodexProjects {
        path,
        backup,
        projects,
        original,
        updated: updated.into_bytes(),
    }))
}

fn without_projects(body: &str, projects: &[String]) -> Result<toml::Table> {
    let mut table = toml::from_str::<toml::Table>(body)?;
    let entries = table
        .get_mut("projects")
        .and_then(toml::Value::as_table_mut)
        .context("missing projects table")?;
    for key in projects {
        entries.remove(key);
    }
    if entries.is_empty() {
        table.remove("projects");
    }
    Ok(table)
}

fn is_missing(path: &Path) -> bool {
    ops_files::checked_path(path).is_ok()
        && matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
        && path
            .ancestors()
            .skip(1)
            .find_map(|parent| match fs::symlink_metadata(parent) {
                Ok(meta) => Some(meta.is_dir()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(_) => Some(false),
            })
            == Some(true)
}

fn apply_cleanup(action: &CleanupAction, home: &Path) -> Result<Option<u64>> {
    match action {
        CleanupAction::AddSpotlightMarker { path } => {
            let path = ops_files::checked_path(path)?;
            let parent = path.parent().context("marker directory is missing")?;
            if matches!(fs::symlink_metadata(parent), Err(error) if error.kind() == io::ErrorKind::NotFound)
            {
                return Ok(None);
            }
            ops_files::require_outside_checkout(&path)?;
            ops_files::create_new(&path, b"", 0o644)?;
            Ok(Some(0))
        }
        CleanupAction::CleanCache { path, argv, .. } => {
            let [tool, args @ ..] = argv.as_slice() else {
                anyhow::bail!("cache action missing command");
            };
            cache_is_safe(path)?;
            let before = usage(path)?;
            // Bound a cache tool by a two-minute execution budget, including I/O.
            bounded_output(Command::new(tool).args(args).current_dir(home), 120)?;
            Ok(Some(before.saturating_sub(usage(path)?)))
        }
        CleanupAction::PruneCodexProjects {
            path,
            backup,
            projects,
            original,
            updated,
        } => {
            ops_files::replace_with_backup(
                path,
                backup,
                original,
                updated,
                MAX_CODEX_BYTES,
                || {
                    ensure!(
                        projects.iter().all(|path| is_missing(Path::new(path))),
                        "project path changed"
                    );
                    Ok(())
                },
            )?;
            Ok(Some(0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_parser_filters_locked_live_external_and_duplicate_entries() {
        let records = concat!(
            "managed /home/example/.pool\0\0",
            "worktree /home/example/.pool/old task\0prunable gitdir file points to non-existent location\0\0",
            "worktree /home/example/.pool/old task\0prunable duplicate\0\0",
            "worktree /home/example/.pool/line\nbreak\0prunable\0\0",
            "worktree /home/example/.pool/held\0prunable missing\0locked maintenance\0\0",
            "worktree /home/example/.pool/active\0branch refs/heads/main\0\0",
            "worktree /home/example/.pool/../outside\0prunable\0\0",
            "worktree /home/example/.pool-other/task\0prunable missing\0\0",
        );
        let findings = parse_worktree_records(records);
        assert_eq!(findings.len(), 2);
        assert!(
            findings
                .iter()
                .all(|finding| finding.kind == "prunable_git_worktree")
        );
        assert!(
            findings
                .iter()
                .any(|finding| finding.path.ends_with("old task"))
        );
        assert!(
            findings
                .iter()
                .any(|finding| finding.path.ends_with("line\nbreak"))
        );
    }

    #[test]
    fn codex_config_selects_absolute_project_table_paths_only() {
        let config = r#"
        [mcp_servers.example]
        command = "/ignored/bin/tool"
        [projects.'/abs/worktree one']
        trust_level = "trusted"
        [projects."/abs/worktree.two"]
        trust_level = "untrusted"
        [projects.relative]
        trust_level = "trusted"
        [projects."/abs/../other"]
        trust_level = "trusted"
        "#;
        assert_eq!(
            codex_projects(config).unwrap(),
            ["/abs/worktree one", "/abs/worktree.two"]
        );
        assert!(codex_projects("[projects.'unterminated]").is_err());
    }

    #[test]
    fn path_probe_distinguishes_missing_and_present() {
        let output = Target::local()
            .shell(
                MISSING_PATHS,
                &[env!("CARGO_MANIFEST_DIR"), "/dev/no-keel-test-path"],
                3,
            )
            .unwrap();
        assert_eq!(output, b"/dev/no-keel-test-path\0");
    }

    #[test]
    fn tmpfs_inventory_reports_size_failures_caps_and_unknown_activity() -> Result<()> {
        let root = std::env::temp_dir().join(format!("keel-tmpfs-scan-{}", std::process::id()));
        fs::create_dir(&root)?;
        let uid = fs::metadata(&root)?.uid();
        let old = std::time::SystemTime::now() - Duration::from_secs(200_000);
        let create = |index: usize| -> Result<()> {
            let path = root.join(index.to_string());
            fs::create_dir(&path)?;
            fs::File::open(&path)?.set_modified(old)?;
            Ok(())
        };
        create(0)?;
        let held = fs::File::open(root.join("0"))?;
        let (active, coverage) =
            scan_tmpfs(&root, uid, Instant::now() + Duration::from_secs(10), |_| {
                Some(64 * crate::schema::MIB)
            })?;
        assert_eq!(coverage, "complete");
        assert_eq!(active.len(), 1);
        assert!(active[0].path.ends_with("/0"));
        assert!(active[0].estimated_reclaimable_bytes.is_none());
        assert!(
            active[0]
                .detail
                .contains("Activity and reclaimability are unknown")
        );
        for index in 1..=TMPFS_ENTRY_LIMIT {
            create(index)?;
        }
        let (capped, coverage) = scan_tmpfs(
            &root,
            !uid,
            Instant::now() + Duration::from_secs(10),
            |_| None,
        )?;
        assert!(capped.is_empty());
        assert_eq!(coverage, "partial");
        let (findings, coverage) =
            scan_tmpfs(&root, uid, Instant::now() + Duration::from_secs(10), |_| {
                Some(64 * crate::schema::MIB)
            })?;
        assert_eq!(coverage, "partial");
        assert_eq!(findings.len(), TMPFS_SIZE_LIMIT);
        assert!(
            findings
                .iter()
                .all(|f| f.estimated_reclaimable_bytes.is_none()
                    && f.detail.contains("Activity and reclaimability are unknown"))
        );
        let (denied, coverage) =
            scan_tmpfs(&root, uid, Instant::now() + Duration::from_secs(10), |_| {
                None
            })?;
        assert!(denied.is_empty());
        assert_eq!(coverage, "partial");
        drop(held);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn unavailable_reason_classifies_ssh_keel_and_probe_errors() {
        assert_eq!(
            classify_unavailable_reason(true, Some(255), ""),
            "ssh_unreachable"
        );
        assert_eq!(
            classify_unavailable_reason(true, None, "probe command exited with exit status: 255"),
            "ssh_unreachable"
        );
        assert_eq!(
            classify_unavailable_reason(true, Some(127), "sh: keel: command not found"),
            "keel_not_installed"
        );
        assert_eq!(
            classify_unavailable_reason(true, Some(1), "permission error inside audit"),
            "probe_failed"
        );
        assert_eq!(
            classify_unavailable_reason(false, Some(255), "exit status: 255"),
            "probe_failed"
        );
    }

    #[test]
    fn python_fallback_parser_and_read_only_probe_match_inspect_schema() -> Result<()> {
        let root = std::env::temp_dir().join(format!("keel-inspect-py-{}", std::process::id()));
        fs::create_dir_all(root.join(".npm"))?;
        fs::write(root.join(".npm/pkg.tgz"), vec![b'a'; 2048])?;
        fs::create_dir_all(root.join(".codex/sessions/2026/01"))?;
        fs::write(root.join(".codex/sessions/2026/01/s1.jsonl"), "{}\n")?;
        fs::write(
            root.join(".codex/config.toml"),
            format!(
                "[projects.\"{}\"]\ntrust_level = 'trusted'\n",
                root.join("missing-proj").display()
            ),
        )?;
        let broken_wt = root.join(".treehouse/broken-wt");
        fs::create_dir_all(&broken_wt)?;
        fs::write(
            broken_wt.join(".git"),
            format!("gitdir: {}\n", root.join("missing-gitdir").display()),
        )?;

        let inventory = managed_paths::python_inventory(&Settings::default());
        let out = Command::new("python3")
            .args(["-IBS", "-c", SSH_PYTHON_FALLBACK, &inventory])
            .env("HOME", &root)
            .output()?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed = parse_ssh_python_fallback(&out.stdout)?;
        assert_eq!(parsed.source, Some("ssh_python_fallback"));
        assert!(parsed.findings.iter().any(|f| f.kind == "dev_cache"));
        assert!(parsed.findings.iter().any(|f| f.kind == "codex_sessions"));
        assert!(
            parsed
                .findings
                .iter()
                .any(|f| f.kind == "dead_codex_project")
        );
        assert!(
            parsed
                .findings
                .iter()
                .any(|f| f.kind == "prunable_git_worktree")
        );
        let groups = parsed
            .finding_groups
            .as_ref()
            .context("missing finding_groups")?;
        assert!(groups.contains_key("dev_cache"));
        assert!(groups.contains_key("codex_sessions"));
        assert!(groups.contains_key("prunable_git_worktree"));

        let moved = root.join("moved/uv");
        fs::create_dir_all(&moved)?;
        let out = Command::new("python3")
            .args(["-IBS", "-c", SSH_PYTHON_FALLBACK, &inventory])
            .env("HOME", &root)
            .env("UV_CACHE_DIR", &moved)
            .env("PIP_CACHE_DIR", &root)
            .output()?;
        let parsed = parse_ssh_python_fallback(&out.stdout)?;
        let caches: Vec<&str> = parsed
            .findings
            .iter()
            .filter(|finding| finding.kind == "dev_cache")
            .map(|finding| finding.path.as_str())
            .collect();
        assert!(caches.iter().any(|path| Path::new(path) == moved));
        assert!(caches.iter().all(|path| Path::new(path) != root));

        // Reject traversal paths and unknown finding kinds.
        assert!(
            parse_ssh_python_fallback(
                br#"{"findings":[{"kind":"dev_cache","path":"/tmp/../etc","detail":"bad"}]}"#
            )
            .is_err()
        );
        assert!(
            parse_ssh_python_fallback(
                br#"{"findings":[{"kind":"unknown_kind","path":"/tmp/ok","detail":"bad"}]}"#
            )
            .is_err()
        );
        fs::remove_dir_all(&root)?;
        Ok(())
    }
}
