use std::collections::BTreeMap;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde_yaml_ng::{Mapping, Value};

use crate::{exit, json, ops_files, schema};

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    config: PathBuf,
    #[arg(long, required = true)]
    public: bool,
    #[arg(long)]
    output: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

fn public_text(text: &str) -> Result<()> {
    let folded = text.to_ascii_lowercase();
    for (pattern, label) in [
        ("@", "email or user binding"),
        (".ts.net", "Tailscale domain"),
        ("sk-", "secret key"),
        (concat!("gh", "p_"), "GitHub token"),
        ("gho_", "GitHub token"),
        ("github_pat_", "GitHub token"),
        ("akia", "AWS key"),
        ("asia", "AWS key"),
        ("/users/", "absolute home path"),
        ("/home/", "absolute home path"),
    ] {
        ensure!(!folded.contains(pattern), "public export blocked: {label}");
    }
    for word in folded.split(|c: char| !c.is_ascii_hexdigit() && !matches!(c, '.' | ':')) {
        let candidate = word.trim_matches('.');
        let addresses = [
            candidate.parse::<IpAddr>().ok(),
            candidate
                .rsplit_once(':')
                .and_then(|(host, _)| host.parse::<Ipv4Addr>().ok())
                .map(IpAddr::V4),
        ];
        ensure!(
            !addresses.into_iter().flatten().any(|ip| match ip {
                IpAddr::V4(ip) => {
                    let [first, second, ..] = ip.octets();
                    ip.is_private()
                        || ip.is_loopback()
                        || ip.is_link_local()
                        || ip.is_unspecified()
                        || (first == 100 && (64..=127).contains(&second))
                }
                IpAddr::V6(ip) =>
                    ip.is_unique_local()
                        || ip.is_unicast_link_local()
                        || ip.is_loopback()
                        || ip.is_unspecified()
                        || ip.to_ipv4_mapped().is_some(),
            }),
            "public export blocked: private address"
        );
    }
    Ok(())
}

fn gate(value: &Value) -> Result<()> {
    match value {
        Value::String(text) => public_text(text)?,
        Value::Mapping(map) => {
            for (key, value) in map {
                gate(key)?;
                gate(value)?;
            }
        }
        Value::Sequence(sequence) => {
            for value in sequence {
                gate(value)?;
            }
        }
        Value::Tagged(_) => anyhow::bail!("public export blocked: tagged value"),
        _ => {}
    }
    Ok(())
}

fn map_field<'a>(value: &'a mut Value, name: &str) -> Result<&'a mut Mapping> {
    value
        .get_mut(name)
        .and_then(Value::as_mapping_mut)
        .with_context(|| format!("missing {name} mapping"))
}

fn prune_map(value: &mut Value, field: &str, allowed: &[&str]) -> Result<()> {
    let Some(value) = value.get_mut(field) else {
        return Ok(());
    };
    if !value.is_null() {
        value
            .as_mapping_mut()
            .context("expected a mapping")?
            .retain(|key, _| key.as_str().is_some_and(|key| allowed.contains(&key)));
    }
    Ok(())
}

