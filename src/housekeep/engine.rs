//! Container engine adapter for build cache and dangling volume reclaim, and
//! for a review-only list of superseded images.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use keel::notifications::engine::parse_rfc3339_secs;
use serde::Deserialize;

use crate::process;

/// Engines answer `system df` from daemon metadata; a stopped daemon fails fast.
const QUERY_SECONDS: u64 = 5;
/// Pruning build cache can take minutes on large builders.
const PRUNE_SECONDS: u64 = 300;
/// Detection order when no engine is configured.
const DETECTED: [&str; 3] = ["docker", "podman", "nerdctl"];

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Usage {
    pub build_cache_bytes: u64,
    pub volume_bytes: u64,
    pub dangling_volumes: usize,
}

/// A container command that accepts Docker's command-line grammar.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Engine {
    pub name: String,
    program: PathBuf,
}

/// Choose the engine: a configured name or path, or the first installed one.
/// `none` turns container scans off. `lookup` finds a program on `PATH`.
pub(super) fn engines(
    configured: Option<&str>,
    lookup: impl Fn(&str) -> Option<PathBuf>,
) -> Vec<Engine> {
    let find = |name: &str| {
        let path = Path::new(name);
        let program = if path.is_absolute() {
            Some(path.to_path_buf())
        } else {
            lookup(name)
        }?;
        Some(Engine {
            name: path.file_name()?.to_str()?.to_owned(),
            program,
        })
    };
    match configured {
        Some("none") => Vec::new(),
        Some(name) => find(name).into_iter().collect(),
        None => DETECTED.iter().filter_map(|name| find(name)).collect(),
    }
}

impl Engine {
    /// Engine name for prose, such as `Docker`.
    pub fn title(&self) -> String {
        let mut chars = self.name.chars();
        chars.next().map_or_else(String::new, |first| {
            first.to_uppercase().chain(chars).collect()
        })
    }

    fn output(&self, args: &[&str], seconds: u64) -> Result<Vec<u8>> {
        process::bounded_output(Command::new(&self.program).args(args), seconds)
    }

    /// An unknown subcommand can print its parent's help and still exit 0, so
    /// look for the flag that the prune call needs.
    fn can_prune(&self, resource: &str) -> bool {
        self.output(&[resource, "prune", "--help"], QUERY_SECONDS)
            .is_ok_and(|help| String::from_utf8_lossy(&help).contains("--force"))
    }

    /// Read reclaimable usage. Returns `None` when the engine cannot report it
    /// or its daemon is unreachable, so callers skip the category gracefully.
    /// A resource without a matching prune command reports nothing to reclaim.
    pub fn usage(&self) -> Option<Usage> {
        let text = self
            .output(
                &["system", "df", "--format", "{{.Type}}\t{{.Reclaimable}}"],
                QUERY_SECONDS,
            )
            .ok()?;
        let mut usage = parse_system_df(&String::from_utf8_lossy(&text));
        if usage.build_cache_bytes > 0 && !self.can_prune("builder") {
            usage.build_cache_bytes = 0;
        }
        if let Ok(list) = self.output(
            &["volume", "ls", "-q", "-f", "dangling=true"],
            QUERY_SECONDS,
        ) {
            usage.dangling_volumes = String::from_utf8_lossy(&list)
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count();
        }
        if usage.dangling_volumes > 0 && !self.can_prune("volume") {
            usage.dangling_volumes = 0;
        }
        Some(usage)
    }

    /// Ask for local images and for every container, running or stopped.
    /// Returns `None` when either answer is missing or cannot be parsed.
    pub fn superseded_images(&self) -> Option<Vec<SupersededImage>> {
        let query = |args: &[&str]| {
            let args = [args, &["--no-trunc", "--format", "{{json .}}"]].concat();
            String::from_utf8(self.output(&args, QUERY_SECONDS).ok()?).ok()
        };
        // Containers come second, so one started in between still protects its image.
        let images = query(&["image", "ls"])?;
        let containers = query(&["ps", "-a"])?;
        superseded_images(&images, &containers)
    }

    /// Run the engine's own prune for build cache or dangling volumes.
    pub fn prune(&self, volumes: bool) -> Result<()> {
        let resource = if volumes { "volume" } else { "builder" };
        self.output(&[resource, "prune", "-f"], PRUNE_SECONDS)?;
        Ok(())
    }
}

