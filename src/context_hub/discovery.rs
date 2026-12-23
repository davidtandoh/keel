//! Read-only discovery inside one operator-selected scope. It reads root
//! manifests and, for hub candidates only, the declared entry points it must
//! validate. It never fetches, clones, indexes, or writes.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use serde::Serialize;

use super::store::{self, HubGrant};
use super::{
    Checkout, GitReader, Kind, ManifestState, ValidateOptions, ValidationReport, inspect_checkout,
    validate_with,
};
use crate::managed_fs;

const SCOPE_ENTRIES: usize = 512;
/// File names shown as non-authoritative hints. Only their presence is checked.
const LEGACY_HINTS: [&str; 6] = [
    "AGENTS.md",
    "CLAUDE.md",
    "GEMINI.md",
    ".cursorrules",
    "context.md",
    "docs/context.md",
];

#[derive(Clone, Debug, Serialize)]
pub struct Candidate {
    #[serde(flatten)]
    pub report: ValidationReport,
    pub approval: &'static str,
    /// Paths Keel would read after approval. Nothing is read for indexing now.
    pub would_read: Vec<String>,
    pub conflict: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TrackedHub {
    #[serde(flatten)]
    pub grant: HubGrant,
    pub eligibility: store::Eligibility,
    pub checkout_in_scope: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct LegacyHint {
    pub path: String,
    pub files: Vec<&'static str>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Repository {
    pub identity: String,
    /// Separate local checkouts. They may sit at different revisions.
    pub checkouts: Vec<Checkout>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PreviewAudit {
    pub read_only: bool,
    pub repositories_seen: usize,
    pub manifests_read: usize,
    pub documents_read: BTreeMap<String, usize>,
    pub sibling_documents_read: usize,
    pub git_commands: BTreeMap<String, usize>,
    pub network_operations: usize,
    pub fetches: usize,
    pub clones: usize,
    pub indexed_documents: usize,
    pub writes: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct Preview {
    pub scope: String,
    pub tracked_hubs: Vec<TrackedHub>,
    pub candidates: Vec<Candidate>,
    pub member_pointers: Vec<ValidationReport>,
    pub not_declared: Vec<String>,
    pub legacy_hints: Vec<LegacyHint>,
    pub repositories: Vec<Repository>,
    /// Checkouts without a canonical identity, such as an SSH alias without a link.
    pub unidentified: Vec<Checkout>,
    pub audit: PreviewAudit,
}

fn scope_paths(scope: &Path) -> Result<Vec<PathBuf>> {
    ensure!(
        managed_fs::directory(scope)?.is_some(),
        "discovery scope must be an existing directory"
    );
    let entries = managed_fs::complete_entries(scope, SCOPE_ENTRIES)?;
    let Some(entries) = entries else {
        anyhow::bail!(
            "discovery scope has more than {SCOPE_ENTRIES} entries; choose a narrower scope"
        );
    };
    let mut paths = vec![scope.to_path_buf()];
    for entry in entries {
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        // DirEntry::file_type does not follow symlinks, so a linked sibling is skipped.
        if !hidden && entry.file_type()?.is_dir() {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

/// The scope directory and its immediate child checkouts.
pub(crate) fn scan_checkouts(
    git: &mut GitReader,
    scope: &Path,
    links: &BTreeMap<String, String>,
) -> Result<Vec<Checkout>> {
    let mut found = Vec::new();
    for path in scope_paths(scope)? {
        if let Some(checkout) = inspect_checkout(git, &path, links)? {
            found.push(checkout);
        }
    }
    Ok(found)
}

pub fn preview(state: &Path, scope: &Path) -> Result<Preview> {
    let scope = super::local_path(scope)?;
    let store = store::load(state)?;
    let mut git = GitReader::default();
    let checkouts = scan_checkouts(&mut git, &scope, &store.checkout_links)?;
    let mut candidates = Vec::new();
    let mut member_pointers = Vec::new();
    let mut not_declared = Vec::new();
    let mut legacy_hints = Vec::new();
    let mut hub_paths = Vec::new();
    let mut in_scope = Vec::new();
    for checkout in &checkouts {
        let report = validate_with(
            &mut git,
            &checkout.path,
            ValidateOptions {
                reference: None,
                checkouts: &checkouts,
            },
        );
        match (report.manifest, report.kind) {
            (ManifestState::NotDeclared, _) => {
                let files: Vec<&'static str> = LEGACY_HINTS
                    .into_iter()
                    .filter(|name| std::fs::symlink_metadata(checkout.path.join(name)).is_ok())
                    .collect();
                if !files.is_empty() {
                    legacy_hints.push(LegacyHint {
                        path: report.path.clone(),
                        files,
                    });
                }
                not_declared.push(report.path);
            }
            (ManifestState::Declared, Some(Kind::Member)) => member_pointers.push(report),
            _ => {
                hub_paths.push(checkout.path.display().to_string());
                // An untracked grant no longer claims the project; its hub is a candidate again.
                let grant = report
                    .project_id
                    .as_ref()
                    .and_then(|id| store.hubs.get(id))
                    .filter(|grant| grant.lifecycle != store::Lifecycle::Untracked);
                if let Some(grant) = grant
                    && Some(&grant.hub_repo) == report.repo_identity.as_ref()
                {
                    in_scope.push(grant.project_id.clone());
                    continue;
                }
                let conflict = grant.map(|grant| {
                    format!(
                        "project {} is already tracked from {}; this claim cannot replace it",
                        grant.project_id, grant.hub_repo
                    )
                });
                let would_read = report
                    .entry_points
                    .iter()
                    .map(|entry| entry.path.clone())
                    .collect();
                candidates.push(Candidate {
                    report,
                    approval: "unapproved",
                    would_read,
                    conflict,
                });
            }
        }
    }
    let tracked_hubs = store
        .hubs
        .values()
        .map(|grant| TrackedHub {
            grant: grant.clone(),
            eligibility: grant.eligibility(),
            checkout_in_scope: in_scope.contains(&grant.project_id),
        })
        .collect();
    let mut repositories: BTreeMap<String, Vec<Checkout>> = BTreeMap::new();
    let mut unidentified = Vec::new();
    for checkout in checkouts.iter().cloned() {
        match checkout.key().map(str::to_owned) {
            Some(key) => repositories.entry(key).or_default().push(checkout),
            None => unidentified.push(checkout),
        }
    }
    let audit = git.audit;
    let sibling_documents_read = audit
        .documents_read
        .iter()
        .filter(|(path, _)| !hub_paths.contains(path))
        .map(|(_, count)| count)
        .sum();
    Ok(Preview {
        scope: scope.display().to_string(),
        tracked_hubs,
        candidates,
        member_pointers,
        not_declared,
        legacy_hints,
        repositories: repositories
            .into_iter()
            .map(|(identity, checkouts)| Repository {
                identity,
                checkouts,
            })
            .collect(),
        unidentified,
        audit: PreviewAudit {
            read_only: true,
            repositories_seen: checkouts.len(),
            manifests_read: audit.manifests_read,
            documents_read: audit.documents_read,
            sibling_documents_read,
            git_commands: audit.git_commands,
            network_operations: audit.network_operations,
            fetches: audit.fetches,
            clones: audit.clones,
            indexed_documents: audit.indexed_documents,
            writes: 0,
        },
    })
}
