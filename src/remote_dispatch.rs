//! Remote repository scanning, guarded clone planning/execution, and placement orchestration
//! (Spec 54 Phases 2–3, Spec 57 / ADR-0058).
//!
//! All remote operations pass through [`RemoteTransport`] so deterministic offline tests
//! verify scanning, containment, argv safety, guarded cloning, two-phase admission, and
//! pinned confirmation without live SSH.

use std::collections::BTreeSet;
use std::fmt;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::local_file::reject_secrets;
use crate::placement::{
    ExclusionReason, PlacementDecision, PlacementHost, PlacementRequest, RepoIdentity, RepoState,
    evaluate_placement, normalize_remote_url,
};
use crate::schema;
use crate::workspace_roots;

/// Hard bound on repositories inspected per target workspace scan (Spec 54).
pub const MAX_SCANNED_REPOS: usize = 64;

/// Hard bound on remote account/quota readiness probe stdout bytes (matches `accounts.rs`).
pub const MAX_ACCOUNT_PROBE_BYTES: usize = 64 * 1024;

/// OpenSSH connect timeout in seconds for the remote account readiness probe.
pub const ACCOUNT_PROBE_CONNECT_TIMEOUT_SECS: u64 = 5;

/// Overall wall-clock timeout in seconds for the remote account readiness probe.
pub const ACCOUNT_PROBE_EXEC_TIMEOUT_SECS: u64 = 8;

/// Default timeout for a guarded clone attempt in seconds.
pub const DEFAULT_CLONE_TIMEOUT_SECS: u64 = 180;

/// Disclosure shown whenever a plan includes a fresh clone step.
pub const CLONE_BRANCH_NOTICE: &str =
    "Starts from the remote default branch. Unpushed work on this machine is not included.";

/// Prefix used for temporary clone directories created inside a validated workspace root.
pub const TEMP_CLONE_PREFIX: &str = ".keel-clone-";

/// Credential-free remote Git URL validated for cloning and display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedCloneUrl {
    pub identity: RepoIdentity,
    /// Sanitized clone URL with userinfo, password, query, and fragment removed.
    pub clone_url: String,
}

/// Validate a remote Git URL, reject embedded secrets, and strip credentials/query/fragment.
///
/// Accepts `https://`, `ssh://`, `git://`, and SCP-like `user@host:path` forms.
/// Rejects local paths, `file://`, `http://` (unless? disallowed for remote clone safety),
/// whitespace, control characters, traversal segments, and leading `-` option injection.
pub fn validate_clone_url(raw: &str) -> Result<ValidatedCloneUrl> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "remote repository URL is empty");
    ensure!(
        !trimmed.starts_with('-'),
        "remote repository URL must not start with '-'"
    );
    ensure!(
        !trimmed.chars().any(|c| c.is_control() || c.is_whitespace()),
        "remote repository URL must not contain whitespace or control characters"
    );
    reject_secrets(trimmed).context("remote repository URL rejected")?;

    let identity = normalize_remote_url(trimmed)
        .context("remote repository URL must be a valid https, ssh, git, or SCP-style remote")?;
    ensure!(
        identity.safe_folder_name().is_some(),
        "remote repository path does not end in a safe folder name"
    );

    let clone_url = if let Some((scheme_raw, rest)) = trimmed.split_once("://") {
        let scheme = scheme_raw.to_ascii_lowercase();
        ensure!(
            matches!(scheme.as_str(), "https" | "ssh" | "git"),
            "unsupported remote clone scheme '{scheme}' (use https, ssh, or git)"
        );
        // Check if credentials were embedded in authority; strip them completely.
        let without_frag = rest.split('#').next().unwrap_or(rest);
        let without_query = without_frag.split('?').next().unwrap_or(without_frag);
        ensure!(
            without_query.contains('/'),
            "remote repository URL missing path"
        );
        format!("{scheme}://{}.git", identity.as_str())
    } else {
        // SCP-like `user@host:path` normalized to credential-free `ssh://host[:port]/path.git`.
        format!("ssh://{}.git", identity.as_str())
    };

    ensure!(
        !clone_url.contains('@') && !clone_url.contains('?') && !clone_url.contains('#'),
        "sanitized clone URL must not retain credentials, query, or fragment"
    );
    reject_secrets(&clone_url).context("sanitized clone URL rejected")?;

    Ok(ValidatedCloneUrl {
        identity,
        clone_url,
    })
}

/// Validated clone destination strictly contained inside one host workspace root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloneTarget {
    pub root: String,
    pub path: String,
    pub folder_name: String,
}

