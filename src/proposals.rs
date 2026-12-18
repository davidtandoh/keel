//! Offline, content-addressed proposals for one operator's isolated scratch files.
mod audit;
mod cli;
pub use cli::{Command, Transition};

use crate::benchmark::{canonical, fingerprint, label, verified_case, verified_suite};
use crate::dispatch::sha256;
use crate::experiment::runner::verified_ablation;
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
        Self::bind(evidence, change, &args.location.config)
    }

    /// Bind verified evidence and a change to the exact prior config bytes.
    fn bind(evidence: Evidence, change: Change, config_path: &Path) -> Result<Self> {
        let raw = read(config_path, CONFIG_BYTES)?;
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
    record_proposal(&proposal, &args.location, args.write.apply)
}

fn record_proposal(proposal: &Proposal, location: &cli::Location, apply: bool) -> Result<Value> {
    let store = Store::open(location)?;
    let id = fingerprint(&proposal.key)?;
    let status = store_record(
        &store.dir,
        &store.record(&id)?,
        &canonical(proposal)?,
        apply,
    )?;
    Ok(
        json!({"status":status, "id":id, "key":proposal.key, "case":proposal.evidence.case,
            "max_microdollars_per_attempt":proposal.change.max_microdollars_per_attempt,
            "target":fingerprint(&proposal.change.target)?}),
    )
}

/// Create a content-addressed record once. Never replace a stored one.
fn store_record(dir: &Path, path: &Path, bytes: &[u8], apply: bool) -> Result<&'static str> {
    ensure!(bytes.len() <= RECORD_BYTES, "oversized proposal");
    if let Some(stored) = existing_record(path)? {
        ensure!(stored == bytes, "proposal conflict");
        return Ok("deduplicated");
    }
    if !apply {
        return Ok("preview");
    }
    managed_fs::create_private_directory(dir)?;
    let mut file = input::open_regular(
        path,
        OpenOptions::new().write(true).create_new(true).mode(0o600),
        true,
    )?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok("created")
}

/// What the operator wants to propose after reading a scored experiment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExperimentDecision {
    Retire,
    Keep,
}

/// Scored files. Counts are always recomputed and never taken from the caller.
///
/// A suite's baseline is the arm without the component and its challenger is
/// the arm with it, like the `off` and `on` arms of an ablation case.
#[derive(Clone, Copy, Debug)]
pub enum ExperimentEvidence<'a> {
    Suite {
        suite_path: &'a Path,
        results_path: &'a Path,
    },
    Case {
        case_path: &'a Path,
        score_path: &'a Path,
    },
}

/// Accepted and planned counts without and with the component.
struct Lift {
    cases: Vec<(String, [usize; 2], [usize; 2])>,
    score_sha256: String,
    baseline_sha256: String,
    ceiling: u64,
    command: &'static str,
}

impl Lift {
    fn verify(
        evidence: ExperimentEvidence<'_>,
        decision: ExperimentDecision,
        component: &str,
        l0_lines_saved: usize,
    ) -> Result<Self> {
        match evidence {
            ExperimentEvidence::Suite {
                suite_path,
                results_path,
            } => {
                let suite = verified_suite(
                    &read(suite_path, CONFIG_BYTES)?,
                    &read(results_path, RESULTS_BYTES)?,
                )?;
                ensure!(
                    suite.components.is_empty() || suite.components.contains(component),
                    "suite does not cover this component"
                );
                Ok(Self {
                    cases: suite.cases,
                    score_sha256: suite.score_sha256,
                    baseline_sha256: suite.baseline_sha256,
                    ceiling: suite.ceiling,
                    command: "keel benchmark score --suite suite.json --results results.json --json",
                })
            }
            ExperimentEvidence::Case {
                case_path,
                score_path,
            } => {
                let case = verified_ablation(
                    &read(case_path, CONFIG_BYTES)?,
                    &read(score_path, RESULTS_BYTES)?,
                )?;
                ensure!(
                    case.component == component,
                    "case does not vary this component"
                );
                ensure!(
                    decision == ExperimentDecision::Keep
                        || case.l0_lines_saved.is_none_or(|n| n == l0_lines_saved),
                    "L0 line count does not match the case"
                );
                Ok(Self {
                    cases: vec![(case.component, case.off, case.on)],
                    score_sha256: case.score_sha256,
                    baseline_sha256: case.component_sha256,
                    ceiling: case.ceiling,
                    command: "keel experiment run --case case.json --dry-run --json",
                })
            }
        }
    }

    fn totals(&self) -> ([usize; 2], [usize; 2]) {
        self.cases
            .iter()
            .fold(([0; 2], [0; 2]), |(a, b), (_, off, on)| {
                ([a[0] + off[0], a[1] + off[1]], [b[0] + on[0], b[1] + on[1]])
            })
    }
}

