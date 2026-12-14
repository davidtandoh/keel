//! Bounded projection of Backstage repository descriptors.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use clap::Subcommand;

use serde::{Deserialize, Serialize};
use yaml_rust2::parser::{Event, Parser};

use crate::local_file::{display_metadata, read_text};
use crate::managed_fs::{absolute, regular_file};

const MAX_BYTES: usize = 64 * 1024;
const MAX_ITEMS: usize = 16;
// Remote-name inspection is local; stop a stalled Git process after two seconds.
const GIT_PROBE_SECONDS: u64 = 2;
const BACKSTAGE_VERSION: &str = "backstage.io/v1alpha1";

#[derive(Clone, Debug, Serialize)]
pub struct CatalogEntity {
    pub api_version: String,
    pub kind: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_dlc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    api_version: Option<String>,
    kind: String,
    metadata: Metadata,
    spec: Spec,
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
    #[serde(default)]
    annotations: std::collections::BTreeMap<String, String>,
    title: Option<String>,
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Spec {
    r#type: Option<String>,
    lifecycle: Option<String>,
    owner: Option<String>,
    system: Option<String>,
    #[serde(default)]
    depends_on: Vec<String>,
}

fn clean(value: &str, limit: usize) -> Option<String> {
    let text: String = value.chars().filter(|ch| !ch.is_control()).collect();
    display_metadata(&text, limit)
}

fn clean_list(values: Vec<String>) -> Vec<String> {
    values
        .iter()
        .filter_map(|value| clean(value, 160))
        .take(MAX_ITEMS)
        .collect()
}

fn safe_yaml(text: &str) -> bool {
    // Check the stream before deserialization to bound nesting and alias expansion.
    let mut parser = Parser::new_from_str(text);
    let mut depth = 0usize;
    loop {
        match match parser.next_token() {
            Ok(token) => token.0,
            Err(_) => return false,
        } {
            Event::StreamEnd => break,
            Event::MappingStart(..) | Event::SequenceStart(..) => {
                depth += 1;
                if depth > 32 {
                    return false;
                }
            }
            Event::MappingEnd | Event::SequenceEnd => {
                depth = match depth.checked_sub(1) {
                    Some(depth) => depth,
                    None => return false,
                }
            }
            Event::Alias(_) => return false,
            _ => {}
        }
    }
    true
}

fn parse(text: &str) -> Option<CatalogEntity> {
    if text.len() > MAX_BYTES {
        return None;
    }
    if !safe_yaml(text) {
        return None;
    }
    serde_yaml_ng::Deserializer::from_str(text).find_map(|document| {
        let Descriptor {
            api_version,
            kind,
            metadata,
            spec,
        } = Descriptor::deserialize(document).ok()?;
        let field = |value: Option<String>, limit| value.as_deref().and_then(|s| clean(s, limit));
        Some(CatalogEntity {
            api_version: clean(api_version.as_deref().map_or(BACKSTAGE_VERSION, |s| s), 128)?,
            kind: clean(&kind, 80)?,
            name: clean(&metadata.name, 128)?,
            ai_dlc: metadata
                .annotations
                .get("keel.dev/ai-dlc")
                .and_then(|s| clean(s, 160)),
            title: field(metadata.title, 160),
            description: field(metadata.description, 512),
            entity_type: field(spec.r#type, 80),
            lifecycle: field(spec.lifecycle, 80),
            owner: field(spec.owner, 160),
            system: field(spec.system, 160),
            tags: clean_list(metadata.tags),
            depends_on: clean_list(spec.depends_on),
        })
    })
}

pub fn read_repo_entity(root: &Path) -> Option<CatalogEntity> {
    let root = absolute(root).ok()?;
    ["catalog-info.yaml", "catalog-info.yml"]
        .into_iter()
        .find_map(|name| {
            let path = root.join(name);
            regular_file(&path).ok()??;
            parse(&read_text(&path, MAX_BYTES).ok()?)
        })
}

/// Only these lifecycle classes participate in estate catalog policy.
const LIFECYCLES: &[&str] = &[
    "production",
    "experimental",
    "fork",
    "reference",
    "scratch",
    "archived",
];

#[derive(Clone, Debug, Serialize)]
pub struct CatalogOverride {
    pub repo: String,
    pub entity: CatalogEntity,
}

impl CatalogOverride {
    /// Registry files contain `{repo: name-or-glob, entity: <descriptor>}`.
    pub fn from_yaml(text: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            text.len() <= MAX_BYTES,
            "catalog override exceeds byte limit"
        );
        // Reuse the descriptor parser's depth and alias guard before decoding.
        anyhow::ensure!(safe_yaml(text), "invalid catalog override YAML");
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Registry {
            repo: String,
            entity: serde_yaml_ng::Value,
        }
        let value: Registry = serde_yaml_ng::from_str(text)
            .map_err(|_| anyhow::anyhow!("invalid catalog override"))?;
        anyhow::ensure!(
            !value.repo.is_empty()
                && value.repo.len() <= 128
                && value
                    .repo
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.?*".contains(&b)),
            "invalid catalog repo pattern"
        );
        let entity = parse(&serde_yaml_ng::to_string(&value.entity)?)
            .ok_or_else(|| anyhow::anyhow!("invalid catalog entity"))?;
        anyhow::ensure!(
            entity
                .lifecycle
                .as_deref()
                .is_some_and(|s| LIFECYCLES.contains(&s)),
            "invalid catalog lifecycle"
        );
        Ok(Self {
            repo: value.repo,
            entity,
        })
    }
}

/// Read one flat registry directory. Sorting makes overlapping globs stable.
pub fn read_catalog_overrides(directory: &Path) -> anyhow::Result<Vec<CatalogOverride>> {
    let entries = crate::managed_fs::bounded_entries(directory, 101)?;
    anyhow::ensure!(entries.len() <= 100, "catalog registry exceeds 100 entries");
    let mut overrides = Vec::new();
    for entry in entries {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|ext| ext == "yaml" || ext == "yml")
        {
            regular_file(&absolute(&path)?)?;
            overrides.push(CatalogOverride::from_yaml(&read_text(&path, MAX_BYTES)?)?);
        }
    }
    Ok(overrides)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogSource {
    RepoLocal,
    EstateOverride,
    Unlinked,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResolvedEntity {
    pub source: CatalogSource,
    pub entity: Option<CatalogEntity>,
    pub init_hint: Option<String>,
}

// Bounded dynamic programming handles '*' and '?' without recursive backtracking.
fn repo_matches(pattern: &str, name: &str) -> bool {
    let mut row = vec![false; name.len() + 1];
    row[0] = true;
    for p in pattern.bytes() {
        let mut diagonal = row[0];
        row[0] &= p == b'*';
        for (i, n) in name.bytes().enumerate() {
            let previous = row[i + 1];
            row[i + 1] = if p == b'*' {
                previous || row[i]
            } else {
                diagonal && (p == b'?' || p == n)
            };
            diagonal = previous;
        }
    }
    row[name.len()]
}

/// Invalid local metadata is an error, never permission to use a lower tier.
pub fn resolve_entity(
    repo_path: &Path,
    overrides: &[CatalogOverride],
) -> anyhow::Result<ResolvedEntity> {
    let root = absolute(repo_path)?;
    anyhow::ensure!(overrides.len() <= 100, "too many catalog overrides");
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| anyhow::anyhow!("invalid repository name"))?;
    anyhow::ensure!(name.len() <= 128, "repository name exceeds limit");
    for filename in ["catalog-info.yaml", "catalog-info.yml"] {
        let path = root.join(filename);
        if regular_file(&path)?.is_some() {
            let entity = parse(&read_text(&path, MAX_BYTES)?)
                .ok_or_else(|| anyhow::anyhow!("invalid local catalog descriptor"))?;
            return Ok(ResolvedEntity {
                source: CatalogSource::RepoLocal,
                entity: Some(entity),
                init_hint: None,
            });
        }
    }
    let matched = overrides.iter().find(|item| item.repo == name).or_else(|| {
        overrides
            .iter()
            .find(|item| item.repo.len() <= 128 && repo_matches(&item.repo, name))
    });
    if let Some(item) = matched {
        return Ok(ResolvedEntity {
            source: CatalogSource::EstateOverride,
            entity: Some(item.entity.clone()),
            init_hint: None,
        });
    }
    Ok(ResolvedEntity {
        source: CatalogSource::Unlinked,
        entity: None,
        init_hint: Some(format!(
            "keel catalog init --repo {}",
            crate::process::shell_word(&root.to_string_lossy())
        )),
    })
}

#[derive(Debug, Serialize)]
pub struct CatalogInitPlan {
    repo_path: std::path::PathBuf,
    pub estate_override: bool,
    pub stack: Option<String>,
    pub ci_present: bool,
    pub yaml: String,
}

/// Pure preview except for bounded repository probes. No files are created.
pub fn plan_catalog_init(
    repo_path: &Path,
    system: Option<&str>,
    lifecycle: Option<&str>,
) -> anyhow::Result<CatalogInitPlan> {
    let root = absolute(repo_path)?;
    anyhow::ensure!(
        crate::managed_fs::directory(&root)?.is_some(),
        "repository directory missing"
    );
    let name = root
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("repository name missing"))?;
    anyhow::ensure!(
        name.len() <= 128
            && !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
        "invalid repository name"
    );
    if let Some(system) = system {
        anyhow::ensure!(
            clean(system, 160).as_deref() == Some(system),
            "invalid catalog system"
        );
    }
    let remotes = crate::process::bounded_output(
        crate::process::git_command(&root).arg("remote"),
        GIT_PROBE_SECONDS,
    )
    .map_err(|_| anyhow::anyhow!("cannot inspect repository remotes"))?;
    anyhow::ensure!(remotes.len() <= MAX_BYTES, "remote inventory exceeds limit");
    let has_upstream = std::str::from_utf8(&remotes)?
        .lines()
        .any(|line| line == "upstream");
    let lifecycle = lifecycle.unwrap_or(if has_upstream { "fork" } else { "experimental" });
    anyhow::ensure!(LIFECYCLES.contains(&lifecycle), "invalid catalog lifecycle");
    let estate_override =
        has_upstream || matches!(lifecycle, "fork" | "reference" | "scratch" | "archived");
    let stack = [
        ("Cargo.toml", "rust"),
        ("package.json", "javascript"),
        ("pyproject.toml", "python"),
        ("go.mod", "go"),
    ]
    .into_iter()
    .find_map(|(file, stack)| {
        regular_file(&root.join(file))
            .ok()
            .flatten()
            .map(|_| stack.to_owned())
    });
    let ci_present =
        !crate::managed_fs::bounded_entries(&root.join(".github/workflows"), 100)?.is_empty();
    let mut tags: Vec<&str> = stack.as_deref().into_iter().collect();
    if ci_present {
        tags.push("ci");
    }
    let descriptor = serde_json::json!({"apiVersion": BACKSTAGE_VERSION, "kind": "Component", "metadata": {"name": name, "tags": tags}, "spec": {"type": "service", "lifecycle": lifecycle, "system": system}});
    let yaml = if estate_override {
        serde_yaml_ng::to_string(&serde_json::json!({"repo": name, "entity": descriptor}))?
    } else {
        serde_yaml_ng::to_string(&descriptor)?
    };
    Ok(CatalogInitPlan {
        repo_path: root,
        estate_override,
        stack,
        ci_present,
        yaml,
    })
}

