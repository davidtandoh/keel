//! Bounded Method inventory and a selection manifest beside the fleet config.
//! The closed fleet schema stays valid, including after other Setup Hub edits.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    DetectedKitRoot, MAX_DIRECTORY_ENTRIES, detect_local_kit_roots, load_optional_config,
    resolve_config_path, resolve_home, validate_safe_method_path,
};
use crate::dispatch::sha256;
use crate::local_file::{display_metadata, read_text};
use crate::{managed_fs, schema};

const MAX_BYTES: usize = 128 * 1024;
pub const MAX_ASSETS: usize = 128;
pub const MAX_ID: usize = 64;
pub const L0_BUDGET_LINES: usize = 100;
pub const L0_BUDGET_BYTES: usize = 12_288;
const QUIET: &str = "design-pack-quiet-craft";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    #[serde(
        default,
        deserialize_with = "optional_root",
        skip_serializing_if = "Option::is_none"
    )]
    pub kit_root: Option<String>,
    pub selected_assets: Vec<String>,
    /// Wire mirror only. The selected asset IDs determine both the flag and cost.
    pub enable_quiet_craft: bool,
}

impl Selection {
    fn ids(&self) -> Result<BTreeSet<&str>> {
        ensure!(
            self.selected_assets.len() <= MAX_ASSETS,
            "too many selected assets"
        );
        if let Some(root) = &self.kit_root {
            ensure!(root.len() <= 4096, "kit_root is too long");
            validate_safe_method_path(root, "kit_root")?;
        }
        let mut ids = BTreeSet::new();
        for id in &self.selected_assets {
            ensure!(
                valid_id(id) && ids.insert(id.as_str()),
                "invalid or duplicate asset ID"
            );
        }
        Ok(ids)
    }
}

