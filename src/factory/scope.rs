//! Admission for repository paths and local factory milestones.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::{
    managed_fs,
    schema::{self, Fleet, ProjectFactory},
    sessions,
};

// Factory routes and loop effects require strictly more than ten percent.
pub(crate) const MIN_QUOTA_FLOOR: u8 = 11;

pub(crate) fn lookup<'a>(fleet: &'a Fleet, id: &str) -> Result<&'a ProjectFactory> {
    fleet
        .factories
        .iter()
        .find(|factory| factory.id == id)
        .context("unknown factory ID in fleet config")
}

fn absolute(path: &Path) -> Result<PathBuf> {
    let path = path.to_str().context("factory path must be UTF-8")?;
    ensure!(schema::valid_factory_path(path), "invalid factory path");
    let expanded = match path.strip_prefix("~/") {
        Some(relative) => {
            let home = sessions::home()?;
            ensure!(home.is_absolute(), "HOME must be an absolute path");
            home.join(relative.trim_start_matches('/'))
        }
        None => PathBuf::from(path),
    };
    // Check each component before canonicalization, including parents.
    // std::path::absolute leaves symlinks intact for that check.
    Ok(std::path::absolute(expanded)?)
}

pub(crate) fn canonical_directory(path: &Path) -> Result<Option<PathBuf>> {
    let path = absolute(path)?;
    if managed_fs::directory(&path)?.is_none() {
        return Ok(None);
    }
    let canonical = fs::canonicalize(&path)?;
    ensure!(
        canonical == path,
        "factory directory resolved through an alias"
    );
    Ok(Some(canonical))
}

/// Check an existing directory against the closed list of repository roots.
pub fn contains_repo(factory: &ProjectFactory, candidate_path: &Path) -> Result<bool> {
    let Some(candidate) = canonical_directory(candidate_path)? else {
        return Ok(false);
    };
    for declared in &factory.repos {
        if canonical_directory(&factory.declared_path(declared))?.as_ref() == Some(&candidate) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn concurrency_limit(fleet: &Fleet, factory: &ProjectFactory) -> u16 {
    let local = fleet
        .hosts
        .values()
        .find(|host| matches!(host.connection, schema::Connection::Local {}));
    let affinity = factory
        .host_affinity
        .as_ref()
        .and_then(|id| fleet.hosts.get(id));
    local
        .into_iter()
        .chain(affinity)
        .map(|host| host.resources.max_concurrent_workers)
        .min()
        .unwrap_or(1)
        .min(u16::from(factory.max_concurrent_loops.clamp(1, 4)))
}
