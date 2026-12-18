//! Closed operator actions with a single-use preview and immutable receipt.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    accounts, backpass, catalog, component, control, fleet_deploy, fleet_sync, housekeep, init,
    jobs, managed_fs, method_pack, ops_files, process, ratchet, schema, security, sessions, traces,
};
use keel::setup_hub;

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
    },
    ExperimentRun {
        kind: String,
        path: PathBuf,
        out: Option<PathBuf>,
        plan_sha256: String,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchParams {
    agent: jobs::Agent,
    cwd: PathBuf,
    prompt: String,
    #[serde(default)]
    profile_config_dir: Option<PathBuf>,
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
        "experiment.propose" => ("preview", "Propose skill update"),
        "mcp.proposal_decide" => ("preview", "Review MCP proposal"),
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
        json!({"action_id":"setup.tracing","schema":{"type":"object","additionalProperties":false,"required":["primary_host"]},"summary":"Configure topology.tracing and preview per-agent tracing hooks"}),
        json!({"action_id":"setup.schedules","schema":{"type":"object","additionalProperties":false},"summary":"Configure declared fleet schedules and preview launchd/systemd units"}),
        json!({"action_id":"setup.method_root","schema":{"type":"object","additionalProperties":false},"summary":"Configure method.kit_root and method.skill_roots in fleet.yaml"}),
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
        json!({"action_id":"job.dispatch","schema":{"type":"object","additionalProperties":false,"required":["agent","cwd","prompt"],"properties":{"agent":{"enum":["codex","claude"]},"cwd":{"type":"string"},"prompt":{"type":"string","minLength":1,"maxLength":4000},"profile_config_dir":{"type":"string"}}},"summary":"Start detached worker"}),
        json!({"action_id":"experiment.run","schema":{"type":"object","additionalProperties":false,"required":["kind","path"],"properties":{"kind":{"enum":["experiment","benchmark"]},"path":{"type":"string","minLength":1,"maxLength":4096},"out":{"type":"string","minLength":1,"maxLength":4096}}},"summary":"Run a bounded, isolated paired ablation experiment or benchmark suite"}),
        json!({"action_id":"experiment.propose","schema":{"type":"object","additionalProperties":false,"required":["decision","component_id","kind","target_path","results_path"],"properties":{"decision":{"enum":["retire","keep"]},"component_id":{"type":"string","pattern":"^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$"},"kind":{"enum":["suite","case"]},"target_path":{"type":"string","minLength":1,"maxLength":4096},"results_path":{"type":"string","minLength":1,"maxLength":4096},"l0_lines_saved":{"type":"integer","minimum":0}}},"summary":"Create a reviewable retirement or keep proposal from scored experiment evidence"}),
        json!({"action_id":"mcp.proposal_decide","schema":{"type":"object","additionalProperties":false,"required":["proposal_id","approve"],"properties":{"proposal_id":{"type":"string","pattern":"^[0-9a-f]{64}$"},"approve":{"type":"boolean"}}},"summary":"Approve or dismiss a pending MCP proposal without auto-applying"}),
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
            let candidates: Vec<Value> = host
                .report
                .as_ref()
                .and_then(|r| r.get("candidates"))
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter(|row| row["action"] == "tier1_safe_reclaim")
                        .map(|row| {
                            json!({
                                "category": row["category"],
                                "path": row["path"],
                                "estimated_bytes": row["estimated_bytes"],
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            json!({
                "host_id": host.host_id,
                "status": host.status,
                "estimated_reclaimable_bytes": host
                    .report
                    .as_ref()
                    .and_then(|r| r.get("estimated_reclaimable_bytes"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                "candidates": candidates,
            })
        })
        .collect();
    let digest_payload = serde_json::to_vec(&json!({
        "mode": report.mode,
        "tier": report.tier,
        "total_estimated_reclaimable_bytes": report.total_estimated_reclaimable_bytes,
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
        allowed.push(managed_fs::absolute(&home.join("workspace"))?);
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
        "experiment path must stay inside workspace, examples, or Keel state directory"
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
            let project =
                managed_fs::absolute(&sessions::home()?.join("workspace").join(&params.project))?;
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
            let project =
                managed_fs::absolute(&sessions::home()?.join("workspace").join(&params.project))?;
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
            let params: DispatchParams = serde_json::from_value(params)?;
            Action::JobDispatch {
                config: config_path(config)?,
                agent: params.agent,
                cwd: managed_fs::absolute(&params.cwd)?,
                prompt: params.prompt,
                profile_config_dir: params
                    .profile_config_dir
                    .map(|p| managed_fs::absolute(&p))
                    .transpose()?,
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
            let ctx = crate::experiment_context_for(state.to_path_buf())?;
            ensure_experiment_ready(&ctx)?;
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
            ensure!(
                params.proposal_id.len() == 64
                    && params
                        .proposal_id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "invalid proposal_id"
            );
            let pending = crate::mcp_write::list_pending_proposals(state)?;
            let found = pending
                .into_iter()
                .find(|item| item["proposal_id"].as_str() == Some(params.proposal_id.as_str()))
                .context("pending MCP proposal not found")?;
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
            ..
        } => jobs::validate_kind(
            &jobs::Kind::WorkerDispatch {
                agent: *agent,
                cwd: cwd.clone(),
                prompt: prompt.clone(),
                profile_config_dir: profile_config_dir.clone(),
                remote_identity: None,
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
            "Runs non-interactive quota-axi refresh on target host without returning tokens",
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
        Action::ExperimentPropose { .. } => (
            "Propose skill update",
            "Writes one pending proposal under ~/.keel/proposals without deleting skills or rules",
        ),
        Action::McpProposalDecide { .. } => (
            "Review MCP proposal",
            "Transitions one pending MCP proposal status without auto-applying changes",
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
        Action::AccountRefreshToken {
            provider,
            config_dir,
            ..
        } => {
            let env_prefix = match (provider.as_str(), config_dir.as_deref()) {
                ("claude", Some(dir)) => format!("CLAUDE_CONFIG_DIR={} ", process::shell_word(dir)),
                ("codex", Some(dir)) => format!("CODEX_HOME={} ", process::shell_word(dir)),
                _ => String::new(),
            };
            format!("{env_prefix}quota-axi --provider {provider} --json")
        }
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
            ..
        } => jobs::preview(&jobs::Kind::WorkerDispatch {
            agent: *agent,
            cwd: cwd.clone(),
            prompt: prompt.clone(),
            profile_config_dir: profile_config_dir.clone(),
            remote_identity: None,
        }),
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
        Action::ExperimentPropose { .. } => vec![state.join("proposals")],
        Action::McpProposalDecide { proposal_id, .. } => {
            vec![
                state
                    .join("mcp-proposals")
                    .join(format!("{proposal_id}.json")),
            ]
        }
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
        let detail = jobs::redact(&String::from_utf8_lossy(&stderr));
        let detail = detail.trim();
        if detail.is_empty() {
            bail!("inspect preview failed ({status})");
        }
        bail!("inspect preview failed: {detail}");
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
            Action::ExperimentPropose { .. } => "experiment.propose",
            Action::McpProposalDecide { .. } => "mcp.proposal_decide",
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
            config,
        } => jobs::spawn_after_admission(
            state,
            jobs::Kind::WorkerDispatch {
                agent: *agent,
                cwd: cwd.clone(),
                prompt: prompt.clone(),
                profile_config_dir: profile_config_dir.clone(),
                remote_identity: None,
            },
            config.as_deref(),
            consume,
        )
        .map(|job| ("running".into(), Some(job.job_id), String::new())),
        Action::ExperimentRun {
            kind,
            path,
            out,
            plan_sha256,
        } => (|| -> Result<(String, Option<String>, String)> {
            let ctx = crate::experiment_context_for(state.to_path_buf())?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