fn portable(fleet: &schema::Fleet, document: &mut Value) -> Result<()> {
    let aliases: BTreeMap<_, _> = fleet
        .hosts
        .keys()
        .enumerate()
        .map(|(index, name)| (name.as_str(), format!("node-{}", index + 1)))
        .collect();
    let alias = |value: &mut Value| -> Result<()> {
        let name = value.as_str().context("expected a host reference")?;
        if name != "all" {
            *value = Value::String(aliases.get(name).context("missing host alias")?.clone());
        }
        Ok(())
    };
    let hosts = map_field(document, "hosts")?;
    let original = std::mem::take(hosts);
    for (name, mut settings) in original {
        settings
            .as_mapping_mut()
            .context("expected host settings")?
            .retain(|key, _| {
                matches!(key.as_str(), Some("profile" | "capabilities" | "resources"))
            });
        let mut reference = name;
        alias(&mut reference)?;
        hosts.insert(reference, settings);
    }
    if let Some(knowledge) = document
        .get_mut("knowledge")
        .and_then(Value::as_mapping_mut)
    {
        knowledge.remove("source_path");
    }
    if let Some(schedules) = document
        .get_mut("schedules")
        .and_then(Value::as_sequence_mut)
    {
        for (index, schedule) in schedules.iter_mut().enumerate() {
            let map = schedule
                .as_mapping_mut()
                .context("expected schedule settings")?;
            // Detect secrets in repo bindings before omitting the private repo names.
            if let Some(repos) = map.remove("target_repos") {
                gate(&repos)?;
            }
            map.insert(
                Value::from("id"),
                Value::String(format!("job-{}", index + 1)),
            );
            alias(map.get_mut("host").context("missing schedule host")?)?;
            // A public recipe must require local consent to enable cleanup.
            if map.contains_key("dry_run") {
                map.insert(Value::from("dry_run"), Value::Bool(true));
            }
            if let Some(breach) = map.get_mut("on_breach").and_then(Value::as_mapping_mut) {
                breach.remove("notify_target");
                breach.insert(Value::from("safe_cleanup"), Value::Bool(false));
            }
        }
    }
    if let Some(topology) = document
        .get_mut("topology")
        .filter(|value| !value.is_null())
    {
        if let Some(control) = topology
            .get_mut("control_plane")
            .and_then(Value::as_mapping_mut)
        {
            control.remove("omnigent_url");
            alias(
                control
                    .get_mut("omnigent_host")
                    .context("missing control host")?,
            )?;
        }
        if let Some(tracing) = topology.get_mut("tracing").and_then(Value::as_mapping_mut) {
            alias(
                tracing
                    .get_mut("primary_host")
                    .context("missing tracing host")?,
            )?;
            if let Some(sources) = tracing
                .get_mut("export_from")
                .and_then(Value::as_sequence_mut)
            {
                for source in sources {
                    alias(source)?;
                }
            }
        }
    }
    prune_map(document, "secrets", &["provider"])?;
    let root = document
        .as_mapping_mut()
        .context("expected fleet mapping")?;
    root.remove("source_override");
    root.insert(Value::from("stack_version"), Value::from(1));
    Ok(())
}

pub fn run(options: Options, out: &mut impl Write) -> Result<std::process::ExitCode> {
    ensure!(options.public, "public export requires --public");
    let (fleet, mut document) = schema::load_document(&options.config)
        .map_err(|_| anyhow::anyhow!("public export requires a readable, valid fleet manifest"))?;
    portable(&fleet, &mut document)?;
    gate(&document)?;
    let yaml = serde_yaml_ng::to_string(&document)?;
    public_text(&yaml)?;
    if let Some(path) = options.output.as_deref() {
        let path = ops_files::checked_path(path)
            .map_err(|_| anyhow::anyhow!("public export output path is unsafe"))?;
        ops_files::create_new(&path, yaml.as_bytes(), 0o644)
            .map_err(|_| anyhow::anyhow!("could not create public export output file"))?;
    }
    if options.json {
        json(
            out,
            &serde_json::json!({"status": "exported", "bundle": document, "written": options.output.is_some()}),
        )?;
    } else if options.output.is_none() {
        out.write_all(yaml.as_bytes())?;
    } else {
        writeln!(out, "Exported public stack")?;
    }
    Ok(exit(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_blocks_network_and_credential_identifiers() {
        for value in [
            "MAIL@EXAMPLE.INVALID",
            "Node.Example.TS.NET.",
            "SK-example",
            concat!("AK", "IAKEY"),
            "https://172.30.4.3:8080/",
            "100.64.0.8",
            "https://[fd7a:115c:a1e0::1]/",
            "::ffff:10.0.0.1",
            "/Users/example/a",
            "/home/example",
        ] {
            assert!(public_text(value).is_err(), "{value}");
        }
        assert!(public_text("schema_version: 2").is_ok());
    }
}