/// An image that only older tags name and that no container uses.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct SupersededImage {
    /// First `repository:tag` that names the image.
    pub reference: String,
    /// Virtual size. Layers shared with other images are included.
    pub bytes: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ImageRow {
    #[serde(rename = "ID")]
    id: String,
    repository: String,
    tag: String,
    created_at: String,
    size: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerRow {
    image: String,
}

struct Image {
    id: String,
    repository: String,
    tag: String,
    created: u64,
    bytes: u64,
}

fn json_rows<T: for<'de> Deserialize<'de>>(text: &str) -> Option<Vec<T>> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Docker drops the default registry from the names it lists.
fn short_repository(name: &str) -> &str {
    let name = name
        .strip_prefix("docker.io/")
        .or_else(|| name.strip_prefix("index.docker.io/"))
        .unwrap_or(name);
    name.strip_prefix("library/").unwrap_or(name)
}

/// Pure selection over the JSON lines of `image ls` and `ps -a`.
///
/// Every repository keeps its newest image; equal creation times all count as
/// newest, because reproducible builds share one fixed time. An image is
/// listed once, and only if no container uses it and no repository needs it.
/// Untagged images are left to the engine's own dangling-image prune. One bad row
/// could hide a reference, so it makes the whole answer unknown.
fn superseded_images(images: &str, containers: &str) -> Option<Vec<SupersededImage>> {
    let images = json_rows::<ImageRow>(images)?
        .into_iter()
        .filter(|row| row.repository != "<none>" && row.tag != "<none>")
        .map(|row| {
            // `2026-01-02 03:04:05 +0000 UTC`: the zone name repeats the offset.
            let created = row
                .created_at
                .split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" ");
            Some(Image {
                created: parse_rfc3339_secs(&created)?,
                bytes: parse_human_size(&row.size)?,
                id: row.id.trim_start_matches("sha256:").to_owned(),
                repository: row.repository,
                tag: row.tag,
            })
        })
        .collect::<Option<Vec<_>>>()?;

    let mut newest: BTreeMap<&str, u64> = BTreeMap::new();
    for image in &images {
        let latest = newest.entry(&image.repository).or_default();
        *latest = (*latest).max(image.created);
    }
    let mut keep: BTreeSet<&str> = images
        .iter()
        .filter(|image| newest.get(image.repository.as_str()) == Some(&image.created))
        .map(|image| image.id.as_str())
        .collect();
    for container in json_rows::<ContainerRow>(containers)? {
        keep.extend(container_images(&images, &container.image));
    }

    let mut superseded: BTreeMap<&str, SupersededImage> = BTreeMap::new();
    for image in images.iter().filter(|i| !keep.contains(i.id.as_str())) {
        let reference = format!("{}:{}", image.repository, image.tag);
        let entry = superseded.entry(&image.id).or_insert(SupersededImage {
            reference: reference.clone(),
            bytes: image.bytes,
        });
        if reference < entry.reference {
            entry.reference = reference;
        }
    }
    let mut superseded: Vec<SupersededImage> = superseded.into_values().collect();
    superseded.sort_by(|a, b| a.reference.cmp(&b.reference));
    Some(superseded)
}

/// Image IDs that a container's image field can mean: an ID, `name:tag`, or
/// `name@digest`. A name without a matching tag protects its whole repository.
fn container_images<'a>(images: &'a [Image], reference: &str) -> Vec<&'a str> {
    let id = reference.trim_start_matches("sha256:");
    let is_id = id.len() >= 12 && id.bytes().all(|b| b.is_ascii_hexdigit());
    let name = reference.split('@').next().unwrap_or(reference);
    // A colon before the last slash is a registry port, not a tag.
    let (repository, tag) = match name.rsplit_once(':') {
        Some((repository, tag)) if !tag.contains('/') => (repository, tag),
        _ => (name, "latest"),
    };
    let repository = short_repository(repository);
    let in_repository = || {
        images
            .iter()
            .filter(|image| short_repository(&image.repository) == repository)
    };
    let pinned = reference.contains('@');
    let tagged = !pinned && in_repository().any(|image| image.tag == tag);
    in_repository()
        .filter(|image| !tagged || image.tag == tag)
        .chain(
            images
                .iter()
                .filter(|image| is_id && image.id.starts_with(id)),
        )
        .map(|image| image.id.as_str())
        .collect()
}