#[derive(Debug, Serialize)]
pub struct CatalogInitReceipt {
    pub applied: bool,
    pub source: CatalogSource,
    pub bytes: usize,
}

/// For an estate override the caller must explicitly supply an estate registry destination.
/// Refuse replacement and recheck the preview so remotes cannot change unnoticed.
pub fn apply_catalog_init(
    plan: &CatalogInitPlan,
    estate_destination: Option<&Path>,
) -> anyhow::Result<CatalogInitReceipt> {
    anyhow::ensure!(plan.yaml.len() <= MAX_BYTES, "catalog plan exceeds limit");
    let entity = if plan.estate_override {
        CatalogOverride::from_yaml(&plan.yaml)?.entity
    } else {
        parse(&plan.yaml).ok_or_else(|| anyhow::anyhow!("invalid catalog plan"))?
    };
    let current = plan_catalog_init(
        &plan.repo_path,
        entity.system.as_deref(),
        entity.lifecycle.as_deref(),
    )?;
    anyhow::ensure!(
        current.yaml == plan.yaml && current.estate_override == plan.estate_override,
        "catalog plan changed; preview again"
    );
    let path = if plan.estate_override {
        let path = absolute(estate_destination.ok_or_else(|| {
            anyhow::anyhow!("catalog plan requires an estate override destination")
        })?)?;
        anyhow::ensure!(
            !path.starts_with(&plan.repo_path),
            "estate override must be outside repository"
        );
        path
    } else {
        anyhow::ensure!(
            estate_destination.is_none(),
            "local catalog does not use estate destination"
        );
        anyhow::ensure!(
            regular_file(&plan.repo_path.join("catalog-info.yml"))?.is_none(),
            "catalog already exists"
        );
        plan.repo_path.join("catalog-info.yaml")
    };
    regular_file(&path)?;
    crate::ops_files::create_new(&path, plan.yaml.as_bytes(), 0o600)?;
    Ok(CatalogInitReceipt {
        applied: true,
        source: if plan.estate_override {
            CatalogSource::EstateOverride
        } else {
            CatalogSource::RepoLocal
        },
        bytes: plan.yaml.len(),
    })
}

