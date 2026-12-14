//! Local model comparison. Neither an imported result nor a plan authorizes execution.
mod score;

use crate::experiment::{Pin, digest, identifier, spend_ceiling};
use crate::local_file::{display_metadata, read_text, reject_secrets};
use anyhow::{Result, ensure};
use keel::dispatch::sha256;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, io::Write, path::PathBuf, process::ExitCode};

#[derive(clap::Subcommand)]
pub enum Command {
    /// Preview paired attempts, frozen settings and the maximum cost.
    Plan {
        /// Frozen tasks and pinned configurations (local JSON, up to 64 KiB).
        #[arg(long)]
        suite: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Compare local observations against a recomputed plan.
    Score {
        /// Frozen tasks and pinned configurations (local JSON, up to 64 KiB).
        #[arg(long)]
        suite: PathBuf,
        /// Operator-supplied attempts for this plan (local JSON, up to 1 MiB).
        #[arg(long)]
        results: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Configuration {
    provider: String,
    model_revision: String,
    harness_build: String,
    effort_policy_sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Suite {
    version: u8,
    synthetic: bool,
    seed: u32,
    pairs: u8,
    max_microdollars_per_attempt: u64,
    baseline: Configuration,
    challenger: Configuration,
    cases: Vec<Pin>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Eq, PartialEq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Side {
    Baseline,
    Challenger,
}

pub(crate) fn canonical(value: &impl Serialize) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&serde_json::to_value(value)?)?)
}

pub(crate) fn fingerprint(value: &impl Serialize) -> Result<String> {
    // Use the same compact, sorted JSON representation as the component planner.
    Ok(sha256(&canonical(value)?))
}

pub(crate) fn label(value: &str) -> bool {
    identifier(value)
        && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && display_metadata(value, 64).is_some()
}

impl Configuration {
    fn validate(&self) -> Result<()> {
        let revision = self.model_revision.to_ascii_lowercase();
        ensure!(
            label(&self.provider)
                && label(&self.model_revision)
                && label(&self.harness_build)
                && digest(&self.effort_policy_sha256)
                && !matches!(revision.as_str(), "auto" | "latest" | "default")
                && !revision.ends_with("-latest"),
            "invalid model or policy pin"
        );
        Ok(())
    }
}

impl Suite {
    fn comparison(&self) -> &'static str {
        if self.baseline.harness_build == self.challenger.harness_build
            && self.baseline.effort_policy_sha256 == self.challenger.effort_policy_sha256
        {
            "model"
        } else {
            "configuration"
        }
    }

    fn evidence(&self) -> &'static str {
        if self.synthetic {
            "synthetic"
        } else {
            "operator_supplied"
        }
    }

    fn parse(text: &str) -> Result<Self> {
        reject_secrets(text)?;
        let suite: Self = serde_json::from_str(text)
            .map_err(|_| anyhow::anyhow!("invalid benchmark suite schema"))?;
        ensure!(suite.version == 1, "unsupported benchmark suite version");
        ensure!(
            (1..=16).contains(&suite.cases.len()),
            "expected 1 to 16 cases"
        );
        ensure!(
            (3..=16).contains(&suite.pairs),
            "expected 3 to 16 pairs per case"
        );
        suite.baseline.validate()?;
        suite.challenger.validate()?;
        ensure!(
            suite.baseline != suite.challenger,
            "identical configurations"
        );
        let (mut ids, mut hashes) = (BTreeSet::new(), BTreeSet::new());
        for case in &suite.cases {
            ensure!(label(&case.id) && digest(&case.sha256), "invalid case pin");
            ensure!(
                ids.insert(&case.id) && hashes.insert(&case.sha256),
                "duplicate case pin"
            );
        }
        Ok(suite)
    }
}

struct Plan {
    suite: Suite,
    baseline_sha256: String,
    challenger_sha256: String,
    plan_sha256: String,
    value: Value,
}