fn parse_system_df(text: &str) -> Usage {
    let mut usage = Usage::default();
    for line in text.lines() {
        let Some((kind, reclaimable)) = line.split_once('\t') else {
            continue;
        };
        let bytes = parse_human_size(reclaimable).unwrap_or(0);
        match kind.trim() {
            "Build Cache" => usage.build_cache_bytes = bytes,
            "Local Volumes" => usage.volume_bytes = bytes,
            _ => {}
        }
    }
    usage
}

/// Parse decimal human sizes such as `243.4MB (12%)` or `0B`.
fn parse_human_size(text: &str) -> Option<u64> {
    let value = text.split_whitespace().next()?;
    let split = value.find(|c: char| c.is_ascii_alphabetic())?;
    let (number, unit) = value.split_at(split);
    let number: f64 = number.parse().ok()?;
    let scale = match unit.to_ascii_uppercase().as_str() {
        "B" => 1.0,
        "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    let bytes = number * scale;
    (bytes.is_finite() && bytes >= 0.0).then(|| {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "checked finite and non-negative; engine sizes are approximate"
        )]
        let rounded = bytes.round() as u64;
        rounded
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn df_parser_reads_decimal_reclaimable_sizes() {
        let usage = parse_system_df(
            "Images\t243.4MB (0%)\nContainers\t136.8MB (100%)\nLocal Volumes\t1.5GB (40%)\nBuild Cache\t2kB\n",
        );
        assert_eq!(usage.volume_bytes, 1_500_000_000);
        assert_eq!(usage.build_cache_bytes, 2_000);
        assert_eq!(parse_human_size("0B"), Some(0));
        assert_eq!(parse_human_size("12 parsecs"), None);
        assert_eq!(parse_human_size(""), None);
        assert_eq!(parse_system_df("garbage"), Usage::default());
    }

    fn installed(names: &'static [&'static str]) -> impl Fn(&str) -> Option<PathBuf> {
        move |name| names.contains(&name).then(|| Path::new("/bin").join(name))
    }

    #[test]
    fn detection_prefers_configuration_then_the_first_installed_engine() {
        let names = |configured, found| -> Vec<String> {
            engines(configured, installed(found))
                .into_iter()
                .map(|engine| engine.name)
                .collect()
        };
        assert_eq!(names(None, &["podman", "docker"]), ["docker", "podman"]);
        assert_eq!(names(None, &["nerdctl"]), ["nerdctl"]);
        assert!(names(None, &[]).is_empty());
        assert_eq!(names(Some("podman"), &["podman", "docker"]), ["podman"]);
        assert_eq!(names(Some("/opt/bin/finch"), &["docker"]), ["finch"]);
        assert!(names(Some("podman"), &["docker"]).is_empty());
        assert!(names(Some("none"), &["docker"]).is_empty());
    }

    #[test]
    fn unsupported_subcommands_are_skipped_not_guessed() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("keel-engine-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let engine = |name: &str, script: &str| -> Result<Engine> {
            let program = dir.join(name);
            fs::write(&program, format!("#!/bin/sh\n{script}\n"))?;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
            Ok(Engine {
                name: name.into(),
                program,
            })
        };
        let df = r#""system df") printf 'Local Volumes\t5MB (50%%)\nBuild Cache\t2kB\n' ;;"#;
        let full = engine(
            "full",
            &format!(
                r#"case "$1 $2" in {df} "volume ls") echo v1; echo v2 ;; *prune) echo '  -f, --force' ;; esac"#
            ),
        )?;
        assert_eq!(
            full.usage(),
            Some(Usage {
                build_cache_bytes: 2_000,
                volume_bytes: 5_000_000,
                dangling_volumes: 2,
            })
        );
        // This engine prints general help and exits 0 for prune commands.
        let partial = engine(
            "partial",
            &format!(r#"case "$1 $2" in {df} "volume ls") echo v1 ;; *) echo Usage ;; esac"#),
        )?;
        let usage = partial.usage().unwrap_or_default();
        assert_eq!((usage.build_cache_bytes, usage.dangling_volumes), (0, 0));
        assert_eq!(engine("no-df", "exit 1")?.usage(), None);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    fn image(id: char, repository: &str, tag: &str, day: u32, size: &str) -> String {
        serde_json::json!({
            "ID": format!("sha256:{}", id.to_string().repeat(64)),
            "Repository": repository,
            "Tag": tag,
            "CreatedAt": format!("2026-01-{day:02} 10:00:00 +0000 UTC"),
            "Size": size,
            "SharedSize": "N/A",
        })
        .to_string()
            + "\n"
    }

    fn container(image: &str) -> String {
        serde_json::json!({"Image": image, "State": "exited"}).to_string() + "\n"
    }

    fn references(images: &str, containers: &str) -> Vec<(String, u64)> {
        superseded_images(images, containers)
            .unwrap()
            .into_iter()
            .map(|image| (image.reference, image.bytes))
            .collect()
    }

    #[test]
    fn superseded_images_keep_the_newest_image_of_each_repository() {
        let images = [
            image('a', "app", "v3", 3, "3GB"),
            image('b', "app", "v2", 2, "2GB"),
            image('b', "app", "stable", 2, "2GB"),
            image('c', "app", "v1", 1, "1GB"),
            image('d', "registry.example:5000/tool", "old", 1, "10MB"),
            image('e', "<none>", "<none>", 1, "5GB"),
        ]
        .concat();
        // Image b has two tags and counts once. A single-image repository keeps it.
        assert_eq!(
            references(&images, ""),
            [
                ("app:stable".to_owned(), 2_000_000_000),
                ("app:v1".to_owned(), 1_000_000_000)
            ]
        );
        // The newest image of one repository is kept under every other name.
        let shared = images + &image('c', "other", "v1", 1, "1GB");
        assert_eq!(references(&shared, "").len(), 1);
    }

    #[test]
    fn images_with_equal_creation_times_are_all_newest() {
        let images = image('a', "app", "one", 1, "1GB") + &image('b', "app", "two", 1, "1GB");
        assert!(references(&images, "").is_empty());
    }

    #[test]
    fn creation_times_are_compared_across_time_zones() {
        let row = |id: char, created: &str| {
            serde_json::json!({"ID": id.to_string().repeat(64), "Repository": "app",
                "Tag": id.to_string(), "CreatedAt": created, "Size": "1GB"})
            .to_string()
                + "\n"
        };
        let images =
            row('a', "2026-01-02 01:00:00 +0200 CEST") + &row('b', "2026-01-01 23:30:00 +0000 UTC");
        assert_eq!(references(&images, "")[0].0, "app:a");
    }

    #[test]
    fn images_used_by_any_container_are_excluded() {
        let images = [
            image('a', "team/app", "v3", 3, "3GB"),
            image('b', "team/app", "v2", 2, "2GB"),
            image('c', "team/app", "v1", 1, "1GB"),
        ]
        .concat();
        let left = |reference: &str| {
            references(&images, &container(reference))
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        };
        assert_eq!(left("team/app:v1"), ["team/app:v2"]);
        assert_eq!(left("docker.io/team/app:v1"), ["team/app:v2"]);
        assert_eq!(left(&"b".repeat(12)), ["team/app:v1"]);
        assert_eq!(left(&format!("sha256:{}", "b".repeat(64))), ["team/app:v1"]);
        // These name the repository but no listed image, so all of it is kept.
        assert!(left("team/app@sha256:0123").is_empty());
        assert!(left("team/app").is_empty());
        assert_eq!(left("unrelated:v1").len(), 2);
    }

    #[test]
    fn malformed_engine_output_is_unknown_not_empty() {
        let good = image('a', "app", "v1", 1, "1GB");
        assert_eq!(superseded_images("", ""), Some(Vec::new()));
        for (images, containers) in [
            ("not json\n".to_owned(), String::new()),
            ("{\"ID\":\"a\"}\n".to_owned(), String::new()),
            (good.clone() + "{\"ID\":", String::new()),
            (image('b', "app", "v2", 2, "huge"), String::new()),
            (good.replace("2026-01-01", "yesterday"), String::new()),
            (good, "{\"Names\":\"x\"}\n".to_owned()),
        ] {
            assert_eq!(superseded_images(&images, &containers), None, "{images}");
        }
    }
}