/// Validate a safe single path component (no `/`, `\`, `.`, `..`, leading `-`, whitespace, or controls).
pub fn valid_folder_component(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name != "."
        && name != ".."
        && !name.starts_with('-')
        && !name.contains(['/', '\\'])
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Resolve the clone destination under the first valid workspace root for `repo`.
pub fn resolve_clone_target(roots: &[String], repo: &RepoIdentity) -> Result<CloneTarget> {
    let first = roots
        .first()
        .context("host has no workspace_roots configured for cloning")?;
    ensure!(
        workspace_roots::valid_root_entry(first),
        "invalid workspace_roots entry '{first}'"
    );
    let folder = repo
        .safe_folder_name()
        .filter(|name| valid_folder_component(name))
        .context("repository identity does not produce a safe folder name")?;
    let trimmed_root = first.trim_end_matches('/');
    let path = format!("{trimmed_root}/{folder}");
    validate_contained_path(roots, &path)?;
    Ok(CloneTarget {
        root: trimmed_root.to_owned(),
        path,
        folder_name: folder.to_owned(),
    })
}

/// Verify `candidate` is strictly contained within one declared workspace root.
///
/// Rejects relative paths (except `~/` matching a `~/` root), parent traversal,
/// control characters, trailing slash tricks, and prefix-collision siblings
/// such as `/srv/projects-other/app` when the root is `/srv/projects`.
pub fn validate_contained_path(roots: &[String], candidate: &str) -> Result<()> {
    ensure!(
        !candidate.is_empty()
            && candidate.len() <= 4096
            && !candidate.chars().any(char::is_control)
            && !candidate.starts_with('-'),
        "invalid target path"
    );
    ensure!(
        !candidate
            .split(['/', '\\'])
            .any(|seg| seg == ".." || seg == "."),
        "target path must not contain traversal segments"
    );
    ensure!(
        candidate.starts_with('/') || candidate.starts_with("~/"),
        "target path must be absolute or start with ~/"
    );
    let normalized_candidate = candidate.trim_end_matches('/');
    let contained = roots.iter().any(|raw_root| {
        if !workspace_roots::valid_root_entry(raw_root) {
            return false;
        }
        let root = raw_root.trim_end_matches('/');
        if normalized_candidate == root {
            return false;
        }
        match normalized_candidate.strip_prefix(root) {
            Some(rest) => rest.starts_with('/') && rest.len() > 1,
            None => false,
        }
    });
    ensure!(
        contained,
        "target path '{candidate}' is outside configured workspace_roots"
    );
    Ok(())
}

/// Read-only result of scanning one host's workspace roots for a repository identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RemoteRepoScan {
    /// Complete (or matching partial) scan found a checkout with the same identity.
    Present {
        path: String,
        #[serde(default)]
        has_others: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dirty: Option<bool>,
    },
    /// Complete scan found no matching checkout and the clone path is free.
    Absent { clone_path: String, root: String },
    /// The clone path already exists with unrelated content or a symlink.
    ClonePathTaken { path: String },
    /// Scan failed, timed out, hit the 64-repo cap without matching, or is unsupported.
    NotChecked { reason: String },
    /// Target host could not be reached.
    Unreachable { reason: String },
    /// Host lacks valid workspace roots or safe folder name for cloning.
    Unsupported { reason: String },
}

impl RemoteRepoScan {
    /// Convert scan result into the pure placement [`RepoState`].
    ///
    /// Partial/failed/unreachable scans always map to [`RepoState::NotChecked`] so
    /// placement never claims absence or shows a clone hint without proof.
    pub fn to_repo_state(&self) -> RepoState {
        match self {
            Self::Present { path, .. } => RepoState::Present { path: path.clone() },
            Self::Absent { clone_path, .. } => RepoState::Absent {
                clone_path: clone_path.clone(),
            },
            Self::ClonePathTaken { path } => RepoState::ClonePathTaken { path: path.clone() },
            Self::Unsupported { .. } => RepoState::CloneUnavailable,
            Self::NotChecked { .. } | Self::Unreachable { .. } => RepoState::NotChecked,
        }
    }

    /// Operator-facing picker hint for this scan outcome (Spec 54 Part 3).
    pub fn display_hint(&self, repo_name: &str) -> String {
        match self {
            Self::Present {
                has_others: true, ..
            } => "Present (additional checkouts exist).".to_owned(),
            Self::Present {
                dirty: Some(true), ..
            } => "Present (uncommitted changes).".to_owned(),
            Self::Present { .. } => String::new(),
            Self::Absent { .. } => format!("Clones {repo_name} there first"),
            Self::ClonePathTaken { path } => format!("Clone path already occupied: {path}"),
            Self::NotChecked { reason } => format!("Not checked: {reason}"),
            Self::Unreachable { reason } => format!("Not checked: {reason}"),
            Self::Unsupported { reason } => format!("Clone unavailable: {reason}"),
        }
    }
}

/// Disclosed clone step recorded inside a `job.dispatch` plan before Confirm.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClonePlan {
    pub host_id: String,
    pub remote_url: String,
    pub target_path: String,
    pub root: String,
    pub branch_notice: String,
}

impl ClonePlan {
    pub fn new(host_id: impl Into<String>, url: &ValidatedCloneUrl, target: &CloneTarget) -> Self {
        Self {
            host_id: host_id.into(),
            remote_url: url.clone_url.clone(),
            target_path: target.path.clone(),
            root: target.root.clone(),
            branch_notice: CLONE_BRANCH_NOTICE.to_owned(),
        }
    }

    pub fn summary(&self, agent_label: &str, folder_name: &str) -> String {
        format!(
            "Clones {folder_name} to {} on {}, then starts {agent_label} there.",
            self.target_path, self.host_id
        )
    }
}

