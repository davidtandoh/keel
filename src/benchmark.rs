//! Local model comparison. Neither an imported result nor a plan authorizes execution.
pub mod curate;
pub mod harness;
pub mod runner;
mod score;
pub mod verdict;

use crate::experiment::runner::{
    self as exp_runner, Arm, Component, Execution, ExecutionContext, Job, Request, Task, Trial,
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
    /// Analyze historical workflow records and emit advisory-only benchmark candidates (Spec 50).
    Discover {
        #[command(subcommand)]
        command: crate::benchmark_discovery::Command,
    },
    /// Try a new model on three real tasks from your own work (Spec 55).
    Try {
        /// Challenger model identifier (required).
        model: String,
        /// Baseline model to compare against (defaults to most-used in last 30 days).
        #[arg(long)]
        against: Option<String>,
        /// Harness to use (`claude` or `codex`).
        #[arg(long)]
        harness: Option<String>,
        /// Run the thorough check (five tasks, three pairs each).
        #[arg(long)]
        thorough: bool,
        /// Skip the confirmation prompt and run the benchmark.
        #[arg(long)]
        apply: bool,
        /// Print deterministic simulated output with no model calls or writes.
        #[arg(long)]
        demo: bool,
        /// Reuse an already-prepared suite JSON from Stage 1.
        #[arg(long)]
        suite: Option<PathBuf>,
        /// Explicit repository checkout to scan (repeatable).
        #[arg(long = "repo")]
        repos: Vec<PathBuf>,
        /// Explicit workspace root to scan for repositories (repeatable).
        #[arg(long = "workspace-root")]
        workspace_roots: Vec<PathBuf>,
        /// Run Stage 1 task preparation only (no model calls).
        #[arg(long)]
        prepare_only: bool,
        /// Optional Keel job ID for streaming progress.json and active_groups.json.
        #[arg(long)]
        job_id: Option<String>,
        /// Optional custom or mock harness executable path (still enforces all safety guards).
        #[arg(long)]
        harness_bin: Option<PathBuf>,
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
    /// Optional Spec 55 profile (`quick` or `thorough`). Omitted for legacy suites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile: Option<verdict::Profile>,
    /// Optional concurrency override (e.g. `1` under admitted YELLOW governor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    concurrency: Option<u8>,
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

pub fn label(value: &str) -> bool {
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
        let min_pairs = if suite.profile == Some(verdict::Profile::Quick) {
            1
        } else {
            3
        };
        ensure!(
            (min_pairs..=16).contains(&suite.pairs),
            "expected {min_pairs} to 16 pairs per case"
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
        let sha256 = exp_runner::component_digest(&source)?;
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
    let text = read_text(request.descriptor, 256 * 1024)
        .map_err(|_| anyhow::anyhow!("cannot read benchmark suite"))?;
    if request.apply
        && let Ok(val) = serde_json::from_str::<Value>(&text)
        && val.get("suite_id").is_some()
        && val.get("tasks").is_some()
    {
        let prepared = runner::read_prepared_suite(&suite_path)?;
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .context("HOME is not set")?;
        let state_dir = ctx
            .map(|c| c.state_dir.clone())
            .or_else(|| std::env::var_os("KEEL_JOB_STATE_DIR").map(PathBuf::from))
            .unwrap_or_else(|| home.join(".keel"));
        let job_id = std::env::var("KEEL_JOB_ID").ok().filter(|v| !v.is_empty());
        let completed = execute_prepared_suite(&state_dir, prepared, job_id.as_deref(), None)?;
        let value = serde_json::to_value(&completed)?;
        crate::json(out, &value)?;
        return Ok(ExitCode::SUCCESS);
    }
    ensure!(
        text.len() <= exp_runner::CASE_BYTES,
        "cannot read benchmark suite"
    );
    let plan = Plan::new(Suite::parse(&text)?)?;
    let suite = &plan.suite;
    let base = exp_runner::base_directory(request.descriptor);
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
    exp_runner::run_job(&job, request, ctx, out, |run, outputs, ctx| {
        let results = plan.results(run)?;
        let report = score::compare(&plan, &results.to_string())?;
        let mut report = serde_json::to_value(&report)?;
        if let Some(obj) = report.as_object_mut() {
            obj.insert(
                "suite_path".into(),
                json!(exp_runner::scrubbed_path(&suite_path, ctx)?),
            );
            obj.insert(
                "results_path".into(),
                json!(exp_runner::scrubbed_path(&outputs.results, ctx)?),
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
                | Self::Try { json: true, .. }
        ) || matches!(self, Self::Discover { command } if command.json_requested())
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
            Self::Discover { command } => return command.run(out),
            Self::Try {
                model,
                against,
                harness,
                thorough,
                apply,
                demo,
                suite,
                repos,
                workspace_roots,
                prepare_only,
                job_id,
                harness_bin,
                json,
            } => {
                return run_try_command(
                    TryArgs {
                        model: &model,
                        against: against.as_deref(),
                        explicit_harness: harness.as_deref(),
                        thorough,
                        apply,
                        demo,
                        suite_path: suite.as_deref(),
                        repos: &repos,
                        workspace_roots: &workspace_roots,
                        prepare_only,
                        job_id: job_id.as_deref(),
                        harness_bin: harness_bin.as_deref(),
                        json_out: json,
                    },
                    out,
                );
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

/// Reject Spec 19 proposals derived from quick-profile suites (AC-10 / Spec 55).
pub fn profile_allows_proposal(suite_json: &str) -> Result<bool> {
    let suite = Suite::parse(suite_json)?;
    Ok(suite.profile.is_none())
}

/// Build the deterministic, zero-PII simulated payload used by `keel benchmark try --demo`.
pub fn demo_try_payload(
    model: &str,
    against: Option<&str>,
    harness: Option<&str>,
    thorough: bool,
) -> Value {
    let profile = if thorough {
        verdict::Profile::Thorough
    } else {
        verdict::Profile::Quick
    };
    let lim = profile.limits();
    let baseline = against.unwrap_or("model-current");
    let chosen_harness = harness::choose_harness(
        model,
        harness.and_then(harness::HarnessKind::parse),
        None,
        harness::HarnessKind::Claude,
    );
    let caps = chosen_harness.capabilities();
    let verdict_out = verdict::evaluate(&verdict::VerdictInput {
        profile: Some(profile),
        valid_pairs: 3,
        informative_tasks: 3,
        tasks_won: 0,
        tasks_lost: 1,
        pairs_won: 0,
        pairs_lost: 1,
        all_pairs_valid: true,
        ..Default::default()
    });
    json!({
        "version": 1,
        "provenance": "demo_simulated",
        "execution_authorized": false,
        "mode": "demo",
        "profile": profile.as_str(),
        "rules_version": verdict_out.rules_version,
        "challenger": model,
        "baseline": baseline,
        "harness": chosen_harness.as_str(),
        "comparison": "model",
        "cost_limit_mode": caps.cost_label,
        "enforces_cost_cap": caps.enforces_cost_cap,
        "limits": {
            "tasks": lim.max_tasks,
            "pairs_per_task": lim.pairs_per_task,
            "attempts": lim.max_tasks * usize::from(lim.pairs_per_task) * 2,
            "agent_timeout_seconds": lim.agent_timeout_seconds,
            "verifier_timeout_seconds": lim.verifier_timeout_seconds,
            "cost_cap_microdollars": lim.cost_cap_microdollars,
            "run_ceiling_microdollars": lim.run_ceiling_microdollars,
            "deadline_seconds": lim.deadline_seconds,
            "can_propose": lim.can_propose,
        },
        "tasks": [
            {
                "id": "sample-api-timeout",
                "title": "Allow overhead in session ensure timeout",
                "repo": "sample-api",
                "source": "repo_history",
                "test_kind": "pytest",
                "baseline": "passed",
                "challenger": "passed",
            },
            {
                "id": "sample-kit-nudge",
                "title": "Skip refresh nudge in validation worktrees",
                "repo": "sample-kit",
                "source": "repo_history",
                "test_kind": "python_unittest",
                "baseline": "passed",
                "challenger": "failed",
            },
            {
                "id": "sample-tools-cwd",
                "title": "Run cache cleanup commands from home directory",
                "repo": "sample-tools",
                "source": "repo_history",
                "test_kind": "python_unittest",
                "baseline": "passed",
                "challenger": "passed",
            }
        ],
        "verdict": {
            "verdict": verdict_out.verdict,
            "reason": verdict_out.reason,
            "headline": verdict_out.headline,
            "can_propose": verdict_out.can_propose,
            "cost_capped_total": verdict_out.cost_capped_total,
        },
        "summary": {
            "baseline_passed": 3,
            "challenger_passed": 2,
            "valid_pairs": 3,
            "informative_tasks": 3,
            "timeouts": 0,
            "cost_cap_stops": 0,
            "total_usd_list_price": 3.76,
            "ceiling_usd": 7.50,
            "elapsed_seconds": 225,
            "deadline_seconds": lim.deadline_seconds,
        },
        "disclosure": "Demo · Simulated data. No model calls, repository checks, or file writes occurred."
    })
}

struct TryArgs<'a> {
    model: &'a str,
    against: Option<&'a str>,
    explicit_harness: Option<&'a str>,
    thorough: bool,
    apply: bool,
    demo: bool,
    suite_path: Option<&'a Path>,
    repos: &'a [PathBuf],
    workspace_roots: &'a [PathBuf],
    prepare_only: bool,
    job_id: Option<&'a str>,
    harness_bin: Option<&'a Path>,
    json_out: bool,
}

fn execute_prepared_suite(
    state_dir: &Path,
    suite: self::runner::PreparedSuite,
    job_id: Option<&str>,
    harness_bin: Option<&Path>,
) -> Result<self::runner::CompletedRun> {
    let source_env: BTreeMap<String, String> = std::env::vars().collect();
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            source_env
                .get("HOME")
                .map(|h| PathBuf::from(h).join(".cargo"))
        });
    let state_for_prog = state_dir.to_path_buf();
    let job_for_prog = job_id.map(str::to_owned);
    let on_progress = move |progress: &self::runner::ProgressSnapshot| {
        if let Some(ref jid) = job_for_prog {
            let _ = self::runner::write_job_progress(&state_for_prog, jid, progress);
        }
    };
    let state_for_grp = state_dir.to_path_buf();
    let job_for_grp = job_id.map(str::to_owned);
    let on_groups = move |pgids: &[u32]| {
        if let Some(ref jid) = job_for_grp {
            let _ = self::runner::write_job_active_groups(&state_for_grp, jid, pgids);
        }
    };
    self::runner::run_suite(&self::runner::RunConfig {
        state_dir: state_dir.to_path_buf(),
        suite,
        run_id: None,
        harness_bin: harness_bin.map(Path::to_path_buf),
        baseline_harness_bin: None,
        challenger_harness_bin: None,
        source_env,
        cargo_home,
        cancel: None,
        on_progress: if job_id.is_some() {
            Some(&on_progress)
        } else {
            None
        },
        on_active_groups: if job_id.is_some() {
            Some(&on_groups)
        } else {
            None
        },
        readiness_check: None,
    })
}

fn run_try_command(args: TryArgs<'_>, out: &mut impl Write) -> Result<ExitCode> {
    let model = args.model;
    let against = args.against;
    let explicit_harness = args.explicit_harness;
    let thorough = args.thorough;
    let apply = args.apply;
    let demo = args.demo;
    let json_out = args.json_out;
    reject_secrets(model)?;
    ensure!(
        label(model),
        "invalid challenger model identifier (must be <= 64 safe ASCII chars)"
    );
    let rev = model.to_ascii_lowercase();
    ensure!(
        !matches!(rev.as_str(), "auto" | "latest" | "default") && !rev.ends_with("-latest"),
        "latest-style model aliases are not allowed"
    );
    if let Some(base) = against {
        reject_secrets(base)?;
        ensure!(label(base), "invalid baseline model identifier");
    }
    let parsed_harness =
        match explicit_harness {
            Some(raw) => Some(harness::HarnessKind::parse(raw).ok_or_else(|| {
                anyhow::anyhow!("unsupported harness `{raw}` (use claude or codex)")
            })?),
            None => None,
        };

    if demo {
        let payload = demo_try_payload(
            model,
            against,
            parsed_harness.map(harness::HarnessKind::as_str),
            thorough,
        );
        if json_out {
            crate::json(out, &payload)?;
        } else {
            writeln!(out, "Demo · Simulated data (no model calls, no writes)")?;
            writeln!(
                out,
                "\n  {model}  vs  {}  ({})",
                payload["baseline"].as_str().unwrap_or("model-current"),
                payload["profile"].as_str().unwrap_or("quick")
            )?;
            writeln!(
                out,
                "  Harness  {} ({})",
                payload["harness"].as_str().unwrap_or("claude"),
                payload["cost_limit_mode"].as_str().unwrap_or("enforced")
            )?;
            if let Some(tasks) = payload["tasks"].as_array() {
                for (i, t) in tasks.iter().enumerate() {
                    writeln!(
                        out,
                        "  {:>2}. {:<46} {:<13} {} / {}",
                        i + 1,
                        t["title"].as_str().unwrap_or("-"),
                        t["repo"].as_str().unwrap_or("-"),
                        t["baseline"].as_str().unwrap_or("-"),
                        t["challenger"].as_str().unwrap_or("-")
                    )?;
                }
            }
            writeln!(
                out,
                "\n  Verdict: {} ({})",
                payload["verdict"]["headline"].as_str().unwrap_or("-"),
                payload["verdict"]["reason"].as_str().unwrap_or("-")
            )?;
            writeln!(
                out,
                "  Passed: 2 / 3 challenger vs 3 / 3 baseline · $3.76 / $7.50"
            )?;
        }
        return Ok(ExitCode::SUCCESS);
    }

    let profile = if thorough {
        verdict::Profile::Thorough
    } else {
        verdict::Profile::Quick
    };
    let lim = profile.limits();
    let baseline = against.unwrap_or("model-current");
    let chosen = harness::choose_harness(model, parsed_harness, None, harness::HarnessKind::Claude);
    let caps = chosen.capabilities();

    if args.prepare_only || apply {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .context("HOME is not set")?;
        let state_dir = std::env::var_os("KEEL_JOB_STATE_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".keel"));
        let env_job_id = std::env::var("KEEL_JOB_ID").ok().filter(|v| !v.is_empty());
        let effective_job_id = args.job_id.or(env_job_id.as_deref());

        let suite = if let Some(path) = args.suite_path {
            self::runner::read_prepared_suite(path)?
        } else {
            let roots = if args.workspace_roots.is_empty() {
                crate::workspace_roots::resolve(&home)?
            } else {
                crate::workspace_roots::resolve_from(args.workspace_roots, None, &home)?
            };
            let mut cfg = self::runner::PrepareConfig::for_model(
                state_dir.clone(),
                home.clone(),
                roots,
                model.to_owned(),
                baseline.to_owned(),
                chosen,
                profile,
            );
            cfg.explicit_repos = args.repos.to_vec();
            cfg.cargo_home = std::env::var_os("CARGO_HOME")
                .map(PathBuf::from)
                .or_else(|| Some(home.join(".cargo")));
            self::runner::prepare_suite(&cfg, None)?
        };

        if args.prepare_only {
            let payload = serde_json::to_value(&suite)?;
            if json_out {
                crate::json(out, &payload)?;
            } else {
                writeln!(
                    out,
                    "Prepared suite {} ({} ready, {} rejected)",
                    suite.suite_id,
                    suite.tasks.len(),
                    suite.rejected.len()
                )?;
            }
            return Ok(ExitCode::SUCCESS);
        }

        ensure!(
            suite.tasks.len() >= lim.max_tasks.min(3),
            "only {} checked task(s) available (need at least 3)",
            suite.tasks.len()
        );
        let completed =
            execute_prepared_suite(&state_dir, suite, effective_job_id, args.harness_bin)?;
        let payload = serde_json::to_value(&completed)?;
        if json_out {
            crate::json(out, &payload)?;
        } else {
            writeln!(
                out,
                "\n  {} ({})",
                completed.verdict.headline,
                serde_json::to_string(&completed.verdict.reason).unwrap_or_default()
            )?;
            writeln!(
                out,
                "  Passed: {} / {} challenger vs {} / {} baseline · ${:.2} / ${:.2}",
                completed.summary.challenger_passed,
                completed.summary.valid_pairs,
                completed.summary.baseline_passed,
                completed.summary.valid_pairs,
                completed.summary.spent_microdollars as f64 / 1_000_000.0,
                completed.summary.ceiling_microdollars as f64 / 1_000_000.0
            )?;
        }
        return Ok(ExitCode::SUCCESS);
    }

    let preview = json!({
        "version": 1,
        "status": "preview",
        "execution_authorized": false,
        "profile": profile.as_str(),
        "challenger": model,
        "baseline": baseline,
        "harness": chosen.as_str(),
        "cost_limit_mode": caps.cost_label,
        "enforces_cost_cap": caps.enforces_cost_cap,
        "limits": {
            "tasks": lim.max_tasks,
            "pairs_per_task": lim.pairs_per_task,
            "attempts": lim.max_tasks * usize::from(lim.pairs_per_task) * 2,
            "agent_timeout_seconds": lim.agent_timeout_seconds,
            "verifier_timeout_seconds": lim.verifier_timeout_seconds,
            "cost_cap_microdollars": lim.cost_cap_microdollars,
            "run_ceiling_microdollars": lim.run_ceiling_microdollars,
            "deadline_seconds": lim.deadline_seconds,
            "can_propose": lim.can_propose,
        },
        "note": "Preview only (no model calls). Pass --apply after preparing tasks, or --demo for simulated output."
    });
    if json_out {
        crate::json(out, &preview)?;
    } else {
        writeln!(out, "\n  {model}  vs  {baseline}")?;
        writeln!(
            out,
            "  Harness  {}, your current setup ({})",
            chosen.as_str(),
            caps.cost_label
        )?;
        writeln!(
            out,
            "  Limits   {} attempts · up to {}s · up to ${:.2} list price",
            lim.max_tasks * usize::from(lim.pairs_per_task) * 2,
            lim.deadline_seconds,
            lim.run_ceiling_microdollars as f64 / 1_000_000.0
        )?;
        writeln!(
            out,
            "  Preview only. No model calls started. Use --demo to inspect simulated output."
        )?;
    }
    Ok(ExitCode::SUCCESS)
}
