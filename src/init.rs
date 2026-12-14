use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use serde_json::{Value, json};

use crate::input::open_regular;
use crate::probe::{System, probe_local};
use crate::schema::{self, GIB, Resources};

#[derive(Clone, Copy, ValueEnum)]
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
pub struct Options {
    #[arg(long)]
    profile: Profile,
    #[arg(long)]
    output: Option<PathBuf>,
    #[arg(long, requires = "output")]
    apply: bool,
    #[arg(long, requires = "apply")]
    force: bool,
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

fn manifest(profile: Profile, resources: &Value) -> Result<String> {
    let (rung, host_profile) = profile.fleet_shape();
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
    }))?;
    schema::parse(&yaml)?;
    Ok(yaml)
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

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let system = probe_local(true)?;
    let resources = planned_resources(&budgets(&system));
    let yaml = manifest(options.profile, &resources)?;
    if options.apply {
        let path = options
            .output
            .as_deref()
            .context("--apply requires --output")?;
        apply(path, options.force, &yaml)?;
    }
    if options.json || options.apply {
        crate::json(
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