impl Plan {
    fn new(suite: Suite) -> Result<Self> {
        let attempts = 2 * u64::from(suite.pairs) * suite.cases.len() as u64;
        let ceiling = spend_ceiling(attempts, suite.max_microdollars_per_attempt)?;
        let baseline_sha256 = fingerprint(&suite.baseline)?;
        let challenger_sha256 = fingerprint(&suite.challenger)?;
        let mut order = Vec::new();
        for case in &suite.cases {
            for index in 0..suite.pairs {
                // Counterbalance adjacent pairs. The seed chooses the first side in each block.
                let key = format!("keel-benchmark-v1/{}/{}/{}", suite.seed, case.id, index / 2);
                let start = sha256(key.as_bytes()).as_bytes()[0] < b'8';
                let first = if start == (index % 2 == 0) {
                    Side::Baseline
                } else {
                    Side::Challenger
                };
                order.push(json!({"case":case.id,"pair":index+1,"first":first}));
            }
        }
        let mut value = json!({
            "version":1, "execution_authorized":false, "comparison":suite.comparison(),
            "suite":suite, "order":order, "attempts":attempts, "max_microdollars":ceiling,
            "baseline_sha256":baseline_sha256, "challenger_sha256":challenger_sha256,
        });
        let plan_sha256 = fingerprint(&value)?;
        value["plan_sha256"] = json!(plan_sha256);
        Ok(Self {
            suite,
            baseline_sha256,
            challenger_sha256,
            plan_sha256,
            value,
        })
    }

    fn write_header(&self, out: &mut impl Write) -> Result<()> {
        let suite = &self.suite;
        writeln!(
            out,
            "Offline {} comparison · {} · no execution authorized",
            suite.comparison(),
            suite.evidence()
        )?;
        for (name, c) in [
            ("Baseline", &suite.baseline),
            ("Challenger", &suite.challenger),
        ] {
            writeln!(
                out,
                "{name}: {} / {}  ({})",
                c.provider, c.model_revision, c.harness_build
            )?;
        }
        writeln!(
            out,
            "{} cases × {} pairs · {} attempts · limit {} microdollars",
            suite.cases.len(),
            suite.pairs,
            self.value["attempts"],
            self.value["max_microdollars"]
        )?;
        writeln!(out, "Plan {}", self.plan_sha256)?;
        Ok(())
    }
}

/// Recompute the Spec 14 score, including observed pins, from the supplied files.
pub(crate) fn verified_case(
    suite: &str,
    results: &str,
    case: &str,
) -> Result<(String, [usize; 2], [usize; 2])> {
    let plan = Plan::new(Suite::parse(suite)?)?;
    let report = score::compare(&plan, results)?;
    let (baseline, challenger) = report.verified_counts(case)?;
    Ok((fingerprint(&report)?, baseline, challenger))
}

impl Command {
    pub fn json_requested(&self) -> bool {
        matches!(
            self,
            Self::Plan { json: true, .. } | Self::Score { json: true, .. }
        )
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let (suite, results, json) = match self {
            Self::Plan { suite, json } => (suite, None, json),
            Self::Score {
                suite,
                results,
                json,
            } => (suite, Some(results), json),
        };
        let text = read_text(&suite, 64 * 1024)
            .map_err(|_| anyhow::anyhow!("cannot read benchmark suite"))?;
        let plan = Plan::new(Suite::parse(&text)?)?;
        if let Some(path) = results {
            let results = read_text(&path, 1024 * 1024)
                .map_err(|_| anyhow::anyhow!("cannot read benchmark results"))?;
            let report = score::compare(&plan, &results)?;
            if json {
                crate::json(out, &report)?;
            } else {
                plan.write_header(out)?;
                report.print(out)?;
            }
        } else {
            if !json {
                plan.write_header(out)?;
            }
            crate::json(out, &plan.value)?;
        }
        Ok(ExitCode::SUCCESS)
    }
}