/// Outcome returned by [`RemoteTransport::guarded_clone`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloneOutcome {
    pub path: String,
    pub temp_dir: String,
    pub default_branch: Option<String>,
    pub identity: String,
}

/// Result of checking target admission before or after cloning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmissionCheck {
    pub allowed: bool,
    pub governor_state: String,
    pub stopped: bool,
    pub reason: Option<String>,
}

/// Probe result returned by [`RemoteTransport::probe_host`].
#[derive(Clone, Debug)]
pub struct HostProbeResult {
    pub host: PlacementHost,
    pub repo_scan: Option<RemoteRepoScan>,
}

/// Receipt produced after executing a guarded clone plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloneReceipt {
    pub host_id: String,
    pub remote_url: String,
    pub target_path: String,
    pub cloned: bool,
    pub worker_started: bool,
    pub default_branch: Option<String>,
    pub refusal_reason: Option<String>,
}

/// Injectable boundary for remote host probing, repository scanning, cloning, and admission.
pub trait RemoteTransport {
    fn probe_host(
        &self,
        host_id: &str,
        ssh_identity: Option<&str>,
        agent: &str,
        workspace_roots: &[String],
        repo: Option<&RepoIdentity>,
        now_ms: u64,
    ) -> HostProbeResult;

    fn scan_repo(
        &self,
        host_id: &str,
        ssh_identity: Option<&str>,
        workspace_roots: &[String],
        repo: &RepoIdentity,
    ) -> RemoteRepoScan;

    fn guarded_clone(
        &self,
        host_id: &str,
        ssh_identity: Option<&str>,
        clone_url: &ValidatedCloneUrl,
        target: &CloneTarget,
        timeout_secs: u64,
    ) -> Result<CloneOutcome>;

    fn check_admission(&self, host_id: &str, ssh_identity: Option<&str>) -> Result<AdmissionCheck>;
}

/// POSIX single-quote one argv element without escaping surprises.
pub fn shell_quote_posix(word: &str) -> String {
    if !word.is_empty()
        && word.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b'@')
        })
    {
        return word.to_owned();
    }
    let mut out = String::with_capacity(word.len() + 2);
    out.push('\'');
    for ch in word.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Build an argv-safe `git clone` command with hooks, symlinks, and submodules disabled.
///
/// The caller must also set `GIT_TERMINAL_PROMPT=0` so clone never hangs on prompts.
pub fn build_git_clone_argv(url: &ValidatedCloneUrl, temp_path: &str) -> Result<Vec<String>> {
    ensure!(
        !url.clone_url.starts_with('-'),
        "clone URL must not start with '-'"
    );
    ensure!(
        !temp_path.is_empty()
            && !temp_path.starts_with('-')
            && !temp_path.chars().any(char::is_control)
            && !temp_path.split(['/', '\\']).any(|seg| seg == ".."),
        "invalid temporary clone path"
    );
    ensure!(
        temp_path.contains(TEMP_CLONE_PREFIX),
        "temporary clone path must use the isolated '{TEMP_CLONE_PREFIX}' prefix"
    );
    Ok(vec![
        "git".to_owned(),
        "-c".to_owned(),
        "core.hooksPath=/dev/null".to_owned(),
        "-c".to_owned(),
        "core.symlinks=false".to_owned(),
        "-c".to_owned(),
        "protocol.file.allow=never".to_owned(),
        "clone".to_owned(),
        "--no-recurse-submodules".to_owned(),
        "--".to_owned(),
        url.clone_url.clone(),
        temp_path.to_owned(),
    ])
}