#[derive(Debug, Serialize)]
pub struct CatalogAudit {
    pub total: usize,
    pub linked: usize,
    pub coverage_percent: f64,
    pub broken_dependencies: Vec<(String, String)>,
}

pub fn audit_catalog(entities: &[ResolvedEntity]) -> CatalogAudit {
    let linked = entities.iter().filter(|e| e.entity.is_some()).count();
    let known: std::collections::BTreeSet<_> = entities
        .iter()
        .filter_map(|e| e.entity.as_ref())
        .map(|e| {
            format!(
                "{}:default/{}",
                e.kind.to_ascii_lowercase(),
                e.name.to_ascii_lowercase()
            )
        })
        .collect();
    let mut broken_dependencies = Vec::new();
    for entity in entities.iter().filter_map(|e| e.entity.as_ref()) {
        for dependency in &entity.depends_on {
            let lower = dependency.to_ascii_lowercase();
            let (kind, name) = lower.split_once(':').unwrap_or(("component", &lower));
            let reference = if name.contains('/') {
                format!("{kind}:{name}")
            } else {
                format!("{kind}:default/{name}")
            };
            if !known.contains(&reference) {
                broken_dependencies.push((entity.name.clone(), dependency.clone()));
            }
        }
    }
    CatalogAudit {
        total: entities.len(),
        linked,
        coverage_percent: if entities.is_empty() {
            0.0
        } else {
            linked as f64 * 100.0 / entities.len() as f64
        },
        broken_dependencies,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPONENT: &str = r"
apiVersion: backstage.io/v1alpha1
kind: Component
metadata:
  name: inventory
  title: Inventory
  description: Tracks stock.
  tags: [rust, service]
spec:
  type: service
  lifecycle: production
  owner: group:default/operations
  system: fulfillment
  dependsOn: [resource:default/database]
";

    #[test]
    fn projects_backstage_component() {
        let entity = parse(COMPONENT).expect("component");
        assert_eq!(entity.api_version, "backstage.io/v1alpha1");
        assert_eq!(entity.kind, "Component");
        assert_eq!(entity.name, "inventory");
        assert_eq!(entity.title.as_deref(), Some("Inventory"));
        assert_eq!(entity.description.as_deref(), Some("Tracks stock."));
        assert_eq!(entity.entity_type.as_deref(), Some("service"));
        assert_eq!(entity.lifecycle.as_deref(), Some("production"));
        assert_eq!(entity.owner.as_deref(), Some("group:default/operations"));
        assert_eq!(entity.system.as_deref(), Some("fulfillment"));
        assert_eq!(entity.tags, ["rust", "service"]);
        assert_eq!(entity.depends_on, ["resource:default/database"]);
    }

    #[test]
    fn selects_first_valid_document() {
        let input = format!(
            "kind: Component\nmetadata: {{}}\n---\nkind: System\nmetadata: {{name: fulfillment}}\nspec: {{}}\n---\n{COMPONENT}"
        );
        let entity = parse(&input).expect("system");
        assert_eq!(entity.kind, "System");
        assert_eq!(entity.name, "fulfillment");
        assert_eq!(entity.system, None);
    }

    #[test]
    fn rejects_invalid_and_oversized_yaml() {
        for input in [
            "",
            "kind: [",
            "kind: Component\nmetadata: [inventory]\nspec: {}",
            "kind: Component\nmetadata: {name: inventory}",
            "kind: Component\nmetadata: *unknown\nspec: {}",
        ] {
            assert!(parse(input).is_none(), "{input}");
        }
        assert!(parse(&format!("{COMPONENT}{}", " ".repeat(MAX_BYTES))).is_none());
    }

    #[test]
    fn sanitizes_and_caps_metadata() {
        let entries = "[tag, ".to_owned() + &"tag, ".repeat(20) + "tag]";
        let input = format!(
            "kind: Component\nmetadata:\n  name: \"in\\u0007ventory\"\n  title: {}\n  tags: {entries}\nspec:\n  dependsOn: {entries}\n",
            "a".repeat(300)
        );
        let entity = parse(&input).expect("component");
        assert_eq!(entity.name, "inventory");
        assert_eq!(entity.title.as_deref().map(str::len), Some(160));
        assert_eq!(entity.tags.len(), 16);
        assert_eq!(entity.depends_on.len(), 16);
    }

    #[test]
    fn refuses_symlink_and_reads_yml() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(crate::jobs::new_id()?);
        std::fs::create_dir(&root)?;
        let actual = root.join("descriptor.yaml");
        std::fs::write(&actual, COMPONENT)?;
        std::os::unix::fs::symlink(&actual, root.join("catalog-info.yaml"))?;
        assert!(read_repo_entity(&root).is_none());
        std::fs::rename(actual, root.join("catalog-info.yml"))?;
        assert_eq!(
            read_repo_entity(&root).map(|entity| entity.name),
            Some("inventory".into())
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}

#[derive(Subcommand)]
pub enum Command {
    /// Preview a catalog descriptor. Write it only with --apply.
    Init {
        #[arg(long)]
        repo: PathBuf,
        #[arg(long)]
        system: Option<String>,
        #[arg(long)]
        lifecycle: Option<String>,
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
        #[arg(long)]
        apply: bool,
        #[arg(long, requires = "apply")]
        estate_destination: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Validate the catalog for repositories declared by fleet factories.
    Audit {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::Init { apply, json, .. } => *apply || *json,
            Self::Audit { json, .. } => *json,
        }
    }

    pub fn run(self, out: &mut impl Write) -> anyhow::Result<std::process::ExitCode> {
        match self {
            Self::Init {
                repo,
                system,
                lifecycle,
                apply,
                estate_destination,
                json,
                ..
            } => {
                let plan = plan_catalog_init(&repo, system.as_deref(), lifecycle.as_deref())?;
                if apply {
                    crate::json(
                        out,
                        &apply_catalog_init(&plan, estate_destination.as_deref())?,
                    )?;
                } else if json {
                    crate::json(out, &plan)?;
                } else {
                    out.write_all(plan.yaml.as_bytes())?;
                }
            }
            Self::Audit { config, json } => {
                let config = absolute(&config)?;
                let fleet = crate::schema::load(&config)?;
                let directory = config
                    .parent()
                    .ok_or_else(|| anyhow::anyhow!("config directory missing"))?;
                let overrides = read_catalog_overrides(&directory.join("estate/catalog"))?;
                let roots = fleet
                    .factories
                    .iter()
                    .flat_map(|factory| {
                        factory
                            .repos
                            .iter()
                            .chain(&factory.context_hub)
                            .map(|path| factory.declared_path(path))
                    })
                    .collect::<BTreeSet<_>>();
                let entities = roots
                    .iter()
                    .map(|path| resolve_entity(path, &overrides))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                let audit = audit_catalog(&entities);
                if json {
                    crate::json(out, &audit)?;
                } else {
                    writeln!(
                        out,
                        "Catalog coverage {:.1}% ({}/{})",
                        audit.coverage_percent, audit.linked, audit.total
                    )?;
                    for (entity, dependency) in &audit.broken_dependencies {
                        writeln!(out, "{entity}: unresolved dependency {dependency}")?;
                    }
                }
                if !audit.broken_dependencies.is_empty() {
                    return Ok(std::process::ExitCode::FAILURE);
                }
            }
        }
        Ok(std::process::ExitCode::SUCCESS)
    }
}
