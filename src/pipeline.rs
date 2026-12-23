//! Declarative stages, pure state transitions, and explicit gate execution.
use crate::{
    input, job_wait, managed_fs,
    schema::{self, Fleet},
};
use anyhow::{Context, Result, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom, Write},
    os::{
        fd::OwnedFd,
        unix::{fs::OpenOptionsExt, net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

pub use crate::schema::AiDlcMechanism as Mechanism;

pub const MAX_STAGES: usize = 16;
pub const MAX_LANES: usize = 6;
pub const MAX_GATE_OUTPUT: usize = 256 * 1024;
const MAX_LEDGER_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Pattern {
    BuilderVerifier,
    ParallelLanes,
    BestOfN,
    ModelCouncil,
    SpecialistReviewers,
    VerbatimHandoff,
    SuperTeam,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StagePipeline {
    #[schemars(regex(pattern = "^[a-z][a-z0-9-]{0,62}$"))]
    pub name: String,
    #[serde(default = "default_max_stages")]
    #[schemars(range(min = 1, max = 16))]
    pub max_stages: usize,
    #[serde(default = "default_max_lanes")]
    #[schemars(range(min = 1, max = 6))]
    pub max_parallel_lanes: usize,
    #[serde(default = "default_best_of_n")]
    #[schemars(range(min = 2, max = 4))]
    pub best_of_n: usize,
    #[serde(default = "default_retries")]
    #[schemars(range(min = 1, max = 3))]
    pub max_stage_retries: u8,
    #[schemars(length(min = 1, max = 16))]
    pub stages: Vec<Stage>,
}

const fn default_max_stages() -> usize {
    MAX_STAGES
}
const fn default_max_lanes() -> usize {
    MAX_LANES
}
const fn default_best_of_n() -> usize {
    2
}
const fn default_retries() -> u8 {
    3
}
// Allow the normal verification suite ten minutes before terminating its process group.
const fn default_timeout() -> u64 {
    600
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    #[schemars(regex(pattern = "^[a-z][a-z0-9-]{0,62}$"))]
    pub id: String,
    pub pattern: Pattern,
    #[serde(default)]
    #[schemars(length(max = 16))]
    pub patterns: Vec<Pattern>,
    pub gate: Gate,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeAuthority {
    #[default]
    HumanOnly,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Gate {
    Command {
        #[schemars(length(min = 1, max = 32))]
        run: Vec<String>,
        #[serde(default = "default_timeout")]
        #[schemars(range(min = 1, max = 3600))]
        timeout_secs: u64,
    },
    // `keel schema` still publishes the earlier type names, so the generated
    // schema file stays in sync until it can be regenerated. Both names parse.
    #[serde(alias = "no_mistakes")]
    #[schemars(rename = "no_mistakes")]
    Validation {
        #[serde(default)]
        open_pr: bool,
        #[serde(default)]
        merge_authority: MergeAuthority,
        #[serde(default = "default_timeout")]
        #[schemars(range(min = 1, max = 3600))]
        timeout_secs: u64,
    },
    #[serde(alias = "lavish")]
    #[schemars(rename = "lavish")]
    ArtifactReview {
        #[serde(default)]
        publish_html: bool,
        #[serde(default = "require_signoff")]
        require_owner_signoff: bool,
    },
    HumanApproval {
        artifact: Option<PathBuf>,
    },
    // Run the factory's verify command, or one detected from the repository.
    #[schemars(skip)]
    ProjectVerify {
        #[serde(default = "default_timeout")]
        timeout_secs: u64,
    },
}

const fn require_signoff() -> bool {
    true
}

impl Mechanism {
    pub const PRESETS: [Self; 6] = [
        Self::KeelNative,
        Self::KunchenAxi,
        Self::AwsAidlc,
        Self::AnthropicHarness,
        Self::GoogleSpec,
        Self::Poteto,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::KeelNative => "keel-native",
            Self::KunchenAxi => "review-gate",
            Self::AwsAidlc => "aws-aidlc",
            Self::AnthropicHarness => "anthropic-harness",
            Self::GoogleSpec => "google-spec",
            Self::Poteto => "standard",
            Self::Custom => "custom",
        }
    }

    /// Match the preset name or the fleet config's `ai_dlc.mechanism` value.
    pub fn matches(self, name: &str) -> bool {
        self.name() == name || serde_json::to_value(self).is_ok_and(|value| value == name)
    }

    fn yaml(self) -> Option<&'static str> {
        Some(match self {
            Self::KeelNative => {
                r#"
name: keel-native
stages:
  - {id: build, pattern: builder_verifier, gate: {type: project_verify}}
  - {id: milestone-pr, pattern: verbatim_handoff, gate: {type: validation, open_pr: true}}
"#
            }
            Self::KunchenAxi => {
                r#"
name: review-gate
stages:
  - {id: spec, pattern: model_council, gate: {type: human_approval, artifact: spec.md}}
  - {id: build, pattern: parallel_lanes, gate: {type: project_verify}}
  - {id: review-board, pattern: specialist_reviewers, gate: {type: artifact_review, publish_html: true}}
  - {id: ship, pattern: builder_verifier, gate: {type: validation, open_pr: true}}
"#
            }
            Self::AwsAidlc => {
                r#"
name: aws-aidlc
stages:
  - {id: inception, pattern: model_council, gate: {type: human_approval, artifact: spec.md}}
  - {id: construction, pattern: builder_verifier, gate: {type: project_verify}}
  - {id: operations, pattern: specialist_reviewers, gate: {type: validation}}
"#
            }
            Self::AnthropicHarness => {
                r#"
name: anthropic-harness
stages:
  - {id: initializer, pattern: verbatim_handoff, gate: {type: human_approval, artifact: FEATURES.md}}
  - {id: incremental-build, pattern: builder_verifier, gate: {type: project_verify}}
"#
            }
            Self::GoogleSpec => {
                r#"
name: google-spec
stages:
  - {id: design, pattern: model_council, gate: {type: human_approval, artifact: design.md}}
  - {id: tasks, pattern: verbatim_handoff, gate: {type: human_approval, artifact: tasks.md}}
  - {id: review, pattern: specialist_reviewers, gate: {type: validation, open_pr: true}}
"#
            }
            Self::Poteto => {
                r#"
name: standard
stages:
  - {id: build, pattern: builder_verifier, gate: {type: project_verify}}
  - {id: test, pattern: verbatim_handoff, gate: {type: project_verify}}
"#
            }
            Self::Custom => return None,
        })
    }
}

impl StagePipeline {
    pub fn parse(yaml: &str) -> Result<Self> {
        ensure!(
            yaml.len() <= schema::MAX_CONFIG_BYTES,
            "pipeline exceeds 1 MiB"
        );
        schema::check_yaml(yaml)?;
        let document: serde_yaml_ng::Value = serde_yaml_ng::from_str(yaml)
            .map_err(|_| anyhow::anyhow!("invalid pipeline YAML or duplicate key"))?;
        let pipeline: Self = serde_yaml_ng::from_value(document)
            .map_err(|_| anyhow::anyhow!("invalid pipeline field"))?;
        pipeline.validate()?;
        Ok(pipeline)
    }

    pub fn resolve(
        mechanism: Mechanism,
        fleet: Option<&Fleet>,
        repo: Option<&Path>,
    ) -> Result<Self> {
        let pipeline = if let Some(pipeline) = fleet.and_then(|fleet| fleet.pipeline.as_ref()) {
            pipeline.validate()?;
            pipeline.clone()
        } else {
            let local_path = repo.map(|repo| repo.join(".keel/pipeline.yaml"));
            let local_yaml = if let Some(path) = local_path
                && managed_fs::regular_file(&path)?.is_some()
            {
                Some(managed_fs::read_prefix(
                    &path,
                    schema::MAX_CONFIG_BYTES + 1,
                )?)
            } else {
                None
            };
            let yaml = match &local_yaml {
                Some(bytes) => std::str::from_utf8(bytes).context("pipeline must be UTF-8")?,
                None => mechanism
                    .yaml()
                    .context("custom requires a pipeline override")?,
            };
            Self::parse(yaml)?
        };
        ensure!(
            mechanism == Mechanism::Custom || mechanism.matches(&pipeline.name),
            "pipeline name must match the requested mechanism"
        );
        Ok(pipeline)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(schema::valid_id(&self.name), "invalid pipeline name");
        ensure!(
            (1..=MAX_STAGES).contains(&self.max_stages)
                && (1..=self.max_stages).contains(&self.stages.len()),
            "max_stages must permit 1 to 16 stages"
        );
        ensure!(
            (1..=MAX_LANES).contains(&self.max_parallel_lanes),
            "max_parallel_lanes must be 1 to 6"
        );
        ensure!(
            (2..=4).contains(&self.best_of_n),
            "best_of_n must be 2 to 4"
        );
        ensure!(
            (1..=3).contains(&self.max_stage_retries),
            "max_stage_retries must be 1 to 3"
        );
        let mut ids = BTreeSet::new();
        for stage in &self.stages {
            ensure!(
                schema::valid_id(&stage.id) && ids.insert(&stage.id),
                "invalid or duplicate stage ID"
            );
            if stage.pattern == Pattern::SuperTeam {
                ensure!(
                    (1..=MAX_STAGES).contains(&stage.patterns.len())
                        && !stage.patterns.contains(&Pattern::SuperTeam),
                    "invalid super_team composition"
                );
            } else {
                ensure!(stage.patterns.is_empty(), "patterns requires super_team");
            }
            stage.gate.validate()?;
        }
        Ok(())
    }
}

/// An eligible execution profile and its vendor identity supplied by the caller.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatternProfile {
    pub id: String,
    pub vendor: String,
}

impl PatternProfile {
    fn valid(&self) -> bool {
        schema::valid_agent_profile_id(&self.id) && schema::valid_agent_profile_id(&self.vendor)
    }
}

#[derive(Debug, Default)]
pub struct PatternInputs {
    pub profiles: Vec<PatternProfile>,
    /// Repo-relative, literal files or directory roots assigned to each lane.
    pub lanes: Vec<Vec<PathBuf>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Specialist {
    Security,
    PerformanceMemory,
    Architecture,
    Accessibility,
}

/// The driver assigns each builder, lane, or candidate an isolated worktree.
/// Verifiers, council members, and specialist reviewers have read-only access.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Work {
    Builder { profile: PatternProfile },
    Verifier { profile: PatternProfile },
    Lane { index: usize, scope: Vec<PathBuf> },
    Candidate(usize),
    CouncilMember { profile: PatternProfile },
    Reviewer(Specialist),
    Handoff,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Effect {
    VerifySpec,
    Run(Vec<Work>),
    CheckLaneConflicts,
    EvaluateCandidates,
    PresentRanking(Vec<usize>),
    SynthesizeCouncil,
    FreezeFindings,
    EvaluateGate,
    NotifyOperator,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Ready,
    VerifyingSpec,
    Working,
    VerifyingBuilder,
    Combining,
    ChoosingWinner,
    Gating,
    AwaitingHuman,
    Complete,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Event {
    Start,
    SpecVerified,
    SpecTampered,
    WorkFinished,
    ConflictsChecked,
    CandidatesScored(Vec<i64>),
    WinnerSelected(usize),
    CouncilSynthesized,
    FindingsFrozen { unresolved_high: usize },
    GateFinished(GateOutcome),
    OperatorApproved,
    RetryAuthorized,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct State {
    stage: usize,
    component: usize,
    failures: u8,
    phase: Phase,
    verifying_builder: bool,
    breaker_open: bool,
    reviewer: Option<PatternProfile>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            stage: 0,
            component: 0,
            failures: 0,
            phase: Phase::Ready,
            verifying_builder: false,
            breaker_open: false,
            reviewer: None,
        }
    }
}

impl State {
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn stage(&self) -> usize {
        self.stage
    }
    pub fn failures(&self) -> u8 {
        self.failures
    }
}

impl StagePipeline {
    /// Apply one effect completion to the current stage. The driver must
    /// associate completions with the effect it issued for this attempt.
    pub fn step(
        &self,
        mut state: State,
        event: Event,
        inputs: &PatternInputs,
    ) -> Result<(State, Vec<Effect>)> {
        self.validate()?;
        let stage = self
            .stages
            .get(state.stage)
            .context("pipeline has no active stage")?;
        let pattern = if stage.pattern == Pattern::SuperTeam {
            stage
                .patterns
                .get(state.component)
                .copied()
                .context("missing super_team component")?
        } else {
            stage.pattern
        };
        let effect = match (state.phase, event) {
            (Phase::Ready, Event::Start) => state.verify(),
            (Phase::VerifyingSpec, Event::SpecVerified) if state.verifying_builder => {
                state.phase = Phase::VerifyingBuilder;
                let profile = state
                    .reviewer
                    .take()
                    .context("no opposite verifier vendor")?;
                ensure!(
                    inputs.profiles.contains(&profile),
                    "opposite verifier vendor unavailable"
                );
                Effect::Run(vec![Work::Verifier { profile }])
            }
            (Phase::VerifyingSpec, Event::SpecVerified) => {
                let jobs = self.plan(pattern, inputs, &mut state)?;
                state.phase = Phase::Working;
                Effect::Run(jobs)
            }
            (Phase::Working, Event::WorkFinished) => match pattern {
                Pattern::BuilderVerifier => {
                    state.verifying_builder = true;
                    state.verify()
                }
                Pattern::ParallelLanes => state.combine(Effect::CheckLaneConflicts),
                Pattern::BestOfN => state.combine(Effect::EvaluateCandidates),
                Pattern::ModelCouncil => state.combine(Effect::SynthesizeCouncil),
                Pattern::SpecialistReviewers => state.combine(Effect::FreezeFindings),
                Pattern::VerbatimHandoff => state.next_component(stage),
                Pattern::SuperTeam => bail!("nested super_team"),
            },
            (Phase::VerifyingBuilder, Event::WorkFinished) => state.next_component(stage),
            (Phase::Combining, Event::ConflictsChecked) if pattern == Pattern::ParallelLanes => {
                state.next_component(stage)
            }
            (Phase::Combining, Event::CouncilSynthesized) if pattern == Pattern::ModelCouncil => {
                state.next_component(stage)
            }
            (Phase::Combining, Event::FindingsFrozen { unresolved_high })
                if pattern == Pattern::SpecialistReviewers =>
            {
                if unresolved_high == 0 {
                    state.next_component(stage)
                } else {
                    state.await_human(true)
                }
            }
            (Phase::Combining, Event::CandidatesScored(scores)) if pattern == Pattern::BestOfN => {
                ensure!(
                    scores.len() == self.best_of_n,
                    "every candidate needs an evaluation"
                );
                let mut ranking: Vec<_> = (0..scores.len()).collect();
                ranking.sort_by_key(|index| (std::cmp::Reverse(scores[*index]), *index));
                state.phase = Phase::ChoosingWinner;
                Effect::PresentRanking(ranking)
            }
            (Phase::ChoosingWinner, Event::WinnerSelected(index)) if index < self.best_of_n => {
                state.next_component(stage)
            }
            (Phase::Gating, Event::GateFinished(GateOutcome::Passed))
                if !stage.gate.requires_human() =>
            {
                return Ok(self.advance(state));
            }
            (Phase::AwaitingHuman, Event::OperatorApproved) if !state.breaker_open => {
                return Ok(self.advance(state));
            }
            (Phase::Gating, Event::GateFinished(GateOutcome::AwaitingHuman))
                if stage.gate.requires_human() =>
            {
                state.await_human(false)
            }
            (Phase::VerifyingSpec, Event::SpecTampered) => state.await_human(true),
            (Phase::AwaitingHuman, Event::RetryAuthorized) if state.breaker_open => {
                state.failures = 0;
                state.breaker_open = false;
                state.restart()
            }
            (Phase::Working | Phase::VerifyingBuilder | Phase::Combining, Event::Failed)
            | (Phase::Gating, Event::GateFinished(GateOutcome::Failed)) => {
                state.failures += 1;
                if state.failures >= self.max_stage_retries {
                    state.await_human(true)
                } else {
                    state.restart()
                }
            }
            _ => bail!("event is invalid for the current stage"),
        };
        Ok((state, vec![effect]))
    }

    fn advance(&self, state: State) -> (State, Vec<Effect>) {
        let stage = state.stage + 1;
        let mut next = State {
            stage,
            ..State::default()
        };
        if stage == self.stages.len() {
            next.phase = Phase::Complete;
            (next, Vec::new())
        } else {
            let effect = next.verify();
            (next, vec![effect])
        }
    }

    fn plan(
        &self,
        pattern: Pattern,
        inputs: &PatternInputs,
        state: &mut State,
    ) -> Result<Vec<Work>> {
        let profiles = &inputs.profiles;
        let work = match pattern {
            Pattern::BuilderVerifier => {
                let builder = profiles
                    .first()
                    .filter(|profile| profile.valid())
                    .context("no eligible builder profile")?;
                state.reviewer = Some(
                    profiles
                        .iter()
                        .find(|profile| {
                            profile.id != builder.id
                                && profile.vendor != builder.vendor
                                && profile.valid()
                        })
                        .context("no opposite verifier vendor")?
                        .clone(),
                );
                vec![Work::Builder {
                    profile: builder.clone(),
                }]
            }
            Pattern::ParallelLanes => {
                ensure!(
                    (1..=self.max_parallel_lanes).contains(&inputs.lanes.len()),
                    "invalid lane count"
                );
                let mut roots: Vec<&Path> = Vec::new();
                for lane in &inputs.lanes {
                    ensure!(
                        (1..=32).contains(&lane.len()),
                        "each lane needs 1 to 32 roots"
                    );
                    for path in lane {
                        ensure!(
                            safe_artifact(path)
                                && path.to_str().is_some_and(|text| {
                                    text.len() <= 4096
                                        && !text.contains(['*', '?', '[', ']', '{', '}'])
                                }),
                            "invalid literal lane root"
                        );
                        ensure!(
                            !roots
                                .iter()
                                .any(|root| root.starts_with(path) || path.starts_with(root)),
                            "lane roots overlap"
                        );
                        roots.push(path);
                    }
                }
                inputs
                    .lanes
                    .iter()
                    .enumerate()
                    .map(|(index, scope)| Work::Lane {
                        index,
                        scope: scope.clone(),
                    })
                    .collect()
            }
            Pattern::BestOfN => (0..self.best_of_n).map(Work::Candidate).collect(),
            Pattern::ModelCouncil => {
                ensure!(
                    (2..=3).contains(&profiles.len())
                        && profiles.iter().all(PatternProfile::valid)
                        && profiles
                            .iter()
                            .map(|profile| &profile.vendor)
                            .collect::<BTreeSet<_>>()
                            .len()
                            == profiles.len(),
                    "council requires 2 or 3 distinct eligible vendors"
                );
                profiles
                    .iter()
                    .cloned()
                    .map(|profile| Work::CouncilMember { profile })
                    .collect()
            }
            Pattern::SpecialistReviewers => [
                Specialist::Security,
                Specialist::PerformanceMemory,
                Specialist::Architecture,
                Specialist::Accessibility,
            ]
            .into_iter()
            .map(Work::Reviewer)
            .collect(),
            Pattern::VerbatimHandoff => vec![Work::Handoff],
            Pattern::SuperTeam => bail!("nested super_team"),
        };
        Ok(work)
    }
}

impl State {
    fn verify(&mut self) -> Effect {
        self.phase = Phase::VerifyingSpec;
        Effect::VerifySpec
    }

    fn combine(&mut self, effect: Effect) -> Effect {
        self.phase = Phase::Combining;
        effect
    }

    fn next_component(&mut self, stage: &Stage) -> Effect {
        self.verifying_builder = false;
        if self.component + 1 < stage.patterns.len() {
            self.component += 1;
            self.verify()
        } else {
            self.phase = Phase::Gating;
            Effect::EvaluateGate
        }
    }

    fn restart(&mut self) -> Effect {
        self.component = 0;
        self.verifying_builder = false;
        self.reviewer = None;
        self.verify()
    }

    fn await_human(&mut self, breaker_open: bool) -> Effect {
        self.phase = Phase::AwaitingHuman;
        self.breaker_open = breaker_open;
        Effect::NotifyOperator
    }
}

fn safe_artifact(path: &Path) -> bool {
    use std::path::Component;
    path.components()
        .any(|part| matches!(part, Component::Normal(_)))
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        && path.to_str().is_some_and(schema::valid_factory_path)
}

impl Gate {
    fn validate(&self) -> Result<()> {
        match self {
            Self::Command { run, timeout_secs } => {
                ensure!(schema::valid_argv(run), "invalid gate command");
                ensure!((1..=3600).contains(timeout_secs), "invalid gate timeout");
            }
            Self::Validation { timeout_secs, .. } | Self::ProjectVerify { timeout_secs } => {
                ensure!((1..=3600).contains(timeout_secs), "invalid gate timeout");
            }
            Self::ArtifactReview {
                require_owner_signoff,
                ..
            } => {
                ensure!(
                    *require_owner_signoff,
                    "artifact_review requires owner signoff"
                );
            }
            Self::HumanApproval { artifact } => {
                ensure!(
                    artifact.as_deref().is_none_or(safe_artifact),
                    "invalid approval artifact"
                );
            }
        }
        Ok(())
    }

    fn requires_human(&self) -> bool {
        matches!(
            self,
            Self::HumanApproval { .. } | Self::ArtifactReview { .. }
        )
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Command { .. } => "command",
            Self::ProjectVerify { .. } => "project_verify",
            Self::Validation { .. } => "validation",
            Self::ArtifactReview { .. } => "artifact_review",
            Self::HumanApproval { .. } => "human_approval",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GateOutcome {
    Passed,
    Failed,
    AwaitingHuman,
}

#[derive(Debug, Serialize)]
pub struct GateReceipt<'a> {
    pub event: &'static str,
    pub schema_version: u8,
    pub stage_id: &'a str,
    pub gate: &'static str,
    pub outcome: GateOutcome,
    pub exit_code: Option<i32>,
    pub output_bytes: usize,
    pub reason: &'static str,
    pub pr_url: Option<String>,
    pub merge_authority: Option<MergeAuthority>,
}

pub struct GateContext<'a> {
    pub repo: &'a Path,
    /// Operator-installed adapter to the local validation CLI. It must honor the
    /// publication mode and emit {passed, pr_url, merged} as JSON on stdout.
    pub validation: Option<&'a [String]>,
    /// Operator-installed publisher to the configured review surface.
    pub artifact_publish: Option<&'a [String]>,
    pub review_artifact: Option<&'a Path>,
    /// The factory's effective verify command. `None` asks for detection.
    pub verify_cmd: Option<&'a str>,
}

pub trait GateAdapter {
    fn evaluate<'a>(&self, stage_id: &'a str, context: &GateContext<'_>)
    -> Result<GateReceipt<'a>>;
}

impl GateAdapter for Gate {
    fn evaluate<'a>(
        &self,
        stage_id: &'a str,
        context: &GateContext<'_>,
    ) -> Result<GateReceipt<'a>> {
        self.validate()?;
        ensure!(schema::valid_id(stage_id), "invalid stage ID");
        let mut receipt = GateReceipt {
            event: "stage_gate",
            schema_version: 1,
            stage_id,
            gate: self.name(),
            outcome: GateOutcome::Failed,
            exit_code: None,
            output_bytes: 0,
            reason: "command_failed",
            pr_url: None,
            merge_authority: None,
        };
        let detected;
        let (argv, extra, timeout) = match self {
            Self::Command { run, timeout_secs } => (run.as_slice(), Vec::new(), *timeout_secs),
            Self::ProjectVerify { timeout_secs } => {
                detected = match context.verify_cmd {
                    Some(command) => ["sh", "-c", command].map(str::to_owned).to_vec(),
                    None => match detect_project_verify(context.repo) {
                        Ok(command) => command,
                        Err(reason) => {
                            receipt.reason = reason;
                            return Ok(receipt);
                        }
                    },
                };
                (detected.as_slice(), Vec::new(), *timeout_secs)
            }
            Self::Validation {
                open_pr,
                merge_authority,
                timeout_secs,
            } => {
                receipt.merge_authority = Some(*merge_authority);
                let mode = if *open_pr {
                    "--open-pr"
                } else {
                    "--validate-only"
                };
                let Some(command) = context.validation else {
                    receipt.reason = "validation_adapter_unconfigured";
                    return Ok(receipt);
                };
                (
                    command,
                    vec![mode, "--merge-authority", "human_only"],
                    *timeout_secs,
                )
            }
            Self::ArtifactReview {
                publish_html: true, ..
            } => {
                let Some((command, artifact)) =
                    context.artifact_publish.zip(context.review_artifact)
                else {
                    receipt.reason = "review_publisher_or_artifact_unconfigured";
                    return Ok(receipt);
                };
                ensure!(safe_artifact(artifact), "invalid review artifact");
                ensure!(
                    managed_fs::regular_file(&context.repo.join(artifact))?.is_some(),
                    "missing review artifact"
                );
                (
                    command,
                    vec!["--", artifact.to_str().context("invalid review artifact")?],
                    default_timeout(),
                )
            }
            Self::ArtifactReview { .. } | Self::HumanApproval { .. } => {
                receipt.outcome = GateOutcome::AwaitingHuman;
                receipt.reason = "owner_approval_required";
                return Ok(receipt);
            }
        };
        ensure!(schema::valid_argv(argv), "invalid gate adapter command");
        let (bin, args) = argv.split_first().context("missing gate executable")?;
        let mut command = Command::new(bin);
        command.args(args).args(extra).current_dir(context.repo);
        let structured = matches!(self, Self::Validation { .. });
        let (status, bytes) = match capture(command, timeout, structured) {
            Ok(output) => output,
            Err(reason) => {
                receipt.reason = reason;
                return Ok(receipt);
            }
        };
        receipt.exit_code = status.code();
        receipt.output_bytes = bytes.len();
        if !status.success() {
            return Ok(receipt);
        }
        match self {
            Self::Validation { open_pr, .. } => receipt.read_validation(&bytes, *open_pr),
            Self::ArtifactReview { .. } => {
                receipt.outcome = GateOutcome::AwaitingHuman;
                receipt.reason = "owner_approval_required";
            }
            _ => {
                receipt.outcome = GateOutcome::Passed;
                receipt.reason = "passed";
            }
        }
        Ok(receipt)
    }
}

/// Find the repository's own verification command from its root files.
///
/// A Make target is an explicit project entry point, so it wins. Several
/// language manifests without one are ambiguous: running a single suite would
/// pass the gate with the rest untested. Both failures ask for a `verify_cmd`.
pub fn detect_project_verify(repo: &Path) -> Result<Vec<String>, &'static str> {
    const MAX_MANIFEST: usize = 256 * 1024;
    let present = |name: &str| {
        managed_fs::regular_file(&repo.join(name))
            .ok()
            .flatten()
            .is_some()
    };
    let read = |name: &str| {
        present(name)
            .then(|| managed_fs::read_prefix(&repo.join(name), MAX_MANIFEST).ok())
            .flatten()
            .and_then(|bytes| String::from_utf8(bytes).ok())
    };
    let argv = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect();

    if let Some(makefile) = ["GNUmakefile", "makefile", "Makefile"]
        .into_iter()
        .find_map(read)
        && let Some(target) = ["verify", "check", "test"].into_iter().find(|target| {
            makefile.lines().any(|line| {
                line.strip_prefix(target)
                    .and_then(|rest| rest.trim_start().strip_prefix(':'))
                    .is_some_and(|rest| !rest.starts_with('='))
            })
        })
    {
        return Ok(argv(&["make", target]));
    }

    let mut found: Vec<Vec<String>> = Vec::new();
    if present("Cargo.toml") {
        found.push(if present("Cargo.lock") {
            argv(&["cargo", "test", "--locked"])
        } else {
            argv(&["cargo", "test"])
        });
    }
    let test_script = read("package.json")
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|package| package["scripts"]["test"].as_str().map(str::to_owned))
        // `npm init` writes a placeholder that always fails.
        .is_some_and(|script| !script.trim().is_empty() && !script.contains("no test specified"));
    if test_script {
        let manager = [
            ("pnpm-lock.yaml", "pnpm"),
            ("yarn.lock", "yarn"),
            ("bun.lock", "bun"),
            ("bun.lockb", "bun"),
        ]
        .into_iter()
        .find_map(|(lock, manager)| present(lock).then_some(manager))
        .unwrap_or("npm");
        found.push(argv(&[manager, "run", "test"]));
    }
    if present("pyproject.toml") {
        found.push(if present("uv.lock") {
            argv(&["uv", "run", "--locked", "pytest"])
        } else {
            argv(&["python3", "-m", "pytest"])
        });
    }
    if present("go.mod") {
        found.push(argv(&["go", "test", "./..."]));
    }
    match (found.pop(), found.is_empty()) {
        (Some(command), true) => Ok(command),
        (Some(_), false) => Err("project_verify_ambiguous_configure_verify_cmd"),
        (None, _) => Err("project_verify_unconfigured_configure_verify_cmd"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidationResult {
    passed: bool,
    pr_url: Option<String>,
    merged: bool,
}

impl GateReceipt<'_> {
    fn read_validation(&mut self, bytes: &[u8], open_pr: bool) {
        let Ok(report) = serde_json::from_slice::<ValidationResult>(bytes) else {
            self.reason = "invalid_validation_receipt";
            return;
        };
        if report.merged {
            self.reason = "human_only_merge_violation";
        } else if report.passed {
            if report.pr_url.is_some() != open_pr
                || report.pr_url.as_deref().is_some_and(|url| {
                    !url.starts_with("https://")
                        || url.len() > 2048
                        || url.contains(['@', '?', '#', '\\'])
                        || url.chars().any(|c| c.is_whitespace() || c.is_control())
                })
            {
                self.reason = "invalid_pr_url";
                return;
            }
            self.outcome = GateOutcome::Passed;
            self.reason = "passed";
            self.pr_url = report.pr_url;
        }
    }

    pub fn record(&self, repo: &Path) -> Result<()> {
        append_receipt(repo, self)
    }
}

pub(crate) fn append_receipt(repo: &Path, receipt: &impl Serialize) -> Result<()> {
    let dir = managed_fs::absolute(&repo.join(".keel"))?;
    managed_fs::create_private_directory(&dir)?;
    let _lock = managed_fs::lock_directory(&dir, false)?;
    let mut bytes = serde_json::to_vec(&serde_json::to_value(receipt)?)?;
    bytes.push(b'\n');
    let mut file = input::open_regular(
        &dir.join("events.jsonl"),
        OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .mode(0o600),
        true,
    )?;
    let size = file.metadata()?.len();
    ensure!(
        size.saturating_add(bytes.len() as u64) <= MAX_LEDGER_BYTES,
        "event ledger full"
    );
    if size > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        ensure!(last[0] == b'\n', "event ledger has an incomplete record");
    }
    if let Err(error) = file.write_all(&bytes) {
        file.set_len(size)
            .context("restore event ledger after a partial append")?;
        return Err(error).context("write event ledger");
    }
    file.sync_all()?;
    Ok(())
}

