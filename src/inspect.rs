use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::process::{Target, bounded_output};
use crate::{exit, json, ops_files, terminal};

const MAX_CODEX_BYTES: usize = 1024 * 1024;
pub const SPOTLIGHT_DIRS: &[&str] = &[
    ".npm",
    ".cache/uv",
    ".cache/pnpm",
    ".treehouse",
    ".no-mistakes/worktrees",
    ".agents/state/observation",
    ".agents/state/observation/serve/generations",
];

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

#[derive(Default, Serialize)]
pub struct Audit {
    pub estimated_reclaimable_bytes: u64,
    pub findings: Vec<Finding>,
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmpfs_coverage: Option<&'static str>,
}

pub fn audit(target: Target<'_>, check_spotlight: bool, detailed: bool) -> Result<Audit> {
    let mut audit = Audit::default();
    let marker_mode = if check_spotlight {
        "markers"
    } else {
        "no-markers"
    };
    std::thread::scope(|scope| -> Result<()> {
        let inventory = scope.spawn(|| inventory(target, &["sizes", marker_mode]));
        let worktrees = scope.spawn(|| worktrees(target));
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

        audit.findings = inventory
            .map_err(|_| anyhow::anyhow!("inventory worker failed"))?
            .context("probe managed directories")?;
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
    let mut audit = Audit {
        findings: inventory(target, &["sizes", marker_mode])?,
        ..Audit::default()
    };
    for (label, probe) in [
        (
            "Git worktrees",
            worktrees as fn(Target<'_>) -> Result<Vec<Finding>>,
        ),
        ("Codex config", dead_codex_projects),
        ("observation generations", observation_generations),
    ] {
        match probe(target) {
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

pub fn spotlight(target: Target<'_>) -> Result<Vec<Finding>> {
    inventory(target, &["no-sizes", "markers"])
}

fn inventory(target: Target<'_>, args: &[&str]) -> Result<Vec<Finding>> {
    let args: Vec<_> = args.iter().chain(SPOTLIGHT_DIRS).copied().collect();
    let bytes = target.shell(INVENTORY, &args, 35)?;
    let mut findings = Vec::new();
    let mut fields = null_fields(std::str::from_utf8(&bytes)?);
    while let Some(kind) = fields.next() {
        let path = fields
            .next()
            .context("incomplete inspection record")?
            .to_owned();
        let value = fields.next().context("incomplete inspection record")?;
        let finding = match kind {
            "metadata_never_index" => Finding::new(
                MISSING_MARKER,
                path,
                "managed directory has no regular .metadata_never_index marker",
            ),
            "cache" => Finding::sized(
                "dev_cache",
                path,
                "allocated cache size, before any cleanup policy",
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
        findings.push(finding);
    }
    Ok(findings)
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
record() { printf '%s\0%s\0%s\0' "$1" "$2" "$3"; }
managed_directory() {
  [ -d "$1" ] || return 1
  candidate=$1
  while [ "$candidate" != "$base" ]; do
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

if [ "$sizes" != no-sizes ]; then
  for path in "$base/.npm" "$base/.cache/uv" "$base/.cache/pnpm"; do
    if managed_directory "$path"; then size cache "$path"; fi
  done
fi

if [ "$markers" = markers ] && [ "$os" = Darwin ]; then
  for managed do
    path="$base/$managed"
    if managed_directory "$path" &&
        { [ ! -f "$path/.metadata_never_index" ] || [ -L "$path/.metadata_never_index" ]; }; then
      record metadata_never_index "$path" ""
    fi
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

fn worktrees(target: Target<'_>) -> Result<Vec<Finding>> {
    worktree_inventory(target, false)
}

fn worktree_inventory(target: Target<'_>, include_protected: bool) -> Result<Vec<Finding>> {
    let output = target.shell(WORKTREES, &[], 35)?;
    ensure!(output != b"symlink\0", "symlinked managed worktree path");
    Ok(parse_worktree_records(
        std::str::from_utf8(&output)?,
        include_protected,
    ))
}

const WORKTREES: &str = r#"
set -eu
base="${HOME:?HOME is not set}"
for rel in .treehouse .no-mistakes .no-mistakes/worktrees; do
  if [ -L "$base/$rel" ]; then printf 'symlink\0'; exit 0; fi
done
for rel in .treehouse .no-mistakes/worktrees; do
  if [ -d "$base/$rel" ] && [ ! -L "$base/$rel" ]; then
    managed=$(cd -P "$base/$rel" && pwd -P)
    printf 'managed %s\0\0' "$managed"
  fi
done
if ! command -v git >/dev/null 2>&1; then
  printf 'unavailable Git is required to enumerate worktrees\0\0'
  exit 0
fi
if git rev-parse --git-dir >/dev/null 2>&1; then
  git --no-optional-locks worktree list --porcelain -z --expire now || :
fi
for rel in .treehouse .no-mistakes/worktrees; do
  root="$base/$rel"
  if [ ! -d "$root" ] || [ -L "$root" ]; then continue; fi
  root=$(cd -P "$root" && pwd -P)
  if ! find "$root" -maxdepth 5 \( -name node_modules -o -name .venv \) -prune -o \
      -name .git -prune ! -type l -exec sh -c '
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

fn parse_worktree_records(text: &str, include_protected: bool) -> Vec<Finding> {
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
                } else if include_protected {
                    candidates.insert(
                        path,
                        (
                            "protected_worktree",
                            "live or locked worktree; Git worktree cleanup is disabled",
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
            && (include_protected
                || managed_roots.iter().any(|root| {
                    absolute_without_traversal(root) && path != *root && path.starts_with(root)
                })))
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
    let mut plan = cleanup_plan(&home, check_markers)?;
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

fn cleanup_plan(home: &Path, check_markers: bool) -> Result<CleanupPlan> {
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
    let findings = inventory(Target::local(), &["cache-only", marker_mode])?;
    for finding in findings {
        let path = Path::new(&finding.path);
        let relative = path.strip_prefix(home).ok().and_then(Path::to_str);
        match (finding.kind, relative) {
            (
                MISSING_MARKER,
                Some(
                    ".npm" | ".cache/uv" | ".cache/pnpm" | ".treehouse" | ".no-mistakes/worktrees",
                ),
            ) => {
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
            ("dev_cache", Some(kind @ (".npm" | ".cache/uv"))) => {
                if let Some(action) = plan_cache(path, kind)? {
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
    for relative in [
        ".treehouse",
        ".no-mistakes/worktrees",
        ".codex/sessions",
        ".agents/state",
        "/opt/omnigent",
    ] {
        let path = home.join(relative);
        if fs::symlink_metadata(&path).is_ok() {
            plan.skipped.push(Finding::new("protected_state", path.display().to_string(), "all Git worktrees (including dirty worktrees) and active session state are preserved"));
        }
    }
    match worktree_inventory(Target::local(), true) {
        Ok(findings) => plan.skipped.extend(findings),
        Err(error) => plan.skipped.push(Finding::new(
            "inspection_unavailable",
            String::new(),
            &format!("Git worktree inventory: {error:#}"),
        )),
    }
    let config_home =
        std::env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
    ensure!(config_home.is_absolute(), "CODEX_HOME must be absolute");
    if let Some(action) = plan_codex(&config_home.join("config.toml"), &mut plan.skipped)? {
        plan.actions.push(action);
    }
    Ok(plan)
}

fn plan_cache(path: &Path, kind: &str) -> Result<Option<CleanupAction>> {
    let Ok(path) = ops_files::checked_path(path) else {
        return Ok(None);
    };
    let path_text = path
        .to_str()
        .context("cache path must be UTF-8")?
        .to_owned();
    let (name, args, measured) = if kind == ".npm" {
        (
            "npm",
            vec![
                "cache".into(),
                "clean".into(),
                "--force".into(),
                "--cache".into(),
                path_text,
            ],
            path.join("_cacache"),
        )
    } else {
        (
            "uv",
            vec![
                "cache".into(),
                "clean".into(),
                "--cache-dir".into(),
                path_text,
            ],
            path,
        )
    };
    let Some(tool) = find_tool(name) else {
        return Ok(None);
    };
    if cache_is_safe(&measured).is_err() {
        return Ok(None);
    }
    let estimated_bytes = usage(&measured)?;
    let mut argv = vec![tool];
    argv.extend(args);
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
            "managed /home/example/.treehouse\0\0",
            "worktree /home/example/.treehouse/old task\0prunable gitdir file points to non-existent location\0\0",
            "worktree /home/example/.treehouse/old task\0prunable duplicate\0\0",
            "worktree /home/example/.treehouse/line\nbreak\0prunable\0\0",
            "worktree /home/example/.treehouse/held\0prunable missing\0locked maintenance\0\0",
            "worktree /home/example/.treehouse/active\0branch refs/heads/main\0\0",
            "worktree /home/example/.treehouse/../outside\0prunable\0\0",
            "worktree /home/example/.treehouse-other/task\0prunable missing\0\0",
        );
        let findings = parse_worktree_records(records, false);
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
}
