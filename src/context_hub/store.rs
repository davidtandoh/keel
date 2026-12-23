//! Operator-owned grants. Discovery never writes here, and a manifest never
//! approves itself: every grant comes from a reviewed, single-use plan.
use std::collections::BTreeMap;
use std::fs::{File, Permissions};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Checkout, ContextHealth, EntryKind, GitReader, Kind, RepoIdentity, Role, ValidateOptions,
    canonical_repo, discovery, inspect_checkout, repo_relative, validate_with,
};
use crate::dispatch::sha256;
use crate::managed_fs;

const DIR: &str = "context-hub";
const GRANTS: &str = "grants.json";
const PLANS: &str = "plans.json";
const PLAN_SECONDS: u64 = 15 * 60;
const STORE_BYTES: usize = 4 * 1024 * 1024;
const PLAN_BYTES: usize = 1024 * 1024;
const PENDING_PLANS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    Active,
    Paused,
    Untracked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleAction {
    Pause,
    Resume,
    Untrack,
    Refresh,
    AccessLost,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccessLoss {
    pub repo: String,
    pub reason: String,
    pub observed_unix: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeEntry {
    pub role: Role,
    pub path: String,
    pub kind: EntryKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberGrant {
    pub repo: String,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    pub checkout: Option<String>,
    pub revision: Option<String>,
}

/// A durable per-project grant. Members are approved per repository.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HubGrant {
    pub project_id: String,
    pub owner: String,
    pub name: String,
    pub hub_repo: String,
    pub hub_url: String,
    pub hub_checkout: String,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    pub approved_revision: String,
    pub manifest_sha256: String,
    pub members: BTreeMap<String, MemberGrant>,
    pub document_scope: Vec<ScopeEntry>,
    pub lifecycle: Lifecycle,
    pub context_health: ContextHealth,
    pub access: Option<AccessLoss>,
    /// Declared by a later manifest revision. Never approved by refresh.
    pub suggested_members: BTreeMap<String, MemberGrant>,
    /// Declared at review but not selected. Refresh does not suggest them again.
    pub declined_members: Vec<String>,
    pub approved_unix: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Eligibility {
    pub reads: bool,
    pub sync: bool,
    pub queue_index: bool,
    pub serve_cached: bool,
}

impl HubGrant {
    pub fn eligibility(&self) -> Eligibility {
        let open = self.lifecycle == Lifecycle::Active && self.access.is_none();
        Eligibility {
            reads: open,
            sync: open,
            queue_index: open,
            serve_cached: open,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Store {
    pub version: u32,
    pub hubs: BTreeMap<String, HubGrant>,
    /// Absolute checkout path to canonical repository key. Locations, not identities.
    pub checkout_links: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackingPlan {
    pub plan_id: String,
    pub owner: String,
    pub project_id: String,
    pub name: String,
    pub hub_repo: String,
    pub hub_url: String,
    pub hub_checkout: String,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    pub revision: String,
    pub manifest_sha256: String,
    pub members: BTreeMap<String, MemberGrant>,
    /// Declared members the operator did not select. They stay unapproved.
    pub unselected_members: Vec<String>,
    pub document_scope: Vec<ScopeEntry>,
    pub created_unix: u64,
    pub expires_unix: u64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRequest {
    #[serde(default)]
    pub owner: String,
    pub hub_checkout: PathBuf,
    #[serde(default, rename = "ref")]
    pub reference: Option<String>,
    /// Selected member repository URLs. A subset of the declared members.
    #[serde(default)]
    pub members: Vec<String>,
    /// Selected entry-point roles. Defaults to every declared role.
    #[serde(default)]
    pub roles: Option<Vec<Role>>,
    /// Discovery scope used to find member checkouts. Never fetched.
    #[serde(default)]
    pub scope: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PlannedTracking {
    /// Shown once. Only its digest is stored.
    pub token: String,
    pub plan: TrackingPlan,
}

#[derive(Clone, Debug, Serialize)]
pub struct ConfirmReceipt {
    pub outcome: &'static str,
    pub plan_id: String,
    pub project_id: String,
    pub hub_repo: String,
    pub revision: String,
    pub members: Vec<String>,
    pub document_scope: Vec<ScopeEntry>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryRequest {
    pub project_id: String,
    #[serde(default)]
    pub repo: Option<String>,
    pub path: String,
}

/// Records what was decided, never what the document says.
#[derive(Clone, Debug, Serialize)]
pub struct DeliveryReceipt {
    pub outcome: &'static str,
    pub reason: Option<&'static str>,
    pub project_id: String,
    pub repo: Option<String>,
    pub path: String,
    pub revision: Option<String>,
    pub bytes: Option<usize>,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Delivery {
    pub receipt: DeliveryReceipt,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

pub(crate) fn root(state: &Path) -> PathBuf {
    state.join(DIR)
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

/// The local account name, used as the owner of Studio and CLI plans.
pub fn local_operator() -> String {
    ["USER", "LOGNAME"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|name| valid_owner(name))
        .unwrap_or_else(|| "operator".into())
}

fn valid_owner(owner: &str) -> bool {
    (1..=64).contains(&owner.len())
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@'))
}

fn short_text(text: &str, limit: usize) -> Result<String> {
    let text = text.trim();
    ensure!(
        !text.is_empty() && text.len() <= limit && !text.chars().any(char::is_control),
        "text must be one non-empty line of at most {limit} bytes"
    );
    Ok(text.to_owned())
}

pub fn load(state: &Path) -> Result<Store> {
    let path = root(state).join(GRANTS);
    if managed_fs::regular_file(&path)?.is_none() {
        return Ok(Store {
            version: 1,
            ..Store::default()
        });
    }
    let store: Store = serde_json::from_str(&crate::local_file::read_text(&path, STORE_BYTES)?)
        .context("context hub grant store is corrupt")?;
    ensure!(store.version == 1, "unsupported context hub store version");
    Ok(store)
}

fn save(state: &Path, store: &Store) -> Result<()> {
    managed_fs::atomic_write(
        &root(state).join(GRANTS),
        &serde_json::to_vec_pretty(store)?,
        Some(Permissions::from_mode(0o600)),
    )
}

fn lock(state: &Path) -> Result<File> {
    managed_fs::create_private_directory(&root(state))?;
    managed_fs::lock_directory(&root(state), false)
}

/// Plans are keyed by the token digest; the token itself is never stored.
fn token_digest(token: &str) -> Result<(String, String)> {
    ensure!(
        token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
        "unknown, cancelled or already used confirmation"
    );
    let digest = sha256(token.as_bytes());
    let plan_id = digest[..16].to_owned();
    Ok((digest, plan_id))
}

/// Pending plans live in one file that is rewritten atomically. Consuming or
/// cancelling a plan rewrites that file; nothing is deleted.
fn load_plans(state: &Path) -> Result<BTreeMap<String, TrackingPlan>> {
    let path = root(state).join(PLANS);
    if managed_fs::regular_file(&path)?.is_none() {
        return Ok(BTreeMap::new());
    }
    serde_json::from_str(&crate::local_file::read_text(&path, PLAN_BYTES)?)
        .context("context hub plan store is corrupt")
}

fn save_plans(state: &Path, plans: &mut BTreeMap<String, TrackingPlan>) -> Result<()> {
    let now = now();
    plans.retain(|_, plan| plan.expires_unix >= now);
    managed_fs::atomic_write(
        &root(state).join(PLANS),
        &serde_json::to_vec_pretty(plans)?,
        Some(Permissions::from_mode(0o600)),
    )
}

fn new_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn checkouts(git: &mut GitReader, store: &Store, scope: Option<&Path>) -> Result<Vec<Checkout>> {
    match scope {
        Some(scope) => {
            discovery::scan_checkouts(git, &super::local_path(scope)?, &store.checkout_links)
        }
        None => Ok(Vec::new()),
    }
}

/// Prepare a reviewable plan. The only write is the pending plan itself.
pub fn plan_tracking(state: &Path, request: PlanRequest) -> Result<PlannedTracking> {
    ensure!(
        valid_owner(&request.owner),
        "owner must be a local account name"
    );
    let hub_checkout = super::local_path(&request.hub_checkout)?;
    let mut git = GitReader::default();
    let store = load(state)?;
    let found = checkouts(&mut git, &store, request.scope.as_deref())?;
    let report = validate_with(
        &mut git,
        &hub_checkout,
        ValidateOptions {
            reference: request.reference.as_deref(),
            checkouts: &found,
        },
    );
    let Some(manifest) = report
        .manifest()
        .filter(|_| report.context_health == ContextHealth::Valid)
    else {
        let codes: Vec<&str> = report.issues.iter().map(|found| found.code).collect();
        bail!(
            "hub manifest is not valid ({:?}); fix it before planning: {}",
            report.context_health,
            codes.join(", ")
        );
    };
    ensure!(
        manifest.kind == Kind::Hub,
        "only a hub manifest can be tracked; a member pointer is a hint"
    );
    let hub_repo = report
        .repo_identity
        .clone()
        .context("hub has no canonical identity")?;
    if let Some(existing) = store.hubs.get(&manifest.project_id) {
        ensure!(
            existing.hub_repo == hub_repo || existing.lifecycle == Lifecycle::Untracked,
            "project {} is already tracked from a different canonical hub ({})",
            manifest.project_id,
            existing.hub_repo
        );
    }
    let mut members = BTreeMap::new();
    for url in &request.members {
        let key = canonical_repo(url)
            .key()
            .map(str::to_owned)
            .with_context(|| format!("{url} is not an ordinary canonical repository URL"))?;
        let row = report
            .members
            .iter()
            .find(|row| row.identity.as_deref() == Some(key.as_str()))
            .with_context(|| format!("{url} is not declared by this hub"))?;
        members.insert(
            key,
            MemberGrant {
                repo: row.repo.clone(),
                reference: row.reference.clone(),
                checkout: row.checkouts.first().cloned(),
                revision: row.revision.clone(),
            },
        );
    }
    let unselected_members = report
        .members
        .iter()
        .filter(|row| {
            row.identity
                .as_ref()
                .is_none_or(|key| !members.contains_key(key))
        })
        .map(|row| row.repo.clone())
        .collect();
    let roles = request
        .roles
        .unwrap_or_else(|| manifest.entry_points.keys().copied().collect());
    let mut document_scope = Vec::new();
    for role in roles {
        let entry = report
            .entry_points
            .iter()
            .find(|entry| entry.role == role)
            .with_context(|| format!("role {} is not declared by this hub", role.as_str()))?;
        document_scope.push(ScopeEntry {
            role,
            path: entry.path.clone(),
            kind: entry.kind.context("entry point did not resolve")?,
        });
    }
    let token = new_token()?;
    let (digest, plan_id) = token_digest(&token)?;
    let created = now();
    let plan = TrackingPlan {
        plan_id,
        owner: request.owner,
        project_id: manifest.project_id.clone(),
        name: manifest.name.clone().unwrap_or_default(),
        hub_repo,
        hub_url: manifest.canonical_repo.clone().unwrap_or_default(),
        hub_checkout: hub_checkout.display().to_string(),
        reference: request.reference,
        revision: report.revision.clone().context("hub has no revision")?,
        manifest_sha256: report
            .manifest_sha256
            .clone()
            .context("hub has no manifest digest")?,
        members,
        unselected_members,
        document_scope,
        created_unix: created,
        expires_unix: created + PLAN_SECONDS,
    };
    let _lock = lock(state)?;
    let mut plans = load_plans(state)?;
    plans.retain(|_, pending| pending.expires_unix >= created);
    ensure!(
        plans.len() < PENDING_PLANS,
        "too many pending plans; confirm or cancel one first"
    );
    plans.insert(digest, plan.clone());
    save_plans(state, &mut plans)?;
    Ok(PlannedTracking { token, plan })
}

/// Consume a plan once. The reviewed revision and manifest must still match.
pub fn confirm_tracking(state: &Path, token: &str, owner: &str) -> Result<ConfirmReceipt> {
    let (digest, _) = token_digest(token)?;
    let _lock = lock(state)?;
    let mut plans = load_plans(state)?;
    let plan = plans
        .get(&digest)
        .cloned()
        .context("unknown, cancelled or already used confirmation")?;
    // A wrong owner cannot burn the owner's token.
    ensure!(plan.owner == owner, "plan belongs to a different owner");
    plans.remove(&digest);
    save_plans(state, &mut plans)?;
    ensure!(
        now() <= plan.expires_unix,
        "plan expired; preview and plan again"
    );
    let mut git = GitReader::default();
    let report = validate_with(
        &mut git,
        Path::new(&plan.hub_checkout),
        ValidateOptions {
            reference: plan.reference.as_deref(),
            checkouts: &[],
        },
    );
    ensure!(
        report.revision.as_deref() == Some(plan.revision.as_str())
            && report.manifest_sha256.as_deref() == Some(plan.manifest_sha256.as_str())
            && report.context_health == ContextHealth::Valid
            && report.project_id.as_deref() == Some(plan.project_id.as_str()),
        "stale plan: the hub revision or manifest changed since review; preview and plan again"
    );
    let mut store = load(state)?;
    if let Some(existing) = store.hubs.get(&plan.project_id) {
        ensure!(
            existing.hub_repo == plan.hub_repo || existing.lifecycle == Lifecycle::Untracked,
            "project {} is already tracked from a different canonical hub ({}); the approved hub is unchanged",
            plan.project_id,
            existing.hub_repo
        );
    }
    let mut members = store
        .hubs
        .get(&plan.project_id)
        .filter(|existing| existing.hub_repo == plan.hub_repo)
        .map(|existing| existing.members.clone())
        .unwrap_or_default();
    let mut suggested = store
        .hubs
        .get(&plan.project_id)
        .map(|existing| existing.suggested_members.clone())
        .unwrap_or_default();
    for (key, member) in &plan.members {
        suggested.remove(key);
        members.insert(key.clone(), member.clone());
    }
    store.hubs.insert(
        plan.project_id.clone(),
        HubGrant {
            project_id: plan.project_id.clone(),
            owner: plan.owner,
            name: plan.name,
            hub_repo: plan.hub_repo.clone(),
            hub_url: plan.hub_url,
            hub_checkout: plan.hub_checkout,
            reference: plan.reference,
            approved_revision: plan.revision.clone(),
            manifest_sha256: plan.manifest_sha256,
            members: members.clone(),
            document_scope: plan.document_scope.clone(),
            lifecycle: Lifecycle::Active,
            context_health: ContextHealth::Valid,
            access: None,
            suggested_members: suggested,
            declined_members: plan
                .unselected_members
                .iter()
                .filter_map(|url| canonical_repo(url).key().map(str::to_owned))
                .filter(|key| !members.contains_key(key))
                .collect(),
            approved_unix: now(),
        },
    );
    save(state, &store)?;
    Ok(ConfirmReceipt {
        outcome: "approved",
        plan_id: plan.plan_id,
        project_id: plan.project_id,
        hub_repo: plan.hub_repo,
        revision: plan.revision,
        members: members.into_keys().collect(),
        document_scope: plan.document_scope,
    })
}

/// Discard a pending plan. No grant, link or index state is written.
pub fn cancel_plan(state: &Path, token: &str) -> Result<Value> {
    let (digest, plan_id) = token_digest(token)?;
    if managed_fs::directory(&root(state))?.is_none() {
        return Ok(json!({"plan_id": plan_id, "cancelled": false, "grants_written": false}));
    }
    let _lock = lock(state)?;
    let mut plans = load_plans(state)?;
    let cancelled = plans.remove(&digest).is_some();
    if cancelled {
        save_plans(state, &mut plans)?;
    }
    Ok(json!({"plan_id": plan_id, "cancelled": cancelled, "grants_written": false}))
}

/// Record that an ambiguous SSH alias checkout is a checkout of one canonical repository.
pub fn link_checkout(state: &Path, repo: &str, checkout: &Path) -> Result<Value> {
    let RepoIdentity::Canonical { key } = canonical_repo(repo) else {
        bail!("link to an ordinary HTTPS or SSH repository URL with a domain");
    };
    let checkout = super::local_path(checkout)?;
    let mut git = GitReader::default();
    let found = inspect_checkout(&mut git, &checkout, &BTreeMap::new())?
        .context("checkout is not a local Git repository")?;
    if let Some(RepoIdentity::Canonical { key: origin }) = &found.origin_identity {
        ensure!(
            *origin == key,
            "checkout origin resolves to a different repository ({origin})"
        );
        return Ok(
            json!({"outcome": "already_canonical", "repo": key, "checkout": checkout, "written": false}),
        );
    }
    let _lock = lock(state)?;
    let mut store = load(state)?;
    store
        .checkout_links
        .insert(checkout.display().to_string(), key.clone());
    save(state, &store)?;
    Ok(json!({"outcome": "linked", "repo": key, "checkout": checkout, "written": true}))
}

pub fn lifecycle(
    state: &Path,
    project_id: &str,
    action: LifecycleAction,
    reason: Option<&str>,
    repo: Option<&str>,
    scope: Option<&Path>,
) -> Result<Value> {
    let _lock = lock(state)?;
    let mut store = load(state)?;
    let grant = store
        .hubs
        .get_mut(project_id)
        .context("project is not tracked")?;
    let result = match action {
        LifecycleAction::Pause => {
            ensure!(
                grant.lifecycle == Lifecycle::Active,
                "only an active project can be paused"
            );
            grant.lifecycle = Lifecycle::Paused;
            json!({"outcome": "paused"})
        }
        LifecycleAction::Resume => {
            ensure!(
                grant.lifecycle == Lifecycle::Paused,
                "only a paused project can resume"
            );
            grant.lifecycle = Lifecycle::Active;
            json!({"outcome": "resumed"})
        }
        LifecycleAction::Untrack => {
            grant.lifecycle = Lifecycle::Untracked;
            json!({"outcome": "untracked", "local_content_deleted": false})
        }
        LifecycleAction::AccessLost => {
            let repo = match repo {
                Some(url) => canonical_repo(url)
                    .key()
                    .map(str::to_owned)
                    .context("repo must be an ordinary canonical URL")?,
                None => grant.hub_repo.clone(),
            };
            ensure!(
                repo == grant.hub_repo || grant.members.contains_key(&repo),
                "repo is not part of this grant"
            );
            grant.access = Some(AccessLoss {
                repo,
                reason: short_text(reason.unwrap_or("access revoked"), 200)?,
                observed_unix: now(),
            });
            grant.context_health = ContextHealth::AccessLost;
            json!({"outcome": "access_lost", "sync_stopped": true, "cached_content_served": false, "local_content_deleted": false})
        }
        LifecycleAction::Refresh => {
            let result = refresh(grant, &store.checkout_links, scope)?;
            let grant = store
                .hubs
                .get(project_id)
                .context("project is not tracked")?;
            let mut result = result;
            result["eligibility"] = json!(grant.eligibility());
            save(state, &store)?;
            return Ok(result);
        }
    };
    let mut result = result;
    result["project_id"] = json!(project_id);
    result["eligibility"] = json!(grant.eligibility());
    save(state, &store)?;
    Ok(result)
}

/// Read the hub's current manifest locally and suggest newly declared members.
fn refresh(
    grant: &mut HubGrant,
    links: &BTreeMap<String, String>,
    scope: Option<&Path>,
) -> Result<Value> {
    ensure!(
        grant.lifecycle == Lifecycle::Active,
        "refresh is stopped while the project is paused or untracked"
    );
    ensure!(
        grant.access.is_none(),
        "refresh is stopped after access loss"
    );
    let mut git = GitReader::default();
    let found = match scope {
        Some(scope) => discovery::scan_checkouts(&mut git, &super::local_path(scope)?, links)?,
        None => Vec::new(),
    };
    let report = validate_with(
        &mut git,
        Path::new(&grant.hub_checkout),
        ValidateOptions {
            reference: grant.reference.as_deref(),
            checkouts: &found,
        },
    );
    grant.context_health = report.context_health;
    let mut suggested = Vec::new();
    if report.project_id.as_deref() == Some(grant.project_id.as_str())
        && report.repo_identity.as_deref() == Some(grant.hub_repo.as_str())
    {
        for row in &report.members {
            let Some(key) = &row.identity else { continue };
            if grant.members.contains_key(key)
                || grant.suggested_members.contains_key(key)
                || grant.declined_members.contains(key)
            {
                continue;
            }
            grant.suggested_members.insert(
                key.clone(),
                MemberGrant {
                    repo: row.repo.clone(),
                    reference: row.reference.clone(),
                    checkout: row.checkouts.first().cloned(),
                    revision: row.revision.clone(),
                },
            );
            suggested.push(key.clone());
        }
    } else if report.context_health == ContextHealth::Valid {
        grant.context_health = ContextHealth::Broken;
    }
    let declared: Vec<String> = report
        .members
        .iter()
        .filter_map(|row| row.identity.clone())
        .collect();
    let no_longer_declared: Vec<&String> = grant
        .members
        .keys()
        .filter(|key| !declared.contains(key))
        .collect();
    Ok(json!({
        "outcome": "refreshed",
        "project_id": grant.project_id,
        "context_health": grant.context_health,
        "approved_revision": grant.approved_revision,
        "current_revision": report.revision,
        "review_required": report.revision.as_deref() != Some(grant.approved_revision.as_str()),
        "suggested_members": suggested,
        "approved_members": grant.members.keys().collect::<Vec<_>>(),
        "no_longer_declared": no_longer_declared,
    }))
}

/// Scoped delivery: approved entry points at the approved revision, nothing else.
pub fn resolve_agent_context(state: &Path, request: &DeliveryRequest) -> Result<Delivery> {
    let store = load(state)?;
    let mut receipt = DeliveryReceipt {
        outcome: "denied",
        reason: None,
        project_id: request.project_id.clone(),
        repo: None,
        path: request.path.clone(),
        revision: None,
        bytes: None,
        sha256: None,
    };
    let deny = |mut receipt: DeliveryReceipt, reason| {
        receipt.reason = Some(reason);
        Ok(Delivery {
            receipt,
            content: None,
        })
    };
    let Some(grant) = store.hubs.get(&request.project_id) else {
        return deny(receipt, "not_tracked");
    };
    receipt.repo = Some(grant.hub_repo.clone());
    receipt.revision = Some(grant.approved_revision.clone());
    if let Some(url) = &request.repo {
        let key = canonical_repo(url).key().map(str::to_owned);
        receipt.repo.clone_from(&key);
        match key {
            Some(key) if key == grant.hub_repo => (),
            Some(key) if grant.members.contains_key(&key) => {
                return deny(receipt, "outside_document_scope");
            }
            _ => return deny(receipt, "repo_not_approved"),
        }
    }
    match grant.lifecycle {
        Lifecycle::Active => (),
        Lifecycle::Paused => return deny(receipt, "paused"),
        Lifecycle::Untracked => return deny(receipt, "untracked"),
    }
    if grant.access.is_some() {
        return deny(receipt, "access_lost");
    }
    let Ok(path) = repo_relative(&request.path) else {
        return deny(receipt, "outside_document_scope");
    };
    receipt.path.clone_from(&path);
    let in_scope = grant.document_scope.iter().any(|entry| match entry.kind {
        EntryKind::File => entry.path == path,
        EntryKind::Directory => {
            entry.path.is_empty()
                || entry.path == path
                || path.starts_with(&format!("{}/", entry.path))
        }
    });
    if !in_scope {
        return deny(receipt, "outside_document_scope");
    }
    let bytes = match GitReader::default().read_file(
        Path::new(&grant.hub_checkout),
        &grant.approved_revision,
        &path,
    )? {
        Ok(bytes) => bytes,
        Err("not_a_file") => return deny(receipt, "not_a_file"),
        Err("unreachable") => return deny(receipt, "unreachable"),
        Err(_) => return deny(receipt, "not_tracked_at_revision"),
    };
    let Ok(content) = String::from_utf8(bytes) else {
        return deny(receipt, "not_utf8");
    };
    if crate::local_file::reject_secrets(&content).is_err() {
        return deny(receipt, "secret_detected");
    }
    receipt.outcome = "delivered";
    receipt.bytes = Some(content.len());
    receipt.sha256 = Some(sha256(content.as_bytes()));
    Ok(Delivery {
        receipt,
        content: Some(content),
    })
}

/// Grants, links and unexpired pending plans. Plan tokens are never listed.
pub fn snapshot(state: &Path) -> Result<Value> {
    let store = load(state)?;
    let hubs: Vec<Value> = store
        .hubs
        .values()
        .map(|grant| {
            let mut value = json!(grant);
            value["eligibility"] = json!(grant.eligibility());
            value
        })
        .collect();
    let mut plans = Vec::new();
    let now = now();
    for plan in load_plans(state)?.into_values() {
        if plan.expires_unix >= now {
            plans.push(json!({
                "plan_id": plan.plan_id, "owner": plan.owner, "project_id": plan.project_id,
                "name": plan.name, "revision": plan.revision, "members": plan.members.keys().collect::<Vec<_>>(),
                "expires_unix": plan.expires_unix,
            }));
        }
    }
    Ok(json!({
        "operator": local_operator(),
        "hubs": hubs,
        "checkout_links": store.checkout_links,
        "pending_plans": plans,
        "runtime_delivery": "scoped_interface_only",
        "mcp_exposure": false,
    }))
}