// An omitted root inherits the kit. An explicit value must be a string.
fn optional_root<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Asset {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub l0_lines: usize,
    pub selected: bool,
    pub installed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Category {
    pub id: String,
    pub label: String,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Pack {
    pub effective_kit_root: Option<String>,
    pub enable_quiet_craft: bool,
    pub truncated: bool,
    pub unseen_selected_assets: Vec<String>,
    pub l0_line_budget: usize,
    pub estimated_l0_lines: usize,
    pub estimated_l0_tokens: usize,
    pub categories: Vec<Category>,
}

// Only the startup file is loaded in full. Other assets cost a short entry
// in the startup index. Never charge the body of an on-demand skill to L0.
const CATEGORIES: [(&str, &str, usize); 5] = [
    ("rules", "Engineering rules", 2),
    ("skills", "Skills", 1),
    ("playbooks", "Playbooks", 1),
    ("design-pack", "Design pack", 4),
    ("hooks", "Hooks and checks", 1),
];

impl Pack {
    pub fn empty() -> Self {
        Self {
            effective_kit_root: None,
            enable_quiet_craft: false,
            truncated: false,
            unseen_selected_assets: Vec::new(),
            l0_line_budget: L0_BUDGET_LINES,
            estimated_l0_lines: 0,
            estimated_l0_tokens: 0,
            categories: CATEGORIES
                .iter()
                .map(|&(id, label, _)| Category {
                    id: id.into(),
                    label: label.into(),
                    assets: Vec::new(),
                })
                .collect(),
        }
    }

    pub fn estimate(&mut self) {
        self.enable_quiet_craft = self
            .categories
            .iter()
            .flat_map(|c| &c.assets)
            .any(|asset| asset.id == QUIET && asset.selected);
        self.estimated_l0_lines = self
            .categories
            .iter()
            .flat_map(|c| &c.assets)
            .filter(|a| a.selected)
            .map(|a| a.l0_lines)
            .sum();
        self.estimated_l0_tokens = self.estimated_l0_lines * 13;
    }

    // Only a saved selection for this same kit can supply non-visible IDs.
    fn restore(&mut self, saved: &Selection) -> Result<()> {
        let mut ids = saved.ids()?;
        for asset in self.categories.iter_mut().flat_map(|c| &mut c.assets) {
            asset.selected = ids.remove(asset.id.as_str());
        }
        if self.truncated {
            self.unseen_selected_assets = ids.into_iter().map(str::to_owned).collect();
        }
        self.estimate();
        Ok(())
    }

    pub fn select(&mut self, selection: &mut Selection) -> Result<()> {
        let mut ids = selection.ids()?;
        for id in &self.unseen_selected_assets {
            ids.insert(id);
        }
        ensure!(
            ids.len() <= MAX_ASSETS,
            "too many selected assets including retained selections"
        );
        let selected_assets = ids.iter().map(|&id| id.to_owned()).collect();
        for id in &self.unseen_selected_assets {
            ids.remove(id.as_str());
        }
        for asset in self.categories.iter_mut().flat_map(|c| &mut c.assets) {
            asset.selected = ids.remove(asset.id.as_str());
        }
        ensure!(ids.is_empty(), "unknown or unavailable method asset");
        self.estimate();
        selection.selected_assets = selected_assets;
        selection.enable_quiet_craft = self.enable_quiet_craft;
        Ok(())
    }

    pub fn preview(&self, selection: &Selection) -> Result<Value> {
        let yaml = serde_yaml_ng::to_string(selection)?;
        schema::check_yaml_structure(&yaml, true)?;
        let mut warnings = Vec::new();
        if self.estimated_l0_lines > self.l0_line_budget {
            warnings.push("Startup context exceeds the 100-line target");
        }
        if self.truncated {
            warnings.push("Inventory truncated. Estimates cover visible assets only. Unseen saved selections are retained for this kit.");
        }
        Ok(json!({
            "effective_kit_root":self.effective_kit_root, "truncated":self.truncated,
            "unseen_selected_assets":self.unseen_selected_assets,
            "enable_quiet_craft":self.enable_quiet_craft,
            "rendered_yaml":yaml, "expected_yaml_sha256":sha256(yaml.as_bytes()),
            "estimated_l0_lines":self.estimated_l0_lines, "estimated_l0_tokens":self.estimated_l0_tokens,
            "l0_line_budget":self.l0_line_budget, "warnings":warnings
        }))
    }
}

fn valid_id(id: &str) -> bool {
    (1..=MAX_ID).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !id.contains("..")
}

struct Scan {
    pack: Pack,
    remaining: usize,
    fingerprints: Option<Vec<String>>,
}

impl Scan {
    fn file(&mut self, category: usize, slug: &str, path: &Path, startup: bool) -> bool {
        let (prefix, label, cost) = CATEGORIES[category];
        let id = format!("{prefix}-{slug}");
        if self.remaining == 0
            || !valid_id(&id)
            || display_metadata(slug, MAX_ID).is_none()
            || self.pack.categories[category]
                .assets
                .iter()
                .any(|a| a.id == id)
            || !matches!(managed_fs::regular_file(path), Ok(Some(_)))
        {
            return false;
        }
        self.remaining -= 1;
        let Ok(text) = read_text(path, MAX_BYTES) else {
            return false;
        };
        let name = slug
            .split(['-', '_'])
            .filter(|s| !s.is_empty())
            .map(|word| {
                let mut s = word.to_owned();
                s[..1].make_ascii_uppercase();
                s
            })
            .collect::<Vec<_>>()
            .join(" ");
        let summary = text
            .lines()
            .take(24)
            .find_map(|line| {
                line.strip_prefix("description: ")
                    .or_else(|| line.strip_prefix("# "))
                    .and_then(|s| display_metadata(s, 120))
            })
            .unwrap_or_else(|| format!("{label} · {name}"));
        if let Some(fingerprints) = &mut self.fingerprints {
            fingerprints.push(sha256(text.as_bytes()));
        }
        if id == QUIET {
            // The installed design pack takes the slot reserved for the built-in one.
            self.remaining += 1;
        }
        let selected = id != QUIET;
        self.pack.categories[category].assets.push(Asset {
            id,
            name,
            summary,
            l0_lines: if startup { text.lines().count() } else { cost },
            selected,
            installed: true,
        });
        true
    }

    fn directory(&mut self, category: usize, dir: &Path) {
        let limit = if self.remaining == 0 {
            0
        } else {
            MAX_DIRECTORY_ENTRIES
        };
        let Ok(Some(entries)) = managed_fs::complete_entries(dir, limit) else {
            self.pack.truncated = true;
            return;
        };
        for entry in entries {
            if self.remaining == 0 {
                self.pack.truncated = true;
                break;
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let Some(slug) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let index = if category == 1 {
                    "SKILL.md"
                } else {
                    "README.md"
                };
                self.file(category, slug, &path.join(index), false);
            } else if kind.is_file()
                && let Some(ext) = path.extension().and_then(|s| s.to_str())
                && (ext == "md" || (category == 4 && matches!(ext, "sh" | "py" | "json" | "js")))
                && let Some(slug) = path.file_stem().and_then(|s| s.to_str())
            {
                self.file(category, slug, &path, false);
            }
        }
    }

    fn kit(&mut self, root: &Path) {
        for path in [
            "global-instructions/core.md",
            "L0.md",
            "core.md",
            "AGENTS.md",
            "CLAUDE.md",
        ] {
            if self.file(0, "core", &root.join(path), true) {
                break;
            }
        }
        for (category, relative) in [
            (0, "global-instructions/rules"),
            (0, "rules"),
            (2, "playbooks"),
            (3, "design-pack"),
            (3, "packs"),
            (4, "global-instructions/hooks"),
            (4, "hooks"),
            (1, "skills"),
        ] {
            self.directory(category, &root.join(relative));
        }
    }
}

fn resolve(raw: &str, config: &Path, home: Option<&Path>) -> Result<PathBuf> {
    let raw = validate_safe_method_path(raw, "method root")?;
    let path = if let Some(relative) = raw.strip_prefix("~/") {
        home.context("missing home for method root")?
            .join(relative.trim_start_matches('/'))
    } else {
        config
            .parent()
            .context("missing config directory")?
            .join(raw)
    };
    let path = managed_fs::absolute(&path)?;
    managed_fs::check_directory(&path)?;
    Ok(path)
}

fn configured_root(method: Option<&schema::Method>) -> Option<&str> {
    method.and_then(|m| m.kit_root.as_deref().or(m.path.as_deref()))
}

fn detected_root(kit: &DetectedKitRoot, home: Option<&Path>) -> String {
    let relative = home.and_then(|base| kit.path.strip_prefix(base).ok());
    let path = relative.map_or_else(|| kit.path.clone(), |rel| Path::new("~").join(rel));
    path.to_string_lossy().into_owned()
}

fn scan(
    config: &Path,
    home: Option<&Path>,
    method: Option<&schema::Method>,
    detected: Option<&DetectedKitRoot>,
    root: Option<&str>,
    strict: bool,
) -> Result<Scan> {
    let mut scan = Scan {
        pack: Pack::empty(),
        remaining: MAX_ASSETS - 1,
        fingerprints: strict.then(Vec::new),
    };
    let root = root.or_else(|| configured_root(method));
    let resolve_root = |raw: &str| match resolve(raw, config, home) {
        Ok(path) => Ok(Some(path)),
        Err(error) if strict => Err(error),
        Err(_) => Ok(None),
    };
    if let Some(raw) = root {
        scan.pack.effective_kit_root = Some(raw.trim().to_owned());
        if let Some(dir) = resolve_root(raw)? {
            if strict {
                managed_fs::directory(&dir)?.context("method directory is missing")?;
            }
            scan.kit(&dir);
        }
    } else if let Some(kit) = detected {
        scan.pack.effective_kit_root = Some(detected_root(kit, home));
        scan.kit(&kit.path);
    }
    if let Some(method) = method {
        for raw in &method.skill_roots {
            if let Some(dir) = resolve_root(raw)? {
                scan.directory(1, &dir);
            }
        }
        if let Some(raw) = &method.playbooks_path
            && let Some(dir) = resolve_root(raw)?
        {
            scan.directory(2, &dir);
        }
    }
    if method.is_none_or(|m| m.skill_roots.is_empty())
        && let Some(home) = home
    {
        for dir in [
            ".agents/skills",
            ".claude/skills",
            ".codex/skills",
            ".gemini/config/skills",
            ".kiro/skills",
        ] {
            scan.directory(1, &home.join(dir));
        }
    }
    // Reserve one selectable slot for the built-in design option on a full kit.
    if !scan.pack.categories[3].assets.iter().any(|a| a.id == QUIET) {
        scan.pack.categories[3].assets.push(Asset {
            id: QUIET.into(),
            name: "Quiet Craft".into(),
            summary: "Use the Quiet Craft design guidelines".into(),
            l0_lines: CATEGORIES[3].2,
            selected: false,
            installed: false,
        });
    }
    for category in &mut scan.pack.categories {
        category.assets.sort_by(|a, b| a.id.cmp(&b.id));
    }
    scan.pack.estimate();
    Ok(scan)
}

fn target(config: &Path) -> PathBuf {
    config.with_added_extension("method-pack.yaml")
}

fn existing(path: &Path) -> Result<Option<String>> {
    let Some(_) = managed_fs::regular_file(path)? else {
        return Ok(None);
    };
    let source = read_text(path, MAX_BYTES)?;
    schema::check_yaml_structure(&source, true)?;
    Ok(Some(source))
}

pub(super) fn inspect(
    config: Option<&Path>,
    home: Option<&Path>,
    method: Option<&schema::Method>,
    detected: Option<&DetectedKitRoot>,
) -> Pack {
    let Some(config) = config else {
        return Pack::empty();
    };
    let saved = existing(&target(config))
        .ok()
        .flatten()
        .and_then(|text| serde_yaml_ng::from_str::<Selection>(&text).ok());
    let root = saved.as_ref().and_then(|s| s.kit_root.as_deref());
    let Ok(mut scan) = scan(config, home, method, detected, root, false) else {
        return Pack::empty();
    };
    if let Some(saved) = saved {
        let _ = scan.pack.restore(&saved);
    }
    scan.pack
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub config: PathBuf,
    pub selection: Selection,
    pub digest: String,
}

impl Plan {
    pub fn path(&self) -> PathBuf {
        target(&self.config)
    }

    pub fn apply(&self, digest: Option<&str>) -> Result<Value> {
        let path = self.path();
        managed_fs::regular_file(&path)?;
        let parent = path.parent().context("missing pack directory")?;
        managed_fs::create_private_directory(parent)?;
        let _lock = managed_fs::lock_directory(parent, false)?;
        let (current, preview) = plan(Some(&self.config), self.selection.clone())?;
        ensure!(
            digest == Some(&self.digest) && self.digest == current.digest,
            "method pack changed since plan"
        );
        let yaml = preview["rendered_yaml"]
            .as_str()
            .context("missing method manifest")?;
        let backup = managed_fs::write_with_backup(&path, yaml.as_bytes(), MAX_BYTES)?;
        Ok(
            json!({"config_path":path,"backup_path":backup,"applied_yaml_sha256":preview["expected_yaml_sha256"]}),
        )
    }
}

pub fn plan(config: Option<&Path>, mut selection: Selection) -> Result<(Plan, Value)> {
    let config = resolve_config_path(config, None)?.context("missing config path")?;
    let path = target(&config);
    let saved = existing(&path)?;
    let previous = saved
        .as_deref()
        .map(serde_yaml_ng::from_str::<Selection>)
        .transpose()
        .context("invalid method manifest")?;
    if selection.kit_root.is_none() {
        selection.kit_root = previous.as_ref().and_then(|p| p.kit_root.clone());
    }
    let loaded = load_optional_config(Some(&config))?;
    let method = loaded
        .as_ref()
        .and_then(|(fleet, _, _)| fleet.method.as_ref());
    let home = resolve_home(None);
    let detected = if configured_root(method).is_none()
        && (selection.kit_root.is_none() || previous.as_ref().is_some_and(|s| s.kit_root.is_none()))
    {
        detect_local_kit_roots(home.as_deref())?
    } else {
        Vec::new()
    };
    let fallback = detected
        .first()
        .map(|kit| detected_root(kit, home.as_deref()));
    if selection.kit_root.is_none() {
        selection.kit_root.clone_from(&fallback);
    }
    let mut scan = scan(
        &config,
        home.as_deref(),
        method,
        detected.first(),
        selection.kit_root.as_deref(),
        true,
    )?;
    if scan.pack.truncated
        && let Some(previous) = &previous
    {
        let prior = previous
            .kit_root
            .as_deref()
            .or_else(|| configured_root(method))
            .or(fallback.as_deref());
        let current = scan.pack.effective_kit_root.as_deref();
        // Studio may submit a home-relative spelling of the same configured path.
        let same_kit = match (prior, current) {
            (Some(old), Some(new)) if old != new => {
                let requested = resolve(new, &config, home.as_deref())?;
                resolve(old, &config, home.as_deref()).is_ok_and(|path| path == requested)
            }
            _ => prior == current,
        };
        if same_kit {
            scan.pack.restore(previous)?;
        }
    }
    scan.pack.select(&mut selection)?;
    let mut preview = scan.pack.preview(&selection)?;
    preview["config_path"] = json!(path);
    preview["existing_digest"] =
        json!(saved.map_or_else(|| "missing".into(), |text| sha256(text.as_bytes())));
    let fleet_digest = loaded.as_ref().map(|(fleet, _, _)| &fleet.config_digest);
    let digest = sha256(&serde_json::to_vec(&(
        &preview,
        fleet_digest,
        scan.pack,
        scan.fingerprints,
    ))?);
    preview["preview_digest"] = json!(digest);
    Ok((
        Plan {
            config,
            selection,
            digest,
        },
        preview,
    ))
}