/// Drop a component's key, list entry or `{"id": ...}` item from a config.
fn without_component(value: &Value, id: &str) -> Value {
    match value {
        Value::Object(fields) => fields
            .iter()
            .filter(|(key, _)| key.as_str() != id)
            .map(|(key, value)| (key.clone(), without_component(value, id)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        Value::Array(items) => items
            .iter()
            .filter(|item| item.as_str() != Some(id) && item["id"].as_str() != Some(id))
            .map(|item| without_component(item, id))
            .collect(),
        other => other.clone(),
    }
}

/// Propose retiring or keeping a component from scored evidence (Spec 41).
///
/// Nothing is retired here. Without `apply` the proposal is only previewed, and
/// with it one pending record is stored for the owner's review. A retirement
/// with a config becomes a Spec 19 change that still needs a grant to apply.
/// Evidence that does not support the proposal returns a `withheld` receipt.
pub fn create_experiment_proposal(
    store_dir: &Path,
    config_path: Option<&Path>,
    decision: ExperimentDecision,
    component_id: &str,
    evidence: ExperimentEvidence<'_>,
    l0_lines_saved: usize,
    apply: bool,
) -> Result<Value> {
    ensure!(label(component_id), "invalid component identifier");
    let withheld = |reason: String| Ok(json!({"status":"withheld", "reason":reason}));
    let lift = match Lift::verify(evidence, decision, component_id, l0_lines_saved) {
        Ok(lift) => lift,
        Err(reason) => return withheld(reason.to_string()),
    };
    let (off, on) = lift.totals();
    let retire = decision == ExperimentDecision::Retire;
    if retire && on[0] > off[0] && l0_lines_saved == 0 {
        return withheld("component improved the pass rate and saves no startup lines".into());
    }
    if let (true, Some(config)) = (retire, config_path) {
        let proposal = match spec19_retirement(&lift, component_id, config) {
            Ok(proposal) => proposal,
            Err(reason) => return withheld(reason.to_string()),
        };
        let location = cli::Location {
            store: store_dir.into(),
            config: config.into(),
            json: true,
        };
        return record_proposal(&proposal, &location, apply);
    }
    let action = if retire { "retire" } else { "keep" };
    let summary = format!(
        "{} {component_id}: {}/{} passed without it, {}/{} with it, {l0_lines_saved} startup lines saved if removed",
        if retire { "Retire" } else { "Keep" },
        off[0],
        off[1],
        on[0],
        on[1]
    );
    let mut record = json!({
        "version": 1, "origin": "benchmark", "risk_tier": "review", "status": "pending",
        "decision": action, "case": component_id, "summary": summary,
        "affected_items": [component_id], "l0_lines_saved": l0_lines_saved,
        "max_microdollars_per_attempt": lift.ceiling,
        "baseline_sha256": lift.baseline_sha256,
        "change_sha256": fingerprint(&json!({"component": component_id, "decision": action}))?,
        "evidence_digest": lift.score_sha256,
        "decision_history": [],
        // Commands that reproduce the evidence. Spec 19 approval needs a config.
        "cli_commands": {"status": lift.command},
    });
    let id = fingerprint(&record)?;
    record["id"] = json!(id);
    record["proposal_hash"] = json!(id);
    let dir = managed_fs::absolute(store_dir).map_err(|_| anyhow::anyhow!("invalid store path"))?;
    managed_fs::directory(&dir).map_err(|_| anyhow::anyhow!("unsafe proposal store"))?;
    let path = dir.join(format!("{id}.json"));
    let status = store_record(&dir, &path, &canonical(&record)?, apply)?;
    Ok(json!({"status": status, "id": id, "proposal_hash": id, "proposal": record}))
}

fn spec19_retirement(lift: &Lift, component: &str, config_path: &Path) -> Result<Proposal> {
    // Prefer the case named after the component, then any case it regressed.
    let (case, off, on) = lift
        .cases
        .iter()
        .find(|(id, _, _)| id == component)
        .or_else(|| {
            lift.cases
                .iter()
                .find(|(_, off, on)| cli::Criterion::Regression.qualifies(off[0], on[0]))
        })
        .or_else(|| lift.cases.first())
        .ok_or_else(|| anyhow::anyhow!("missing scored case"))?;
    let prior: Value = parse(&read(config_path, CONFIG_BYTES)?)?;
    Proposal::bind(
        Evidence {
            epoch: 1,
            case: case.clone(),
            score_sha256: lift.score_sha256.clone(),
            baseline: *off,
            challenger: *on,
        },
        Change {
            case: case.clone(),
            max_microdollars_per_attempt: lift.ceiling.min(DEFAULT_CAP),
            target: without_component(&prior, component),
        },
        config_path,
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