/// Build a hardened OpenSSH argv vector passing `remote_argv` safely via POSIX single-quoting.
pub fn build_ssh_argv(
    identity: &str,
    remote_argv: &[String],
    connect_timeout_secs: u64,
) -> Result<Vec<String>> {
    ensure!(schema::valid_ssh(identity), "invalid SSH destination");
    ensure!(
        !remote_argv.is_empty(),
        "remote SSH command must not be empty"
    );
    ensure!(
        (1..=60).contains(&connect_timeout_secs),
        "connect timeout out of bounds"
    );
    for arg in remote_argv {
        ensure!(
            !arg.contains('\0'),
            "remote command argument must not contain NUL"
        );
    }
    let quoted_cmd = remote_argv
        .iter()
        .map(|arg| shell_quote_posix(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let mut argv = vec![
        "ssh".to_owned(),
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        format!("ConnectTimeout={connect_timeout_secs}"),
    ];
    for opt in crate::ssh::STRICT_SSH_OPTIONS {
        argv.push("-o".to_owned());
        argv.push((*opt).to_owned());
    }
    argv.push("-T".to_owned());
    argv.push("--".to_owned());
    argv.push(identity.to_owned());
    argv.push(quoted_cmd);
    Ok(argv)
}

/// Build an argv-safe, read-only remote `quota-axi` invocation for `agent`.
///
/// Clears `QUOTA_AXI_MAX_AGE` so an inherited remote cache setting cannot
/// present stale quota evidence as fresh. Accepts only allowlisted provider IDs.
pub fn build_account_readiness_argv(agent: &str) -> Result<Vec<String>> {
    let provider = schema::quota_provider_id(agent).context("unsupported quota provider")?;
    Ok(vec![
        "env".to_owned(),
        "-u".to_owned(),
        "QUOTA_AXI_MAX_AGE".to_owned(),
        "quota-axi".to_owned(),
        "--provider".to_owned(),
        provider.to_owned(),
        "--json".to_owned(),
        "--no-credential-refresh".to_owned(),
    ])
}

#[derive(Deserialize)]
struct RemoteQuotaReport {
    providers: Vec<RemoteQuotaRow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteQuotaRow {
    provider: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    state: Option<RemoteQuotaState>,
    #[serde(default)]
    not_set_up: bool,
    #[serde(default)]
    stale: bool,
    #[serde(default)]
    effective_percent_remaining: Option<f64>,
    #[serde(default)]
    windows: Vec<RemoteQuotaWindow>,
    #[serde(default)]
    credits: Option<RemoteQuotaCredits>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteQuotaState {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    stale: bool,
    #[serde(default)]
    auth_status: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteQuotaWindow {
    #[serde(default)]
    percent_remaining: Option<f64>,
    #[serde(default)]
    percent_used: Option<f64>,
    #[serde(default)]
    share_of: Option<String>,
}

#[derive(Deserialize)]
struct RemoteQuotaCredits {
    #[serde(default)]
    remaining: Option<f64>,
    #[serde(default)]
    unlimited: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowReadiness {
    Ready,
    NotReady,
    Unknown,
}

const AUTH_FAILURE_MARKERS: &[&str] = &[
    "auth_required",
    "credentials_missing",
    "expired",
    "expired_refreshable",
    "notSetUp",
    "keychain_access_denied",
    "keychain_unreachable",
    "keychain_prompt_required",
    "keychain_access_required",
];

fn classify_remote_quota_row(row: &RemoteQuotaRow) -> RowReadiness {
    if row.not_set_up {
        return RowReadiness::NotReady;
    }
    let state = row.state.as_ref();
    let status = state
        .and_then(|s| s.status.as_deref())
        .or(row.status.as_deref());
    let auth_status = state.and_then(|s| s.auth_status.as_deref());
    let error = state.and_then(|s| s.error.as_deref());

    if matches!(
        status,
        Some(
            "auth_required"
                | "notSetUp"
                | "credentials_missing"
                | "expired"
                | "blocked"
                | "exhausted"
        )
    ) || auth_status == Some("unusable")
        || error.is_some_and(|e| AUTH_FAILURE_MARKERS.iter().any(|m| e.contains(m)))
    {
        return RowReadiness::NotReady;
    }

    if row.stale || state.is_some_and(|s| s.stale) || status == Some("stale") {
        return RowReadiness::Unknown;
    }
    if error.is_some_and(|e| !e.trim().is_empty()) {
        return RowReadiness::Unknown;
    }

    let mut remaining = row.effective_percent_remaining;
    for win in row.windows.iter().filter(|w| w.share_of.is_none()) {
        let val = win
            .percent_remaining
            .or_else(|| win.percent_used.map(|used| 100.0 - used));
        if let Some(pct) = val {
            if !pct.is_finite() || pct > 100.0 {
                return RowReadiness::Unknown;
            }
            remaining = Some(remaining.map_or(pct, |cur| cur.min(pct)));
        }
    }

    if remaining.is_some_and(|pct| !pct.is_finite() || pct > 100.0) {
        return RowReadiness::Unknown;
    }
    let credits_exhausted = row
        .credits
        .as_ref()
        .is_some_and(|c| !c.unlimited && c.remaining.is_some_and(|r| r.is_finite() && r <= 0.0));
    let credits_positive = row
        .credits
        .as_ref()
        .is_some_and(|c| c.unlimited || c.remaining.is_some_and(|r| r.is_finite() && r > 0.0));

    if remaining.is_some_and(|pct| pct <= 0.0) || credits_exhausted {
        return RowReadiness::NotReady;
    }
    if matches!(status, Some("fresh" | "ok" | "low"))
        && (remaining.is_some_and(|pct| pct > 0.0 && pct <= 100.0) || credits_positive)
    {
        return RowReadiness::Ready;
    }
    RowReadiness::Unknown
}

/// Parse bounded `quota-axi --json` stdout into a fail-closed account readiness verdict.
///
/// - Returns `Some(true)` ONLY on fresh, authenticated, non-exhausted evidence for `agent`.
/// - Returns `Some(false)` on explicit `auth_required`, `notSetUp`, blocked, or exhausted quota
///   (`<= 0%` remaining or zero non-unlimited credits).
/// - Returns `None` on unknown agent, oversized/empty/malformed JSON, secret-bearing output,
///   stale evidence, missing provider row, or ambiguous/unavailable status.
pub fn parse_remote_account_readiness(stdout: &str, agent: &str) -> Option<bool> {
    let provider = schema::quota_provider_id(agent)?;
    if stdout.is_empty() || stdout.len() > MAX_ACCOUNT_PROBE_BYTES {
        return None;
    }
    if reject_secrets(stdout).is_err() {
        return None;
    }
    let report: RemoteQuotaReport = serde_json::from_str(stdout).ok()?;
    let mut saw_not_set_up = false;
    let mut saw_ready = false;
    let mut saw_not_ready = false;
    let mut saw_unknown = false;

    for row in report.providers.iter().filter(|r| r.provider == provider) {
        if row.not_set_up {
            saw_not_set_up = true;
            continue;
        }
        match classify_remote_quota_row(row) {
            RowReadiness::Ready => saw_ready = true,
            RowReadiness::NotReady => saw_not_ready = true,
            RowReadiness::Unknown => saw_unknown = true,
        }
    }

    if saw_not_ready {
        Some(false)
    } else if saw_unknown {
        None
    } else if saw_ready {
        Some(true)
    } else if saw_not_set_up {
        Some(false)
    } else {
        None
    }
}

/// Build an argv-safe read-only remote scan invocation capped at [`MAX_SCANNED_REPOS`].
///
/// Roots and expected identity are passed strictly as positional arguments (`$1..`),
/// never interpolated into the script text.
pub fn build_scan_script_argv(roots: &[String], expected: &RepoIdentity) -> Result<Vec<String>> {
    ensure!(!roots.is_empty(), "workspace_roots must not be empty");
    ensure!(
        roots.len() <= workspace_roots::MAX_ROOTS,
        "too many workspace_roots"
    );
    for root in roots {
        ensure!(
            workspace_roots::valid_root_entry(root),
            "invalid workspace_roots entry '{root}'"
        );
    }
    let folder = expected
        .safe_folder_name()
        .filter(|name| valid_folder_component(name))
        .context("unsafe repository folder name")?;

    let script = format!(
        "count=0; max={MAX_SCANNED_REPOS}; folder=\"$1\"; shift; \
         for root in \"$@\"; do \
           case \"$root\" in '~/'*) root=\"$HOME/${{root#~/}}\" ;; esac; \
           [ -d \"$root\" ] && [ ! -L \"$root\" ] || continue; \
           for entry in \"$root\"/*; do \
             [ -d \"$entry\" ] && [ ! -L \"$entry\" ] || continue; \
             count=$((count + 1)); \
             if [ \"$count\" -gt \"$max\" ]; then printf 'TRUNCATED\\n'; exit 0; fi; \
             if [ -d \"$entry/.git\" ] && [ ! -L \"$entry/.git\" ]; then \
               url=$(git -C \"$entry\" config --get remote.origin.url 2>/dev/null || true); \
               if [ -n \"$url\" ]; then printf 'REPO\\t%s\\t%s\\n' \"$entry\" \"$url\"; fi; \
             fi; \
           done; \
           cand=\"$root/$folder\"; \
           if [ -e \"$cand\" ] || [ -L \"$cand\" ]; then printf 'EXISTS\\t%s\\n' \"$cand\"; fi; \
         done; \
         printf 'COMPLETE\\n'"
    );
    let mut argv = vec![
        "sh".to_owned(),
        "-c".to_owned(),
        script,
        "keel-repo-scan".to_owned(),
        folder.to_owned(),
    ];
    argv.extend(roots.iter().cloned());
    Ok(argv)
}

/// Parse bounded output from [`build_scan_script_argv`] into a [`RemoteRepoScan`].
pub fn parse_scan_output(
    stdout: &str,
    roots: &[String],
    expected: &RepoIdentity,
) -> RemoteRepoScan {
    let mut matching_paths = Vec::new();
    let mut taken_path: Option<String> = None;
    let mut complete = false;
    let mut truncated = false;

    for line in stdout.lines().take(MAX_SCANNED_REPOS + 64) {
        if line == "COMPLETE" {
            complete = true;
        } else if line == "TRUNCATED" {
            truncated = true;
        } else if let Some(rest) = line.strip_prefix("REPO\t") {
            let Some((path, raw_url)) = rest.split_once('\t') else {
                continue;
            };
            if let Some(id) = normalize_remote_url(raw_url)
                && id == *expected
            {
                matching_paths.push(path.to_owned());
            }
        } else if let Some(path) = line.strip_prefix("EXISTS\t")
            && taken_path.is_none()
        {
            taken_path = Some(path.to_owned());
        }
    }

    if let Some(first) = matching_paths.first() {
        return RemoteRepoScan::Present {
            path: first.clone(),
            has_others: matching_paths.len() > 1,
            dirty: None,
        };
    }
    // Partial or truncated scans never prove absence (Spec 54 AC-8).
    if truncated || !complete {
        let reason = if truncated {
            format!("scan reached the {MAX_SCANNED_REPOS}-repository limit")
        } else {
            "scan did not finish".to_owned()
        };
        return RemoteRepoScan::NotChecked { reason };
    }
    match resolve_clone_target(roots, expected) {
        Ok(target) => {
            if let Some(existing) = taken_path
                && existing.trim_end_matches('/') == target.path.trim_end_matches('/')
            {
                return RemoteRepoScan::ClonePathTaken { path: existing };
            }
            RemoteRepoScan::Absent {
                clone_path: target.path,
                root: target.root,
            }
        }
        Err(err) => RemoteRepoScan::Unsupported {
            reason: err.to_string(),
        },
    }
}

/// Errors produced by guarded clone execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloneExecutionError {
    /// Target already holds a matching checkout — caller should launch there directly.
    AlreadyPresent { path: String },
    /// Clone target is occupied by unrelated content or a symlink.
    ClonePathTaken { path: String },
    /// Target scan could not prove presence or absence.
    ScanUnavailable { reason: String },
    /// First admission check refused before any clone started.
    FirstAdmissionRefused { reason: String },
    /// Clone failed; only the created temp directory was cleaned up, no worker started.
    CloneFailed { reason: String },
    /// Clone completed, but the second admission check refused — keep clone, start no worker (AC-11).
    SecondAdmissionRefused { receipt: Box<CloneReceipt> },
    /// Target path failed containment or URL validation.
    InvalidRequest { reason: String },
}

impl fmt::Display for CloneExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyPresent { path } => write!(f, "repository already present at {path}"),
            Self::ClonePathTaken { path } => {
                write!(f, "clone_path_taken: {path} already exists")
            }
            Self::ScanUnavailable { reason } => write!(f, "repo_not_checked: {reason}"),
            Self::FirstAdmissionRefused { reason } => {
                write!(f, "admission refused before clone: {reason}")
            }
            Self::CloneFailed { reason } => write!(f, "clone failed (nothing started): {reason}"),
            Self::SecondAdmissionRefused { receipt } => write!(
                f,
                "clone completed at {} but second admission refused ({}); worker not started",
                receipt.target_path,
                receipt
                    .refusal_reason
                    .as_deref()
                    .unwrap_or("target ineligible")
            ),
            Self::InvalidRequest { reason } => write!(f, "invalid clone request: {reason}"),
        }
    }
}

impl std::error::Error for CloneExecutionError {}

/// Parameters for executing a confirmed guarded clone plan.
#[derive(Clone, Copy, Debug)]
pub struct CloneExecutionRequest<'a> {
    pub host_id: &'a str,
    pub ssh_identity: Option<&'a str>,
    pub raw_url: &'a str,
    pub roots: &'a [String],
    pub expected_target: &'a str,
    pub confirmed: bool,
    pub timeout_secs: u64,
}

/// Execute a confirmed guarded clone plan with scan, first admission, clone, and second admission.
///
/// Enforces Spec 54 AC-9..AC-11:
/// - No clone runs unless `req.confirmed` is `true`.
/// - Target path must stay strictly contained inside `req.roots`.
/// - Existing folders/symlinks fail with `ClonePathTaken`.
/// - Failed clones return `CloneFailed` without starting a worker.
/// - If the target turns Red or stopped during clone, returns `SecondAdmissionRefused`
///   containing a [`CloneReceipt`] with `cloned: true` and `worker_started: false`.
pub fn execute_guarded_clone_plan(
    transport: &dyn RemoteTransport,
    req: &CloneExecutionRequest<'_>,
) -> std::result::Result<CloneReceipt, CloneExecutionError> {
    if !req.confirmed {
        return Err(CloneExecutionError::InvalidRequest {
            reason: "clone requires explicit operator confirmation before executing".to_owned(),
        });
    }
    let validated_url =
        validate_clone_url(req.raw_url).map_err(|e| CloneExecutionError::InvalidRequest {
            reason: e.to_string(),
        })?;
    let target = resolve_clone_target(req.roots, &validated_url.identity).map_err(|e| {
        CloneExecutionError::InvalidRequest {
            reason: e.to_string(),
        }
    })?;
    if target.path != req.expected_target {
        return Err(CloneExecutionError::InvalidRequest {
            reason: format!(
                "planned clone path '{}' does not match validated target '{}'",
                req.expected_target, target.path
            ),
        });
    }
    if let Err(err) = validate_contained_path(req.roots, req.expected_target) {
        return Err(CloneExecutionError::InvalidRequest {
            reason: err.to_string(),
        });
    }

    match transport.scan_repo(
        req.host_id,
        req.ssh_identity,
        req.roots,
        &validated_url.identity,
    ) {
        RemoteRepoScan::Present { path, .. } => {
            return Err(CloneExecutionError::AlreadyPresent { path });
        }
        RemoteRepoScan::ClonePathTaken { path } => {
            return Err(CloneExecutionError::ClonePathTaken { path });
        }
        RemoteRepoScan::NotChecked { reason }
        | RemoteRepoScan::Unreachable { reason }
        | RemoteRepoScan::Unsupported { reason } => {
            return Err(CloneExecutionError::ScanUnavailable { reason });
        }
        RemoteRepoScan::Absent { clone_path, .. } => {
            if clone_path != target.path {
                return Err(CloneExecutionError::InvalidRequest {
                    reason: format!(
                        "target scan returned clone path '{clone_path}', expected '{}'",
                        target.path
                    ),
                });
            }
        }
    }

    // First admission gate before clone begins.
    let first = transport
        .check_admission(req.host_id, req.ssh_identity)
        .map_err(|e| CloneExecutionError::FirstAdmissionRefused {
            reason: e.to_string(),
        })?;
    if !first.allowed || first.stopped || first.governor_state.eq_ignore_ascii_case("red") {
        let reason = first.reason.unwrap_or_else(|| {
            if first.stopped {
                "stopped".to_owned()
            } else {
                format!("governor_{}", first.governor_state.to_ascii_lowercase())
            }
        });
        return Err(CloneExecutionError::FirstAdmissionRefused { reason });
    }

    let outcome = transport
        .guarded_clone(
            req.host_id,
            req.ssh_identity,
            &validated_url,
            &target,
            req.timeout_secs,
        )
        .map_err(|e| CloneExecutionError::CloneFailed {
            reason: e.to_string(),
        })?;

    if outcome.path != target.path {
        return Err(CloneExecutionError::CloneFailed {
            reason: format!(
                "cloned path '{}' did not match expected target '{}'",
                outcome.path, target.path
            ),
        });
    }
    if outcome.identity != validated_url.identity.as_str() {
        return Err(CloneExecutionError::CloneFailed {
            reason: "cloned repository identity mismatch".to_owned(),
        });
    }

    // Second admission gate after clone finishes (AC-11).
    let second = match transport.check_admission(req.host_id, req.ssh_identity) {
        Ok(check) => check,
        Err(err) => {
            let receipt = CloneReceipt {
                host_id: req.host_id.to_owned(),
                remote_url: validated_url.clone_url,
                target_path: outcome.path,
                cloned: true,
                worker_started: false,
                default_branch: outcome.default_branch,
                refusal_reason: Some(format!("admission check failed: {err}")),
            };
            return Err(CloneExecutionError::SecondAdmissionRefused {
                receipt: Box::new(receipt),
            });
        }
    };
    if !second.allowed || second.stopped || second.governor_state.eq_ignore_ascii_case("red") {
        let reason = second.reason.unwrap_or_else(|| {
            if second.stopped {
                "stopped".to_owned()
            } else {
                format!("governor_{}", second.governor_state.to_ascii_lowercase())
            }
        });
        let receipt = CloneReceipt {
            host_id: req.host_id.to_owned(),
            remote_url: validated_url.clone_url,
            target_path: outcome.path,
            cloned: true,
            worker_started: false,
            default_branch: outcome.default_branch,
            refusal_reason: Some(reason),
        };
        return Err(CloneExecutionError::SecondAdmissionRefused {
            receipt: Box::new(receipt),
        });
    }

    Ok(CloneReceipt {
        host_id: req.host_id.to_owned(),
        remote_url: validated_url.clone_url,
        target_path: outcome.path,
        cloned: true,
        worker_started: true,
        default_branch: outcome.default_branch,
        refusal_reason: None,
    })
}

/// Complete placement resolution result for Review Plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPlacementPlan {
    pub decision: PlacementDecision,
    pub host_id: String,
    pub cwd: String,
    pub repo_identity: Option<String>,
    pub clone_plan: Option<ClonePlan>,
    pub config_digest: String,
}

