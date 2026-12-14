//! Offline, content-addressed proposals for one operator's isolated scratch files.
mod audit;
mod cli;
pub use cli::{Command, Transition};

use crate::benchmark::{canonical, fingerprint, label, verified_case};
use crate::dispatch::sha256;
use crate::experiment::{MAX_SAFE_INTEGER, digest, spend_ceiling};
use crate::local_file::{
    display_metadata, open_single_link, read_single_link, reject_secrets, secret_field,
};
use crate::{input, managed_fs};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const CONFIG_BYTES: usize = 64 * 1024;
const RESULTS_BYTES: usize = 1024 * 1024;
const RECORD_BYTES: usize = 3 * CONFIG_BYTES;
const DEFAULT_CAP: u64 = 250_000;

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
struct Key {
    baseline_sha256: String,
    change_sha256: String,
    evidence_digest: String,
}

impl Key {
    fn valid(&self) -> bool {
        [
            &self.baseline_sha256,
            &self.change_sha256,
            &self.evidence_digest,
        ]
        .into_iter()
        .all(|hash| digest(hash))
    }
}

/// The frozen Phase 5 projection binds the epoch and paired counts to a score.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    epoch: u64,
    case: String,
    score_sha256: String,
    baseline: [usize; 2],
    challenger: [usize; 2],
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Change {
    case: String,
    max_microdollars_per_attempt: u64,
    target: Value,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    key: Key,
    evidence: Evidence,
    change: Change,
    prior: Value,
}

fn read_bytes(path: &Path, limit: usize) -> Result<Vec<u8>> {
    read_single_link(path, limit)
        .map_err(|_| anyhow::anyhow!("cannot read regular single-link file"))
}

fn read(path: &Path, limit: usize) -> Result<String> {
    String::from_utf8(read_bytes(path, limit)?).map_err(|_| anyhow::anyhow!("invalid UTF-8 input"))
}

fn exists(path: &Path) -> Result<bool> {
    managed_fs::regular_file(path)
        .map(|metadata| metadata.is_some())
        .map_err(|_| anyhow::anyhow!("unsafe local file"))
}

/// One extra byte distinguishes an oversized conflict from an identical record.
fn existing_record(path: &Path) -> Result<Option<Vec<u8>>> {
    if !exists(path)? {
        return Ok(None);
    }
    let file = open_single_link(path).map_err(|_| anyhow::anyhow!("unsafe proposal record"))?;
    Ok(Some(input::read_bounded(file, RECORD_BYTES)?))
}

fn parse<T: DeserializeOwned>(text: &str) -> Result<T> {
    reject_secrets(text)?;
    serde_json::from_str(text).map_err(|_| anyhow::anyhow!("invalid proposal input schema"))
}

fn safe_values(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields
            .iter()
            .all(|(key, value)| label(key) && !secret_field(key) && safe_values(value)),
        Value::Array(items) => items.iter().all(safe_values),
        Value::String(text) => {
            !text.contains(['/', '\\']) && display_metadata(text, CONFIG_BYTES).is_some()
        }
        _ => true,
    }
}

fn config(value: &Value) -> Result<Vec<u8>> {
    ensure!(value.is_object() && safe_values(value), "unsafe config");
    let bytes = canonical(value)?;
    ensure!(bytes.len() <= CONFIG_BYTES, "oversized config");
    Ok(bytes)
}

impl Proposal {
    fn key(prior: &Value, change: &Change, evidence: &Evidence) -> Result<Key> {
        Ok(Key {
            baseline_sha256: sha256(&config(prior)?),
            change_sha256: fingerprint(change)?,
            evidence_digest: fingerprint(evidence)?,
        })
    }

    fn plan(args: &cli::Propose) -> Result<Self> {
        let evidence: Evidence = parse(&read(&args.evidence, CONFIG_BYTES)?)?;
        let change: Change = parse(&read(&args.change, CONFIG_BYTES)?)?;
        ensure!(evidence.epoch == args.active_epoch, "stale evidence");
        ensure!(
            label(&evidence.case) && evidence.case == change.case,
            "case mismatch"
        );
        ensure!(
            args.cap <= MAX_SAFE_INTEGER
                && spend_ceiling(1, change.max_microdollars_per_attempt)? <= args.cap,
            "invalid cost ceiling"
        );
        let (score, baseline, challenger) = verified_case(
            &read(&args.suite, CONFIG_BYTES)?,
            &read(&args.results, RESULTS_BYTES)?,
            &change.case,
        )?;
        ensure!(
            score == evidence.score_sha256
                && baseline == evidence.baseline
                && challenger == evidence.challenger
                && baseline[1] == challenger[1],
            "score projection mismatch"
        );
        ensure!(
            args.criterion.qualifies(baseline[0], challenger[0]),
            "case does not qualify"
        );
        let raw = read(&args.location.config, CONFIG_BYTES)?;
        let prior: Value = parse(&raw)?;
        let key = Self::key(&prior, &change, &evidence)?;
        // H0 binds both canonical JSON and exact bytes for byte-for-byte rollback.
        ensure!(
            canonical(&prior)? == raw.as_bytes(),
            "scratch config must be canonical JSON"
        );
        ensure!(
            config(&change.target)? != raw.as_bytes(),
            "change has no effect"
        );
        Ok(Self {
            key,
            evidence,
            change,
            prior,
        })
    }

