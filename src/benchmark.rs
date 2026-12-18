//! Local model comparison. Neither an imported result nor a plan authorizes execution.
mod score;

use crate::experiment::runner::{
    self, Arm, Component, Execution, ExecutionContext, Job, Request, Task, Trial,
};
use crate::experiment::{Pin, digest, identifier, spend_ceiling};
use crate::local_file::{display_metadata, read_text, reject_secrets};
use anyhow::{Context, Result, ensure};
use keel::dispatch::sha256;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
};

pub use crate::experiment::runner::CaseRunnerSpec;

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
    /// Preview isolated paired attempts, or run and score them with --apply.
    Run {
        /// Frozen tasks with runner settings under case_specs.
        #[arg(long)]
        suite: PathBuf,
        /// New file for recorded attempts. Defaults to the Keel state directory.
        #[arg(long)]
        out: Option<PathBuf>,
        /// New file for the scorecard. Defaults to the Studio evidence directory.
        #[arg(long)]
        score_out: Option<PathBuf>,
        /// Start the previewed attempts.
        #[arg(long)]
        apply: bool,
        /// Preview without starting a worker. This is the default.
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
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
    /// Runner settings by case ID. The plan digest covers them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    case_specs: Option<BTreeMap<String, CaseRunnerSpec>>,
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
        for (id, spec) in suite.case_specs.iter().flatten() {
            ensure!(ids.contains(id), "case_specs names an unknown case");
            spec.validate()?;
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

/// Every case of a recomputed score, with the pins a proposal binds.
pub(crate) struct SuiteEvidence {
    pub score_sha256: String,
    pub baseline_sha256: String,
    pub ceiling: u64,
    /// Accepted and planned counts per case: baseline, then challenger.
    pub cases: Vec<(String, [usize; 2], [usize; 2])>,
    /// Component IDs the suite materializes, if it declares any.
    pub components: BTreeSet<String>,
}

pub(crate) fn verified_suite(suite: &str, results: &str) -> Result<SuiteEvidence> {
    let plan = Plan::new(Suite::parse(suite)?)?;
    let report = score::compare(&plan, results)?;
    let cases = plan
        .suite
        .cases
        .iter()
        .map(|case| {
            let (baseline, challenger) = report.verified_counts(&case.id)?;
            Ok((case.id.clone(), baseline, challenger))
        })
        .collect::<Result<_>>()?;
    Ok(SuiteEvidence {
        score_sha256: fingerprint(&report)?,
        baseline_sha256: plan.baseline_sha256.clone(),
        ceiling: plan.suite.max_microdollars_per_attempt,
        cases,
        components: plan
            .suite
            .case_specs
            .iter()
            .flat_map(BTreeMap::values)
            .flat_map(|spec| spec.components.iter().flat_map(BTreeMap::keys).cloned())
            .collect(),
    })
}

/// A suite pins components through each side's effort policy digest. A source
/// that matches neither side has no pin, so it cannot be materialized.
fn suite_arms(suite: &Suite, spec: &CaseRunnerSpec, base: &Path) -> Result<[Arm; 2]> {
    let mut sides = [Vec::new(), Vec::new()];
    for (id, source) in spec.components.iter().flatten() {
        let source = crate::managed_fs::absolute(&base.join(source))?;
        let sha256 = runner::component_digest(&source)?;
        let mut pinned = false;
        for (side, config) in sides.iter_mut().zip([&suite.baseline, &suite.challenger]) {
            if config.effort_policy_sha256 == sha256 {
                side.push(Component::new(id, &sha256, source.clone()));
                pinned = true;
            }
        }
        ensure!(
            pinned,
            "component {id} does not match a pinned effort policy: found {sha256}"
        );
    }
    let [baseline, challenger] = sides;
    Ok([
        Arm::new(
            "baseline",
            baseline,
            Some(serde_json::to_value(&suite.baseline)?),
        )?,
        Arm::new(
            "challenger",
            challenger,
            Some(serde_json::to_value(&suite.challenger)?),
        )?,
    ])
}

fn run_suite(
    request: &Request<'_>,
    ctx: Option<&ExecutionContext<'_>>,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let suite_path = crate::managed_fs::absolute(request.descriptor)?;
    let text = read_text(request.descriptor, runner::CASE_BYTES)
        .map_err(|_| anyhow::anyhow!("cannot read benchmark suite"))?;
    let plan = Plan::new(Suite::parse(&text)?)?;
    let suite = &plan.suite;
    let base = runner::base_directory(request.descriptor);
    let mut prepared = BTreeMap::new();
    for case in &suite.cases {
        let spec = suite
            .case_specs
            .as_ref()
            .and_then(|specs| specs.get(&case.id))
            .with_context(|| format!("not runnable: case {} has no case_specs", case.id))?;
        let task = Task::prepare(spec, base).with_context(|| format!("case {}", case.id))?;
        prepared.insert(case.id.as_str(), (task, suite_arms(suite, spec, base)?));
    }
    let mut trials = Vec::new();
    for slot in plan.value["order"].as_array().into_iter().flatten() {
        let (&case, (task, [baseline, challenger])) = slot["case"]
            .as_str()
            .and_then(|id| prepared.get_key_value(id))
            .context("unknown planned case")?;
        let pair = slot["pair"]
            .as_u64()
            .and_then(|pair| u8::try_from(pair).ok())
            .context("invalid planned pair")?;
        let order = if slot["first"] == "baseline" {
            [baseline, challenger]
        } else {
            [challenger, baseline]
        };
        trials.extend(order.map(|arm| Trial {
            case,
            pair,
            task,
            arm,
        }));
    }
    let job = Job {
        name: "suite",
        evidence: "benchmarks",
        plan_sha256: &plan.plan_sha256,
        ceiling: suite.max_microdollars_per_attempt,
        budget: plan.value["max_microdollars"]
            .as_u64()
            .context("missing plan")?,
        tasks: prepared.iter().map(|(id, (task, _))| (*id, task)).collect(),
        arms: prepared
            .iter()
            .map(|(id, (_, arms))| Ok(((*id).to_owned(), serde_json::to_value(arms)?)))
            .collect::<Result<serde_json::Map<_, _>>>()?
            .into(),
        trials,
    };
    runner::run_job(&job, request, ctx, out, |run, outputs, ctx| {
        let results = plan.results(run)?;
        let report = score::compare(&plan, &results.to_string())?;
        let mut report = serde_json::to_value(&report)?;
        if let Some(obj) = report.as_object_mut() {
            obj.insert(
                "suite_path".into(),
                json!(runner::scrubbed_path(&suite_path, ctx)?),
            );
            obj.insert(
                "results_path".into(),
                json!(runner::scrubbed_path(&outputs.results, ctx)?),
            );
        }
        Ok((results, report))
    })
}

impl Plan {
    /// Project runner records onto the results schema that scoring accepts.
    fn results(&self, run: &Execution) -> Result<Value> {
        let attempts = run
            .records
            .iter()
            .map(|record| {
                let case = self
                    .suite
                    .cases
                    .iter()
                    .find(|case| case.id == record.case)
                    .context("unplanned attempt")?;
                let config = if record.arm == "baseline" {
                    &self.baseline_sha256
                } else {
                    &self.challenger_sha256
                };
                Ok(json!({
                    "case": record.case, "pair": record.pair, "side": record.arm,
                    "observed_case_sha256": case.sha256, "observed_config_sha256": config,
                    "outcome": record.outcome, "elapsed_ms": record.elapsed_ms,
                    "first_useful_ms": record.first_useful_ms,
                    "cost_microdollars": record.cost_microdollars,
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({"version": 1, "plan_sha256": self.plan_sha256, "attempts": attempts}))
    }
}

impl Command {
    pub fn json_requested(&self) -> bool {
        matches!(
            self,
            Self::Plan { json: true, .. }
                | Self::Score { json: true, .. }
                | Self::Run { json: true, .. }
                | Self::Run { apply: true, .. }
        )
    }

    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        self.run_with_context(None, out)
    }

    /// Without a context, a run can be previewed but never applied.
    pub fn run_with_context(
        self,
        ctx: Option<&ExecutionContext<'_>>,
        out: &mut impl Write,
    ) -> Result<ExitCode> {
        let (suite, results, json) = match self {
            Self::Plan { suite, json } => (suite, None, json),
            Self::Score {
                suite,
                results,
                json,
            } => (suite, Some(results), json),
            Self::Run {
                suite,
                out: results,
                score_out,
                apply,
                dry_run: _,
                json,
            } => {
                let request = Request {
                    descriptor: &suite,
                    out: results,
                    score_out,
                    apply,
                    json,
                };
                return run_suite(&request, ctx, out);
            }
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
