//! Offline comparison only. No discovery, job state, network or update action.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::PathBuf,
    process::ExitCode,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(clap::Args)]
pub struct Options {
    /// Independently supplied, approved pins for one scope.
    #[arg(long)]
    target: PathBuf,
    /// Local producer export. Only the two explicit input files are read.
    #[arg(long)]
    evidence: PathBuf,
    /// Replay at a supplied UTC second (YYYY-MM-DDTHH:MM:SSZ).
    #[arg(long)]
    as_of: Option<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Binding {
    origin_sha256: String,
    ref_sha256: String,
    scope_sha256: String,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Artifact {
    version: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    head: String,
    tree: String,
    content_sha256: String,
}

#[derive(Deserialize, PartialEq, Serialize, Copy, Clone)]
#[serde(rename_all = "snake_case")]
enum CopyScope {
    User,
    System,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    version: u8,
    binding: Binding,
    issued_utc: String,
    max_age_s: i64,
    source: Source,
    artifact: Artifact,
    selected: CopyScope,
    generation_sha256: String,
    catalogue_sha256: String,
}

#[derive(Deserialize, PartialEq, Copy, Clone)]
#[serde(rename_all = "snake_case")]
enum Layer {
    Source,
    User,
    System,
    Running,
    Client,
}

const LAYERS: [(&str, Layer); 5] = [
    ("source", Layer::Source),
    ("user", Layer::User),
    ("system", Layer::System),
    ("running", Layer::Running),
    ("client", Layer::Client),
];

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Reading {
    Checkout {
        local_head: Option<String>,
        remote_head: Option<String>,
        tree: Option<String>,
        content_sha256: Option<String>,
        dirty: Option<bool>,
        active: Option<bool>,
        verified: Option<bool>,
        state: SyncState,
    },
    Installed {
        artifact: Artifact,
        selected: bool,
    },
    Process {
        artifact: Artifact,
        generation_sha256: String,
    },
    Catalogue {
        catalogue_sha256: String,
        generation_sha256: String,
    },
    Failure(Failure),
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum SyncState {
    Synced,
    Stale,
    Diverged,
    Unpublished,
    Failed,
    Unknown,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Failure {
    Offline,
    Stopped,
    Unsupported,
    Ambiguous,
    Unknown,
    Failed,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Observation {
    binding: Binding,
    layer: Layer,
    observed_utc: String,
    reading: Reading,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    version: u8,
    observations: Vec<Observation>,
}

fn hex(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn timestamp(s: &str) -> Result<i64> {
    ensure!(s.len() == 20 && s.ends_with('Z'));
    Ok(crate::utc::timestamp(s).context("invalid timestamp")?.0)
}

impl Binding {
    fn valid(&self) -> bool {
        hex(&self.origin_sha256, 64) && hex(&self.ref_sha256, 64) && hex(&self.scope_sha256, 64)
    }
}

impl Artifact {
    fn valid(&self) -> bool {
        hex(&self.sha256, 64)
            && (1..=128).contains(&self.version.len())
            && self
                .version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".+-_".contains(&b))
    }
}

type Verdict = (&'static str, &'static str);
// Spec 18 applies the Spec 09 budget to both files together, including CLI-only builds.
const MAX_BYTES: usize = 1024 * 1024;
const MAX_OBSERVATIONS: usize = 500;
const MATCH: Verdict = ("match", "pins_equal");

fn compare(row: &Observation, target: &Target) -> Result<Verdict> {
    use Layer::*;
    use Reading::{Catalogue, Checkout, Installed, Process};
    let pins = &target.source;
    let width = pins.head.len();
    let result = match (row.layer, &row.reading) {
        (_, Reading::Failure(reason)) => match reason {
            Failure::Unsupported => ("unsupported", "unsupported"),
            Failure::Ambiguous => ("ambiguous", "identity"),
            Failure::Stopped => ("unknown", "stopped"),
            Failure::Offline => ("unknown", "offline"),
            Failure::Failed => ("unknown", "failed"),
            Failure::Unknown => ("unknown", "unobserved"),
        },
        (
            Source,
            Checkout {
                local_head,
                remote_head,
                tree,
                content_sha256,
                dirty,
                active,
                verified,
                state,
            },
        ) => {
            ensure!(
                [local_head, remote_head, tree]
                    .iter()
                    .all(|s| s.as_ref().is_none_or(|v| hex(v, width)))
                    && content_sha256.as_ref().is_none_or(|v| hex(v, 64))
            );
            if matches!(state, SyncState::Failed | SyncState::Unknown) {
                ("unknown", "unverified")
            } else if remote_head.as_ref().is_some_and(|id| id != &pins.head) {
                ("drift", "remote_head")
            } else if local_head.as_ref().is_some_and(|id| id != &pins.head)
                || *state != SyncState::Synced
            {
                ("drift", "checkout")
            } else if tree.as_ref().is_some_and(|id| id != &pins.tree)
                || content_sha256
                    .as_ref()
                    .is_some_and(|id| id != &pins.content_sha256)
            {
                ("drift", "content")
            } else if *verified != Some(true)
                || remote_head.is_none()
                || local_head.is_none()
                || tree.is_none()
                || content_sha256.is_none()
            {
                ("unknown", "unverified")
            } else if *dirty == Some(true) || *active == Some(true) {
                ("held", "local_work")
            } else if active.is_none() || dirty.is_none() {
                ("unknown", "ownership_or_edits")
            } else {
                MATCH
            }
        }
        (User | System, Installed { artifact, selected }) => {
            ensure!(artifact.valid());
            let expected = matches!(
                (row.layer, target.selected),
                (User, CopyScope::User) | (System, CopyScope::System)
            );
            if *selected != expected {
                ("drift", "selection")
            } else if artifact != &target.artifact {
                ("drift", "installed_artifact")
            } else {
                MATCH
            }
        }
        (
            Running,
            Process {
                artifact,
                generation_sha256,
            },
        ) => {
            ensure!(artifact.valid() && hex(generation_sha256, 64));
            if artifact != &target.artifact {
                ("drift", "loaded_artifact")
            } else if generation_sha256 != &target.generation_sha256 {
                ("drift", "generation")
            } else {
                MATCH
            }
        }
        (
            Client,
            Catalogue {
                catalogue_sha256,
                generation_sha256,
            },
        ) => {
            ensure!(hex(catalogue_sha256, 64) && hex(generation_sha256, 64));
            if generation_sha256 != &target.generation_sha256 {
                ("drift", "server_generation")
            } else if catalogue_sha256 != &target.catalogue_sha256 {
                ("drift", "catalogue")
            } else {
                MATCH
            }
        }
        _ => anyhow::bail!("wrong layer"),
    };
    Ok(result)
}

fn evaluate(target: &Target, export: &Export, now: i64, replay: bool) -> Result<Value> {
    let issued = timestamp(&target.issued_utc)?;
    let width = target.source.head.len();
    ensure!(
        target.version == 1
            && export.version == 1
            && export.observations.len() <= MAX_OBSERVATIONS
            && target.max_age_s > 0
            && target.binding.valid()
            && target.artifact.valid()
            && matches!(width, 40 | 64)
            && hex(&target.source.head, width)
            && hex(&target.source.tree, width)
            && hex(&target.source.content_sha256, 64)
            && hex(&target.catalogue_sha256, 64)
            && hex(&target.generation_sha256, 64)
    );
    let mut result = json!({"version":1,"live_status":"unknown","replay":replay,"target_age_s":now-issued,
        "selected":target.selected,"evaluated_at_s":now});
    let mut all_match = true;
    for (name, layer) in LAYERS {
        let mut latest = None;
        let mut conflict = false;
        let mut wrong_scope = false;
        for row in export.observations.iter().filter(|row| row.layer == layer) {
            ensure!(row.binding.valid());
            wrong_scope |= row.binding != target.binding;
            let time = timestamp(&row.observed_utc)?;
            let verdict = compare(row, target)?;
            match latest {
                Some((last, _, _)) if time < last => (),
                Some((last, previous, _)) if time == last => conflict |= previous != row,
                _ => {
                    latest = Some((time, row, verdict));
                    conflict = false;
                }
            }
        }
        let mut value = json!({"status":"unknown","reason":"missing","age_s":null});
        if let Some((time, row, (status, reason))) = latest {
            let age = now - time;
            let (state, why) = if wrong_scope {
                ("ambiguous", "binding")
            } else if conflict {
                ("ambiguous", "conflict")
            } else if age < 0 || issued > now {
                ("unknown", "future")
            } else if time < issued {
                ("stale", "before_target")
            } else if now - issued > target.max_age_s || age > target.max_age_s {
                ("stale", "expired")
            } else {
                (status, reason)
            };
            value = json!({"status":state,"reason":why,"age_s":age});
            if !wrong_scope && !conflict {
                if why != reason {
                    value["comparison"] = json!(reason);
                }
                match &row.reading {
                    Reading::Checkout { dirty, active, .. } => {
                        value["dirty"] = json!(dirty);
                        value["active"] = json!(active);
                    }
                    Reading::Installed { selected, .. } => value["selected"] = json!(selected),
                    _ => (),
                }
            }
        }
        all_match &= value["status"] == "match";
        result[name] = value;
    }
    result["all_observations_match"] = json!(all_match);
    Ok(result)
}

fn report(options: &Options) -> Result<Value> {
    let pins = crate::local_file::read_text(&options.target, MAX_BYTES)?;
    let evidence = crate::local_file::read_text(&options.evidence, MAX_BYTES - pins.len())?;
    let now = match &options.as_of {
        Some(time) => timestamp(time)?,
        None => i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?,
    };
    evaluate(
        &serde_json::from_str(&pins)?,
        &serde_json::from_str(&evidence)?,
        now,
        options.as_of.is_some(),
    )
}

impl Options {
    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let start = Instant::now();
        let mut report = report(&self)
            .map_err(|_| anyhow::anyhow!("invalid or unreadable fleet comparison input"))?;
        if self.json {
            report["comparison_us"] = json!(start.elapsed().as_micros());
            crate::json(out, &report)?;
        } else {
            writeln!(
                out,
                "Offline comparison (replay={}). Live status unknown. Target age {} s. Selected target {}.",
                report["replay"],
                report["target_age_s"],
                report["selected"].as_str().unwrap_or("unknown")
            )?;
            for (name, _) in LAYERS {
                let row = &report[name];
                write!(
                    out,
                    "{name}: {} ({}) age_s={}",
                    row["status"].as_str().unwrap_or("unknown"),
                    row["reason"].as_str().unwrap_or("unknown"),
                    row["age_s"]
                )?;
                for key in ["dirty", "active", "selected", "comparison"] {
                    if let Some(v) = row.get(key) {
                        write!(out, " {key}={v}")?;
                    }
                }
                writeln!(out)?;
            }
        }
        Ok(crate::exit(report["all_observations_match"] != true))
    }
}
