use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, ErrorKind, IsTerminal, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use serde_json::{Value, json};

use crate::input::open_regular;
use crate::probe::{System, probe_local};
use crate::schema::{self, GIB, Resources};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Laptop,
    Station,
    Worker,
}

impl Profile {
    pub fn fleet_shape(self) -> (u8, &'static str) {
        match self {
            Self::Laptop => (1, "laptop"),
            Self::Station => (2, "station"),
            Self::Worker => (3, "linux-worker"),
        }
    }
}

#[derive(Args)]
#[command(
    after_help = "Examples:\n  keel init                          Preview YAML without writing\n  keel init --write                  Create your user config\n  keel init --output ./fleet.yaml --apply"
)]
pub struct Options {
    /// Choose laptop, station or worker.
    #[arg(long, hide_possible_values = true, default_value = "laptop")]
    profile: Profile,
    /// Create the user config without overwriting it.
    #[arg(long, conflicts_with_all = ["output", "apply", "force"])]
    write: bool,
    /// Select a separate file. Add --apply to write it.
    #[arg(long)]
    output: Option<PathBuf>,
    /// Write the file selected by --output.
    #[arg(long, requires = "output")]
    apply: bool,
    /// Replace an existing --output file when applying.
    #[arg(long, requires = "apply")]
    force: bool,
    /// Include hardware, tools and YAML in a JSON receipt.
    #[arg(long)]
    pub json: bool,
}

pub fn budgets(system: &System) -> Resources {
    let workers = match system.metrics.ram_total_bytes {
        Some(bytes) if bytes >= 32 * GIB => 4,
        Some(bytes) if bytes > 18 * GIB => 3,
        _ => 2,
    };
    let defaults = Resources::default();
    let disk = system
        .metrics
        .free_disk_bytes
        .map_or(defaults.min_free_disk_gb, |bytes| {
            (bytes / GIB / 4).clamp(5, u64::from(defaults.min_free_disk_gb)) as u32
        });
    Resources {
        max_concurrent_workers: workers,
        min_free_disk_gb: disk,
        spotlight_exclude_managed_dirs: system.os == "Darwin",
        ..defaults
    }
}

pub fn planned_resources(resources: &Resources) -> Value {
    json!({
        "max_concurrent_workers": resources.max_concurrent_workers,
        "worker_idle_timeout_s": resources.worker_idle_timeout_s,
        "min_free_disk_gb": resources.min_free_disk_gb,
        "spotlight_exclude_managed_dirs": resources.spotlight_exclude_managed_dirs,
    })
}

pub fn prompt_enable_local_notifications(
    is_tty: bool,
    input: &mut impl BufRead,
    prompt_out: &mut impl Write,
) -> Result<bool> {
    if !is_tty {
        return Ok(false);
    }
    write!(
        prompt_out,
        "Enable local OS desktop notifications for this machine? [y/N]: "
    )?;
    prompt_out.flush()?;
    let mut line = String::new();
    let _ = input.read_line(&mut line)?;
    let answer = line.trim().to_ascii_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes"))
}

pub fn manifest_with_notifications(
    profile: Profile,
    resources: &Value,
    enable_local_os: bool,
) -> Result<String> {
    let (rung, host_profile) = profile.fleet_shape();
    let notifications = if enable_local_os {
        json!({
            "enabled": true,
            "worker_needs_input_grace_secs": schema::DEFAULT_WORKER_NEEDS_INPUT_GRACE_SECS,
            "channels": [
                {
                    "id": "desktop",
                    "kind": "os_desktop",
                    "enabled": true,
                    "min_severity": "warn",
                }
            ]
        })
    } else {
        json!({
            "enabled": false,
        })
    };
    let yaml = serde_yaml_ng::to_string(&json!({
        "schema_version": "2",
        "rung": rung,
        "hosts": {
            "local": {
                "profile": host_profile,
                "connection": { "kind": "local" },
                "capabilities": ["core"],
                "resources": resources,
            },
        },
        "notifications": notifications,
    }))?;
    schema::parse(&yaml)?;
    Ok(yaml)
}

fn manifest(profile: Profile, resources: &Value) -> Result<String> {
    manifest_with_notifications(profile, resources, false)
}