/// Probe every host in `fleet` via `transport`, run pure placement, and produce a pinned plan.
///
/// Refuses cleanly (no fallback, no tag relaxation) when zero hosts qualify.
pub fn resolve_placement_plan(
    transport: &dyn RemoteTransport,
    fleet: &schema::Fleet,
    agent: &str,
    request: &PlacementRequest,
    raw_repo_url: Option<&str>,
    local_stop: Option<bool>,
    now_ms: u64,
) -> Result<ResolvedPlacementPlan> {
    let validated_repo = raw_repo_url.map(validate_clone_url).transpose()?;
    let mut probed = Vec::with_capacity(fleet.hosts.len());
    let mut scans = std::collections::BTreeMap::new();

    for (host_id, model) in &fleet.hosts {
        let ssh_id = match &model.connection {
            schema::Connection::Local {} => None,
            schema::Connection::Ssh { identity } => Some(identity.as_str()),
        };
        let result = transport.probe_host(
            host_id,
            ssh_id,
            agent,
            &model.workspace_roots,
            validated_repo.as_ref().map(|v| &v.identity),
            now_ms,
        );
        let mut host = result.host;
        host.id = host_id.clone();
        host.tags = model.tags.clone();
        host.apply_resources(&model.resources);
        if let Some(scan) = result.repo_scan {
            host.repo_state = Some(scan.to_repo_state());
            scans.insert(host_id.clone(), scan);
        }
        probed.push(host);
    }

    let decision = evaluate_placement(&probed, request, local_stop, now_ms)?;
    let Some(selected) = decision.selected.as_ref() else {
        let summary = format_no_eligible_message(&decision);
        bail!("{summary}");
    };

    let (cwd, clone_plan) = match (&validated_repo, selected.repo_state.as_ref()) {
        (Some(_), Some(RepoState::Present { path })) => (path.clone(), None),
        (Some(repo), Some(RepoState::Absent { clone_path })) => {
            let model = &fleet.hosts[&selected.host_id];
            let target = resolve_clone_target(&model.workspace_roots, &repo.identity)?;
            ensure!(
                target.path == *clone_path,
                "host {} clone target mismatch",
                selected.host_id
            );
            (
                target.path.clone(),
                Some(ClonePlan::new(&selected.host_id, repo, &target)),
            )
        }
        (Some(_), other) => {
            bail!(
                "selected host {} has unusable repository state: {other:?}",
                selected.host_id
            );
        }
        (None, _) => {
            let model = &fleet.hosts[&selected.host_id];
            let default_cwd = model
                .workspace_roots
                .first()
                .cloned()
                .unwrap_or_else(|| "~/workspace".to_owned());
            (default_cwd, None)
        }
    };

    Ok(ResolvedPlacementPlan {
        host_id: selected.host_id.clone(),
        cwd,
        repo_identity: validated_repo.map(|v| v.identity.as_str().to_owned()),
        clone_plan,
        config_digest: fleet.config_digest.clone(),
        decision,
    })
}