// Use one capture budget per command. Keep a local socket handle so
// cancellation can wake the reader if a descendant escaped the group.
fn capture(
    mut command: Command,
    seconds: u64,
    structured: bool,
) -> Result<(ExitStatus, Vec<u8>), &'static str> {
    let (read, write) = UnixStream::pair().map_err(|_| "output_setup_failed")?;
    let cancel = read.try_clone().map_err(|_| "output_setup_failed")?;
    // Keep diagnostics out of the structured JSON stream.
    let stderr = if structured {
        Stdio::null()
    } else {
        Stdio::from(OwnedFd::from(
            write.try_clone().map_err(|_| "output_setup_failed")?,
        ))
    };
    let (out_tx, out_rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            let _ = out_tx.send(input::read_bounded(read, MAX_GATE_OUTPUT));
        })
        .map_err(|_| "command_io_failed")?;

    // Start the waiter before the child so a thread spawn failure cannot
    // leave a running command without a waiter.
    let (child_tx, child_rx) = mpsc::sync_channel::<std::process::Child>(1);
    let (exit_tx, exit_rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            if let Ok(mut child) = child_rx.recv() {
                let _ = exit_tx.send(child.wait());
            }
        })
        .map_err(|_| "command_io_failed")?;
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::from(OwnedFd::from(write)))
        .stderr(stderr)
        .process_group(0)
        .spawn()
        .map_err(|_| "command_start_failed")?;
    drop(command);
    let pgid = child.id();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    child_tx.send(child).map_err(|_| "command_io_failed")?;
    fn receive<T>(
        channel: &mpsc::Receiver<std::io::Result<T>>,
        deadline: Instant,
    ) -> Result<T, &'static str> {
        channel
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => "command_timed_out",
                mpsc::RecvTimeoutError::Disconnected => "command_io_failed",
            })?
            .map_err(|_| "command_io_failed")
    }
    let result = receive(&out_rx, deadline).and_then(|bytes| {
        if bytes.len() > MAX_GATE_OUTPUT {
            return Err("command_output_limit");
        }
        Ok((receive(&exit_rx, deadline)?, bytes))
    });
    if result.is_err() {
        let cleanup = job_wait::terminate_group(pgid, |grace| {
            let _ = exit_rx.recv_timeout(grace);
        });
        let _ = cancel.shutdown(std::net::Shutdown::Both);
        cleanup.map_err(|_| "command_cleanup_failed")?;
    }
    result
}
