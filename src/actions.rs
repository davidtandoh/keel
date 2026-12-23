//! Closed operator actions with a single-use preview and immutable receipt.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    accounts, backpass, catalog, component, control, fleet_deploy, fleet_sync, governor, housekeep,
    init, jobs, managed_fs, method_pack, ops_files, process, ratchet, schema, security, sessions,
    traces, workspace_roots,
};
use keel::{placement, remote_dispatch, setup_hub};

// A plan expires quickly so a changed workspace cannot be approved later.
const PLAN_TTL: Duration = Duration::from_secs(300);
const MAX_RECORD: usize = 16 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub action_id: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    FleetSync {
        config: PathBuf,
        digest: String,
    },
    FleetSyncPreview {
        config: PathBuf,
        digest: String,
    },
    FleetDeploySelf {
        config: PathBuf,
        digest: String,
        host: Option<String>,
        source_repo: Option<PathBuf>,
        install_dir: Option<PathBuf>,
        binary: Option<PathBuf>,
        #[serde(default)]
        from_source: bool,
        #[serde(default)]
        expected_binary_sha256: Option<String>,
    },
    FleetDeploySelfRelease {
        config: PathBuf,
        digest: String,
        host: String,
        install_dir: Option<PathBuf>,
        binary_path: PathBuf,
        expected_sha256: String,
        #[serde(default)]
        release_url: Option<String>,
        #[serde(default)]
        signature_verified: bool,
    },
    HostOnboard {
        config: PathBuf,
        existing_digest: String,
        id: String,
        profile: schema::Profile,
        identity: String,
        #[serde(default)]
        pin_host_key: Option<String>,
        confirm_key_rotation: bool,
        key_review_digest: String,
        expected_yaml_sha256: String,
    },
    HousekeepSafeReclaim {
        config: Option<PathBuf>,
        config_digest: Option<String>,
        host: Option<String>,
    },
    HostTuneResources {
        plan: housekeep::TuneResourcesPlan,
    },
    AccountRefreshToken {
        config: Option<PathBuf>,
        host: String,
        provider: String,
        config_dir: Option<String>,
        profile_id: String,
    },
    AccountGuidedAuth {
        host: String,
        profile_id: String,
        provider: String,
        auth_state: String,
        config_dir: Option<String>,
    },
    SetupTracing {
        config_path: PathBuf,
        existing_digest: String,
        expected_yaml_sha256: String,
        summary: String,
        request: setup_hub::TracingSetupRequest,
    },
    SetupSchedules {
        config_path: PathBuf,
        existing_digest: String,
        expected_yaml_sha256: String,
        summary: String,
        request: setup_hub::SchedulesSetupRequest,
    },
    SetupMethodRoot {
        config_path: PathBuf,
        existing_digest: String,
        expected_yaml_sha256: String,
        summary: String,
        request: setup_hub::MethodRootSetupRequest,
    },
    SetupMethodPack {
        plan: method_pack::Plan,
    },
    RetroPinTrace {
        pin: ratchet::TracePin,
    },
    BackpassRun {
        config: Option<PathBuf>,
        config_sha256: String,
        dry_run: bool,
    },
    TracingCanary {
        config: PathBuf,
    },
    SecurityScan,
    SecurityBootstrap {
        sensor: String,
    },
    SecurityWatchdog {
        request: security::WatchdogRequest,
    },
    ComponentCheckPins {
        config: Option<PathBuf>,
        lock: Option<PathBuf>,
    },
    InspectCleanPreview {
        config: Option<PathBuf>,
        #[serde(default)]
        host: Option<String>,
    },
    InspectClean {
        config: Option<PathBuf>,
        #[serde(default)]
        host: Option<String>,
    },
    BackpassDataset {
        out_dir: PathBuf,
        expected_sha256: String,
    },
    ProjectEvaluate {
        project: PathBuf,
        slug: String,
        agent: Option<jobs::Agent>,
    },
    FleetInit {
        profile: init::Profile,
        path: PathBuf,
        expected_yaml_sha256: String,
    },
    CatalogInit {
        project: PathBuf,
        slug: String,
        system: Option<String>,
        lifecycle: Option<String>,
        expected_yaml_sha256: String,
    },
    TracingAuthInit {
        config: PathBuf,
        username: String,
        provision: bool,
    },
    JobDispatch {
        config: Option<PathBuf>,
        agent: jobs::Agent,
        cwd: PathBuf,
        prompt: String,
        profile_config_dir: Option<PathBuf>,
        #[serde(default)]
        target_host: Option<String>,
        #[serde(default)]
        remote_identity: Option<String>,
        #[serde(default)]
        repo_url: Option<String>,
        #[serde(default)]
        placement_tags: Vec<String>,
        #[serde(default)]
        require_repo: bool,
        #[serde(default)]
        clone_plan: Option<remote_dispatch::ClonePlan>,
        #[serde(default)]
        config_digest: Option<String>,
    },
    ExperimentRun {
        #[serde(default)]
        config: Option<PathBuf>,
        kind: String,
        path: PathBuf,
        out: Option<PathBuf>,
        plan_sha256: String,
    },
    BenchmarkPrepare {
        model: String,
        #[serde(default)]
        against: Option<String>,
        #[serde(default)]
        harness: Option<String>,
        #[serde(default)]
        thorough: bool,
    },
    BenchmarkRun {
        suite_id: String,
        suite_path: PathBuf,
        plan_sha256: String,
        deadline_seconds: u64,
    },
    ExperimentPropose {
        decision: String,
        component_id: String,
        kind: String,
        target_path: PathBuf,
        results_path: PathBuf,
        l0_lines_saved: usize,
    },
    McpProposalDecide {
        proposal_id: String,
        approve: bool,
    },
    NotificationsTest {
        config: Option<PathBuf>,
        channel: Option<String>,
        severity: keel::notifications::NotificationSeverity,
    },
    NotificationsConfigure {
        config_path: PathBuf,
        existing_digest: String,
        expected_yaml_sha256: String,
        notifications: keel::schema::Notifications,
    },
}