    fn from_record(text: &str, id: &str) -> Result<Self> {
        let proposal: Self = parse(text)?;
        ensure!(
            proposal.key == Self::key(&proposal.prior, &proposal.change, &proposal.evidence)?
                && fingerprint(&proposal.key)? == id
                && canonical(&proposal)? == text.as_bytes(),
            "proposal conflict"
        );
        config(&proposal.change.target)?;
        Ok(proposal)
    }
}

struct Store {
    dir: PathBuf,
    config: PathBuf,
}

impl Store {
    fn open(location: &cli::Location) -> Result<Self> {
        let dir = managed_fs::absolute(&location.store)
            .map_err(|_| anyhow::anyhow!("invalid store path"))?;
        let config = managed_fs::absolute(&location.config)
            .map_err(|_| anyhow::anyhow!("invalid config path"))?;
        let existing =
            managed_fs::directory(&dir).map_err(|_| anyhow::anyhow!("unsafe proposal store"))?;
        ensure!(exists(&config)?, "missing config");
        if existing.is_some() {
            ensure!(
                !config.canonicalize()?.starts_with(dir.canonicalize()?),
                "scratch config must be outside proposal store"
            );
        }
        Ok(Self { dir, config })
    }

    fn record(&self, id: &str) -> Result<PathBuf> {
        ensure!(digest(id), "invalid proposal id");
        Ok(self.dir.join(format!("{id}.json")))
    }
}

fn propose(args: &cli::Propose) -> Result<Value> {
    let proposal = match Proposal::plan(args) {
        Ok(proposal) => proposal,
        Err(reason) => return Ok(json!({"status":"withheld", "reason":reason.to_string()})),
    };
    let store = Store::open(&args.location)?;
    let id = fingerprint(&proposal.key)?;
    let path = store.record(&id)?;
    let bytes = canonical(&proposal)?;
    ensure!(bytes.len() <= RECORD_BYTES, "oversized proposal");
    let status = if let Some(stored) = existing_record(&path)? {
        ensure!(stored == bytes, "proposal conflict");
        "deduplicated"
    } else if args.write.apply {
        managed_fs::create_private_directory(&store.dir)?;
        let mut file = input::open_regular(
            &path,
            OpenOptions::new().write(true).create_new(true).mode(0o600),
            true,
        )?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        "created"
    } else {
        "preview"
    };
    Ok(
        json!({"status":status, "id":id, "key":proposal.key, "case":proposal.evidence.case,
            "max_microdollars_per_attempt":proposal.change.max_microdollars_per_attempt,
            "target":fingerprint(&proposal.change.target)?}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_projection_is_stable_for_nested_objects_but_retains_pair_order() {
        let first: Value = serde_json::from_str(r#"{"y":[3,2],"x":{"b":2,"a":1}}"#).unwrap();
        let canonical_bytes = br#"{"x":{"a":1,"b":2},"y":[3,2]}"#;
        assert_eq!(canonical(&first).unwrap(), canonical_bytes);
        assert_eq!(fingerprint(&first).unwrap(), sha256(canonical_bytes));
        let reversed = json!({"x":first["x"],"y":[2,3]});
        assert_ne!(
            fingerprint(&first).unwrap(),
            fingerprint(&reversed).unwrap()
        );
    }

    #[test]
    fn escaped_secrets_are_checked_after_decoding_nested_config() {
        for text in [
            r#"{"model":[{"pass\u0077ord":"example"}]}"#,
            r#"{"model":"\u0042earer sample"}"#,
            r#"{"model":"\u002fexample"}"#,
        ] {
            let decoded: Value = parse(text).unwrap();
            assert!(config(&decoded).is_err());
        }
    }
}