/// Format an honest refusal message listing every excluded host and its reasons.
pub fn format_no_eligible_message(decision: &PlacementDecision) -> String {
    if !decision.requested_tags.is_empty() && decision.tag_matches == 0 {
        let joined = if decision.requested_tags.len() == 2 {
            format!(
                "both {} and {}",
                decision.requested_tags[0], decision.requested_tags[1]
            )
        } else {
            decision.requested_tags.join(", ")
        };
        return format!("No machine has {joined}.");
    }
    let mut lines = vec!["No machine can take this now.".to_owned()];
    for ex in &decision.exclusions {
        let codes = ex
            .reasons
            .iter()
            .map(|r| r.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("{}: {codes}", ex.host_id));
    }
    lines.join("\n")
}

/// Parameters for re-checking ONLY the pinned host at Confirm (Spec 54 AC-12).
#[derive(Clone, Copy, Debug)]
pub struct PinnedConfirmRequest<'a> {
    pub planned_host_id: &'a str,
    pub expected_config_digest: &'a str,
    pub agent: &'a str,
    pub placement: &'a PlacementRequest,
    pub raw_repo_url: Option<&'a str>,
    pub local_stop: Option<bool>,
    pub now_ms: u64,
}

/// Re-check ONLY the pinned host at Confirm (Spec 54 AC-12).
///
/// Never evaluates or switches to any other host. Even if another host would now
/// rank higher, returns `Ok(())` as long as the pinned host remains eligible.
pub fn confirm_pinned_host(
    transport: &dyn RemoteTransport,
    fleet: &schema::Fleet,
    req: &PinnedConfirmRequest<'_>,
) -> Result<PlacementHost> {
    ensure!(
        fleet.config_digest == req.expected_config_digest,
        "fleet config changed since plan; review a new plan"
    );
    let model = fleet
        .hosts
        .get(req.planned_host_id)
        .with_context(|| format!("{} is no longer in the fleet", req.planned_host_id))?;
    let ssh_id = match &model.connection {
        schema::Connection::Local {} => None,
        schema::Connection::Ssh { identity } => Some(identity.as_str()),
    };
    let validated_repo = req.raw_repo_url.map(validate_clone_url).transpose()?;
    let probe = transport.probe_host(
        req.planned_host_id,
        ssh_id,
        req.agent,
        &model.workspace_roots,
        validated_repo.as_ref().map(|v| &v.identity),
        req.now_ms,
    );
    let mut host = probe.host;
    host.id = req.planned_host_id.to_owned();
    host.tags = model.tags.clone();
    host.apply_resources(&model.resources);
    if let Some(scan) = probe.repo_scan {
        host.repo_state = Some(scan.to_repo_state());
    }

    let single_decision =
        evaluate_placement(&[host.clone()], req.placement, req.local_stop, req.now_ms)?;
    if single_decision.selected.is_some() {
        return Ok(host);
    }
    let reasons = single_decision
        .exclusions
        .first()
        .map(|ex| {
            ex.reasons
                .iter()
                .copied()
                .map(ExclusionReason::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_else(|| "ineligible".to_owned());
    bail!(
        "{} is no longer eligible: {reasons}. Nothing started.",
        req.planned_host_id
    );
}

/// Shared-report / default MCP projection omitting tags, repo identities, and private paths (AC-15).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedPlacementSummary {
    pub selected_host_id: Option<String>,
    pub eligible: bool,
    pub exclusion_count: usize,
    pub exclusion_reasons: Vec<String>,
    pub clone_required: bool,
}

impl RedactedPlacementSummary {
    pub fn from_decision(decision: &PlacementDecision) -> Self {
        let mut reasons = BTreeSet::new();
        for ex in &decision.exclusions {
            for r in &ex.reasons {
                reasons.insert(r.as_str().to_owned());
            }
        }
        let clone_required = decision
            .selected
            .as_ref()
            .is_some_and(|s| matches!(s.repo_state, Some(RepoState::Absent { .. })));
        Self {
            selected_host_id: decision.selected.as_ref().map(|s| s.host_id.clone()),
            eligible: decision.selected.is_some(),
            exclusion_count: decision.exclusions.len(),
            exclusion_reasons: reasons.into_iter().collect(),
            clone_required,
        }
    }
}