fn write_new(path: &Path, yaml: &str) -> Result<()> {
    let mut file = open_regular(
        path,
        OpenOptions::new().write(true).create_new(true).mode(0o600),
        true,
    )?;
    file.write_all(yaml.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

fn apply(path: &Path, force: bool, yaml: &str) -> Result<()> {
    if !force {
        return write_new(path, yaml);
    }
    match path.symlink_metadata() {
        Ok(metadata) => ensure!(
            metadata.is_file() && metadata.nlink() == 1,
            "fleet config output must be a regular file with no other links"
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => (),
        Err(error) => return Err(error).context("check fleet config output"),
    }

    // Stage next to the destination so readers see a complete manifest on either side of rename.
    let staged = path.with_file_name(format!(".keel-init-{}.tmp", std::process::id()));
    write_new(&staged, yaml)?;
    fs::rename(&staged, path).with_context(|| {
        format!(
            "replace fleet config {}; staged manifest at {}",
            path.display(),
            staged.display()
        )
    })?;
    Ok(())
}

fn validate_new_user_config_path() -> Result<PathBuf> {
    let path = crate::user_config_path()?
        .context("keel init --write requires an absolute XDG_CONFIG_HOME or HOME")?;
    let parent = path.parent().context("missing config directory")?;
    let uid = crate::config_uid()?;
    for ancestor in parent.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(dir) => ensure!(
                crate::trusted_config_directory(&dir, uid),
                "untrusted config directory: {} ({}). Set XDG_CONFIG_HOME to an absolute, user-owned directory with mode 0700 and no symlink parents, or use `keel init --output ./fleet.yaml --apply`.",
                ancestor.display(),
                if dir.is_symlink() {
                    "symlink"
                } else {
                    "check ownership and write permissions"
                }
            ),
            Err(err) if err.kind() == ErrorKind::NotFound => (),
            Err(err) => return Err(err.into()),
        }
    }
    if fs::symlink_metadata(&path).is_ok() {
        anyhow::bail!("fleet config already exists at {}", path.display());
    }
    Ok(path)
}

fn new_user_config() -> Result<PathBuf> {
    let path = validate_new_user_config_path()?;
    let parent = path.parent().context("missing config directory")?;
    crate::managed_fs::create_private_directory(parent)?;
    Ok(path)
}

#[cfg_attr(
    not(feature = "ui"),
    expect(dead_code, reason = "used by guarded Studio fleet.init action")
)]
pub(crate) fn preview_user_config(profile: Profile) -> Result<(PathBuf, Resources, String)> {
    let path = validate_new_user_config_path()?;
    let system = probe_local(true)?;
    let limits = budgets(&system);
    let resources = planned_resources(&limits);
    let yaml = manifest(profile, &resources)?;
    Ok((path, limits, yaml))
}

#[cfg_attr(
    not(feature = "ui"),
    expect(dead_code, reason = "used by guarded Studio fleet.init action")
)]
pub(crate) fn apply_user_config(expected_path: &Path, yaml: &str) -> Result<()> {
    schema::parse(yaml)?;
    let path = new_user_config()?;
    ensure!(
        path == expected_path,
        "fleet config path changed since preview, replan"
    );
    write_new(&path, yaml)
}

pub fn run(mut options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let system = probe_local(options.json)?;
    let limits = budgets(&system);
    let resources = planned_resources(&limits);
    let enable_local_os = if options.write && !options.json {
        let is_tty =
            io::stdin().is_terminal() || std::env::var_os("KEEL_INIT_FORCE_PROMPT").is_some();
        let stdin = io::stdin();
        let mut locked = stdin.lock();
        let mut stderr = io::stderr().lock();
        prompt_enable_local_notifications(is_tty, &mut locked, &mut stderr).unwrap_or(false)
    } else {
        false
    };
    let yaml = manifest_with_notifications(options.profile, &resources, enable_local_os)?;
    if options.write {
        options.output = Some(new_user_config()?);
        options.apply = true;
    }
    if options.apply {
        let path = options
            .output
            .as_deref()
            .context("--apply requires --output")?;
        apply(path, options.force, &yaml)?;
        if !options.json {
            let path = crate::terminal(&path.to_string_lossy());
            writeln!(out, "Wrote {path}")?;
            writeln!(
                out,
                "Profile   {}   Up to {} workers",
                options.profile.fleet_shape().1,
                limits.max_concurrent_workers
            )?;
            writeln!(
                out,
                "Limits    {}% RAM   {} MiB swap   {} GiB minimum free disk",
                limits.max_ram_used_percent, limits.max_swap_mb, limits.min_free_disk_gb
            )?;
            if options.write {
                writeln!(out, "Next      keel status")?;
            } else {
                writeln!(
                    out,
                    "Next      keel status --config {}",
                    crate::process::shell_word(&path)
                )?;
            }
            return Ok(ExitCode::SUCCESS);
        }
    }
    if options.json {
        keel::json_value(
            out,
            &json!({
                "applied": options.apply,
                "output": options.output,
                "hardware": { "os": system.os, "arch": system.arch, "metrics": system.metrics },
                "tools": system.tools,
                "tailscale": system.tailscale,
                "resources": resources,
                "yaml": yaml,
            }),
        )?;
    } else {
        out.write_all(yaml.as_bytes())?;
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::Metrics;
    use crate::schema::Rung;

    #[test]
    fn hardware_budgets_and_manifest_round_trip() {
        let mut system = System {
            hostname: "fixture".into(),
            os: "Darwin".into(),
            arch: "aarch64".into(),
            metrics: Metrics::default(),
            tools: None,
            extra_tools: None,
            tailscale: None,
        };
        for (ram, workers) in [
            (None, 2),
            (Some(18 * GIB), 2),
            (Some(18 * GIB + 1), 3),
            (Some(32 * GIB - 1), 3),
            (Some(32 * GIB), 4),
        ] {
            system.metrics.ram_total_bytes = ram;
            let resources = budgets(&system);
            assert_eq!(resources.max_concurrent_workers, workers);
            assert_eq!(resources.worker_idle_timeout_s, 1800);
            assert!(resources.spotlight_exclude_managed_dirs);
        }
        system.os = "Linux".into();
        system.metrics.free_disk_bytes = Some(40 * GIB);
        let resources = budgets(&system);
        assert!(!resources.spotlight_exclude_managed_dirs);
        assert_eq!(resources.min_free_disk_gb, 10);
        for (profile, rung) in [
            (Profile::Laptop, Rung::One),
            (Profile::Station, Rung::Two),
            (Profile::Worker, Rung::Three),
        ] {
            let parsed =
                schema::parse(&manifest(profile, &planned_resources(&resources)).unwrap()).unwrap();
            assert_eq!(parsed.rung, rung);
            assert_eq!(parsed.hosts["local"].resources.max_concurrent_workers, 4);
        }
    }
}