impl Action {
    fn mutates(&self) -> bool {
        !matches!(
            self,
            Self::InspectCleanPreview { .. }
                | Self::SecurityScan
                | Self::ComponentCheckPins { .. }
                | Self::AccountGuidedAuth { .. }
                | Self::FleetSyncPreview { .. }
                | Self::BackpassRun { dry_run: true, .. }
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SensorParams {
    pub(crate) sensor: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckParams {
    #[serde(default)]
    lock: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeployParams {
    host: Option<String>,
    source_repo: Option<PathBuf>,
    install_dir: Option<PathBuf>,
    binary: Option<PathBuf>,
    #[serde(default)]
    from_source: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeployReleaseParams {
    host: String,
    #[serde(default)]
    binary: Option<PathBuf>,
    #[serde(default)]
    release_url: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    signature: Option<String>,
    #[serde(default)]
    install_dir: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HousekeepReclaimParams {
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    estimated_reclaimable_bytes: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TuneResourcesParams {
    host: String,
    #[serde(default)]
    cold_swap_ceiling_mb: Option<u32>,
    #[serde(default)]
    yellow_max_background_workers: Option<u16>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountRefreshParams {
    host: String,
    provider: String,
    #[serde(default)]
    config_dir: Option<String>,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "accepted when callers forward action_params_for_profile"
    )]
    auth_state: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountGuidedAuthParams {
    host: String,
    profile_id: String,
    provider: String,
    #[serde(default)]
    auth_state: Option<String>,
    #[serde(default)]
    config_dir: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BackpassRunParams {
    #[serde(default)]
    dry_run: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectCleanParams {
    #[serde(default)]
    host: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FleetSyncPreviewParams {
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    config_dir: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostOnboardParams {
    id: String,
    profile: schema::Profile,
    identity: String,
    #[serde(default)]
    pin_host_key: Option<String>,
    #[serde(default)]
    confirm_key_rotation: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectParams {
    project: String,
    #[serde(default)]
    agent: Option<jobs::Agent>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FleetInitParams {
    #[serde(default)]
    profile: Option<init::Profile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogInitParams {
    project: String,
    #[serde(default)]
    lifecycle: Option<String>,
    #[serde(default)]
    system: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TracingAuthInitParams {
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    provision: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlacementSpec {
    strategy: String,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchParams {
    agent: jobs::Agent,
    #[serde(default)]
    cwd: Option<PathBuf>,
    prompt: String,
    #[serde(default)]
    profile_config_dir: Option<PathBuf>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    placement: Option<PlacementSpec>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BenchmarkPrepareParams {
    model: String,
    #[serde(default)]
    against: Option<String>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    thorough: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BenchmarkRunParams {
    suite_id: String,
    plan_sha256: String,
    #[serde(default)]
    deadline_seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExperimentRunParams {
    kind: String,
    path: String,
    #[serde(default)]
    out: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExperimentProposeParams {
    decision: String,
    component_id: String,
    kind: String,
    target_path: String,
    results_path: String,
    #[serde(default)]
    l0_lines_saved: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpProposalDecideParams {
    proposal_id: String,
    approve: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationsTestParams {
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    severity: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationsConfigureParams {
    notifications: keel::schema::Notifications,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub plan_id: String,
    pub action_id: String,
    pub summary: String,
    pub command_preview: String,
    pub blast_radius: String,
    pub affected_paths: Vec<PathBuf>,
    pub expires_utc: String,
    pub requires_confirm: bool,
    expires_epoch: u64,
    pub(crate) preview_digest: Option<String>,
    #[serde(skip)]
    pub preview: Option<Value>,
    action: Action,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub receipt_id: String,
    pub plan_id: String,
    pub action_id: String,
    pub status: String,
    pub job_id: Option<String>,
    pub summary: String,
    pub output_preview: String,
    pub created_utc: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum StoredReceipt {
    Action(Receipt),
    Slo(keel::slo::Observation),
    #[expect(
        dead_code,
        reason = "fleet-sync, deploy, method-sync, and loop receipts share the receipts directory"
    )]
    Other(serde_json::Map<String, Value>),
}

pub(crate) fn read_receipt(path: &Path) -> Result<StoredReceipt> {
    managed_fs::regular_file(path)?.context("receipt is missing")?;
    let bytes = managed_fs::read_prefix(path, MAX_RECORD + 1)?;
    ensure!(bytes.len() <= MAX_RECORD, "receipt too large");
    serde_json::from_slice(&bytes).with_context(|| format!("invalid receipt {}", path.display()))
}

pub fn action_meta(action_id: &str) -> (&'static str, &'static str) {
    match action_id {
        "fleet.init" => ("preview", "Create fleet config"),
        "catalog.init" => ("preview", "Create catalog entry"),
        "tracing.auth_init" => ("preview", "Set up trace sign-in"),
        "fleet.sync" => ("confirm", "Sync fleet"),
        "fleet.sync_preview" => ("immediate", "Check fleet drift"),
        "fleet.deploy_self" => ("confirm", "Deploy Keel"),
        "fleet.deploy_self_release" => ("confirm", "Deploy release"),
        "host.onboard" => ("confirm", "Add machine"),
        "housekeep.safe_reclaim" => ("confirm", "Delete reclaimable files"),
        "host.tune_resources" => ("confirm", "Save thresholds"),
        "account.refresh_token" => ("preview", "Refresh token"),
        "account.guided_auth" => ("immediate", "Record guided check"),
        "setup.tracing" => ("preview", "Save tracing setup"),
        "setup.schedules" => ("preview", "Save schedule setup"),
        "setup.method_root" => ("preview", "Save Method paths"),
        "setup.method_pack" => ("preview", "Save Method pack"),
        "retro.pin_trace" => ("preview", "Pin trace to eval"),
        "retro.run" | "backpass.run" => ("preview", "Run Retro analysis"),
        "retro.dataset" | "backpass.dataset" => ("preview", "Export eval dataset"),
        "tracing.canary" => ("preview", "Send test trace"),
        "security.scan" => ("immediate", "Run security scan"),
        "security.bootstrap" => ("preview", "Check prerequisites"),
        "security.watchdog" => ("preview", "Update watchdog"),
        "component.check_pins" => ("immediate", "Check local readiness"),
        "inspect.clean_preview" => ("immediate", "Preview managed cleanup"),
        "inspect.clean" => ("confirm", "Clean findings"),
        "project.evaluate" => ("confirm", "Run audit"),
        "job.dispatch" => ("confirm", "Start worker"),
        "experiment.run" => ("confirm", "Run paired experiment"),
        "benchmark.prepare" => ("preview", "Check my tasks"),
        "benchmark.run" => ("confirm", "Run benchmark"),
        "experiment.propose" => ("preview", "Propose skill update"),
        "mcp.proposal_decide" => ("preview", "Review MCP proposal"),
        "notifications.test" => ("preview", "Send test notification"),
        "notifications.configure" => ("confirm", "Save notification settings"),
        _ => ("confirm", "Run action"),
    }
}

pub fn catalog() -> Value {
    let mut items = vec![
        json!({"action_id":"fleet.init","schema":{"type":"object","additionalProperties":false,"properties":{"profile":{"enum":["laptop","station","worker"],"default":"laptop"}}},"summary":"Create a hardware-sized user fleet.yaml without overwriting existing files"}),
        json!({"action_id":"catalog.init","schema":{"type":"object","additionalProperties":false,"required":["project"],"properties":{"project":{"type":"string","pattern":"^[A-Za-z0-9_-]{1,64}$"},"lifecycle":{"enum":["production","experimental"]},"system":{"type":"string","maxLength":160}}},"summary":"Create a repo-local catalog-info.yaml for a workspace project"}),
        json!({"action_id":"tracing.auth_init","schema":{"type":"object","additionalProperties":false,"properties":{"username":{"type":"string","pattern":"^[A-Za-z0-9._-]{1,128}$","default":"keel-reader"},"provision":{"type":"boolean","default":true}}},"summary":"Preflight and set up MLflow trace reader authentication without exposing passwords"}),
        json!({"action_id":"fleet.sync","schema":{"type":"object","additionalProperties":false},"summary":"Preview and reconcile declared fleet drift"}),
        json!({"action_id":"fleet.sync_preview","schema":{"type":"object","additionalProperties":false,"properties":{"host":{"type":"string"},"profile_id":{"type":"string"},"provider":{"type":"string"},"config_dir":{"type":"string"}}},"summary":"Preview declared fleet drift"}),
        json!({"action_id":"fleet.deploy_self","schema":{"type":"object","additionalProperties":false,"properties":{"host":{"type":"string"},"source_repo":{"type":"string"},"install_dir":{"type":"string"},"binary":{"type":"string"},"from_source":{"type":"boolean"}}},"summary":"Preview and deploy Keel on selected fleet hosts"}),
        json!({"action_id":"fleet.deploy_self_release","schema":{"type":"object","additionalProperties":false,"required":["host"],"properties":{"host":{"type":"string"},"binary":{"type":"string"},"release_url":{"type":"string"},"sha256":{"type":"string"},"signature":{"type":"string"},"install_dir":{"type":"string"}}},"summary":"Preview and deploy a verified cross-OS release binary to a host"}),
        json!({"action_id":"host.onboard","schema":{"type":"object","additionalProperties":false,"required":["id","profile","identity"],"properties":{"id":{"type":"string"},"profile":{"enum":["laptop","station","linux-worker"]},"identity":{"type":"string"},"pin_host_key":{"type":"string"},"confirm_key_rotation":{"type":"boolean","default":false}}},"summary":"Add a verified machine to the user fleet manifest"}),
        json!({"action_id":"housekeep.safe_reclaim","schema":{"type":"object","additionalProperties":false,"properties":{"host":{"type":"string"},"estimated_reclaimable_bytes":{"type":"integer"}}},"summary":"Preview and safely reclaim Tier 1 regenerable caches, dead worktrees, and stale projects"}),
        json!({"action_id":"host.tune_resources","schema":{"type":"object","additionalProperties":false,"required":["host"],"properties":{"host":{"type":"string"},"cold_swap_ceiling_mb":{"type":"integer","minimum":1},"yellow_max_background_workers":{"type":"integer","minimum":0}}},"summary":"Update per-host swap ceiling or yellow-tier worker limits in fleet.yaml"}),
        json!({"action_id":"account.refresh_token","schema":{"type":"object","additionalProperties":false,"required":["host","provider"],"properties":{"host":{"type":"string"},"provider":{"type":"string"},"config_dir":{"type":"string"},"profile_id":{"type":"string"},"auth_state":{"type":"string"}}},"summary":"Refresh quota/credentials non-interactively without exposing tokens"}),
        json!({"action_id":"account.guided_auth","schema":{"type":"object","additionalProperties":false,"required":["host","profile_id","provider"],"properties":{"host":{"type":"string"},"profile_id":{"type":"string"},"provider":{"type":"string"},"auth_state":{"type":"string"},"config_dir":{"type":"string"}}},"summary":"Generate interactive sign-in or keychain unlock steps for an operator"}),
        json!({"action_id":"setup.tracing","schema":setup_hub::tracing_setup_schema(),"summary":"Configure topology.tracing and preview per-agent tracing hooks"}),
        json!({"action_id":"setup.schedules","schema":setup_hub::schedules_setup_schema(),"summary":"Configure declared fleet schedules and preview launchd/systemd units"}),
        json!({"action_id":"setup.method_root","schema":setup_hub::method_root_setup_schema(),"summary":"Configure method.kit_root and method.skill_roots in fleet.yaml"}),
        json!({"action_id":"setup.method_pack","summary":"Compose a Method pack and estimate startup context",
        "schema":{"type":"object","additionalProperties":false,"required":["selected_assets","enable_quiet_craft"],
            "properties":{
                "kit_root":{"type":"string","minLength":1,"maxLength":4096},
                "selected_assets":{"type":"array","maxItems":method_pack::MAX_ASSETS,"uniqueItems":true,
                    "items":{"type":"string","minLength":1,"maxLength":method_pack::MAX_ID,"pattern":"^[A-Za-z0-9][A-Za-z0-9_.-]*$"}},
                "enable_quiet_craft":{"type":"boolean","description":"Mirrors design-pack-quiet-craft in selected_assets. The asset list determines the selection."}
            }}}),
        json!({"action_id":"retro.pin_trace","summary":"Pin a trace to the frozen evaluation ledger",
        "schema":{"type":"object","additionalProperties":false,"required":["trace_id"],
            "properties":{
                "trace_id":{"type":"string","pattern":"^[A-Za-z0-9_.-]{1,128}$","not":{"enum":[".",".."]}},
                "reason":{"enum":["trace_loop","trace_retried","trace_failed","operator_pinned"]},
                "harness":{"type":"string","maxLength":128},
                "project":{"type":"string","maxLength":128},
                "skill":{"type":"string","maxLength":128},
                "source_backend":{"type":"string"},
                "loop_tools":{"type":"array","maxItems":8,"items":{"type":"string","maxLength":80}}
            }}}),
        json!({"action_id":"retro.run","schema":{"type":"object","additionalProperties":false,"properties":{"dry_run":{"type":"boolean"}}},"summary":"Review skill hygiene and trace findings"}),
        json!({"action_id":"retro.dataset","schema":{"type":"object","additionalProperties":false},"summary":"Export frozen eval cases only"}),
        json!({"action_id":"backpass.run","schema":{"type":"object","additionalProperties":false,"properties":{"dry_run":{"type":"boolean"}}},"summary":"Run backpass skill hygiene and trace-ingest analysis"}),
        json!({"action_id":"tracing.canary","schema":{"type":"object","additionalProperties":false},"summary":"Send one configured OTLP canary"}),
        json!({"action_id":"security.scan","schema":{"type":"object","additionalProperties":false},"summary":"Check local security posture"}),
        json!({"action_id":"security.bootstrap","schema":{"type":"object","additionalProperties":false,"required":["sensor"],"properties":{"sensor":{"type":"string"}}},"summary":"Preview the sensor recipe and verify prerequisites","description":security::BOOTSTRAP_DESCRIPTION}),
        json!({"action_id":"security.watchdog","schema":{"type":"object","additionalProperties":false,"required":["enable"],"properties":{"enable":{"type":"boolean"},"interval_seconds":{"type":"integer","minimum":300,"maximum":86400,"default":900}}},"summary":"Manage the current user's security scan schedule"}),
        json!({"action_id":"component.check_pins","schema":{"type":"object","additionalProperties":false,"properties":{"lock":{"type":"string"}}},"summary":"Check pinned components or run the local doctor"}),
        json!({"action_id":"inspect.clean_preview","schema":{"type":"object","additionalProperties":false,"properties":{"host":{"type":"string"}}},"summary":"Preview managed cleanup"}),
        json!({"action_id":"inspect.clean","schema":{"type":"object","additionalProperties":false,"properties":{"host":{"type":"string"}}},"summary":"Apply guarded managed cleanup"}),
        json!({"action_id":"backpass.dataset","schema":{"type":"object","additionalProperties":false},"summary":"Export frozen eval cases only"}),
        json!({"action_id":"project.evaluate","schema":{"type":"object","additionalProperties":false,"required":["project"],"properties":{"project":{"type":"string","pattern":"^[A-Za-z0-9_-]{1,64}$"},"agent":{"enum":["codex","claude"]}}},"summary":"Read-only semantic audit"}),
        json!({"action_id":"job.dispatch","schema":{"type":"object","additionalProperties":false,"required":["agent","prompt"],"properties":{"agent":{"enum":["codex","claude"]},"cwd":{"type":"string"},"prompt":{"type":"string","minLength":1,"maxLength":4000},"profile_config_dir":{"type":"string"},"host":{"type":"string","minLength":1,"maxLength":128},"repo":{"type":"string","minLength":1,"maxLength":1024},"placement":{"type":"object","additionalProperties":false,"required":["strategy"],"properties":{"strategy":{"enum":["auto"]},"tags":{"type":"array","maxItems":8,"items":{"type":"string","pattern":"^[a-z0-9][a-z0-9-]{0,31}$"}}}}}},"summary":"Start detached worker"}),
        json!({"action_id":"experiment.run","schema":{"type":"object","additionalProperties":false,"required":["kind","path"],"properties":{"kind":{"enum":["experiment","benchmark"]},"path":{"type":"string","minLength":1,"maxLength":4096},"out":{"type":"string","minLength":1,"maxLength":4096}}},"summary":"Run a bounded, isolated paired ablation experiment or benchmark suite"}),
        json!({"action_id":"benchmark.prepare","schema":{"type":"object","additionalProperties":false,"required":["model"],"properties":{"model":{"type":"string","minLength":1,"maxLength":64},"against":{"type":"string","minLength":1,"maxLength":64},"harness":{"enum":["claude","codex"]},"thorough":{"type":"boolean"}}},"summary":"Check local benchmark tasks without model calls (Spec 55)"}),
        json!({"action_id":"benchmark.run","schema":{"type":"object","additionalProperties":false,"required":["suite_id","plan_sha256"],"properties":{"suite_id":{"type":"string","pattern":"^[A-Za-z0-9_-]{1,64}$"},"plan_sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"},"deadline_seconds":{"type":"integer","minimum":1,"maximum":7200}}},"summary":"Start a confirmed personal model benchmark job (Spec 55)"}),
        json!({"action_id":"experiment.propose","schema":{"type":"object","additionalProperties":false,"required":["decision","component_id","kind","target_path","results_path"],"properties":{"decision":{"enum":["retire","keep"]},"component_id":{"type":"string","pattern":"^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$"},"kind":{"enum":["suite","case"]},"target_path":{"type":"string","minLength":1,"maxLength":4096},"results_path":{"type":"string","minLength":1,"maxLength":4096},"l0_lines_saved":{"type":"integer","minimum":0}}},"summary":"Create a reviewable retirement or keep proposal from scored experiment evidence"}),
        json!({"action_id":"mcp.proposal_decide","schema":{"type":"object","additionalProperties":false,"required":["proposal_id","approve"],"properties":{"proposal_id":{"type":"string","pattern":"^[0-9a-f]{64}$"},"approve":{"type":"boolean"}}},"summary":"Approve or dismiss a pending MCP proposal without auto-applying"}),
        json!({"action_id":"notifications.test","schema":{"type":"object","additionalProperties":false,"properties":{"channel":{"type":"string","pattern":"^[a-z][a-z0-9-]{0,62}$"},"severity":{"enum":["info","warn","critical"],"default":"info"}}},"summary":"Preview and send a redacted test notification to configured channels"}),
        json!({"action_id":"notifications.configure","schema":{"type":"object","additionalProperties":false,"required":["notifications"],"properties":{"notifications":{"type":"object"}}},"summary":"Update outbound notification settings in fleet.yaml using env-var-only secret references"}),
    ];
    for item in &mut items {
        if let Some(id) = item.get("action_id").and_then(Value::as_str) {
            let (tier, confirm_label) = action_meta(id);
            item["tier"] = json!(tier);
            item["confirm_label"] = json!(confirm_label);
        }
    }
    Value::Array(items)
}

fn config_path(config: Option<&Path>) -> Result<Option<PathBuf>> {
    match config {
        Some(path) => {
            let path = managed_fs::absolute(path)?;
            managed_fs::regular_file(&path)?.context("fleet config missing")?;
            Ok(Some(path))
        }
        None => crate::discover_config(),
    }
}

// Recompute the offer at both boundaries. A client may echo a reviewed key,
// but cannot select a different host, add aliases, or supply the trust source.
fn review_onboard_key(
    identity: &str,
    requested: Option<&str>,
    confirm_rotation: bool,
) -> Result<(Option<keel::discover::HostKeyOffer>, Option<String>)> {
    let (report, digest) = crate::host::probe_candidate(identity, None)?;
    let changed = report.status == keel::discover::SshProbeStatus::HostKeyChanged;
    ensure!(
        !changed || confirm_rotation,
        "SSH key rotation or conflict requires confirm_key_rotation: true. {}",
        report.summary
    );
    let Some(offer) = report.host_key else {
        ensure!(
            !changed && requested.is_none(),
            "unable to verify SSH host key"
        );
        return Ok((None, None));
    };
    if let Some(line) = requested {
        let (_, normalized) = keel::discover::parse_ssh_host_key_line(line)?;
        ensure!(
            normalized == offer.key_line,
            "requested key does not match the SSH host key offer"
        );
    } else if offer.source.is_none() {
        ensure!(!changed, "verify and supply the replacement SSH host key");
        return Ok((None, None));
    }
    Ok((Some(offer), digest))
}

fn validate_optional_host(host: Option<&str>) -> Result<Option<String>> {
    let Some(raw) = host.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    ensure!(
        raw == "all" || schema::valid_id(raw),
        "invalid host id '{raw}'"
    );
    Ok(Some(raw.to_owned()))
}

fn validate_config_dir(config_dir: Option<&str>) -> Result<Option<String>> {
    let Some(dir) = config_dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    ensure!(
        dir.starts_with("~/") && !dir.contains("..") && !dir.bytes().any(|b| b.is_ascii_control()),
        "invalid profile config_dir"
    );
    Ok(Some(dir.to_owned()))
}

fn resolve_release_signature(signature: Option<&str>) -> Result<(bool, Option<PathBuf>)> {
    let Some(raw) = signature.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((false, None));
    };
    if matches!(raw, "required" | "verify" | "true") {
        return Ok((true, None));
    }
    let path = managed_fs::absolute(Path::new(raw))?;
    managed_fs::regular_file(&path)?.context("allowed_signers file missing")?;
    Ok((true, Some(path)))
}

fn housekeep_preview_digest(
    report: &housekeep::FleetReport,
) -> Result<(String, Vec<PathBuf>, Value)> {
    let deterministic_hosts: Vec<Value> = report
        .hosts
        .iter()
        .map(|host| {
            let mut candidates: Vec<_> = host
                .report
                .as_ref()
                .and_then(|r| r.get("candidates"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|row| row["action"] == "tier1_safe_reclaim")
                .map(|row| (row["category"].as_str(), row["path"].as_str()))
                .collect();
            candidates.sort_unstable();
            json!({
                "host_id": host.host_id,
                "status": host.status,
                "candidates": candidates,
            })
        })
        .collect();
    let digest_payload = serde_json::to_vec(&json!({
        "mode": report.mode,
        "tier": report.tier,

        "hosts": deterministic_hosts,
    }))?;
    let digest = component::digest(digest_payload.as_slice(), 4 * 1024 * 1024)?;
    let affected = report
        .hosts
        .iter()
        .flat_map(|host| {
            host.report
                .as_ref()
                .and_then(|r| r.get("candidates"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|row| row["action"] == "tier1_safe_reclaim")
                .filter_map(|row| row["path"].as_str().map(PathBuf::from))
        })
        .take(64)
        .collect();
    Ok((digest, affected, serde_json::to_value(report)?))
}

fn workspace_project(slug: &str) -> Result<PathBuf> {
    let roots = workspace_roots::resolve(&sessions::home()?)?;
    managed_fs::absolute(&workspace_roots::project_dir(&roots, slug)?)
}

fn validate_experiment_path(raw: &str, state: &Path, must_exist: bool) -> Result<PathBuf> {
    ensure!(
        !raw.is_empty()
            && raw.len() <= 4096
            && !raw.contains('\0')
            && !raw.chars().any(char::is_control),
        "invalid experiment path"
    );
    keel::local_file::reject_secrets(raw)?;
    let raw_path = Path::new(raw);
    ensure!(
        !raw_path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir)),
        "parent traversal is not allowed in experiment paths"
    );
    let cwd = std::env::current_dir()?;
    let candidate = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else if must_exist {
        let mut candidates = vec![cwd.join(raw_path), cwd.join("keel").join(raw_path)];
        if let Ok(stripped) = raw_path.strip_prefix("keel") {
            candidates.push(cwd.join(stripped));
        }
        candidates
            .into_iter()
            .find(|path| path.symlink_metadata().is_ok())
            .unwrap_or_else(|| cwd.join(raw_path))
    } else {
        cwd.join(raw_path)
    };
    let resolved = managed_fs::absolute(&candidate)?;
    let mut allowed = vec![managed_fs::absolute(state)?];
    if let Ok(home) = sessions::home() {
        allowed.extend(workspace_roots::resolve(&home)?);
    }
    if let Some(evidence_dir) = std::env::var_os("KEEL_EVIDENCE_DIR").filter(|v| !v.is_empty()) {
        allowed.push(managed_fs::absolute(Path::new(&evidence_dir))?);
    }
    allowed.push(managed_fs::absolute(&cwd.join("examples"))?);
    if must_exist {
        allowed.push(managed_fs::absolute(&cwd.join("docs"))?);
        allowed.push(managed_fs::absolute(&cwd.join("keel/examples"))?);
        allowed.push(managed_fs::absolute(&cwd.join("keel/docs"))?);
    }
    ensure!(
        allowed.iter().any(|root| resolved.starts_with(root)),
        "experiment path must stay inside a workspace root ({}), examples, or Keel state directory",
        workspace_roots::ENV
    );
    if must_exist {
        managed_fs::regular_file(&resolved)?.context("experiment file missing")?;
        let _ = keel::input::open_regular(&resolved, std::fs::OpenOptions::new().read(true), true)?;
    } else {
        ensure!(
            managed_fs::regular_file(&resolved)?.is_none(),
            "output already exists: {}",
            resolved.display()
        );
    }
    Ok(resolved)
}

fn ensure_experiment_ready(ctx: &keel::experiment::runner::ExecutionContext<'_>) -> Result<()> {
    let ready = (ctx.check_readiness)()?;
    ensure!(
        !ready.control_paused && !ready.control_block_new,
        "control_stop_active"
    );
    ensure!(
        matches!(ready.governor_state.as_str(), "GREEN" | "YELLOW")
            && ready.allow_background_spawns,
        "governor_held"
    );
    Ok(())
}

fn run_experiment_command(
    kind: &str,
    path: &Path,
    out: Option<&Path>,
    apply: bool,
    ctx: &keel::experiment::runner::ExecutionContext<'_>,
) -> Result<(std::process::ExitCode, Value)> {
    let mut buf = Vec::new();
    let code = match kind {
        "experiment" => keel::experiment::Command::Run {
            case: path.to_path_buf(),
            out: out.map(Path::to_path_buf),
            score_out: None,
            apply,
            dry_run: !apply,
            json: true,
        }
        .run_with_context(Some(ctx), &mut buf)?,
        "benchmark" => keel::benchmark::Command::Run {
            suite: path.to_path_buf(),
            out: out.map(Path::to_path_buf),
            score_out: None,
            apply,
            dry_run: !apply,
            json: true,
        }
        .run_with_context(Some(ctx), &mut buf)?,
        _ => bail!("invalid experiment kind"),
    };
    let value: Value = serde_json::from_slice(&buf).context("invalid experiment runner JSON")?;
    Ok((code, value))
}

fn parse_experiment_decision(raw: &str) -> Result<keel::proposals::ExperimentDecision> {
    match raw {
        "retire" => Ok(keel::proposals::ExperimentDecision::Retire),
        "keep" => Ok(keel::proposals::ExperimentDecision::Keep),
        _ => bail!("decision must be 'retire' or 'keep'"),
    }
}

fn run_backpass_analysis(
    config: Option<&Path>,
    dry_run: bool,
    reviewed: Option<(&str, &str)>,
) -> Result<Value> {
    let apply = reviewed.is_some() && !dry_run;
    if config.is_none() && reviewed.is_some() {
        ensure!(
            crate::discover_config()?.is_none(),
            "tracing configuration appeared since preview, replan"
        );
    }
    let (fleet, config_sha256) = match config {
        Some(path) => {
            let (fleet, source) = schema::load_with_source(path)?;
            (Some(fleet), keel::dispatch::sha256(source.as_bytes()))
        }
        None => (None, "unconfigured".into()),
    };
    if let Some((expected, _)) = reviewed {
        ensure!(
            config_sha256 == expected,
            "tracing configuration changed since preview, replan"
        );
    }
    let hygiene = fleet
        .as_ref()
        .map(|f| backpass::hygiene(f, None, None))
        .transpose()?
        .map(|(summary, details)| {
            json!({
                "summary": summary,
                "l0_candidates": details["l0_candidates"],
                "l1_index_candidates": details["l1_index_candidates"],
            })
        });
    let eval = ratchet::eval()?;
    let ratchet = ratchet::ratchet()?;
    let listing = traces::list_traces(fleet.as_ref(), 20, None);
    // Read-only hygiene remains useful with the reader offline. Never
    // authorize a write from an unavailable or unauthenticated trace store.
    ensure!(
        dry_run || listing["status"] == "ok",
        "trace reader unavailable, replan"
    );
    let rows = listing["traces"].as_array().context("missing trace list")?;
    let mut trace_ingest = ratchet::ingest_traces(
        rows,
        traces::backend(fleet.as_ref()),
        apply,
        reviewed.map(|(_, digest)| digest),
    )?;
    trace_ingest["reader_status"] = listing["status"].clone();
    Ok(json!({
        "config_sha256":config_sha256,
        "dry_run": !apply,
        "hygiene": hygiene,
        "eval": eval,
        "ratchet": ratchet,
        "trace_ingest": trace_ingest,
    }))
}

struct ParsedPlan {
    action: Action,
    preview_digest: Option<String>,
    affected_paths: Option<Vec<PathBuf>>,
    summary_override: Option<String>,
    preview: Option<Value>,
}

fn parse_action(config: Option<&Path>, request: Request, state: &Path) -> Result<ParsedPlan> {
    let params = if request.params.is_null() {
        json!({})
    } else {
        request.params
    };
    let mut preview_digest = None;
    let mut affected_paths = None;
    let mut summary_override = None;
    let mut preview = None;
    let action = match request.action_id.as_str() {
        "fleet.sync" => {
            let _: Empty = serde_json::from_value(params)?;
            let config = config_path(config)?.context("fleet sync needs --config")?;
            let digest = schema::load(&config)?.config_digest;
            let (sync_digest, paths, count) = fleet_sync::preview(&config)?;
            preview_digest = Some(sync_digest);
            affected_paths = Some(paths);
            summary_override = Some(format!("Reconcile {count} fleet paths; first 32 shown"));
            Action::FleetSync { config, digest }
        }
        "fleet.sync_preview" => {
            let params: FleetSyncPreviewParams = serde_json::from_value(params)?;
            let _ = validate_optional_host(params.host.as_deref())?;
            let _ = validate_config_dir(params.config_dir.as_deref())?;
            if let Some(provider) = params.provider.as_deref() {
                ensure!(
                    schema::quota_provider_id(provider).is_some(),
                    "unsupported quota provider"
                );
            }
            if let Some(profile_id) = params.profile_id.as_deref() {
                ensure!(
                    !profile_id.is_empty() && profile_id.len() <= 64,
                    "invalid profile_id"
                );
            }
            let config = config_path(config)?.context("fleet sync preview needs --config")?;
            let digest = schema::load(&config)?.config_digest;
            let (sync_digest, paths, count) = fleet_sync::preview(&config)?;
            preview_digest = Some(sync_digest);
            affected_paths = Some(paths);
            summary_override = Some(format!(
                "Preview {count} fleet paths for drift; first 32 shown"
            ));
            Action::FleetSyncPreview { config, digest }
        }
        "fleet.deploy_self" => {
            let params: DeployParams = serde_json::from_value(params)?;
            let config = config_path(config)?.context("fleet deploy needs --config")?;
            let digest = schema::load(&config)?.config_digest;
            let expected_binary_sha256 =
                Some(fleet_deploy::local_binary_digest(params.binary.as_deref())?);
            let action = Action::FleetDeploySelf {
                config,
                digest,
                host: params.host,
                source_repo: params.source_repo,
                install_dir: params.install_dir,
                binary: params.binary,
                from_source: params.from_source,
                expected_binary_sha256,
            };
            let deploy_preview = fleet_deploy::preview(&deploy_options(&action, false)?)?;
            let bytes = serde_json::to_vec(&deploy_preview)?;
            preview_digest = Some(component::digest(bytes.as_slice(), 1024 * 1024)?);
            preview = Some(deploy_preview);
            action
        }
        "fleet.deploy_self_release" => {
            let params: DeployReleaseParams = serde_json::from_value(params)?;
            ensure!(
                schema::valid_id(&params.host) && params.host != "all",
                "invalid target host '{}'",
                params.host
            );
            if let Some(expected) = params.sha256.as_deref() {
                ensure!(
                    expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
                    "invalid sha256 digest"
                );
            }
            let (require_sig, allowed_signers) =
                resolve_release_signature(params.signature.as_deref())?;
            let config = config_path(config)?.context("fleet release deploy needs --config")?;
            let fleet = schema::load(&config)?;
            let host_entry = fleet
                .hosts
                .get(&params.host)
                .with_context(|| format!("unknown host '{}'", params.host))?;
            let release_preview = fleet_deploy::preview_release_deploy(
                &params.host,
                &host_entry.connection,
                params.install_dir.as_deref(),
                params.binary.as_deref(),
                params.release_url.as_deref(),
                allowed_signers.as_deref(),
                None,
            )?;
            if let Some(expected) = params.sha256.as_deref() {
                ensure!(
                    release_preview
                        .expected_sha256
                        .eq_ignore_ascii_case(expected),
                    "release binary SHA-256 mismatch: expected {expected}, got {}",
                    release_preview.expected_sha256
                );
            }
            if require_sig {
                ensure!(
                    release_preview.signature_verified,
                    "release signature verification required"
                );
            }
            preview_digest = Some(release_preview.expected_sha256.clone());
            preview = Some(serde_json::to_value(&release_preview)?);
            Action::FleetDeploySelfRelease {
                config,
                digest: fleet.config_digest,
                host: params.host,
                install_dir: params.install_dir,
                binary_path: release_preview.binary_path,
                expected_sha256: release_preview.expected_sha256,
                release_url: params.release_url,
                signature_verified: release_preview.signature_verified,
            }
        }
        "host.onboard" => {
            let params: HostOnboardParams = serde_json::from_value(params)?;
            if let Some(key_line) = params.pin_host_key.as_deref() {
                keel::discover::parse_ssh_host_key_line(key_line)?;
            }
            let target_config = managed_fs::absolute(&crate::resolve_target_config(config)?)?;
            let existing = if managed_fs::regular_file(&target_config)?.is_some() {
                Some(schema::load_with_source(&target_config)?)
            } else {
                None
            };
            let existing_digest = existing.as_ref().map_or_else(
                || "missing".to_owned(),
                |(fleet, _)| fleet.config_digest.clone(),
            );
            let existing_yaml = existing.as_ref().map(|(_, src)| src.as_str());
            let rendered = keel::discover::render_fleet_addition(
                existing_yaml,
                &params.id,
                params.profile,
                &params.identity,
                &[],
            )?;
            let expected_yaml_sha256 =
                component::digest(rendered.as_bytes(), schema::MAX_CONFIG_BYTES as u64)?;
            let review = review_onboard_key(
                &params.identity,
                params.pin_host_key.as_deref(),
                params.confirm_key_rotation,
            )?;
            let key_review_digest = keel::dispatch::sha256(&serde_json::to_vec(&review)?);
            let (offer, _) = review;
            if let Some(key) = &offer {
                preview = Some(serde_json::to_value(key)?);
            }
            preview_digest = Some(expected_yaml_sha256.clone());
            Action::HostOnboard {
                config: target_config,
                existing_digest,
                id: params.id,
                profile: params.profile,
                identity: params.identity,
                pin_host_key: offer.map(|key| key.key_line),
                confirm_key_rotation: params.confirm_key_rotation,
                key_review_digest,
                expected_yaml_sha256,
            }
        }
        "housekeep.safe_reclaim" => {
            let params: HousekeepReclaimParams = serde_json::from_value(params)?;
            let _ = params.estimated_reclaimable_bytes;
            let host = validate_optional_host(params.host.as_deref())?;
            let host_filter = host.as_deref().filter(|h| *h != "all").map(str::to_owned);
            let config = config_path(config)?;
            let fleet = config.as_deref().map(schema::load).transpose()?;
            let config_digest = fleet.as_ref().map(|f| f.config_digest.clone());
            let report =
                housekeep::collect_fleet_or_host(fleet.as_ref(), host_filter.as_deref(), false)?;
            let (digest, paths, report_value) = housekeep_preview_digest(&report)?;
            preview_digest = Some(digest);
            affected_paths = Some(paths);
            preview = Some(report_value);
            summary_override = Some(format!(
                "Reclaim {} Tier 1 bytes across {}",
                report.total_estimated_reclaimable_bytes,
                host.as_deref().unwrap_or("fleet")
            ));
            Action::HousekeepSafeReclaim {
                config,
                config_digest,
                host: host_filter,
            }
        }
        "host.tune_resources" => {
            let params: TuneResourcesParams = serde_json::from_value(params)?;
            ensure!(
                schema::valid_id(&params.host) && params.host != "all",
                "invalid host id '{}'",
                params.host
            );
            let config = config_path(config)?.context("host.tune_resources needs --config")?;
            let tune_plan = housekeep::preview_tune_resources(
                &config,
                &housekeep::TuneResourcesRequest {
                    host_id: params.host,
                    cold_swap_ceiling_mb: params.cold_swap_ceiling_mb,
                    yellow_max_background_workers: params.yellow_max_background_workers,
                },
            )?;
            preview_digest = Some(tune_plan.next_config_sha256.clone());
            summary_override = Some(tune_plan.summary.clone());
            preview = Some(serde_json::to_value(&tune_plan)?);
            Action::HostTuneResources { plan: tune_plan }
        }
        "account.refresh_token" => {
            let params: AccountRefreshParams = serde_json::from_value(params)?;
            ensure!(
                schema::valid_id(&params.host) && params.host != "all",
                "invalid host id '{}'",
                params.host
            );
            let provider = schema::quota_provider_id(&params.provider)
                .context("unsupported quota provider")?
                .to_owned();
            let config_dir = validate_config_dir(params.config_dir.as_deref())?;
            let config = config_path(config)?;
            if let Some(path) = config.as_deref() {
                let fleet = schema::load(path)?;
                ensure!(
                    fleet.hosts.contains_key(&params.host),
                    "unknown host '{}'",
                    params.host
                );
            } else {
                ensure!(
                    params.host == "local",
                    "unknown host '{}' — pass --config",
                    params.host
                );
            }
            let profile_id = params
                .profile_id
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| provider.clone());
            ensure!(
                profile_id.len() <= 64 && !profile_id.bytes().any(|b| b.is_ascii_control()),
                "invalid profile_id"
            );
            Action::AccountRefreshToken {
                config,
                host: params.host,
                provider,
                config_dir,
                profile_id,
            }
        }
        "account.guided_auth" => {
            let params: AccountGuidedAuthParams = serde_json::from_value(params)?;
            ensure!(
                schema::valid_id(&params.host) && params.host != "all",
                "invalid host id '{}'",
                params.host
            );
            ensure!(
                !params.profile_id.trim().is_empty()
                    && params.profile_id.len() <= 64
                    && !params.profile_id.bytes().any(|b| b.is_ascii_control()),
                "invalid profile_id"
            );
            let config_dir = validate_config_dir(params.config_dir.as_deref())?;
            let auth_state = params
                .auth_state
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("sign_in_required")
                .to_owned();
            let instruction = accounts::guided_auth_instructions(
                &params.host,
                params.profile_id.trim(),
                &params.provider,
                &auth_state,
                config_dir.as_deref(),
            )?;
            preview = Some(serde_json::to_value(&instruction)?);
            Action::AccountGuidedAuth {
                host: params.host,
                profile_id: params.profile_id.trim().to_owned(),
                provider: instruction.provider,
                auth_state,
                config_dir,
            }
        }
        "setup.tracing" => {
            let home = sessions::home().ok();
            let explicit_cfg = config.map(managed_fs::absolute).transpose()?;
            let setup_plan =
                setup_hub::plan_tracing_action(explicit_cfg.as_deref(), home.as_deref(), params)?;
            let setup_hub::SetupHubAction::Tracing(req) = setup_plan.request else {
                bail!("unexpected setup hub action variant");
            };
            preview_digest = Some(setup_plan.expected_yaml_sha256.clone());
            summary_override = Some(setup_plan.summary.clone());
            preview = Some(json!({
                "config_path": setup_plan.config_path,
                "existing_digest": setup_plan.existing_digest,
                "expected_yaml_sha256": setup_plan.expected_yaml_sha256,
                "rendered_yaml": setup_plan.rendered_yaml,
                "warnings": setup_plan.warnings,
                "agent_previews": setup_plan.agent_previews,
            }));
            Action::SetupTracing {
                config_path: setup_plan.config_path,
                existing_digest: setup_plan.existing_digest,
                expected_yaml_sha256: setup_plan.expected_yaml_sha256,
                summary: setup_plan.summary,
                request: req,
            }
        }
        "setup.schedules" => {
            let request: setup_hub::SchedulesSetupRequest = serde_json::from_value(params)?;
            let home = sessions::home().ok();
            let explicit_cfg = config.map(managed_fs::absolute).transpose()?;
            let setup_plan =
                setup_hub::plan_schedules_setup(explicit_cfg.as_deref(), home.as_deref(), request)?;
            let setup_hub::SetupHubAction::Schedules(req) = setup_plan.request else {
                bail!("unexpected setup hub action variant");
            };
            preview_digest = Some(setup_plan.expected_yaml_sha256.clone());
            summary_override = Some(setup_plan.summary.clone());
            preview = Some(json!({
                "config_path": setup_plan.config_path,
                "existing_digest": setup_plan.existing_digest,
                "expected_yaml_sha256": setup_plan.expected_yaml_sha256,
                "rendered_yaml": setup_plan.rendered_yaml,
                "warnings": setup_plan.warnings,
                "schedule_previews": setup_plan.schedule_previews,
            }));
            Action::SetupSchedules {
                config_path: setup_plan.config_path,
                existing_digest: setup_plan.existing_digest,
                expected_yaml_sha256: setup_plan.expected_yaml_sha256,
                summary: setup_plan.summary,
                request: req,
            }
        }
        "setup.method_root" => {
            let request: setup_hub::MethodRootSetupRequest = serde_json::from_value(params)?;
            let home = sessions::home().ok();
            let explicit_cfg = config.map(managed_fs::absolute).transpose()?;
            let setup_plan = setup_hub::plan_method_root_setup(
                explicit_cfg.as_deref(),
                home.as_deref(),
                request,
            )?;
            let setup_hub::SetupHubAction::MethodRoot(req) = setup_plan.request else {
                bail!("unexpected setup hub action variant");
            };
            preview_digest = Some(setup_plan.expected_yaml_sha256.clone());
            summary_override = Some(setup_plan.summary.clone());
            preview = Some(json!({
                "config_path": setup_plan.config_path,
                "existing_digest": setup_plan.existing_digest,
                "expected_yaml_sha256": setup_plan.expected_yaml_sha256,
                "rendered_yaml": setup_plan.rendered_yaml,
                "warnings": setup_plan.warnings,
            }));
            Action::SetupMethodRoot {
                config_path: setup_plan.config_path,
                existing_digest: setup_plan.existing_digest,
                expected_yaml_sha256: setup_plan.expected_yaml_sha256,
                summary: setup_plan.summary,
                request: req,
            }
        }
        "setup.method_pack" => {
            let (plan, details) = method_pack::plan(config, serde_json::from_value(params)?)?;
            preview_digest = Some(plan.digest.clone());
            preview = Some(details);
            Action::SetupMethodPack { plan }
        }
        "retro.pin_trace" => {
            let params: ratchet::PinTraceParams = serde_json::from_value(params)
                .map_err(|_| anyhow::anyhow!("invalid retro.pin_trace parameters"))?;
            let fleet = config_path(config)?
                .as_deref()
                .map(schema::load)
                .transpose()?;
            let pin = ratchet::pin_trace(fleet.as_ref(), params)?;
            preview = Some(pin.record(false)?);
            Action::RetroPinTrace { pin }
        }
        "retro.run" | "backpass.run" => {
            let params: BackpassRunParams = serde_json::from_value(params)?;
            let config = config_path(config)?;
            let dry_run = params.dry_run.unwrap_or(false);
            let analysis = run_backpass_analysis(config.as_deref(), dry_run, None)?;
            let config_sha256 = analysis["config_sha256"]
                .as_str()
                .context("missing configuration digest")?
                .to_owned();
            preview_digest = Some(
                analysis["trace_ingest"]["batch_sha256"]
                    .as_str()
                    .context("missing findings digest")?
                    .to_owned(),
            );
            preview = Some(analysis);
            Action::BackpassRun {
                config,
                config_sha256,
                dry_run,
            }
        }
        "security.scan" => {
            let _: Empty = serde_json::from_value(params)
                .map_err(|_| anyhow::anyhow!("security.scan takes no parameters"))?;
            let (report, digest) = security::scan_preview(config)?;
            preview_digest = Some(digest);
            preview = Some(report);
            Action::SecurityScan
        }
        "security.bootstrap" => {
            let SensorParams { sensor } = serde_json::from_value(params)
                .map_err(|_| anyhow::anyhow!("expected a sensor ID"))?;
            let recipe = security::bootstrap(&sensor)?;
            preview_digest = Some(security::digest(&recipe)?);
            preview = Some(recipe);
            Action::SecurityBootstrap { sensor }
        }
        "security.watchdog" => {
            let request: security::WatchdogRequest = serde_json::from_value(params)
                .map_err(|_| anyhow::anyhow!("invalid watchdog parameters"))?;
            let plan = request.plan()?;
            affected_paths = Some(plan.paths());
            preview_digest = Some(plan.digest()?);
            preview = Some(serde_json::to_value(plan)?);
            Action::SecurityWatchdog { request }
        }
        "tracing.canary" => {
            let _: Empty = serde_json::from_value(params)?;
            Action::TracingCanary {
                config: config_path(config)?.context("tracing canary needs --config")?,
            }
        }
        "component.check_pins" => {
            let params: CheckParams = serde_json::from_value(params)?;
            let lock = params
                .lock
                .map(|path| -> Result<PathBuf> {
                    let path = managed_fs::absolute(&path)?;
                    managed_fs::regular_file(&path)?.context("component lockfile missing")?;
                    Ok(path)
                })
                .transpose()?;
            Action::ComponentCheckPins {
                config: config_path(config)?,
                lock,
            }
        }
        "inspect.clean_preview" => {
            let params: InspectCleanParams = serde_json::from_value(params)?;
            let host = validate_optional_host(params.host.as_deref())?;
            ensure!(
                host.as_deref() != Some("all"),
                "inspect.clean_preview targets one host at a time"
            );
            let host = host.filter(|h| h != "local");
            let resolved = config_path(config)?;
            let (digest, paths) = inspect_preview(resolved.as_deref(), host.as_deref())?;
            preview_digest = Some(digest);
            affected_paths = Some(paths);
            Action::InspectCleanPreview {
                config: resolved,
                host,
            }
        }
        "inspect.clean" => {
            let params: InspectCleanParams = serde_json::from_value(params)?;
            let host = validate_optional_host(params.host.as_deref())?;
            ensure!(
                host.as_deref() != Some("all"),
                "inspect.clean targets one host at a time"
            );
            let host = host.filter(|h| h != "local");
            let resolved = config_path(config)?;
            let (digest, paths) = inspect_preview(resolved.as_deref(), host.as_deref())?;
            preview_digest = Some(digest);
            affected_paths = Some(paths);
            Action::InspectClean {
                config: resolved,
                host,
            }
        }
        "retro.dataset" | "backpass.dataset" => {
            let _: Empty = serde_json::from_value(params)?;
            let report = ratchet::eval_dataset(None, None)?;
            let expected_sha256 = report["sha256"]
                .as_str()
                .context("missing eval digest")?
                .to_owned();
            preview = Some(report);
            Action::BackpassDataset {
                expected_sha256,
                out_dir: state.join("datasets").join(jobs::new_id()?),
            }
        }
        "project.evaluate" => {
            let params: ProjectParams = serde_json::from_value(params)?;
            ensure!(jobs::valid_slug(&params.project), "invalid project slug");
            let project = workspace_project(&params.project)?;
            Action::ProjectEvaluate {
                project,
                slug: params.project,
                agent: params.agent,
            }
        }
        "fleet.init" => {
            let params: FleetInitParams = serde_json::from_value(params)?;
            let profile = params.profile.unwrap_or(init::Profile::Laptop);
            let (path, limits, yaml) = init::preview_user_config(profile)?;
            let expected_yaml_sha256 =
                component::digest(yaml.as_bytes(), schema::MAX_CONFIG_BYTES as u64)?;
            preview_digest = Some(expected_yaml_sha256.clone());
            affected_paths = Some(vec![path.clone()]);
            summary_override = Some(format!(
                "Create user fleet config ({}, up to {} workers)",
                profile.fleet_shape().1,
                limits.max_concurrent_workers
            ));
            preview = Some(json!({
                "profile": profile.fleet_shape().1,
                "path": path,
                "resources": init::planned_resources(&limits),
                "rendered_yaml": yaml,
            }));
            Action::FleetInit {
                profile,
                path,
                expected_yaml_sha256,
            }
        }
        "catalog.init" => {
            let params: CatalogInitParams = serde_json::from_value(params)?;
            ensure!(jobs::valid_slug(&params.project), "invalid project slug");
            if let Some(ref lifecycle) = params.lifecycle {
                ensure!(
                    matches!(lifecycle.as_str(), "production" | "experimental"),
                    "Studio catalog.init supports repo-local lifecycles (production or experimental); use `keel catalog init --estate-dir` for forks or references"
                );
            }
            let project = workspace_project(&params.project)?;
            ensure!(
                managed_fs::regular_file(&project.join("catalog-info.yaml"))?.is_none()
                    && managed_fs::regular_file(&project.join("catalog-info.yml"))?.is_none(),
                "catalog descriptor already exists in {}",
                params.project
            );
            let planned = catalog::plan_catalog_init(
                &project,
                params.system.as_deref(),
                params.lifecycle.as_deref(),
            )?;
            ensure!(
                !planned.estate_override,
                "repository has an upstream remote and requires an estate override; run `keel catalog init --repo {} --estate-dir <dir>`",
                project.display()
            );
            let expected_yaml_sha256 = component::digest(planned.yaml.as_bytes(), 64 * 1024)?;
            let target = project.join("catalog-info.yaml");
            preview_digest = Some(expected_yaml_sha256.clone());
            affected_paths = Some(vec![target.clone()]);
            summary_override = Some(format!("Create catalog-info.yaml for {}", params.project));
            preview = Some(json!({
                "project": params.project,
                "path": target,
                "stack": planned.stack,
                "ci_present": planned.ci_present,
                "estate_override": planned.estate_override,
                "rendered_yaml": planned.yaml,
            }));
            Action::CatalogInit {
                project,
                slug: params.project,
                system: params.system,
                lifecycle: params.lifecycle,
                expected_yaml_sha256,
            }
        }
        "tracing.auth_init" => {
            let params: TracingAuthInitParams = serde_json::from_value(params)?;
            let config =
                config_path(config)?.context("tracing.auth_init requires a fleet config")?;
            let username = params.username.unwrap_or_else(|| "keel-reader".to_owned());
            let provision = params.provision.unwrap_or(true);
            let planned = traces::preview_auth_init(&config, &username, provision)?;
            let digest_bytes = serde_json::to_vec(&planned)?;
            preview_digest = Some(component::digest(digest_bytes.as_slice(), 64 * 1024)?);
            if let Some(cred_path) = planned["credentials_path"].as_str() {
                affected_paths = Some(vec![PathBuf::from(cred_path)]);
            }
            summary_override = Some(format!("Set up MLflow trace sign-in for {username}"));
            preview = Some(planned);
            Action::TracingAuthInit {
                config,
                username,
                provision,
            }
        }
        "job.dispatch" => {
            control::read(state)?.ensure_dispatch_allowed()?;
            let params: DispatchParams = serde_json::from_value(params)?;
            keel::local_file::reject_secrets(&params.prompt)?;
            if let Some(host) = &params.host {
                keel::local_file::reject_secrets(host)?;
            }
            if let Some(repo) = &params.repo {
                keel::local_file::reject_secrets(repo)?;
            }
            if let Some(placement) = &params.placement {
                ensure!(
                    placement.strategy == "auto",
                    "placement.strategy must be 'auto'"
                );
                for tag in &placement.tags {
                    keel::local_file::reject_secrets(tag)?;
                }
            }
            ensure!(
                !(params.host.is_some() && params.placement.is_some()),
                "host and placement are mutually exclusive"
            );

            let agent_name = match params.agent {
                jobs::Agent::Codex => "codex",
                jobs::Agent::Claude => "claude",
            };
            let agent_label = match params.agent {
                jobs::Agent::Codex => "Codex",
                jobs::Agent::Claude => "Claude",
            };

            if params.host.is_none() && params.placement.is_none() {
                let cwd = params
                    .cwd
                    .context("cwd is required for local job.dispatch without placement")?;
                let repo_url = params
                    .repo
                    .as_deref()
                    .map(remote_dispatch::validate_clone_url)
                    .transpose()?
                    .map(|v| v.clone_url);
                Action::JobDispatch {
                    config: config_path(config)?,
                    agent: params.agent,
                    cwd: managed_fs::absolute(&cwd)?,
                    prompt: params.prompt,
                    profile_config_dir: params
                        .profile_config_dir
                        .map(|p| managed_fs::absolute(&p))
                        .transpose()?,
                    target_host: None,
                    remote_identity: None,
                    repo_url,
                    placement_tags: Vec::new(),
                    require_repo: false,
                    clone_plan: None,
                    config_digest: None,
                }
            } else {
                let cfg_path = config_path(config)?
                    .context("remote or placement job.dispatch requires a fleet config")?;
                let fleet = schema::load(&cfg_path)?;
                let transport = SystemRemoteTransport {
                    state,
                    fleet: &fleet,
                };
                let now_ms = now_epoch_ms()?;
                let local_stop = Some(control::read(state)?.blocks_new_dispatch());

                if let Some(placement_spec) = params.placement {
                    let require_repo = params.repo.is_some();
                    let req = placement::PlacementRequest {
                        tags: placement_spec.tags.clone(),
                        require_repo,
                        max_age_ms: placement::PREVIEW_MAX_AGE_MS,
                    };
                    let resolved = remote_dispatch::resolve_placement_plan(
                        &transport,
                        &fleet,
                        agent_name,
                        &req,
                        params.repo.as_deref(),
                        local_stop,
                        now_ms,
                    )?;
                    let model = &fleet.hosts[&resolved.host_id];
                    let remote_identity = match &model.connection {
                        schema::Connection::Local {} => None,
                        schema::Connection::Ssh { identity } => Some(identity.clone()),
                    };
                    let repo_url = params
                        .repo
                        .as_deref()
                        .map(remote_dispatch::validate_clone_url)
                        .transpose()?
                        .map(|v| v.clone_url);
                    let folder_name = params
                        .repo
                        .as_deref()
                        .and_then(placement::normalize_remote_url)
                        .and_then(|id| id.safe_folder_name().map(str::to_owned))
                        .unwrap_or_else(|| "repository".to_owned());
                    let summary_text = resolved.clone_plan.as_ref().map_or_else(
                        || {
                            format!(
                                "Start {agent_label} on {} in {}",
                                resolved.host_id, resolved.cwd
                            )
                        },
                        |cp| cp.summary(agent_label, &folder_name),
                    );
                    let preview_val = json!({
                        "strategy": "auto",
                        "host": resolved.host_id,
                        "cwd": resolved.cwd,
                        "repo_identity": resolved.repo_identity,
                        "clone_plan": resolved.clone_plan,
                        "branch_notice": resolved.clone_plan.as_ref().map(|c| c.branch_notice.clone()),
                        "exclusions": resolved.decision.exclusions,
                        "requested_tags": resolved.decision.requested_tags,
                        "tag_matches": resolved.decision.tag_matches,
                        "config_digest": resolved.config_digest,
                    });
                    let digest_bytes = serde_json::to_vec(&preview_val)?;
                    preview_digest = Some(component::digest(digest_bytes.as_slice(), 64 * 1024)?);
                    summary_override = Some(summary_text);
                    preview = Some(preview_val);
                    let cwd_path = if remote_identity.is_some() {
                        PathBuf::from(&resolved.cwd)
                    } else {
                        managed_fs::absolute(Path::new(&resolved.cwd))?
                    };
                    Action::JobDispatch {
                        config: Some(cfg_path),
                        agent: params.agent,
                        cwd: cwd_path,
                        prompt: params.prompt,
                        profile_config_dir: params.profile_config_dir,
                        target_host: Some(resolved.host_id),
                        remote_identity,
                        repo_url,
                        placement_tags: placement_spec.tags,
                        require_repo,
                        clone_plan: resolved.clone_plan,
                        config_digest: Some(resolved.config_digest),
                    }
                } else {
                    let host_id = params.host.context("missing host")?;
                    let model = fleet
                        .hosts
                        .get(&host_id)
                        .with_context(|| format!("unknown host '{host_id}'"))?;
                    let remote_identity = match &model.connection {
                        schema::Connection::Local {} => None,
                        schema::Connection::Ssh { identity } => Some(identity.clone()),
                    };
                    let (cwd_str, repo_url, clone_plan, repo_identity) = if let Some(raw_repo) =
                        params.repo.as_deref()
                    {
                        let validated = remote_dispatch::validate_clone_url(raw_repo)?;
                        let scan = remote_dispatch::RemoteTransport::scan_repo(
                            &transport,
                            &host_id,
                            remote_identity.as_deref(),
                            &model.workspace_roots,
                            &validated.identity,
                        );
                        match scan {
                            remote_dispatch::RemoteRepoScan::Present { path, .. } => (
                                path,
                                Some(validated.clone_url),
                                None,
                                Some(validated.identity.as_str().to_owned()),
                            ),
                            remote_dispatch::RemoteRepoScan::Absent { clone_path, .. } => {
                                let target = remote_dispatch::resolve_clone_target(
                                    &model.workspace_roots,
                                    &validated.identity,
                                )?;
                                ensure!(
                                    target.path == clone_path,
                                    "host {host_id} clone target mismatch"
                                );
                                (
                                    target.path.clone(),
                                    Some(validated.clone_url.clone()),
                                    Some(remote_dispatch::ClonePlan::new(
                                        &host_id, &validated, &target,
                                    )),
                                    Some(validated.identity.as_str().to_owned()),
                                )
                            }
                            remote_dispatch::RemoteRepoScan::ClonePathTaken { path } => {
                                bail!("clone_path_taken: {path} already exists on {host_id}")
                            }
                            remote_dispatch::RemoteRepoScan::NotChecked { reason }
                            | remote_dispatch::RemoteRepoScan::Unreachable { reason }
                            | remote_dispatch::RemoteRepoScan::Unsupported { reason } => {
                                bail!("repo_not_checked on {host_id}: {reason}")
                            }
                        }
                    } else {
                        let cwd = params
                            .cwd
                            .context("cwd or repo is required for job.dispatch")?;
                        let text = cwd.to_str().context("invalid cwd")?;
                        ensure!(
                            workspace_roots::valid_root_entry(text),
                            "cwd must be an absolute or ~/ path without parent traversal"
                        );
                        if !model.workspace_roots.is_empty() {
                            remote_dispatch::validate_contained_path(&model.workspace_roots, text)?;
                        }
                        (text.to_owned(), None, None, None)
                    };
                    let folder_name = repo_identity
                        .as_deref()
                        .and_then(|id| id.rsplit('/').next())
                        .unwrap_or("repository");
                    let summary_text = clone_plan.as_ref().map_or_else(
                        || format!("Start {agent_label} on {host_id} in {cwd_str}"),
                        |cp| cp.summary(agent_label, folder_name),
                    );
                    let preview_val = json!({
                        "strategy": "host",
                        "host": host_id,
                        "cwd": cwd_str,
                        "repo_identity": repo_identity,
                        "clone_plan": clone_plan,
                        "branch_notice": clone_plan.as_ref().map(|c| c.branch_notice.clone()),
                        "config_digest": fleet.config_digest,
                    });
                    let digest_bytes = serde_json::to_vec(&preview_val)?;
                    preview_digest = Some(component::digest(digest_bytes.as_slice(), 64 * 1024)?);
                    summary_override = Some(summary_text);
                    preview = Some(preview_val);
                    let cwd_path = if remote_identity.is_some() {
                        PathBuf::from(&cwd_str)
                    } else {
                        managed_fs::absolute(Path::new(&cwd_str))?
                    };
                    Action::JobDispatch {
                        config: Some(cfg_path),
                        agent: params.agent,
                        cwd: cwd_path,
                        prompt: params.prompt,
                        profile_config_dir: params.profile_config_dir,
                        target_host: Some(host_id),
                        remote_identity,
                        repo_url,
                        placement_tags: Vec::new(),
                        require_repo: params.repo.is_some(),
                        clone_plan,
                        config_digest: Some(fleet.config_digest),
                    }
                }
            }
        }
        "benchmark.prepare" => {
            let params: BenchmarkPrepareParams = serde_json::from_value(params)?;
            keel::local_file::reject_secrets(&params.model)?;
            ensure!(
                keel::benchmark::label(&params.model),
                "invalid model identifier"
            );
            if let Some(ref base) = params.against {
                keel::local_file::reject_secrets(base)?;
                ensure!(keel::benchmark::label(base), "invalid baseline identifier");
            }
            if let Some(ref h) = params.harness {
                ensure!(
                    keel::benchmark::harness::HarnessKind::parse(h).is_some(),
                    "unsupported harness"
                );
            }
            let thorough = params.thorough.unwrap_or(false);
            let profile = if thorough {
                keel::benchmark::verdict::Profile::Thorough
            } else {
                keel::benchmark::verdict::Profile::Quick
            };
            let lim = profile.limits();
            preview = Some(json!({
                "model": params.model,
                "against": params.against,
                "harness": params.harness,
                "profile": profile.as_str(),
                "max_tasks": lim.max_tasks,
                "model_calls": 0,
                "checking_deadline_seconds": 120,
            }));
            summary_override = Some(format!(
                "Check local benchmark tasks for {} ({}, no model calls)",
                params.model,
                profile.as_str()
            ));
            Action::BenchmarkPrepare {
                model: params.model,
                against: params.against,
                harness: params.harness,
                thorough,
            }
        }
        "benchmark.run" => {
            let params: BenchmarkRunParams = serde_json::from_value(params)?;
            ensure!(
                !params.suite_id.is_empty()
                    && params.suite_id.len() <= 64
                    && params
                        .suite_id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
                "invalid suite_id"
            );
            ensure!(
                params.plan_sha256.len() == 64
                    && params
                        .plan_sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "invalid plan_sha256"
            );
            let suite_path = state
                .join("benchmark-suites")
                .join(format!("{}.json", params.suite_id));
            managed_fs::regular_file(&suite_path)?.context("prepared benchmark suite not found")?;
            let deadline_seconds = params.deadline_seconds.unwrap_or(450).clamp(1, 7200);
            preview_digest = Some(params.plan_sha256.clone());
            affected_paths = Some(vec![suite_path.clone()]);
            preview = Some(json!({
                "suite_id": params.suite_id,
                "plan_sha256": params.plan_sha256,
                "deadline_seconds": deadline_seconds,
            }));
            summary_override = Some(format!(
                "Run personal model benchmark {} (plan {})",
                params.suite_id,
                &params.plan_sha256[..12]
            ));
            Action::BenchmarkRun {
                suite_id: params.suite_id,
                suite_path,
                plan_sha256: params.plan_sha256,
                deadline_seconds,
            }
        }
        "experiment.run" => {
            let params: ExperimentRunParams = serde_json::from_value(params)?;
            ensure!(
                matches!(params.kind.as_str(), "experiment" | "benchmark"),
                "kind must be 'experiment' or 'benchmark'"
            );
            let path = validate_experiment_path(&params.path, state, true)?;
            let out = params
                .out
                .as_deref()
                .map(|raw| validate_experiment_path(raw, state, false))
                .transpose()?;
            let ctx =
                crate::experiment_context_for(state.to_path_buf(), config.map(Path::to_path_buf))?;
            ensure_experiment_ready(&ctx)?;
            let stored_config = config.map(managed_fs::absolute).transpose()?;
            let (_, preview_val) =
                run_experiment_command(&params.kind, &path, out.as_deref(), false, &ctx)?;
            let plan_sha256 = preview_val["plan_sha256"]
                .as_str()
                .context("missing experiment plan_sha256")?
                .to_owned();
            preview_digest = Some(plan_sha256.clone());
            affected_paths = Some(
                std::iter::once(path.clone())
                    .chain(out.iter().cloned())
                    .collect(),
            );
            summary_override = Some(format!(
                "Run paired {} ({} attempts, ceiling {} microdollars)",
                params.kind,
                preview_val["attempts"].as_u64().unwrap_or(0),
                preview_val["max_microdollars"].as_u64().unwrap_or(0)
            ));
            preview = Some(preview_val);
            Action::ExperimentRun {
                config: stored_config,
                kind: params.kind,
                path,
                out,
                plan_sha256,
            }
        }
        "experiment.propose" => {
            let params: ExperimentProposeParams = serde_json::from_value(params)?;
            let decision = parse_experiment_decision(&params.decision)?;
            ensure!(
                matches!(params.kind.as_str(), "suite" | "case"),
                "kind must be 'suite' or 'case'"
            );
            keel::local_file::reject_secrets(&params.component_id)?;
            ensure!(
                !params.component_id.is_empty() && params.component_id.len() <= 64,
                "invalid component_id"
            );
            let target_path = validate_experiment_path(&params.target_path, state, true)?;
            let results_path = validate_experiment_path(&params.results_path, state, true)?;
            let l0_lines_saved = params.l0_lines_saved.unwrap_or(0);
            let evidence = if params.kind == "suite" {
                keel::proposals::ExperimentEvidence::Suite {
                    suite_path: &target_path,
                    results_path: &results_path,
                }
            } else {
                keel::proposals::ExperimentEvidence::Case {
                    case_path: &target_path,
                    score_path: &results_path,
                }
            };
            let proposal_preview = keel::proposals::create_experiment_proposal(
                &state.join("proposals"),
                None,
                decision,
                &params.component_id,
                evidence,
                l0_lines_saved,
                false,
            )?;
            ensure!(
                proposal_preview["status"] != "withheld",
                "{}",
                proposal_preview["reason"]
                    .as_str()
                    .unwrap_or("experiment evidence does not support proposal")
            );
            preview_digest = proposal_preview["id"].as_str().map(str::to_owned);
            affected_paths = Some(vec![state.join("proposals")]);
            summary_override = Some(format!(
                "{} {} from scored {} evidence",
                if params.decision == "retire" {
                    "Propose retirement of"
                } else {
                    "Propose keeping"
                },
                params.component_id,
                params.kind
            ));
            preview = Some(proposal_preview);
            Action::ExperimentPropose {
                decision: params.decision,
                component_id: params.component_id,
                kind: params.kind,
                target_path,
                results_path,
                l0_lines_saved,
            }
        }
        "mcp.proposal_decide" => {
            let params: McpProposalDecideParams = serde_json::from_value(params)?;
            let found = crate::mcp_write::pending_proposal(state, &params.proposal_id)?;
            preview_digest = found["digest"].as_str().map(str::to_owned);
            affected_paths = Some(vec![
                state
                    .join("mcp-proposals")
                    .join(format!("{}.json", params.proposal_id)),
            ]);
            summary_override = Some(format!(
                "{} MCP proposal {}",
                if params.approve { "Approve" } else { "Dismiss" },
                &params.proposal_id[..12]
            ));
            preview = Some(json!({
                "proposal": found,
                "approve": params.approve,
                "auto_applied": false,
            }));
            Action::McpProposalDecide {
                proposal_id: params.proposal_id,
                approve: params.approve,
            }
        }
        "notifications.test" => {
            let params: NotificationsTestParams = serde_json::from_value(params)?;
            let severity = params
                .severity
                .as_deref()
                .map(crate::notify_cli::parse_severity)
                .transpose()?
                .unwrap_or(keel::notifications::NotificationSeverity::Info);
            let cfg_path = config_path(config)?;
            let fleet = cfg_path.as_deref().map(schema::load).transpose()?;
            let (event, targets, _) = crate::notify_cli::test_preview(
                fleet.as_ref(),
                params.channel.as_deref(),
                severity,
                crate::notify_cli::allow_local_http_env(),
            )?;
            let preview_val = json!({
                "event": event,
                "channels": targets,
            });
            preview_digest = Some(component::digest(
                serde_json::to_string(&preview_val)?.as_bytes(),
                64 * 1024,
            )?);
            summary_override = Some(format!("Send test notification ({})", severity.as_str()));
            preview = Some(preview_val);
            Action::NotificationsTest {
                config: cfg_path,
                channel: params.channel,
                severity,
            }
        }
        "notifications.configure" => {
            let params: NotificationsConfigureParams = serde_json::from_value(params)?;
            params.notifications.validate()?;
            let cfg_path = config_path(config)?
                .context("fleet config is required; run `keel init --write` first")?;
            let existing_raw = keel::local_file::read_text(&cfg_path, schema::MAX_CONFIG_BYTES)?;
            let (existing_fleet, mut doc) = schema::parse_document(&existing_raw)?;
            let map = doc
                .as_mapping_mut()
                .context("fleet config root must be a YAML mapping")?;
            map.insert(
                serde_yaml_ng::Value::String("notifications".into()),
                serde_yaml_ng::to_value(&params.notifications)?,
            );
            let rendered_yaml = serde_yaml_ng::to_string(&doc)?;
            schema::parse(&rendered_yaml)?;
            let expected_yaml_sha256 =
                component::digest(rendered_yaml.as_bytes(), schema::MAX_CONFIG_BYTES as u64)?;
            preview_digest = Some(expected_yaml_sha256.clone());
            affected_paths = Some(vec![cfg_path.clone()]);
            summary_override = Some("Save outbound notification settings".into());
            preview = Some(json!({
                "config_path": cfg_path,
                "existing_digest": existing_fleet.config_digest,
                "expected_yaml_sha256": expected_yaml_sha256,
                "rendered_yaml": rendered_yaml,
            }));
            Action::NotificationsConfigure {
                config_path: cfg_path,
                existing_digest: existing_fleet.config_digest,
                expected_yaml_sha256,
                notifications: params.notifications,
            }
        }
        _ => bail!("unknown action_id"),
    };
    match &action {
        Action::BackpassDataset {
            out_dir,
            expected_sha256,
        } => jobs::validate_kind(
            &jobs::Kind::BackpassDataset {
                out_dir: out_dir.clone(),
                expected_sha256: expected_sha256.clone(),
            },
            state,
        )?,
        Action::ProjectEvaluate {
            project,
            slug,
            agent: Some(agent),
        } => jobs::validate_kind(
            &jobs::Kind::ProjectEval {
                project: project.clone(),
                slug: slug.clone(),
                agent: *agent,
            },
            state,
        )?,
        Action::ProjectEvaluate {
            project,
            slug,
            agent: None,
        } => {
            jobs::validate_kind(
                &jobs::Kind::ProjectEval {
                    project: project.clone(),
                    slug: slug.clone(),
                    agent: jobs::Agent::Codex,
                },
                state,
            )?;
        }
        Action::JobDispatch {
            agent,
            cwd,
            prompt,
            profile_config_dir,
            remote_identity,
            ..
        } => jobs::validate_kind(
            &jobs::Kind::WorkerDispatch {
                agent: *agent,
                cwd: cwd.clone(),
                prompt: prompt.clone(),
                profile_config_dir: profile_config_dir.clone(),
                remote_identity: remote_identity.clone(),
            },
            state,
        )?,
        _ => {}
    }
    Ok(ParsedPlan {
        action,
        preview_digest,
        affected_paths,
        summary_override,
        preview,
    })
}

fn summary(action: &Action) -> (&'static str, &'static str) {
    match action {
        Action::FleetSync { .. } => (
            "Reconcile declared fleet drift",
            "Declared profiles and managed Spotlight markers on fleet hosts",
        ),
        Action::FleetSyncPreview { .. } => (
            "Preview declared fleet drift",
            "Read-only comparison of declared profiles and markers",
        ),
        Action::FleetDeploySelf { .. } => (
            "Deploy Keel across fleet",
            "Selected fleet hosts receive a verified binary",
        ),
        Action::FleetDeploySelfRelease { .. } => (
            "Deploy verified release binary to host",
            "Target host receives a SHA-256 verified Keel release binary with .bak rollback",
        ),
        Action::HostOnboard { .. } => (
            "Onboard host into fleet manifest",
            "Writes fleet YAML and Keel-isolated known_hosts if confirmed",
        ),
        Action::HousekeepSafeReclaim { .. } => (
            "Safe Tier 1 housekeeping reclaim",
            "Removes allowlisted regenerable caches, broken/clean worktrees, and missing Codex project entries",
        ),
        Action::HostTuneResources { .. } => (
            "Tune host resource policy",
            "Updates cold_swap_ceiling_mb and yellow_max_background_workers in fleet.yaml with backup",
        ),
        Action::AccountRefreshToken { .. } => (
            "Refresh account quota and OAuth token",
            "Runs a non-interactive provider quota refresh on target host without returning tokens",
        ),
        Action::AccountGuidedAuth { .. } => (
            "Generate interactive sign-in instructions",
            "Read-only operator steps and command hint for interactive auth or keychain unlock",
        ),
        Action::SetupTracing { .. } => (
            "Configure fleet tracing topology",
            "Writes topology.tracing in fleet.yaml with atomic backup",
        ),
        Action::SetupSchedules { .. } => (
            "Configure fleet maintenance schedules",
            "Writes schedules in fleet.yaml with atomic backup",
        ),
        Action::SetupMethodRoot { .. } => (
            "Configure method root and skill paths",
            "Writes method.kit_root and method.skill_roots in fleet.yaml with atomic backup",
        ),
        Action::SetupMethodPack { .. } => (
            "Save Method pack selection",
            "Writes the Method pack manifest beside the fleet config with atomic backup",
        ),
        Action::RetroPinTrace { .. } => (
            "Pin a trace for evaluation",
            "Appends at most one sanitized finding to .keel/frozen-findings.jsonl",
        ),
        Action::BackpassRun { dry_run: true, .. } => (
            "Preview Retro skill hygiene and trace analysis",
            "Read-only skill health and trace finding preview",
        ),
        Action::BackpassRun { dry_run: false, .. } => (
            "Run Retro analysis and record trace findings",
            "Evaluates skill hygiene and appends new trace findings to .keel/frozen-findings.jsonl",
        ),
        Action::SecurityScan => (
            "Review local security posture",
            "Read-only checks on this machine",
        ),
        Action::SecurityBootstrap { .. } => (
            "Preview the sensor recipe and verify prerequisites",
            security::BOOTSTRAP_DESCRIPTION,
        ),
        Action::SecurityWatchdog { .. } => (
            "Update the local security watchdog",
            "Changes only Keel-owned user schedules for the next login",
        ),
        Action::TracingCanary { .. } => (
            "Send one tracing canary",
            "Configured tracing endpoint receives one batch",
        ),
        Action::ComponentCheckPins { .. } => {
            ("Check local prerequisites", "Read-only local checks")
        }
        Action::InspectCleanPreview { .. } => (
            "Preview managed cleanup",
            "Read-only managed path inventory",
        ),
        Action::InspectClean { .. } => (
            "Clean Keel-managed findings",
            "Only paths in the inspector's managed cleanup plan",
        ),
        Action::BackpassDataset { .. } => (
            "Export frozen eval cases",
            "Writes minimized findings to eval.jsonl in a new dataset directory",
        ),
        Action::ProjectEvaluate { .. } => (
            "Evaluate workspace project",
            "Reads one workspace project; writes one eval cache",
        ),
        Action::FleetInit { .. } => (
            "Create user fleet configuration",
            "Creates one new 0600 fleet.yaml in your user config directory; refuses to overwrite existing files",
        ),
        Action::CatalogInit { .. } => (
            "Create repository catalog entry",
            "Creates one new catalog-info.yaml in the selected workspace repository; refuses to overwrite existing files",
        ),
        Action::TracingAuthInit { .. } => (
            "Set up trace reader sign-in",
            "Preflights local credentials path permissions and writes 0600 reader credentials only when server env credentials are set",
        ),
        Action::JobDispatch { .. } => (
            "Dispatch headless worker",
            "Worker may edit the selected workspace directory",
        ),
        Action::ExperimentRun { .. } => (
            "Run paired experiment",
            "Runs isolated detached worktrees within pinned spend and timeout ceilings",
        ),
        Action::BenchmarkPrepare { .. } => (
            "Check local benchmark tasks",
            "Runs repository tests in a scratch directory with zero model calls",
        ),
        Action::BenchmarkRun { .. } => (
            "Run personal model benchmark",
            "Starts a bounded detached benchmark job using the pinned plan digest",
        ),
        Action::ExperimentPropose { .. } => (
            "Propose skill update",
            "Writes one pending proposal under ~/.keel/proposals without deleting skills or rules",
        ),
        Action::McpProposalDecide { .. } => (
            "Review MCP proposal",
            "Transitions one pending MCP proposal status without auto-applying changes",
        ),
        Action::NotificationsTest { .. } => (
            "Send test notification",
            "Sends one synthetic test event to selected configured notification channels",
        ),
        Action::NotificationsConfigure { .. } => (
            "Save notification settings",
            "Updates notifications block in fleet.yaml with atomic backup; env-var-only secrets",
        ),
    }
}

fn command_preview(action: &Action) -> String {
    match action {
        Action::FleetSync { config, .. } => format!(
            "keel fleet sync --config {} --apply --json",
            process::shell_word(&config.to_string_lossy())
        ),
        Action::FleetSyncPreview { config, .. } => format!(
            "keel fleet sync --config {} --dry-run --json",
            process::shell_word(&config.to_string_lossy())
        ),
        Action::FleetDeploySelf {
            config,
            host,
            source_repo,
            install_dir,
            binary,
            from_source,
            ..
        } => format!(
            "keel fleet deploy-self --config {} {}{}{}{}{}--apply --json",
            process::shell_word(&config.to_string_lossy()),
            host.as_ref().map_or(String::new(), |id| format!(
                "--host {} ",
                process::shell_word(id)
            )),
            source_repo.as_ref().map_or(String::new(), |p| format!(
                "--source-repo {} ",
                process::shell_word(&p.to_string_lossy())
            )),
            install_dir.as_ref().map_or(String::new(), |p| format!(
                "--install-dir {} ",
                process::shell_word(&p.to_string_lossy())
            )),
            binary.as_ref().map_or(String::new(), |p| format!(
                "--binary {} ",
                process::shell_word(&p.to_string_lossy())
            )),
            if *from_source { "--from-source " } else { "" },
        ),
        Action::FleetDeploySelfRelease {
            config,
            host,
            install_dir,
            binary_path,
            release_url,
            expected_sha256,
            ..
        } => format!(
            "keel fleet deploy-self --config {} --host {} {}--binary {} --sha256 {} {}--apply --json",
            process::shell_word(&config.to_string_lossy()),
            process::shell_word(host),
            install_dir.as_ref().map_or(String::new(), |p| format!(
                "--install-dir {} ",
                process::shell_word(&p.to_string_lossy())
            )),
            process::shell_word(&binary_path.to_string_lossy()),
            process::shell_word(expected_sha256),
            release_url.as_deref().map_or(String::new(), |url| format!(
                "--release-url {} ",
                process::shell_word(url)
            )),
        ),
        Action::HousekeepSafeReclaim { config, host, .. } => format!(
            "keel housekeep {}{}--tier safe --apply --json",
            config.as_ref().map_or(String::new(), |p| format!(
                "--config {} ",
                process::shell_word(&p.to_string_lossy())
            )),
            host.as_deref()
                .map_or("--all-hosts ".to_owned(), |id| format!(
                    "--host {} ",
                    process::shell_word(id)
                )),
        ),
        Action::HostTuneResources { plan } => format!(
            "# atomic update {} for host {} (cold_swap_ceiling_mb={:?}, yellow_max_background_workers={})",
            process::shell_word(&plan.config_path.to_string_lossy()),
            process::shell_word(&plan.host_id),
            plan.after_cold_swap_ceiling_mb,
            plan.after_yellow_max_background_workers
        ),
        Action::AccountRefreshToken { config, .. } => format!(
            "keel accounts {}--json",
            config.as_ref().map_or(String::new(), |path| format!(
                "--config {} ",
                process::shell_word(&path.to_string_lossy())
            ))
        ),
        Action::AccountGuidedAuth {
            host,
            profile_id,
            provider,
            auth_state,
            config_dir,
        } => accounts::guided_auth_instructions(
            host,
            profile_id,
            provider,
            auth_state,
            config_dir.as_deref(),
        )
        .map(|g| g.command_hint)
        .unwrap_or_else(|_| format!("{provider} login")),
        Action::SetupTracing { config_path, .. } => format!(
            "# atomic setup.tracing update to {}",
            process::shell_word(&config_path.to_string_lossy())
        ),
        Action::SetupSchedules { config_path, .. } => format!(
            "# atomic setup.schedules update to {}",
            process::shell_word(&config_path.to_string_lossy())
        ),
        Action::SetupMethodRoot { config_path, .. } => format!(
            "# atomic setup.method_root update to {}",
            process::shell_word(&config_path.to_string_lossy())
        ),
        Action::SetupMethodPack { plan } => format!(
            "# atomic setup.method_pack update to {}",
            process::shell_word(&plan.path().to_string_lossy())
        ),
        Action::RetroPinTrace { .. } => {
            "keel retro ingest-traces --help  # Confirm retro.pin_trace in Studio to pin one finding".to_owned()
        }
        Action::BackpassRun { config, dry_run, .. } => match config {
            Some(path) if *dry_run => format!(
                "keel retro hygiene --config {} --json",
                process::shell_word(&path.to_string_lossy())
            ),
            Some(path) => format!(
                "keel retro ingest-traces --config {} --apply --json",
                process::shell_word(&path.to_string_lossy())
            ),
            None if !*dry_run => "# Confirm retro.run in Studio to ingest reviewed local findings".to_owned(),
            None => "keel retro ratchet --json".to_owned(),
        },
        Action::SecurityScan => "keel security scan --json".into(),
        Action::SecurityBootstrap { sensor } => format!("keel security bootstrap --sensor {sensor} --apply --json"),
        Action::SecurityWatchdog { request } => format!("keel security watchdog --{} --interval {} --apply --json",
            if request.enable {"enable"} else {"disable"}, request.interval_seconds),
        Action::TracingCanary { config } => jobs::preview(&jobs::Kind::TracingCanary {
            config: config.clone(),
        }),
        Action::HostOnboard {
            config,
            id,
            profile,
            identity,
            ..
        } => format!(
            "keel host add --config {} --id {} --profile {} --ssh {} --apply",
            process::shell_word(&config.to_string_lossy()),
            process::shell_word(id),
            serde_json::to_value(profile)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "linux-worker".to_owned()),
            process::shell_word(identity)
        ),
        Action::ComponentCheckPins {
            config,
            lock: Some(lock),
        } => format!(
            "keel component check-pins --lock {} {}--json",
            lock.display(),
            config
                .as_ref()
                .map_or(String::new(), |p| format!("--config {} ", p.display()))
        ),
        Action::ComponentCheckPins { config, lock: None } => {
            jobs::preview(&jobs::Kind::CheckPins {
                config: config.clone(),
            })
        }
        Action::InspectCleanPreview { config, host } => match host.as_deref() {
            Some(target) => format!(
                "ssh {} keel inspect --clean --json",
                process::shell_word(target)
            ),
            None => format!(
                "keel inspect --clean {}--json",
                config
                    .as_ref()
                    .map_or(String::new(), |p| format!("--config {} ", p.display()))
            ),
        },
        Action::InspectClean { config, host } => match host.as_deref() {
            Some(target) => format!(
                "ssh {} keel inspect --clean --apply --json",
                process::shell_word(target)
            ),
            None => format!(
                "keel inspect --clean {}--apply --json",
                config
                    .as_ref()
                    .map_or(String::new(), |p| format!("--config {} ", p.display()))
            ),
        },
        Action::BackpassDataset { out_dir, expected_sha256 } => jobs::preview(&jobs::Kind::BackpassDataset {
            out_dir: out_dir.clone(), expected_sha256:expected_sha256.clone(),
        }),
        Action::ProjectEvaluate { project, .. } => {
            format!("read-only semantic audit in {}", project.display())
        }
        Action::FleetInit { profile, .. } => format!(
            "keel init --profile {} --write",
            match profile {
                init::Profile::Laptop => "laptop",
                init::Profile::Station => "station",
                init::Profile::Worker => "worker",
            }
        ),
        Action::CatalogInit {
            project,
            system,
            lifecycle,
            ..
        } => format!(
            "keel catalog init --repo {}{}{} --apply",
            process::shell_word(&project.to_string_lossy()),
            system.as_deref().map_or(String::new(), |s| format!(
                " --system {}",
                process::shell_word(s)
            )),
            lifecycle.as_deref().map_or(String::new(), |l| format!(
                " --lifecycle {}",
                process::shell_word(l)
            )),
        ),
        Action::TracingAuthInit {
            config,
            username,
            provision,
        } => format!(
            "keel tracing auth init --config {} --username {}{} --apply",
            process::shell_word(&config.to_string_lossy()),
            process::shell_word(username),
            if *provision { " --provision" } else { "" },
        ),
        Action::JobDispatch {
            agent,
            cwd,
            prompt,
            profile_config_dir,
            remote_identity,
            clone_plan,
            ..
        } => {
            let launch = jobs::preview(&jobs::Kind::WorkerDispatch {
                agent: *agent,
                cwd: cwd.clone(),
                prompt: prompt.clone(),
                profile_config_dir: profile_config_dir.clone(),
                remote_identity: remote_identity.clone(),
            });
            if let Some(cp) = clone_plan {
                format!(
                    "clone {} -> {} on {} && {launch}",
                    cp.remote_url, cp.target_path, cp.host_id
                )
            } else {
                launch
            }
        }
        Action::ExperimentRun { kind, path, out, .. } => {
            let sub = if kind == "benchmark" {
                "benchmark"
            } else {
                "experiment"
            };
            let flag = if kind == "benchmark" {
                "--suite"
            } else {
                "--case"
            };
            format!(
                "keel {sub} run {flag} {} {}--apply --json",
                process::shell_word(&path.to_string_lossy()),
                out.as_ref().map_or(String::new(), |p| format!(
                    "--out {} ",
                    process::shell_word(&p.to_string_lossy())
                )),
            )
        }
        Action::BenchmarkPrepare {
            model,
            against,
            thorough,
            ..
        } => format!(
            "keel benchmark try {}{}{} --json",
            process::shell_word(model),
            against.as_ref().map_or(String::new(), |b| format!(
                " --against {}",
                process::shell_word(b)
            )),
            if *thorough { " --thorough" } else { "" }
        ),
        Action::BenchmarkRun { suite_path, .. } => format!(
            "keel benchmark run --suite {} --apply --json",
            process::shell_word(&suite_path.to_string_lossy())
        ),
        Action::ExperimentPropose {
            decision,
            component_id,
            kind,
            target_path,
            results_path,
            ..
        } => format!(
            "# record {decision} proposal for {component_id} ({kind}: {}, {})",
            process::shell_word(&target_path.to_string_lossy()),
            process::shell_word(&results_path.to_string_lossy()),
        ),
        Action::McpProposalDecide {
            proposal_id,
            approve,
        } => format!(
            "# {} MCP proposal {proposal_id} without auto-applying",
            if *approve { "approve" } else { "dismiss" }
        ),
        Action::NotificationsTest {
            channel, severity, ..
        } => format!(
            "keel notify test{} --severity {}",
            channel
                .as_deref()
                .map_or(String::new(), |c| format!(" --channel {}", process::shell_word(c))),
            severity.as_str()
        ),
        Action::NotificationsConfigure { config_path, .. } => format!(
            "# atomic notifications.configure update to {}",
            process::shell_word(&config_path.to_string_lossy())
        ),
    }
}

fn paths(action: &Action, state: &Path) -> Vec<PathBuf> {
    match action {
        Action::FleetSync { config, .. } | Action::FleetSyncPreview { config, .. } => {
            vec![config.clone()]
        }
        Action::FleetDeploySelf {
            config,
            binary,
            install_dir,
            ..
        } => std::iter::once(config)
            .chain(binary.iter())
            .chain(install_dir.iter())
            .cloned()
            .collect(),
        Action::FleetDeploySelfRelease {
            config,
            binary_path,
            install_dir,
            ..
        } => std::iter::once(config)
            .chain(std::iter::once(binary_path))
            .chain(install_dir.iter())
            .cloned()
            .collect(),
        Action::HostOnboard {
            config,
            pin_host_key,
            ..
        } => {
            let mut items = vec![config.clone()];
            if pin_host_key.is_some()
                && let Ok(Some(kh)) = keel::ssh::keel_known_hosts_path()
            {
                items.push(kh);
            }
            items
        }
        Action::HousekeepSafeReclaim { config, .. } => config.iter().cloned().collect(),
        Action::HostTuneResources { plan } => vec![plan.config_path.clone()],
        Action::AccountRefreshToken { config, .. } => config.iter().cloned().collect(),
        Action::AccountGuidedAuth { .. } => Vec::new(),
        Action::SetupTracing { config_path, .. }
        | Action::SetupSchedules { config_path, .. }
        | Action::SetupMethodRoot { config_path, .. } => vec![config_path.clone()],
        Action::SetupMethodPack { plan } => vec![plan.path()],
        Action::RetroPinTrace { .. } => vec![state.join("frozen-findings.jsonl")],
        Action::BackpassRun {
            config, dry_run, ..
        } => config
            .iter()
            .cloned()
            .chain((!*dry_run).then(|| state.join("frozen-findings.jsonl")))
            .collect(),
        Action::TracingCanary { config } => vec![config.clone()],
        Action::SecurityScan
        | Action::SecurityBootstrap { .. }
        | Action::SecurityWatchdog { .. } => Vec::new(),
        Action::ComponentCheckPins { config, lock } => {
            config.iter().chain(lock.iter()).cloned().collect()
        }
        Action::InspectCleanPreview { config, .. } | Action::InspectClean { config, .. } => {
            config.iter().cloned().collect()
        }
        Action::BackpassDataset { out_dir, .. } => vec![out_dir.clone()],
        Action::ProjectEvaluate { project, slug, .. } => vec![
            project.clone(),
            state.join("projects").join(slug).join("eval.json"),
        ],
        Action::FleetInit { path, .. } => vec![path.clone()],
        Action::CatalogInit { project, .. } => vec![project.join("catalog-info.yaml")],
        Action::TracingAuthInit { config, .. } => vec![config.clone()],
        Action::JobDispatch { cwd, .. } => vec![cwd.clone()],
        Action::ExperimentRun { path, out, .. } => {
            std::iter::once(path).chain(out.iter()).cloned().collect()
        }
        Action::BenchmarkPrepare { .. } => vec![state.join("benchmark-tasks")],
        Action::BenchmarkRun { suite_path, .. } => vec![suite_path.clone()],
        Action::ExperimentPropose { .. } => vec![state.join("proposals")],
        Action::McpProposalDecide { proposal_id, .. } => {
            vec![
                state
                    .join("mcp-proposals")
                    .join(format!("{proposal_id}.json")),
            ]
        }
        Action::NotificationsTest { .. } => vec![state.join("notifications/receipts.jsonl")],
        Action::NotificationsConfigure { config_path, .. } => vec![config_path.clone()],
    }
}

fn deploy_options(action: &Action, apply: bool) -> Result<fleet_deploy::Options> {
    let Action::FleetDeploySelf {
        config,
        host,
        source_repo,
        install_dir,
        binary,
        from_source,
        ..
    } = action
    else {
        bail!("not a fleet deploy action");
    };
    Ok(fleet_deploy::Options {
        config: Some(config.clone()),
        host: host.clone(),
        source_repo: source_repo.clone(),
        install_dir: install_dir.clone(),
        binary: binary.clone(),
        release_url: None,
        sha256: None,
        signature: None,
        from_source: *from_source,
        dry_run: !apply,
        apply,
        json: true,
    })
}

fn resolve_inspect_ssh_identity(
    config: Option<&Path>,
    host: Option<&str>,
) -> Result<Option<String>> {
    let Some(target) = host.filter(|h| *h != "local") else {
        return Ok(None);
    };
    let path = config.with_context(|| format!("unknown host '{target}' — pass --config"))?;
    let fleet = schema::load(path)?;
    let entry = fleet
        .hosts
        .get(target)
        .with_context(|| format!("unknown host '{target}'"))?;
    match &entry.connection {
        schema::Connection::Local {} => Ok(None),
        schema::Connection::Ssh { identity } => Ok(Some(identity.clone())),
    }
}

fn inspect_clean_command(
    config: Option<&Path>,
    host: Option<&str>,
    apply: bool,
) -> Result<Command> {
    if let Some(identity) = resolve_inspect_ssh_identity(config, host)? {
        let mode_flag = if apply { " --apply" } else { "" };
        let remote_script = format!(
            "set -eu\nfor extra_dir in \"${{HOME:-}}/.local/bin\" \"${{HOME:-}}/.cargo/bin\" /opt/homebrew/bin /usr/local/bin; do\n  if [ -d \"$extra_dir\" ]; then\n    case \":$PATH:\" in *\":$extra_dir:\"*) ;; *) PATH=\"$PATH:$extra_dir\" ;; esac\n  fi\ndone\nexport PATH\nif ! command -v keel >/dev/null 2>&1; then\n  printf 'keel_not_installed: keel binary is required on remote host\\n' >&2\n  exit 127\nfi\nexec keel inspect --clean{mode_flag} --json"
        );
        return keel::ssh::ssh_command(&identity, 5, &remote_script);
    }
    let mut command = Command::new(std::env::current_exe()?);
    command.env("HOME", sessions::home()?);
    command.args(["inspect", "--clean", "--json"]);
    if apply {
        command.arg("--apply");
    }
    if let Some(config) = config {
        command.arg("--config").arg(config);
    }
    Ok(command)
}

fn inspect_preview(config: Option<&Path>, host: Option<&str>) -> Result<(String, Vec<PathBuf>)> {
    let mut command = inspect_clean_command(config, host, false)?;
    let (status, bytes, stderr) = process::bounded_output_with_stderr(&mut command, 30)?;
    if !status.success() {
        let stderr_text = jobs::redact(&String::from_utf8_lossy(&stderr));
        let detail = stderr_text.trim();
        let fallback = if detail.is_empty() {
            serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| v["error"].as_str().map(jobs::redact))
                .unwrap_or_default()
        } else {
            detail.to_owned()
        };
        if fallback.trim().is_empty() {
            bail!("inspect preview failed ({status})");
        }
        bail!("inspect preview failed: {}", fallback.trim());
    }
    let report: Value = serde_json::from_slice(&bytes)?;
    let actions = report
        .get("actions")
        .and_then(Value::as_array)
        .context("inspect preview has no actions")?;
    ensure!(
        actions.len() <= 100,
        "inspection has too many actions to review"
    );
    let affected = actions
        .iter()
        .flat_map(|action| {
            ["path", "backup"]
                .into_iter()
                .filter_map(|key| action.get(key).and_then(Value::as_str).map(PathBuf::from))
        })
        .collect();
    Ok((
        component::digest(bytes.as_slice(), 4 * 1024 * 1024)?,
        affected,
    ))
}

pub fn plan_action(config: Option<&Path>, request: Request, state: &Path) -> Result<Plan> {
    managed_fs::check_directory(state)?;
    let retro = request.action_id.starts_with("retro.");
    let parsed = parse_action(config, request, state)?;
    let action = parsed.action;
    let (default_summary, blast_radius) = summary(&action);
    let id = jobs::new_id()?;
    let expires = SystemTime::now().duration_since(UNIX_EPOCH)? + PLAN_TTL;
    let preview_digest = parsed.preview_digest;
    let affected_paths = parsed
        .affected_paths
        .unwrap_or_else(|| paths(&action, state));
    let plan = Plan {
        plan_id: id.clone(),
        action_id: match &action {
            Action::FleetSync { .. } => "fleet.sync",
            Action::FleetSyncPreview { .. } => "fleet.sync_preview",
            Action::FleetDeploySelf { .. } => "fleet.deploy_self",
            Action::FleetDeploySelfRelease { .. } => "fleet.deploy_self_release",
            Action::HostOnboard { .. } => "host.onboard",
            Action::HousekeepSafeReclaim { .. } => "housekeep.safe_reclaim",
            Action::HostTuneResources { .. } => "host.tune_resources",
            Action::AccountRefreshToken { .. } => "account.refresh_token",
            Action::AccountGuidedAuth { .. } => "account.guided_auth",
            Action::SetupTracing { .. } => "setup.tracing",
            Action::SetupSchedules { .. } => "setup.schedules",
            Action::SetupMethodRoot { .. } => "setup.method_root",
            Action::SetupMethodPack { .. } => "setup.method_pack",
            Action::RetroPinTrace { .. } => "retro.pin_trace",
            Action::BackpassRun { .. } if retro => "retro.run",
            Action::BackpassDataset { .. } if retro => "retro.dataset",
            Action::BackpassRun { .. } => "backpass.run",
            Action::TracingCanary { .. } => "tracing.canary",
            Action::SecurityScan => "security.scan",
            Action::SecurityBootstrap { .. } => "security.bootstrap",
            Action::SecurityWatchdog { .. } => "security.watchdog",
            Action::ComponentCheckPins { .. } => "component.check_pins",
            Action::InspectCleanPreview { .. } => "inspect.clean_preview",
            Action::InspectClean { .. } => "inspect.clean",
            Action::BackpassDataset { .. } => "backpass.dataset",
            Action::ProjectEvaluate { .. } => "project.evaluate",
            Action::FleetInit { .. } => "fleet.init",
            Action::CatalogInit { .. } => "catalog.init",
            Action::TracingAuthInit { .. } => "tracing.auth_init",
            Action::JobDispatch { .. } => "job.dispatch",
            Action::ExperimentRun { .. } => "experiment.run",
            Action::BenchmarkPrepare { .. } => "benchmark.prepare",
            Action::BenchmarkRun { .. } => "benchmark.run",
            Action::ExperimentPropose { .. } => "experiment.propose",
            Action::McpProposalDecide { .. } => "mcp.proposal_decide",
            Action::NotificationsTest { .. } => "notifications.test",
            Action::NotificationsConfigure { .. } => "notifications.configure",
        }
        .into(),
        summary: parsed
            .summary_override
            .unwrap_or_else(|| default_summary.into()),
        command_preview: command_preview(&action),
        blast_radius: blast_radius.into(),
        affected_paths,
        expires_utc: crate::utc::format_timestamp((
            expires.as_secs() as i64,
            expires.subsec_nanos(),
        ))
        .context("expiry out of range")?,
        // Every catalog action requires confirmation, including under revoke_l3.
        requires_confirm: true,
        expires_epoch: expires.as_secs(),
        preview_digest,
        preview: parsed.preview,
        action,
    };
    let dir = state.join("plans");
    let _lock = managed_fs::lock_directory(&dir, true)?;
    let bytes = serde_json::to_vec(&plan)?;
    ensure!(bytes.len() <= MAX_RECORD, "plan exceeds review limit");
    managed_fs::atomic_write(&dir.join(format!("{id}.json")), &bytes, None)?;
    Ok(plan)
}

fn run_fast(action: &Action) -> Result<(String, String)> {
    let mut command = Command::new(std::env::current_exe()?);
    command.env("HOME", sessions::home()?);
    match action {
        Action::FleetSync { config, digest } => {
            ensure!(
                schema::load(config)?.config_digest == *digest,
                "fleet config changed since plan"
            );
            command
                .args(["fleet", "sync", "--config"])
                .arg(config)
                .args(["--apply", "--json"]);
        }
        Action::FleetDeploySelf {
            config,
            digest,
            host,
            source_repo,
            install_dir,
            binary,
            from_source,
            ..
        } => {
            ensure!(
                schema::load(config)?.config_digest == *digest,
                "fleet config changed since plan"
            );
            command
                .args(["fleet", "deploy-self", "--config"])
                .arg(config)
                .args(["--apply", "--json"]);
            if let Some(host) = host {
                command.arg("--host").arg(host);
            }
            if let Some(path) = source_repo {
                command.arg("--source-repo").arg(path);
            }
            if let Some(path) = install_dir {
                command.arg("--install-dir").arg(path);
            }
            if let Some(path) = binary {
                command.arg("--binary").arg(path);
            }
            if *from_source {
                command.arg("--from-source");
            }
        }
        Action::ComponentCheckPins { config, lock } => {
            if let Some(lock) = lock {
                command
                    .args(["component", "check-pins", "--lock"])
                    .arg(lock)
                    .arg("--json");
            } else {
                command.args(["doctor", "--json"]);
            }
            if let Some(config) = config {
                command.arg("--config").arg(config);
            }
        }
        Action::InspectCleanPreview { config, host } | Action::InspectClean { config, host } => {
            command = inspect_clean_command(
                config.as_deref(),
                host.as_deref(),
                matches!(action, Action::InspectClean { .. }),
            )?;
        }
        _ => bail!("action is not a fast operation"),
    }
    let (status, bytes) = process::bounded_output_status(
        &mut command,
        if matches!(
            action,
            Action::FleetSync { .. } | Action::FleetDeploySelf { .. }
        ) {
            900
        } else {
            30
        },
    )?;
    let text = jobs::redact(&String::from_utf8_lossy(&bytes));
    Ok((
        if status.success() {
            "succeeded"
        } else {
            "failed"
        }
        .into(),
        text.chars().take(1024).collect(),
    ))
}

fn choose_agent(agent: Option<jobs::Agent>) -> Option<jobs::Agent> {
    let candidates = match agent {
        Some(jobs::Agent::Codex) => vec![jobs::Agent::Codex],
        Some(jobs::Agent::Claude) => vec![jobs::Agent::Claude],
        None => vec![jobs::Agent::Codex, jobs::Agent::Claude],
    };
    candidates.into_iter().find(|agent| {
        let binary = match agent {
            jobs::Agent::Codex => "codex",
            jobs::Agent::Claude => "claude",
        };
        process::bounded_output_status(Command::new(binary).arg("--version"), 3)
            .is_ok_and(|(status, _)| status.success())
    })
}

pub fn plan_action_id(plan_id: &str, state: &Path) -> Result<String> {
    ensure!(jobs::valid_id(plan_id), "invalid plan_id");
    let source = state.join("plans").join(format!("{plan_id}.json"));
    ensure!(
        managed_fs::regular_file(&source)?.is_some(),
        "plan not found or consumed"
    );
    let bytes = managed_fs::read_prefix(&source, MAX_RECORD + 1)?;
    ensure!(bytes.len() <= MAX_RECORD, "plan too large");
    let plan: Plan = serde_json::from_slice(&bytes)?;
    Ok(plan.action_id)
}

pub fn confirm_action(plan_id: &str, state: &Path) -> Result<Receipt> {
    confirm_action_with_config(plan_id, state, None)
}

// Keep the operator's raw config path out of security plans and receipts.
pub fn confirm_action_with_config(
    plan_id: &str,
    state: &Path,
    config: Option<&Path>,
) -> Result<Receipt> {
    ensure!(jobs::valid_id(plan_id), "invalid plan_id");
    let dir = state.join("plans");
    let plan_lock = managed_fs::lock_directory(&dir, false)?;
    let source = dir.join(format!("{plan_id}.json"));
    ensure!(
        managed_fs::regular_file(&source)?.is_some(),
        "plan not found or consumed"
    );
    let bytes = managed_fs::read_prefix(&source, MAX_RECORD + 1)?;
    ensure!(bytes.len() <= MAX_RECORD, "plan too large");
    let plan: Plan = serde_json::from_slice(&bytes)?;
    ensure!(plan.plan_id == plan_id, "plan ID mismatch");
    let check_expiry = || -> Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        ensure!(now < plan.expires_epoch, "plan expired");
        Ok(())
    };
    let consume = || -> Result<()> {
        check_expiry()?;
        fs::rename(&source, dir.join(format!("{plan_id}.used")))?;
        plan_lock.unlock()?;
        Ok(())
    };
    if matches!(plan.action, Action::JobDispatch { .. }) {
        // Reject stopped confirmations as before. The worker gate rechecks
        // stops under lock and calls consume only after the pressure probe.
        check_expiry()?;
        control::read(state)?.ensure_dispatch_allowed()?;
    } else {
        let _admission = if plan.action.mutates() {
            let lock = control::lock_private_directory(state)?;
            control::read(state)?.ensure_dispatch_allowed()?;
            Some(lock)
        } else {
            None
        };
        consume()?;
    }

    let result: Result<(String, Option<String>, String)> = match &plan.action {
        Action::FleetSync { config, .. } => match fleet_sync::preview(config) {
            Ok((digest, _, _)) if Some(digest.as_str()) == plan.preview_digest.as_deref() => {
                run_fast(&plan.action).map(|(status, output)| (status, None, output))
            }
            Ok(_) => Err(anyhow::anyhow!("fleet sync changed since plan")),
            Err(error) => Err(error),
        },
        Action::FleetSyncPreview { config, digest } => {
            let fleet = schema::load(config)?;
            ensure!(
                fleet.config_digest == *digest,
                "fleet config changed since plan"
            );
            let (sync_digest, _, count) = fleet_sync::preview(config)?;
            ensure!(
                Some(sync_digest.as_str()) == plan.preview_digest.as_deref(),
                "fleet sync changed since plan"
            );
            Ok((
                "succeeded".into(),
                None,
                serde_json::to_string(&json!({
                    "status": "preview",
                    "drifted_paths": count,
                    "preview_digest": sync_digest,
                }))?,
            ))
        }
        Action::FleetDeploySelf {
            binary,
            expected_binary_sha256,
            ..
        } => deploy_options(&plan.action, false)
            .and_then(|options| fleet_deploy::preview(&options))
            .and_then(|preview| {
                let bytes = serde_json::to_vec(&preview)?;
                let digest = component::digest(bytes.as_slice(), 1024 * 1024)?;
                ensure!(
                    Some(digest.as_str()) == plan.preview_digest.as_deref(),
                    "fleet deploy changed since plan"
                );
                let actual_binary = fleet_deploy::local_binary_digest(binary.as_deref())?;
                ensure!(
                    Some(actual_binary.as_str()) == expected_binary_sha256.as_deref(),
                    "local binary changed since plan"
                );
                run_fast(&plan.action).map(|(status, output)| (status, None, output))
            }),
        Action::FleetDeploySelfRelease {
            config,
            digest,
            host,
            install_dir,
            binary_path,
            expected_sha256,
            ..
        } => (|| -> Result<(String, Option<String>, String)> {
            let fleet = schema::load(config)?;
            ensure!(
                fleet.config_digest == *digest,
                "fleet config changed since plan"
            );
            ensure!(
                Some(expected_sha256.as_str()) == plan.preview_digest.as_deref(),
                "release deploy digest changed since plan"
            );
            let host_entry = fleet
                .hosts
                .get(host)
                .with_context(|| format!("unknown host '{host}'"))?;
            let receipt = fleet_deploy::apply_release_deploy(
                host,
                &host_entry.connection,
                install_dir.as_deref(),
                binary_path,
                expected_sha256,
            )?;
            Ok(("succeeded".into(), None, serde_json::to_string(&receipt)?))
        })(),
        Action::HousekeepSafeReclaim {
            config,
            config_digest,
            host,
        } => (|| -> Result<(String, Option<String>, String)> {
            let fleet = config.as_deref().map(schema::load).transpose()?;
            if let Some(expected) = config_digest.as_deref() {
                let actual = fleet
                    .as_ref()
                    .map(|f| f.config_digest.as_str())
                    .unwrap_or("missing");
                ensure!(actual == expected, "fleet config changed since plan");
            }
            let preview_report =
                housekeep::collect_fleet_or_host(fleet.as_ref(), host.as_deref(), false)?;
            let (digest, _, _) = housekeep_preview_digest(&preview_report)?;
            ensure!(
                Some(digest.as_str()) == plan.preview_digest.as_deref(),
                "housekeep targets changed since plan"
            );
            let applied = housekeep::collect_fleet_or_host(fleet.as_ref(), host.as_deref(), true)?;
            let any_failed = applied.hosts.iter().any(|h| h.status != "ok");
            Ok((
                if any_failed { "failed" } else { "succeeded" }.into(),
                None,
                serde_json::to_string(&applied)?,
            ))
        })(),
        Action::HostTuneResources { plan: tune_plan } => {
            ensure!(
                Some(tune_plan.next_config_sha256.as_str()) == plan.preview_digest.as_deref(),
                "tune resources digest mismatch"
            );
            housekeep::apply_tune_resources(tune_plan).and_then(|receipt| {
                Ok(("succeeded".into(), None, serde_json::to_string(&receipt)?))
            })
        }
        Action::AccountRefreshToken {
            config,
            host,
            provider,
            config_dir,
            profile_id,
        } => (|| -> Result<(String, Option<String>, String)> {
            let fleet = config.as_deref().map(schema::load).transpose()?;
            let outcome = accounts::refresh_profile_token(
                fleet.as_ref(),
                host,
                provider,
                config_dir.as_deref(),
                profile_id,
            )?;
            let status = match outcome.status {
                "refreshed" => "succeeded",
                "auth_required" => "auth_required",
                _ => "unavailable",
            };
            Ok((status.into(), None, serde_json::to_string(&outcome)?))
        })(),
        Action::AccountGuidedAuth {
            host,
            profile_id,
            provider,
            auth_state,
            config_dir,
        } => accounts::guided_auth_instructions(
            host,
            profile_id,
            provider,
            auth_state,
            config_dir.as_deref(),
        )
        .and_then(|instruction| {
            Ok((
                "succeeded".into(),
                None,
                serde_json::to_string(&instruction)?,
            ))
        }),
        Action::SetupTracing {
            config_path,
            existing_digest,
            expected_yaml_sha256,
            request,
            ..
        } => (|| -> Result<(String, Option<String>, String)> {
            let home = sessions::home().ok();
            let recomputed =
                setup_hub::plan_tracing_setup(Some(config_path), home.as_deref(), request.clone())?;
            ensure!(
                recomputed.existing_digest == *existing_digest,
                "fleet config changed since plan"
            );
            ensure!(
                recomputed.expected_yaml_sha256 == *expected_yaml_sha256
                    && Some(expected_yaml_sha256.as_str()) == plan.preview_digest.as_deref(),
                "setup tracing plan changed since plan"
            );
            let receipt = setup_hub::apply_plan(&recomputed)?;
            Ok(("succeeded".into(), None, serde_json::to_string(&receipt)?))
        })(),
        Action::SetupSchedules {
            config_path,
            existing_digest,
            expected_yaml_sha256,
            request,
            ..
        } => (|| -> Result<(String, Option<String>, String)> {
            let home = sessions::home().ok();
            let recomputed = setup_hub::plan_schedules_setup(
                Some(config_path),
                home.as_deref(),
                request.clone(),
            )?;
            ensure!(
                recomputed.existing_digest == *existing_digest,
                "fleet config changed since plan"
            );
            ensure!(
                recomputed.expected_yaml_sha256 == *expected_yaml_sha256
                    && Some(expected_yaml_sha256.as_str()) == plan.preview_digest.as_deref(),
                "setup schedules plan changed since plan"
            );
            let receipt = setup_hub::apply_plan(&recomputed)?;
            Ok(("succeeded".into(), None, serde_json::to_string(&receipt)?))
        })(),
        Action::SetupMethodRoot {
            config_path,
            existing_digest,
            expected_yaml_sha256,
            request,
            ..
        } => (|| -> Result<(String, Option<String>, String)> {
            let home = sessions::home().ok();
            let recomputed = setup_hub::plan_method_root_setup(
                Some(config_path),
                home.as_deref(),
                request.clone(),
            )?;
            ensure!(
                recomputed.existing_digest == *existing_digest,
                "fleet config changed since plan"
            );
            ensure!(
                recomputed.expected_yaml_sha256 == *expected_yaml_sha256
                    && Some(expected_yaml_sha256.as_str()) == plan.preview_digest.as_deref(),
                "setup method_root plan changed since plan"
            );
            let receipt = setup_hub::apply_plan(&recomputed)?;
            Ok(("succeeded".into(), None, serde_json::to_string(&receipt)?))
        })(),
        Action::SetupMethodPack { plan: pack } => pack
            .apply(plan.preview_digest.as_deref())
            .map(|report| ("succeeded".into(), None, report.to_string())),
        Action::RetroPinTrace { pin } => pin
            .record(true)
            .and_then(|report| Ok(("succeeded".into(), None, serde_json::to_string(&report)?))),
        Action::BackpassRun {
            config,
            dry_run,
            config_sha256,
        } => plan
            .preview_digest
            .as_deref()
            .context("missing findings digest, replan")
            .and_then(|digest| {
                run_backpass_analysis(config.as_deref(), *dry_run, Some((config_sha256, digest)))
            })
            .and_then(|report| Ok(("succeeded".into(), None, serde_json::to_string(&report)?))),
        Action::HostOnboard {
            config,
            existing_digest,
            id,
            profile,
            identity,
            pin_host_key,
            confirm_key_rotation,
            key_review_digest,
            expected_yaml_sha256,
        } => {
            let review =
                review_onboard_key(identity, pin_host_key.as_deref(), *confirm_key_rotation)?;
            ensure!(
                keel::dispatch::sha256(&serde_json::to_vec(&review)?) == *key_review_digest,
                "SSH host key evidence changed since plan"
            );
            let existing = if managed_fs::regular_file(config)?.is_some() {
                Some(schema::load_with_source(config)?)
            } else {
                None
            };
            let current_digest = existing
                .as_ref()
                .map_or("missing", |(fleet, _)| fleet.config_digest.as_str());
            ensure!(
                current_digest == existing_digest,
                "fleet config changed since plan"
            );
            let yaml = keel::discover::render_fleet_addition(
                existing.as_ref().map(|(_, src)| src.as_str()),
                id,
                *profile,
                identity,
                &[],
            )?;
            let actual_yaml_sha =
                component::digest(yaml.as_bytes(), schema::MAX_CONFIG_BYTES as u64)?;
            ensure!(
                actual_yaml_sha == *expected_yaml_sha256,
                "rendered fleet config changed since plan"
            );
            if let Some(key_line) = pin_host_key.as_deref() {
                let kh_path = keel::ssh::keel_known_hosts_path()?
                    .context("unable to resolve Keel known_hosts path")?;
                keel::discover::pin_reviewed_host(
                    &kh_path,
                    key_line,
                    *confirm_key_rotation,
                    review.1.as_deref(),
                )?;
            }
            let parent = config
                .parent()
                .context("fleet config has no parent directory")?;
            managed_fs::create_private_directory(parent)?;
            let _lock = managed_fs::lock_directory(parent, false)?;
            managed_fs::write_with_backup(config, yaml.as_bytes(), schema::MAX_CONFIG_BYTES)?;
            Ok((
                "succeeded".into(),
                None,
                format!("Added {id} to {}", config.display()),
            ))
        }
        Action::InspectClean { config, host } => {
            match inspect_preview(config.as_deref(), host.as_deref()) {
                Ok((digest, _)) if Some(digest.as_str()) == plan.preview_digest.as_deref() => {
                    run_fast(&plan.action).map(|(status, output)| (status, None, output))
                }
                Ok(_) => Err(anyhow::anyhow!("inspection changed since plan")),
                Err(error) => Err(error),
            }
        }
        Action::ComponentCheckPins { .. } | Action::InspectCleanPreview { .. } => {
            run_fast(&plan.action).map(|(status, output)| (status, None, output))
        }
        Action::SecurityScan => (|| {
            let (report, digest) = security::scan_preview(config)?;
            ensure!(
                plan.preview_digest.as_ref() == Some(&digest),
                "security posture changed, preview again"
            );
            Ok(("succeeded".into(), None, report["posture"].to_string()))
        })(),
        Action::SecurityBootstrap { sensor } => (|| {
            let recipe = security::bootstrap(sensor)?;
            ensure!(
                plan.preview_digest.as_ref() == Some(&security::digest(&recipe)?),
                "sensor prerequisites changed, preview again"
            );
            let result = security::attest(sensor, &recipe)?;
            Ok(("succeeded".into(), None, result.to_string()))
        })(),
        Action::SecurityWatchdog { request } => (|| {
            let current = request.plan()?;
            ensure!(
                plan.preview_digest.as_ref() == Some(&current.digest()?),
                "watchdog schedule changed, preview again"
            );
            let result = request.apply(&current)?;
            Ok(("succeeded".into(), None, serde_json::to_string(&result)?))
        })(),
        Action::TracingCanary { config } => jobs::spawn(
            state,
            jobs::Kind::TracingCanary {
                config: config.clone(),
            },
        )
        .map(|job| ("running".into(), Some(job.job_id), String::new())),
        Action::BackpassDataset {
            out_dir,
            expected_sha256,
        } => jobs::spawn(
            state,
            jobs::Kind::BackpassDataset {
                out_dir: out_dir.clone(),
                expected_sha256: expected_sha256.clone(),
            },
        )
        .map(|job| ("running".into(), Some(job.job_id), String::new())),
        Action::ProjectEvaluate {
            project,
            slug,
            agent,
        } => match choose_agent(*agent) {
            Some(agent) => jobs::spawn(
                state,
                jobs::Kind::ProjectEval {
                    project: project.clone(),
                    slug: slug.clone(),
                    agent,
                },
            )
            .map(|job| ("running".into(), Some(job.job_id), String::new())),
            None => Ok((
                "unavailable".into(),
                None,
                "Neither codex nor claude is installed".into(),
            )),
        },
        Action::FleetInit {
            profile,
            path,
            expected_yaml_sha256,
        } => (|| -> Result<(String, Option<String>, String)> {
            let (current_path, limits, yaml) = init::preview_user_config(*profile)?;
            ensure!(
                current_path == *path,
                "fleet config path changed since preview, replan"
            );
            let actual_sha = component::digest(yaml.as_bytes(), schema::MAX_CONFIG_BYTES as u64)?;
            ensure!(
                actual_sha == *expected_yaml_sha256
                    && Some(actual_sha.as_str()) == plan.preview_digest.as_deref(),
                "fleet config preview changed since plan, replan"
            );
            init::apply_user_config(path, &yaml)?;
            Ok((
                "succeeded".into(),
                None,
                serde_json::to_string(&json!({
                    "applied": true,
                    "path": path,
                    "profile": profile.fleet_shape().1,
                    "resources": init::planned_resources(&limits),
                }))?,
            ))
        })(),
        Action::CatalogInit {
            project,
            slug,
            system,
            lifecycle,
            expected_yaml_sha256,
        } => (|| -> Result<(String, Option<String>, String)> {
            ensure!(jobs::valid_slug(slug), "invalid project slug");
            let planned =
                catalog::plan_catalog_init(project, system.as_deref(), lifecycle.as_deref())?;
            ensure!(
                !planned.estate_override,
                "repository requires estate override"
            );
            let actual_sha = component::digest(planned.yaml.as_bytes(), 64 * 1024)?;
            ensure!(
                actual_sha == *expected_yaml_sha256
                    && Some(actual_sha.as_str()) == plan.preview_digest.as_deref(),
                "catalog preview changed since plan, replan"
            );
            let receipt = catalog::apply_catalog_init(&planned, None)?;
            Ok((
                "succeeded".into(),
                None,
                serde_json::to_string(&json!({
                    "applied": receipt.applied,
                    "source": receipt.source,
                    "path": project.join("catalog-info.yaml"),
                    "bytes": receipt.bytes,
                }))?,
            ))
        })(),
        Action::TracingAuthInit {
            config,
            username,
            provision,
        } => traces::apply_auth_init_action(config, username, *provision)
            .and_then(|report| Ok(("succeeded".into(), None, serde_json::to_string(&report)?))),
        Action::JobDispatch {
            agent,
            cwd,
            prompt,
            profile_config_dir,
            config: planned_config,
            target_host,
            remote_identity,
            repo_url,
            placement_tags,
            require_repo,
            clone_plan,
            config_digest,
        } => (|| -> Result<(String, Option<String>, String)> {
            let effective_config = config.or(planned_config.as_deref());
            if let (Some(host_id), Some(expected_digest)) =
                (target_host.as_deref(), config_digest.as_deref())
            {
                let cfg_path =
                    effective_config.context("pinned job.dispatch requires a fleet config")?;
                let fleet = schema::load(cfg_path)?;
                let transport = SystemRemoteTransport {
                    state,
                    fleet: &fleet,
                };
                let now_ms = now_epoch_ms()?;
                let local_stop = Some(control::read(state)?.blocks_new_dispatch());
                let agent_name = match agent {
                    jobs::Agent::Codex => "codex",
                    jobs::Agent::Claude => "claude",
                };
                let req = placement::PlacementRequest {
                    tags: placement_tags.clone(),
                    require_repo: *require_repo,
                    max_age_ms: placement::PREVIEW_MAX_AGE_MS,
                };
                let _pinned = remote_dispatch::confirm_pinned_host(
                    &transport,
                    &fleet,
                    &remote_dispatch::PinnedConfirmRequest {
                        planned_host_id: host_id,
                        expected_config_digest: expected_digest,
                        agent: agent_name,
                        placement: &req,
                        raw_repo_url: repo_url.as_deref(),
                        local_stop,
                        now_ms,
                    },
                )?;
                if let Some(cp) = clone_plan {
                    let model = &fleet.hosts[host_id];
                    match remote_dispatch::execute_guarded_clone_plan(
                        &transport,
                        &remote_dispatch::CloneExecutionRequest {
                            host_id,
                            ssh_identity: remote_identity.as_deref(),
                            raw_url: &cp.remote_url,
                            roots: &model.workspace_roots,
                            expected_target: &cp.target_path,
                            confirmed: true,
                            timeout_secs: remote_dispatch::DEFAULT_CLONE_TIMEOUT_SECS,
                        },
                    ) {
                        Ok(_receipt) => {}
                        Err(remote_dispatch::CloneExecutionError::SecondAdmissionRefused {
                            receipt,
                        }) => {
                            let detail = serde_json::to_string(&receipt)?;
                            bail!("second admission refused after clone: {detail}");
                        }
                        Err(err) => return Err(err.into()),
                    }
                }
            }
            let job = jobs::spawn_after_admission(
                state,
                jobs::Kind::WorkerDispatch {
                    agent: *agent,
                    cwd: cwd.clone(),
                    prompt: prompt.clone(),
                    profile_config_dir: profile_config_dir.clone(),
                    remote_identity: remote_identity.clone(),
                },
                effective_config,
                consume,
            )?;
            let receipt_note = clone_plan
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?
                .unwrap_or_default();
            Ok(("running".into(), Some(job.job_id), receipt_note))
        })(),
        Action::BenchmarkPrepare {
            model,
            against,
            harness,
            thorough,
        } => jobs::spawn_after_admission(
            state,
            jobs::Kind::BenchmarkPrepare {
                model: model.clone(),
                against: against.clone(),
                harness: harness.clone(),
                thorough: *thorough,
            },
            config,
            consume,
        )
        .map(|job| ("running".into(), Some(job.job_id), String::new())),
        Action::BenchmarkRun {
            suite_id: _,
            suite_path,
            plan_sha256,
            deadline_seconds,
        } => {
            ensure!(
                Some(plan_sha256.as_str()) == plan.preview_digest.as_deref(),
                "benchmark plan changed since preview, replan"
            );
            jobs::spawn_after_admission(
                state,
                jobs::Kind::BenchmarkRun {
                    suite_path: suite_path.clone(),
                    plan_sha256: plan_sha256.clone(),
                    deadline_seconds: *deadline_seconds,
                },
                config,
                consume,
            )
            .map(|job| ("running".into(), Some(job.job_id), String::new()))
        }
        Action::ExperimentRun {
            config: planned_config,
            kind,
            path,
            out,
            plan_sha256,
        } => (|| -> Result<(String, Option<String>, String)> {
            let effective_config = config.or(planned_config.as_deref()).map(Path::to_path_buf);
            let ctx = crate::experiment_context_for(state.to_path_buf(), effective_config)?;
            ensure_experiment_ready(&ctx)?;
            let (_, preview_val) = run_experiment_command(kind, path, out.as_deref(), false, &ctx)?;
            ensure!(
                preview_val["plan_sha256"].as_str() == Some(plan_sha256.as_str())
                    && Some(plan_sha256.as_str()) == plan.preview_digest.as_deref(),
                "experiment plan changed since preview, replan"
            );
            let (code, report) = run_experiment_command(kind, path, out.as_deref(), true, &ctx)?;
            let compact = json!({
                "version": report["version"],
                "status": report["status"],
                "stopped_reason": report["stopped_reason"],
                "plan_sha256": report["plan_sha256"],
                "attempts_planned": report["attempts_planned"],
                "attempts_recorded": report["attempts_recorded"],
                "charged_microdollars": report["charged_microdollars"],
                "max_microdollars": report["max_microdollars"],
                "results": report["results"],
                "score": report["score"],
                "pass_rate_delta": report["scorecard"]["pass_rate_delta"],
                "retry_delta": report["scorecard"]["retry_delta"],
                "l0_lines_saved": report["scorecard"]["l0_lines_saved"],
            });
            let status = if code == std::process::ExitCode::SUCCESS {
                "succeeded"
            } else {
                "failed"
            };
            Ok((status.into(), None, jobs::redact(&compact.to_string())))
        })(),
        Action::ExperimentPropose {
            decision,
            component_id,
            kind,
            target_path,
            results_path,
            l0_lines_saved,
        } => (|| -> Result<(String, Option<String>, String)> {
            let decision = parse_experiment_decision(decision)?;
            let evidence = if kind == "suite" {
                keel::proposals::ExperimentEvidence::Suite {
                    suite_path: target_path,
                    results_path,
                }
            } else {
                keel::proposals::ExperimentEvidence::Case {
                    case_path: target_path,
                    score_path: results_path,
                }
            };
            let receipt = keel::proposals::create_experiment_proposal(
                &state.join("proposals"),
                None,
                decision,
                component_id,
                evidence,
                *l0_lines_saved,
                true,
            )?;
            ensure!(
                receipt["status"] != "withheld",
                "{}",
                receipt["reason"]
                    .as_str()
                    .unwrap_or("experiment evidence does not support proposal")
            );
            if let Some(expected) = plan.preview_digest.as_deref() {
                ensure!(
                    receipt["id"].as_str() == Some(expected),
                    "experiment proposal digest changed since preview, replan"
                );
            }
            Ok((
                "succeeded".into(),
                None,
                jobs::redact(&serde_json::to_string(&receipt)?),
            ))
        })(),
        Action::McpProposalDecide {
            proposal_id,
            approve,
        } => crate::mcp_write::decide_proposal(state, proposal_id, *approve).and_then(|receipt| {
            Ok((
                "succeeded".into(),
                None,
                jobs::redact(&serde_json::to_string(&receipt)?),
            ))
        }),
        Action::NotificationsTest {
            config,
            channel,
            severity,
        } => (|| -> Result<(String, Option<String>, String)> {
            let fleet = config.as_deref().map(schema::load).transpose()?;
            let report = crate::notify_cli::execute_test(
                fleet.as_ref(),
                state,
                channel.as_deref(),
                *severity,
                false,
                crate::notify_cli::allow_local_http_env(),
            )?;
            Ok((
                "succeeded".into(),
                None,
                jobs::redact(&serde_json::to_string(&report)?),
            ))
        })(),
        Action::NotificationsConfigure {
            config_path,
            existing_digest,
            expected_yaml_sha256,
            notifications,
        } => (|| -> Result<(String, Option<String>, String)> {
            notifications.validate()?;
            let current_raw = keel::local_file::read_text(config_path, schema::MAX_CONFIG_BYTES)?;
            let (current_fleet, mut doc) = schema::parse_document(&current_raw)?;
            ensure!(
                current_fleet.config_digest == *existing_digest,
                "fleet config changed since preview, replan"
            );
            let map = doc
                .as_mapping_mut()
                .context("fleet config root must be a YAML mapping")?;
            map.insert(
                serde_yaml_ng::Value::String("notifications".into()),
                serde_yaml_ng::to_value(notifications)?,
            );
            let rendered_yaml = serde_yaml_ng::to_string(&doc)?;
            schema::parse(&rendered_yaml)?;
            let actual_sha =
                component::digest(rendered_yaml.as_bytes(), schema::MAX_CONFIG_BYTES as u64)?;
            ensure!(
                actual_sha == *expected_yaml_sha256
                    && Some(actual_sha.as_str()) == plan.preview_digest.as_deref(),
                "notifications config changed since preview, replan"
            );
            let backup = managed_fs::write_with_backup(
                config_path,
                rendered_yaml.as_bytes(),
                schema::MAX_CONFIG_BYTES,
            )?;
            Ok((
                "succeeded".into(),
                None,
                jobs::redact(&serde_json::to_string(&json!({
                    "applied": true,
                    "path": config_path,
                    "enabled": notifications.enabled,
                    "backup": backup,
                }))?),
            ))
        })(),
    };
    drop(plan_lock);
    let (status, job_id, output_preview) =
        result.unwrap_or_else(|error| ("failed".into(), None, format!("{error:#}")));
    let receipt_id = jobs::new_id()?;
    let receipt = Receipt {
        receipt_id: receipt_id.clone(),
        plan_id: plan.plan_id,
        action_id: plan.action_id,
        status,
        job_id,
        summary: plan.summary,
        output_preview: jobs::redact(&output_preview),
        created_utc: jobs::now()?,
    };
    let receipts = state.join("receipts");
    let _lock = managed_fs::lock_directory(&receipts, true)?;
    let path = receipts.join(format!("{receipt_id}.json"));
    managed_fs::regular_file(&path)?;
    ops_files::create_new(&path, &serde_json::to_vec(&receipt)?, 0o600)?;
    Ok(receipt)
}

pub fn list_receipts(state: &Path, limit: usize) -> Result<Vec<Value>> {
    let entries = managed_fs::bounded_entries(&state.join("receipts"), 1024)?;
    let mut receipts = entries
        .into_iter()
        .filter_map(|entry| match read_receipt(&entry.path()) {
            Ok(StoredReceipt::Action(receipt)) => Some(Ok(json!(receipt))),
            Ok(StoredReceipt::Slo(_) | StoredReceipt::Other(_)) => None,
            Err(error) => Some(Err(error)),
        })
        .collect::<Result<Vec<Value>>>()?;
    receipts.sort_by(|a, b| b["created_utc"].as_str().cmp(&a["created_utc"].as_str()));
    receipts.truncate(limit.min(100));
    Ok(receipts)
}

fn now_epoch_ms() -> Result<u64> {
    let millis = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    Ok(u64::try_from(millis).unwrap_or(u64::MAX))
}

struct SystemRemoteTransport<'a> {
    state: &'a Path,
    fleet: &'a schema::Fleet,
}

impl SystemRemoteTransport<'_> {
    fn probe_remote_stop(&self, ssh_identity: Option<&str>) -> Option<bool> {
        let Some(identity) = ssh_identity else {
            return control::read(self.state)
                .ok()
                .map(|c| c.blocks_new_dispatch());
        };
        let remote_argv = vec![
            "sh".to_owned(),
            "-c".to_owned(),
            "p=\"$HOME/.keel/control.json\"; if [ ! -e \"$p\" ]; then printf 'OPEN\\n'; exit 0; fi; [ -f \"$p\" ] && [ ! -L \"$p\" ] && cat \"$p\"".to_owned(),
            "keel-stop-probe".to_owned(),
        ];
        let ssh_argv = remote_dispatch::build_ssh_argv(identity, &remote_argv, 5).ok()?;
        let mut cmd = Command::new(&ssh_argv[0]);
        cmd.args(&ssh_argv[1..]);
        let (status, out) = process::bounded_output_status(&mut cmd, 8).ok()?;
        if !status.success() {
            return None;
        }
        let text = String::from_utf8(out).ok()?;
        let trimmed = text.trim();
        if trimmed == "OPEN" {
            return Some(false);
        }
        if trimmed.len() > 4096 {
            return None;
        }
        let parsed: control::ControlState = serde_json::from_str(trimmed).ok()?;
        Some(parsed.blocks_new_dispatch())
    }

    fn probe_account_ready(&self, ssh_identity: Option<&str>, agent: &str) -> Option<bool> {
        let mut cmd = if let Some(identity) = ssh_identity {
            let remote_argv = remote_dispatch::build_account_readiness_argv(agent).ok()?;
            let ssh_argv = remote_dispatch::build_ssh_argv(
                identity,
                &remote_argv,
                remote_dispatch::ACCOUNT_PROBE_CONNECT_TIMEOUT_SECS,
            )
            .ok()?;
            let mut c = Command::new(&ssh_argv[0]);
            c.args(&ssh_argv[1..]);
            c
        } else {
            let provider = schema::quota_provider_id(agent)?;
            let mut c = Command::new("quota-axi");
            c.args(["--provider", provider, "--json", "--no-credential-refresh"])
                .env_remove("QUOTA_AXI_MAX_AGE");
            c
        };
        let (status, out) = process::bounded_output_status(
            &mut cmd,
            remote_dispatch::ACCOUNT_PROBE_EXEC_TIMEOUT_SECS,
        )
        .ok()?;
        // quota-axi exits 1 when lanes fail while still emitting structured JSON
        // (e.g. auth_required). Any other exit code (127 missing, 255 SSH error) fails closed.
        if !matches!(status.code(), Some(0 | 1))
            || out.len() > remote_dispatch::MAX_ACCOUNT_PROBE_BYTES
        {
            return None;
        }
        let stdout = String::from_utf8(out).ok()?;
        remote_dispatch::parse_remote_account_readiness(&stdout, agent)
    }
}

impl remote_dispatch::RemoteTransport for SystemRemoteTransport<'_> {
    fn probe_host(
        &self,
        host_id: &str,
        ssh_identity: Option<&str>,
        agent: &str,
        workspace_roots: &[String],
        repo: Option<&placement::RepoIdentity>,
        now_ms: u64,
    ) -> remote_dispatch::HostProbeResult {
        let target = match ssh_identity {
            None => process::Target::local(),
            Some(identity) => process::Target::ssh(identity),
        };
        let probed = crate::probe::status(target, None);
        let remote_stop = self.probe_remote_stop(ssh_identity);
        let account_ready = if probed.is_ok() {
            self.probe_account_ready(ssh_identity, agent)
        } else {
            None
        };
        let repo_scan = repo.map(|id| self.scan_repo(host_id, ssh_identity, workspace_roots, id));
        match probed {
            Ok(sys) => {
                let default_policy = schema::Resources::default();
                let policy = self
                    .fleet
                    .hosts
                    .get(host_id)
                    .map_or(&default_policy, |model| &model.resources);
                let verdict = governor::evaluate(&sys.metrics, policy);
                let gov_state = match verdict.state {
                    governor::State::Green => "green",
                    governor::State::Yellow => "yellow",
                    governor::State::Red => "red",
                };
                let agent_present = sys
                    .tools
                    .as_ref()
                    .and_then(|tools| tools.get(agent))
                    .map(|tool| tool.present);
                remote_dispatch::HostProbeResult {
                    host: placement::PlacementHost {
                        id: host_id.to_owned(),
                        reachable: true,
                        received_at_ms: Some(now_ms),
                        remote_stop,
                        governor_state: gov_state.to_owned(),
                        yellow_background_allowed: false,
                        yellow_max_background_workers: None,
                        active_workers: sys.metrics.active_workers,
                        max_concurrent_workers: None,
                        ram_used_bytes: sys.metrics.ram_used_bytes,
                        ram_total_bytes: sys.metrics.ram_total_bytes,
                        max_ram_used_percent: policy.max_ram_used_percent,
                        free_disk_bytes: sys.metrics.free_disk_bytes,
                        min_free_disk_gb: policy.min_free_disk_gb,
                        load_1m: sys.metrics.load_1m,
                        cpu_cores: sys.metrics.cpu_cores,
                        agent_present,
                        account_ready,
                        tags: Vec::new(),
                        repo_state: repo_scan
                            .as_ref()
                            .map(remote_dispatch::RemoteRepoScan::to_repo_state),
                    },
                    repo_scan,
                }
            }
            Err(_) => remote_dispatch::HostProbeResult {
                host: placement::PlacementHost {
                    id: host_id.to_owned(),
                    reachable: false,
                    received_at_ms: None,
                    remote_stop,
                    governor_state: "unavailable".to_owned(),
                    yellow_background_allowed: false,
                    yellow_max_background_workers: None,
                    active_workers: None,
                    max_concurrent_workers: None,
                    ram_used_bytes: None,
                    ram_total_bytes: None,
                    max_ram_used_percent: 85,
                    free_disk_bytes: None,
                    min_free_disk_gb: 20,
                    load_1m: None,
                    cpu_cores: None,
                    agent_present: None,
                    account_ready: None,
                    tags: Vec::new(),
                    repo_state: repo_scan
                        .as_ref()
                        .map(remote_dispatch::RemoteRepoScan::to_repo_state),
                },
                repo_scan,
            },
        }
    }

    fn scan_repo(
        &self,
        _host_id: &str,
        ssh_identity: Option<&str>,
        workspace_roots: &[String],
        repo: &placement::RepoIdentity,
    ) -> remote_dispatch::RemoteRepoScan {
        if workspace_roots.is_empty() {
            return remote_dispatch::RemoteRepoScan::Unsupported {
                reason: "no workspace_roots configured".to_owned(),
            };
        }
        let Ok(scan_argv) = remote_dispatch::build_scan_script_argv(workspace_roots, repo) else {
            return remote_dispatch::RemoteRepoScan::Unsupported {
                reason: "invalid workspace_roots or repository name".to_owned(),
            };
        };
        let mut cmd = if let Some(identity) = ssh_identity {
            let Ok(ssh_argv) = remote_dispatch::build_ssh_argv(identity, &scan_argv, 5) else {
                return remote_dispatch::RemoteRepoScan::NotChecked {
                    reason: "invalid SSH destination".to_owned(),
                };
            };
            let mut c = Command::new(&ssh_argv[0]);
            c.args(&ssh_argv[1..]);
            c
        } else {
            let mut c = Command::new(&scan_argv[0]);
            c.args(&scan_argv[1..]);
            c
        };
        match process::bounded_output_status(&mut cmd, 10) {
            Ok((status, out)) if status.success() => match String::from_utf8(out) {
                Ok(stdout) => remote_dispatch::parse_scan_output(&stdout, workspace_roots, repo),
                Err(_) => remote_dispatch::RemoteRepoScan::NotChecked {
                    reason: "scan output was not valid UTF-8".to_owned(),
                },
            },
            Ok((status, _)) => remote_dispatch::RemoteRepoScan::Unreachable {
                reason: format!("repository scan exited with {status}"),
            },
            Err(err) => remote_dispatch::RemoteRepoScan::NotChecked {
                reason: format!("repository scan failed: {err}"),
            },
        }
    }

    fn guarded_clone(
        &self,
        _host_id: &str,
        ssh_identity: Option<&str>,
        clone_url: &remote_dispatch::ValidatedCloneUrl,
        target: &remote_dispatch::CloneTarget,
        timeout_secs: u64,
    ) -> Result<remote_dispatch::CloneOutcome> {
        let nonce = jobs::new_id()?;
        let temp_name = format!("{}{nonce}", remote_dispatch::TEMP_CLONE_PREFIX);
        let temp_path = format!("{}/{temp_name}", target.root.trim_end_matches('/'));
        let git_argv = remote_dispatch::build_git_clone_argv(clone_url, &temp_path)?;
        let clone_script = "root=\"$1\"; dest=\"$2\"; tmp=\"$3\"; expected=\"$4\"; shift 4; \
             case \"$root\" in '~/'*) root=\"$HOME/${root#~/}\" ;; esac; \
             case \"$dest\" in '~/'*) dest=\"$HOME/${dest#~/}\" ;; esac; \
             case \"$tmp\" in '~/'*) tmp=\"$HOME/${tmp#~/}\" ;; esac; \
             [ -d \"$root\" ] && [ ! -L \"$root\" ] || { printf 'ERR\\troot_missing\\n'; exit 1; }; \
             if [ -e \"$dest\" ] || [ -L \"$dest\" ]; then printf 'ERR\\tclone_path_taken\\n'; exit 1; fi; \
             cleanup() { [ -n \"$tmp\" ] && [ -d \"$tmp\" ] && rm -r -- \"$tmp\" 2>/dev/null || true; }; \
             GIT_TERMINAL_PROMPT=0 \"$@\" || { cleanup; printf 'ERR\\tgit_clone_failed\\n'; exit 1; }; \
             actual=$(git -C \"$tmp\" config --get remote.origin.url 2>/dev/null || true); \
             if [ -z \"$actual\" ]; then cleanup; printf 'ERR\\tmissing_origin\\n'; exit 1; fi; \
             if [ -e \"$dest\" ] || [ -L \"$dest\" ]; then cleanup; printf 'ERR\\tclone_path_taken\\n'; exit 1; fi; \
             mv -n -- \"$tmp\" \"$dest\" || { cleanup; printf 'ERR\\tmove_failed\\n'; exit 1; }; \
             branch=$(git -C \"$dest\" rev-parse --abbrev-ref HEAD 2>/dev/null || true); \
             printf 'OK\\t%s\\t%s\\n' \"$actual\" \"$branch\"";
        let mut remote_argv = vec![
            "sh".to_owned(),
            "-c".to_owned(),
            clone_script.to_owned(),
            "keel-guarded-clone".to_owned(),
            target.root.clone(),
            target.path.clone(),
            temp_path.clone(),
            clone_url.identity.as_str().to_owned(),
        ];
        remote_argv.extend(git_argv);
        let mut cmd = if let Some(identity) = ssh_identity {
            let ssh_argv = remote_dispatch::build_ssh_argv(identity, &remote_argv, 5)?;
            let mut c = Command::new(&ssh_argv[0]);
            c.args(&ssh_argv[1..]);
            c
        } else {
            let mut c = Command::new(&remote_argv[0]);
            c.args(&remote_argv[1..]);
            c
        };
        let bounded = timeout_secs.clamp(5, 600);
        let (status, out) = process::bounded_output_status(&mut cmd, bounded)?;
        let stdout = String::from_utf8(out).context("clone output was not UTF-8")?;
        ensure!(status.success(), "guarded clone failed: {}", stdout.trim());
        let ok_line = stdout
            .lines()
            .find_map(|line| line.strip_prefix("OK\t"))
            .context("guarded clone did not emit confirmation")?;
        let (actual_url, branch) = ok_line.split_once('\t').unwrap_or((ok_line, ""));
        let actual_identity = placement::normalize_remote_url(actual_url)
            .context("cloned repository origin could not be normalized")?;
        ensure!(
            actual_identity == clone_url.identity,
            "cloned repository identity mismatch"
        );
        Ok(remote_dispatch::CloneOutcome {
            path: target.path.clone(),
            temp_dir: temp_path,
            default_branch: (!branch.is_empty()).then(|| branch.to_owned()),
            identity: actual_identity.as_str().to_owned(),
        })
    }

    fn check_admission(
        &self,
        host_id: &str,
        ssh_identity: Option<&str>,
    ) -> Result<remote_dispatch::AdmissionCheck> {
        let stopped = self
            .probe_remote_stop(ssh_identity)
            .context("target stop state unavailable")?;
        let target = match ssh_identity {
            None => process::Target::local(),
            Some(identity) => process::Target::ssh(identity),
        };
        let sys = crate::probe::status(target, None)?;
        let default_policy = schema::Resources::default();
        let policy = self
            .fleet
            .hosts
            .get(host_id)
            .map_or(&default_policy, |model| &model.resources);
        let verdict = governor::evaluate(&sys.metrics, policy);
        let gov_state = match verdict.state {
            governor::State::Green => "green",
            governor::State::Yellow => "yellow",
            governor::State::Red => "red",
        };
        let allowed = !stopped && matches!(verdict.state, governor::State::Green);
        let reason = if stopped {
            Some("stopped".to_owned())
        } else if !allowed {
            Some(format!("governor_{gov_state}"))
        } else {
            None
        };
        Ok(remote_dispatch::AdmissionCheck {
            allowed,
            governor_state: gov_state.to_owned(),
            stopped,
            reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn housekeep_digest_binds_targets_independently_of_size_and_order() -> Result<()> {
        let digest = |bytes, paths: &[&str]| {
            let rows: Vec<_> = paths
                .iter()
                .map(|path| {
                    json!({
                        "category": "cache", "path": path, "estimated_bytes": bytes,
                        "action": "tier1_safe_reclaim"
                    })
                })
                .collect();
            housekeep_preview_digest(&housekeep::FleetReport {
                mode: "dry_run",
                tier: "safe",
                total_estimated_reclaimable_bytes: bytes,
                total_reclaimed_bytes: 0,
                hosts: vec![housekeep::FleetHostOutcome {
                    host_id: "fixture".into(),
                    connection: "local",
                    status: "ok",
                    error: None,
                    report: Some(json!({"candidates": rows, "estimated_reclaimable_bytes": bytes})),
                }],
            })
            .map(|v| v.0)
        };
        let approved = digest(1, &["a", "b"])?;
        assert_eq!(approved, digest(2, &["b", "a"])?);
        assert_ne!(approved, digest(1, &["a", "b", "c"])?);
        assert_ne!(approved, digest(1, &["a", "c"])?);
        Ok(())
    }

    #[test]
    fn stop_control_blocks_confirmation_without_consuming_plan() -> Result<()> {
        let state = managed_fs::absolute(&std::env::temp_dir().join(jobs::new_id()?))?;
        let control = state.join("control.json");
        managed_fs::atomic_write(
            &control,
            br#"{"revoke_l3":true,"paused":false,"block_new":true}"#,
            None,
        )?;
        let plan = plan_action(
            None,
            Request {
                action_id: "backpass.dataset".into(),
                params: json!({}),
            },
            &state,
        )?;
        assert!(plan.requires_confirm);
        for _ in 0..2 {
            let error = confirm_action(&plan.plan_id, &state)
                .err()
                .context("expected blocked confirmation")?;
            assert_eq!(error.to_string(), "control_stop_active");
        }
        assert!(!state.join("jobs").exists());
        fs::remove_dir_all(state)?;
        Ok(())
    }

    fn schema_matches(schema: &Value, value: &Value) -> Result<(), String> {
        if let Some(variants) = schema
            .get("anyOf")
            .or_else(|| schema.get("oneOf"))
            .and_then(Value::as_array)
        {
            if variants.iter().any(|s| schema_matches(s, value).is_ok()) {
                return Ok(());
            }
            return Err(format!("value {value} matched none of anyOf/oneOf"));
        }
        if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
            && !allowed.contains(value)
        {
            return Err(format!("value {value} not in enum {allowed:?}"));
        }
        if let Some(expected_type) = schema.get("type") {
            let type_ok = |kind: &str| match kind {
                "null" => value.is_null(),
                "boolean" => value.is_boolean(),
                "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
                "number" => value.is_number(),
                "string" => value.is_string(),
                "array" => value.is_array(),
                "object" => value.is_object(),
                _ => false,
            };
            let ok = match expected_type {
                Value::String(kind) => type_ok(kind),
                Value::Array(kinds) => kinds.iter().filter_map(Value::as_str).any(type_ok),
                _ => false,
            };
            if !ok {
                return Err(format!("value {value} does not match type {expected_type}"));
            }
        }
        if let Some(text) = value.as_str()
            && let Some(min_len) = schema.get("minLength").and_then(Value::as_u64)
            && (text.chars().count() as u64) < min_len
        {
            return Err(format!("string {text:?} shorter than minLength {min_len}"));
        }
        if let Some(num) = value.as_f64() {
            if let Some(min) = schema.get("minimum").and_then(Value::as_f64)
                && num < min
            {
                return Err(format!("number {num} below minimum {min}"));
            }
            if let Some(max) = schema.get("maximum").and_then(Value::as_f64)
                && num > max
            {
                return Err(format!("number {num} above maximum {max}"));
            }
        }
        if let Some(items) = value.as_array() {
            if let Some(max_items) = schema.get("maxItems").and_then(Value::as_u64)
                && (items.len() as u64) > max_items
            {
                return Err(format!(
                    "array len {} exceeds maxItems {max_items}",
                    items.len()
                ));
            }
            if let Some(item_schema) = schema.get("items") {
                for item in items {
                    schema_matches(item_schema, item)?;
                }
            }
        }
        if let Some(obj) = value.as_object() {
            if let Some(required) = schema.get("required").and_then(Value::as_array) {
                for key in required.iter().filter_map(Value::as_str) {
                    if !obj.contains_key(key) {
                        return Err(format!("missing required property {key:?}"));
                    }
                }
            }
            let props = schema.get("properties").and_then(Value::as_object);
            let deny_extra =
                schema.get("additionalProperties").and_then(Value::as_bool) == Some(false);
            for (key, val) in obj {
                if let Some(prop_schema) = props.and_then(|map| map.get(key)) {
                    schema_matches(prop_schema, val)?;
                } else if deny_extra {
                    return Err(format!("unexpected property {key:?}"));
                }
            }
        }
        Ok(())
    }

    fn setup_schema_for(action_id: &str) -> Value {
        catalog()
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["action_id"] == action_id)
            .unwrap()["schema"]
            .clone()
    }

    #[test]
    fn k11_setup_schemas_are_coherent_and_match_action_registry() {
        let items = catalog().as_array().unwrap().clone();
        let mut seen = std::collections::BTreeSet::new();
        for item in &items {
            let id = item["action_id"].as_str().unwrap();
            assert!(seen.insert(id.to_owned()), "duplicate action_id: {id}");
            let (tier, label) = action_meta(id);
            assert!(matches!(tier, "immediate" | "preview" | "confirm"), "{id}");
            assert_ne!(
                label, "Run action",
                "action {id} fell through to default action_meta"
            );
            assert_eq!(item["tier"], tier);
            assert_eq!(item["confirm_label"], label);
        }

        for id in ["setup.tracing", "setup.schedules", "setup.method_root"] {
            let schema = setup_schema_for(id);
            assert_eq!(schema, setup_hub::action_schema(id).unwrap(), "{id}");
            assert_eq!(schema["type"], "object", "{id}: {schema}");
            assert_eq!(schema["additionalProperties"], false, "{id}: {schema}");
            let props = schema["properties"].as_object().unwrap();
            assert!(!props.is_empty(), "{id} properties must not be empty");
            if let Some(required) = schema.get("required").and_then(Value::as_array) {
                for key in required.iter().filter_map(Value::as_str) {
                    assert!(
                        props.contains_key(key),
                        "{id} requires {key} but omits it from properties"
                    );
                }
            }
        }

        let tracing_schema = setup_schema_for("setup.tracing");
        assert_eq!(tracing_schema["required"], json!(["primary_host"]));

        let custom_item = &setup_schema_for("setup.schedules")["properties"]["custom"]["items"];
        assert_eq!(custom_item["type"], "object");
        assert_eq!(custom_item["additionalProperties"], false);
        let custom_req = custom_item["required"].as_array().unwrap();
        for key in ["id", "host", "kind"] {
            assert!(
                custom_req.iter().any(|v| v.as_str() == Some(key)),
                "custom schedule entry must require {key}: {custom_item}"
            );
        }
    }

    #[test]
    fn k11_setup_payloads_match_schema_and_runtime_planner_without_writing() -> Result<()> {
        let state = managed_fs::absolute(&std::env::temp_dir().join(jobs::new_id()?))?;
        let cfg_path = state.join("fleet.yaml");
        let initial_yaml = "\
schema_version: '2'
rung: 3
hosts:
  local:
    profile: laptop
    connection: {kind: local}
    capabilities: [core]
  worker:
    profile: linux-worker
    connection: {kind: ssh, identity: operator@worker.example}
    capabilities: [core]
topology:
  tracing:
    primary_host: local
    engine: otlp
    port: 4318
    bind_mode: tailnet-only
    export_from: [worker]
";
        managed_fs::atomic_write(&cfg_path, initial_yaml.as_bytes(), None)?;

        let tracing_schema = setup_schema_for("setup.tracing");
        let schedules_schema = setup_schema_for("setup.schedules");
        let method_schema = setup_schema_for("setup.method_root");

        // Good tracing payloads, including omitted vs explicit empty export_from.
        for params in [
            json!({"primary_host": "local"}),
            json!({
                "primary_host": "local",
                "endpoint": "http://127.0.0.1:4318",
                "enabled_agents": ["claude", "codex"],
                "engine": "otlp",
                "experiment_id": "exp-1",
                "retention_max_gb": 5
            }),
            json!({"primary_host": "local", "export_from": []}),
        ] {
            assert!(
                schema_matches(&tracing_schema, &params).is_ok(),
                "schema rejected valid setup.tracing {params}: {tracing_schema}"
            );
            let plan = plan_action(
                Some(&cfg_path),
                Request {
                    action_id: "setup.tracing".into(),
                    params: params.clone(),
                },
                &state,
            )?;
            let rendered = plan.preview.as_ref().unwrap()["rendered_yaml"]
                .as_str()
                .unwrap();
            let parsed = schema::parse(rendered)?;
            let export_from = parsed.topology.tracing.unwrap().export_from;
            if params.get("export_from").is_none() {
                assert!(
                    export_from.contains("worker"),
                    "omitted export_from must inherit existing worker: {params}"
                );
            } else {
                assert!(
                    export_from.is_empty(),
                    "explicit [] export_from must clear existing worker: {params}"
                );
            }
        }

        // Good schedules payloads.
        for params in [
            json!({"presets": ["hygiene_cleanup"]}),
            json!({
                "custom": [{"id": "nightly-clean", "host": "local", "kind": "inspect-clean", "cron": "0 3 * * *"}]
            }),
            json!({
                "custom": [{"id": "hourly-watch", "host": "local", "kind": "watch-resources", "interval_minutes": 60}]
            }),
            json!({"replace": true}),
        ] {
            assert!(
                schema_matches(&schedules_schema, &params).is_ok(),
                "schema rejected valid setup.schedules {params}"
            );
            plan_action(
                Some(&cfg_path),
                Request {
                    action_id: "setup.schedules".into(),
                    params,
                },
                &state,
            )?;
        }

        // Good method_root payloads.
        for params in [
            json!({}),
            json!({
                "kit_root": "~/method-kit",
                "skill_roots": ["~/method-kit/skills"],
                "traces_path": "~/traces",
                "playbooks_path": "~/playbooks"
            }),
        ] {
            assert!(
                schema_matches(&method_schema, &params).is_ok(),
                "schema rejected valid setup.method_root {params}"
            );
            plan_action(
                Some(&cfg_path),
                Request {
                    action_id: "setup.method_root".into(),
                    params,
                },
                &state,
            )?;
        }

        // Previews must leave fleet.yaml untouched.
        assert_eq!(fs::read_to_string(&cfg_path)?, initial_yaml);

        // Bad payloads rejected by both schema and runtime parser/planner.
        let bad_cases = [
            ("setup.tracing", &tracing_schema, json!({})),
            (
                "setup.tracing",
                &tracing_schema,
                json!({"primary_host": "local", "unknown": true}),
            ),
            (
                "setup.tracing",
                &tracing_schema,
                json!({"primary_host": "local", "enabled_agents": ["not-an-agent"]}),
            ),
            (
                "setup.tracing",
                &tracing_schema,
                json!({"primary_host": "local", "engine": "not-an-engine"}),
            ),
            (
                "setup.tracing",
                &tracing_schema,
                json!({"primary_host": "local", "retention_max_gb": 0}),
            ),
            (
                "setup.tracing",
                &tracing_schema,
                json!({"primary_host": "local", "export_from": null}),
            ),
            (
                "setup.schedules",
                &schedules_schema,
                json!({"unexpected": 1}),
            ),
            (
                "setup.schedules",
                &schedules_schema,
                json!({"custom": [{"id": "c1", "host": "local", "kind": "inspect-clean", "extra": 1}]}),
            ),
            (
                "setup.schedules",
                &schedules_schema,
                json!({"custom": [{"id": "c1", "host": "local"}]}),
            ),
            (
                "setup.schedules",
                &schedules_schema,
                json!({"presets": ["bad_preset"]}),
            ),
            (
                "setup.schedules",
                &schedules_schema,
                json!({"custom": [{"id": "c1", "host": "local", "kind": "inspect-clean", "interval_minutes": 0}]}),
            ),
            ("setup.method_root", &method_schema, json!({"extra": "no"})),
            (
                "setup.method_root",
                &method_schema,
                json!({"skill_roots": "not-an-array"}),
            ),
        ];
        for (action_id, schema, params) in bad_cases {
            assert!(
                schema_matches(schema, &params).is_err(),
                "schema unexpectedly accepted {action_id} {params}"
            );
            assert!(
                plan_action(
                    Some(&cfg_path),
                    Request {
                        action_id: action_id.into(),
                        params: params.clone(),
                    },
                    &state,
                )
                .is_err(),
                "planner unexpectedly accepted {action_id} {params}"
            );
        }

        // Verify setup.* actions stay excluded from MCP write adapter.
        let mcp_ctx = crate::mcp_write::WriteContext {
            state_dir: state.clone(),
            read_readiness: Box::new(|| {
                Ok(crate::mcp_write::ReadinessSnapshot {
                    governor_state: "GREEN".into(),
                    allow_background_spawns: true,
                    control_paused: false,
                    control_block_new: false,
                    control_revoke_l3: false,
                    reasons: vec![],
                })
            }),
            list_actions: Box::new(|| Ok(catalog())),
            plan_action: Box::new(|_, _| bail!("must not be called")),
            confirm_action: Box::new(|_| bail!("must not be called")),
            redact: Box::new(|s| s.to_owned()),
        };
        let mcp_catalog = crate::mcp_write::dispatch(&mcp_ctx, "keel_action_catalog", &json!({}))?;
        let mcp_ids: Vec<_> = mcp_catalog["actions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["action_id"].as_str())
            .collect();
        for excluded in ["setup.tracing", "setup.schedules", "setup.method_root"] {
            assert!(!mcp_ids.contains(&excluded), "{excluded} leaked to MCP");
            let err = crate::mcp_write::dispatch(
                &mcp_ctx,
                "keel_action_plan",
                &json!({"action_id": excluded, "params": {}}),
            )
            .unwrap_err();
            assert_eq!(err.to_string(), "action_not_allowed");
        }

        assert_eq!(fs::read_to_string(&cfg_path)?, initial_yaml);
        fs::remove_dir_all(state)?;
        Ok(())
    }
}
