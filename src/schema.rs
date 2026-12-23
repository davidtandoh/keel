use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema, schema_for};
use serde::{Deserialize, Serialize};
use yaml_rust2::parser::{Event, Parser};

use crate::input::{open_regular, read_bounded};

pub const MAX_CONFIG_BYTES: usize = 1024 * 1024;
pub const MAX_FACTORY_MANIFEST_BYTES: usize = 64 * 1024;
// Bound the number of nodes before allocating a YAML value tree.
const MAX_YAML_EVENTS: usize = 32 * 1024;
const MAX_HOSTS: usize = 128;
pub const MAX_HOST_TAGS: usize = 16;
pub const MAX_REQUEST_TAGS: usize = 8;
pub const GIB: u64 = 1024 * 1024 * 1024;
pub const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 4, max = 8))]
    pub track: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 2048))]
    pub fork: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fleet {
    #[schemars(extend("maxProperties" = 64))]
    pub harnesses: Option<BTreeMap<String, HarnessDefinition>>,
    pub pipeline: Option<keel::pipeline::StagePipeline>,
    pub session_backend: Option<SessionBackendConfig>,
    #[serde(default)]
    pub ci_budget: Option<CiBudget>,
    pub quota: Option<Quota>,
    pub host_tools: Option<Vec<String>>,
    pub schema_version: Version,
    pub rung: Rung,
    #[schemars(length(min = 1, max = 128))]
    pub hosts: BTreeMap<String, Host>,
    #[serde(default)]
    pub topology: Topology,
    #[serde(default)]
    #[schemars(length(max = 128))]
    pub schedules: Vec<Schedule>,
    #[serde(default)]
    #[schemars(length(max = 16))]
    pub agent_profiles: Vec<AgentProfile>,
    #[serde(default)]
    pub factories: Vec<ProjectFactory>,
    #[serde(default)]
    pub knowledge: Knowledge,
    #[serde(default)]
    pub method: Option<Method>,
    pub glass: Option<Glass>,
    pub front_door: Option<FrontDoor>,
    pub voice: Option<Voice>,
    #[serde(default)]
    pub notifications: Option<Notifications>,
    pub secrets: Option<Secrets>,
    pub previews: Option<Previews>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<Cleanup>,
    #[serde(default)]
    #[schemars(extend("maxProperties" = 64))]
    pub source_override: BTreeMap<String, SourceOverride>,
    #[serde(skip)]
    #[schemars(skip)]
    pub config_digest: String,
    #[serde(skip)]
    #[schemars(skip)]
    pub config_path: Option<PathBuf>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Quota {
    #[serde(default)]
    pub probe_mode: QuotaProbeMode,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaProbeMode {
    #[default]
    Native,
    FallbackCli,
    CliOnly,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessDefinition {
    #[schemars(length(min = 1, max = 32))]
    #[schemars(inner(length(max = 4096)))]
    pub command: Vec<String>,
    pub provider: Option<String>,
    pub prompt_flag: Option<String>,
    pub resume_flag: Option<String>,
    pub transcript_glob: Option<String>,
}

impl HarnessDefinition {
    fn validate(&self) -> Result<()> {
        ensure!(valid_argv(&self.command), "invalid harness command");
        for flag in [&self.prompt_flag, &self.resume_flag].into_iter().flatten() {
            ensure!(
                flag.starts_with('-')
                    && flag.len() >= 2
                    && flag.len() <= 128
                    && !flag.chars().any(|c| c.is_control() || c.is_whitespace()),
                "invalid harness flag"
            );
        }
        ensure!(
            self.transcript_glob
                .as_deref()
                .is_none_or(valid_factory_path),
            "invalid harness transcript glob"
        );
        Ok(())
    }
}

pub fn quota_provider_id(value: &str) -> Option<&'static str> {
    // Accepted IDs are quota-axi's identifiers. Never expose an account
    // label, arbitrary vendor error, remedy command, or unknown string.
    [
        "claude",
        "codex",
        "cursor",
        "copilot",
        "grok",
        "kimi",
        "zai",
        "agy",
        "alibaba",
        "opencode-go",
        "commandcode",
        "minimax",
        "mimo",
        "deepseek",
        "openrouter",
        "elevenlabs",
        "devin",
        "muse",
        "kiro",
    ]
    .into_iter()
    .find(|id| *id == value)
}

pub(crate) fn valid_argv(argv: &[String]) -> bool {
    (1..=32).contains(&argv.len())
        && argv
            .first()
            .is_some_and(|bin| !bin.trim().is_empty() && !bin.starts_with('-'))
        && argv
            .iter()
            .all(|arg| arg.len() <= 4096 && !arg.contains('\0'))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionBackendKind {
    #[default]
    Auto,
    Herdr,
    Rex,
    Tmux,
    None,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionBackendConfig {
    #[serde(default)]
    pub default: SessionBackendKind,
    #[serde(default = "default_herdr_bin")]
    #[schemars(length(min = 1, max = 4096))]
    pub herdr_bin: Option<String>,
    #[schemars(length(max = 512))]
    #[schemars(regex(
        pattern = r"^(https?|wss?)://(localhost|127\.0\.0\.1|\[::1\])(:[0-9]{1,5})?/?$"
    ))]
    pub rex_url: Option<String>,
    #[serde(default = "default_idle_detach_secs")]
    #[schemars(range(min = 60, max = 86400))]
    pub idle_detach_secs: u64,
}

fn default_herdr_bin() -> Option<String> {
    Some("herdr".into())
}

const fn default_idle_detach_secs() -> u64 {
    900
}

impl Default for SessionBackendConfig {
    fn default() -> Self {
        Self {
            default: SessionBackendKind::Auto,
            herdr_bin: default_herdr_bin(),
            rex_url: None,
            idle_detach_secs: default_idle_detach_secs(),
        }
    }
}

impl SessionBackendConfig {
    fn validate(&self) -> Result<()> {
        ensure!(
            (60..=86400).contains(&self.idle_detach_secs),
            "session backend idle_detach_secs must be 60 to 86400"
        );
        ensure!(
            self.herdr_bin
                .as_deref()
                .is_none_or(|bin| valid_factory_path(bin)
                    && !bin.starts_with('-')
                    && !bin.trim().is_empty()),
            "invalid session backend herdr_bin"
        );
        ensure!(
            self.rex_url.as_deref().is_none_or(valid_rex_url),
            "session backend rex_url must be a loopback origin"
        );
        Ok(())
    }
}

fn valid_rex_url(url: &str) -> bool {
    let Some((scheme, authority)) = url.split_once("://") else {
        return false;
    };
    if !matches!(scheme, "http" | "https" | "ws" | "wss") {
        return false;
    }
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    ["localhost", "127.0.0.1", "[::1]"].into_iter().any(|host| {
        authority.strip_prefix(host).is_some_and(|suffix| {
            suffix.is_empty()
                || suffix.strip_prefix(':').is_some_and(|port| {
                    port.len() <= 5
                        && port.bytes().all(|b| b.is_ascii_digit())
                        && port.parse::<u16>().is_ok_and(|port| port != 0)
                })
        })
    })
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CiBudget {
    pub github_owner: Option<String>,
    #[serde(default = "default_ci_monthly_limit")]
    pub monthly_limit_minutes: u64,
    #[serde(default = "default_ci_warn_percent")]
    pub warn_percent: u8,
    #[serde(default = "default_ci_preempt_percent")]
    pub preempt_percent: u8,
    pub local_verify_host: Option<String>,
    #[serde(default)]
    pub skip_ci_active: bool,
}

fn default_ci_monthly_limit() -> u64 {
    2000
}
fn default_ci_warn_percent() -> u8 {
    70
}
fn default_ci_preempt_percent() -> u8 {
    85
}

impl Default for CiBudget {
    fn default() -> Self {
        Self {
            github_owner: None,
            monthly_limit_minutes: default_ci_monthly_limit(),
            warn_percent: default_ci_warn_percent(),
            preempt_percent: default_ci_preempt_percent(),
            local_verify_host: None,
            skip_ci_active: false,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub enum Version {
    #[serde(rename = "2")]
    Two,
}

impl JsonSchema for Version {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Version".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type": "string", "const": "2"})
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, PartialOrd)]
#[serde(try_from = "u8", into = "u8")]
pub enum Rung {
    One,
    Two,
    Three,
}

impl From<Rung> for u8 {
    fn from(rung: Rung) -> Self {
        match rung {
            Rung::One => 1,
            Rung::Two => 2,
            Rung::Three => 3,
        }
    }
}

impl TryFrom<u8> for Rung {
    type Error = &'static str;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::One),
            2 => Ok(Self::Two),
            3 => Ok(Self::Three),
            _ => Err("rung must be 1, 2, or 3"),
        }
    }
}

impl JsonSchema for Rung {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Rung".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type": "integer", "enum": [1, 2, 3]})
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub session_backend: Option<SessionBackendConfig>,
    pub profile: Profile,
    pub connection: Connection,
    /// HTTP OTLP base URL for this host when it is the trace store.
    #[schemars(length(max = 512))]
    pub tracing_endpoint: Option<String>,
    #[serde(default)]
    pub capabilities: BTreeSet<Capability>,
    #[serde(default)]
    pub resources: Resources,
    /// Absolute or home-relative path to the coordinator checkout on this host.
    #[serde(rename = "coordinator_checkout", alias = "firstmate_checkout")]
    #[schemars(length(min = 2, max = 4096))]
    pub coordinator_checkout: Option<String>,
    /// Operator-declared host tags for placement filtering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 16))]
    #[schemars(inner(
        length(min = 1, max = 32),
        regex(pattern = r"^[a-z0-9][a-z0-9-]{0,31}$")
    ))]
    pub tags: Vec<String>,
    /// Absolute or home-relative workspace roots on this host, in scan and clone priority order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 16))]
    #[schemars(inner(length(min = 2, max = 4096)))]
    pub workspace_roots: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentProfile {
    #[schemars(length(min = 1, max = 64))]
    #[schemars(regex(pattern = "^[a-z0-9._-]{1,64}$"))]
    pub id: String,
    pub harness: AgentHarness,
    #[schemars(length(min = 1, max = 64))]
    pub label: String,
    #[schemars(length(min = 3, max = 128))]
    #[schemars(regex(pattern = r"^~/(?!.*\.\.)[A-Za-z0-9._/-]{1,126}$"))]
    pub config_dir: Option<String>,
    /// Keep this profile in step with the configured method kit. Off by default.
    #[serde(default, alias = "sync_pak")]
    pub sync_method: bool,
    #[serde(default = "enabled")]
    pub trace_export: bool,
    #[serde(default = "enabled")]
    pub dataset_export: bool,
}

const fn enabled() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AgentHarness {
    Claude,
    Codex,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AiDlcMechanism {
    #[default]
    KeelNative,
    KunchenAxi,
    AwsAidlc,
    AnthropicHarness,
    GoogleSpec,
    Poteto,
    Custom,
}

const AI_DLC_COMMAND_PATTERN: &str = r"^[^\u0000-\u001F\u007F-\u009F]+$";

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend(
    "if" = {"properties": {"mechanism": {"const": "custom"}}},
    "then" = {"anyOf": [
        {"required": ["verify_cmd"], "properties": {"verify_cmd": {"type": "string"}}},
        {"required": ["plan_cmd"], "properties": {"plan_cmd": {"type": "string"}}}
    ]}
))]
pub struct AiDlcConfig {
    pub mechanism: AiDlcMechanism,
    #[schemars(length(min = 1, max = 512), regex(pattern = AI_DLC_COMMAND_PATTERN))]
    pub verify_cmd: Option<String>,
    #[schemars(length(min = 1, max = 512), regex(pattern = AI_DLC_COMMAND_PATTERN))]
    pub ship_cmd: Option<String>,
    #[schemars(length(min = 1, max = 512), regex(pattern = AI_DLC_COMMAND_PATTERN))]
    pub plan_cmd: Option<String>,
    #[serde(default)]
    #[schemars(length(max = 16))]
    #[schemars(inner(
        length(min = 1, max = 4096),
        regex(
            pattern = r"^(?!/|~/|[A-Za-z]:|(?:\./)*\.?$)(?!(?:[^/]*/)*\.\.(?:/|$))[^\u0000-\u001F\u007F-\u009F\\]+$"
        )
    ))]
    pub required_artifacts: Vec<String>,
    #[serde(default)]
    pub require_human_phase_gates: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectFactory {
    #[schemars(regex(pattern = "^[a-z0-9_-]{1,64}$"))]
    pub id: String,
    #[schemars(regex(pattern = "^[a-z0-9_-]{1,64}$"))]
    pub label: String,
    #[schemars(length(min = 1, max = 4096))]
    pub context_hub: Option<String>,
    #[schemars(length(min = 1, max = 32))]
    #[schemars(inner(length(min = 1, max = 4096)))]
    pub repos: Vec<String>,
    pub coder_profile: Option<String>,
    pub reviewer_profile: Option<String>,
    pub host_affinity: Option<String>,
    #[serde(default)]
    pub workload: Workload,
    #[schemars(length(min = 1, max = 4096))]
    pub gate_command: Option<String>,
    #[serde(default)]
    pub ai_dlc: Option<AiDlcConfig>,
    #[schemars(length(max = 2048))]
    pub deploy_url: Option<String>,
    #[serde(default = "one_loop")]
    pub max_concurrent_loops: u8,
    #[serde(default = "default_attention_budget")]
    pub attention_budget_per_day: u8,
    pub trace_experiment_id: Option<String>,
    #[serde(skip)]
    #[schemars(skip)]
    source_dir: Option<PathBuf>,
}

const fn one_loop() -> u8 {
    1
}

const fn default_attention_budget() -> u8 {
    3
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Workload {
    Light,
    #[default]
    Standard,
    Heavy,
}

impl Workload {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Standard => "standard",
            Self::Heavy => "heavy",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    Laptop,
    Station,
    LinuxWorker,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Connection {
    Local {},
    Ssh {
        #[schemars(regex(
            pattern = "^([A-Za-z0-9_][A-Za-z0-9_.-]*|[A-Za-z0-9_][A-Za-z0-9_-]*@[A-Za-z0-9][A-Za-z0-9.-]*)$"
        ))]
        #[schemars(length(max = 253))]
        identity: String,
    },
}

#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    Core,
    Hygiene,
    #[serde(alias = "firstmate")]
    Coordinator,
    #[serde(alias = "omnigent")]
    ControlPlane,
    TailnetServe,
    #[serde(alias = "second-mate")]
    CoordinatorHelper,
    Collector,
    TraceStore,
    PrBoard,
    Automations,
    Relay,
    UpgradeSweep,
    HostHealth,
    CliUpdate,
    ToolUpdate,
    ForkSync,
    TraceCopy,
    MlflowGateway,
}

impl Capability {
    fn minimum_rung(self) -> Rung {
        match self {
            Self::Core | Self::Hygiene => Rung::One,
            Self::Coordinator
            | Self::ControlPlane
            | Self::TailnetServe
            | Self::TraceStore
            | Self::MlflowGateway => Rung::Two,
            _ => Rung::Three,
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Resources {
    #[schemars(range(min = 1))]
    pub max_concurrent_workers: u16,
    #[schemars(range(min = 1))]
    pub worker_idle_timeout_s: u32,
    pub supervisor_idle_timeout_s: u32,
    #[schemars(range(min = 1))]
    pub min_free_disk_gb: u32,
    #[schemars(range(min = 1))]
    pub max_swap_mb: u32,
    #[schemars(range(min = 1, max = 99))]
    pub max_ram_used_percent: u8,
    #[schemars(range(min = 2, max = 100))]
    pub red_ram_used_percent: u8,
    #[schemars(range(min = 2))]
    pub red_swap_mb: Option<u32>,
    #[schemars(range(min = 1))]
    pub red_free_disk_gb: Option<u32>,
    pub yellow_max_background_workers: u16,
    #[schemars(range(min = 2))]
    pub cold_swap_ceiling_mb: Option<u32>,
    pub spotlight_exclude_managed_dirs: bool,
}

impl Default for Resources {
    fn default() -> Self {
        Self {
            max_concurrent_workers: 2,
            worker_idle_timeout_s: 1800,
            supervisor_idle_timeout_s: 0,
            min_free_disk_gb: 20,
            max_swap_mb: 1024,
            max_ram_used_percent: 85,
            red_ram_used_percent: 95,
            red_swap_mb: None,
            red_free_disk_gb: None,
            yellow_max_background_workers: 0,
            cold_swap_ceiling_mb: None,
            spotlight_exclude_managed_dirs: true,
        }
    }
}

impl Resources {
    pub fn critical_swap_bytes(&self) -> u64 {
        self.red_swap_mb
            .map_or(u64::from(self.max_swap_mb) * 3, u64::from)
            * MIB
    }

    pub fn cold_swap_ceiling_bytes(&self) -> u64 {
        self.cold_swap_ceiling_mb
            .map_or_else(|| self.critical_swap_bytes(), |mb| u64::from(mb) * MIB)
    }

    pub fn critical_disk_bytes(&self) -> u64 {
        self.red_free_disk_gb
            .map_or(u64::from(self.min_free_disk_gb) * GIB / 2, |gb| {
                u64::from(gb) * GIB
            })
    }
}

#[derive(Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Topology {
    pub control_plane: Option<ControlPlane>,
    pub tracing: Option<Tracing>,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ControlPlane {
    /// Host that runs the control plane.
    #[serde(alias = "omnigent_host")]
    pub host: String,
    /// Optional private HTTPS origin for the Studio operator link.
    #[serde(alias = "omnigent_url", skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional display name. Studio shows "Control plane" when it is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 64))]
    pub label: Option<String>,
    /// Optional control-plane CLI name, checked by `keel doctor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 64))]
    #[schemars(regex(pattern = "^[a-z0-9._-]{1,64}$"))]
    pub adapter: Option<String>,
    pub exposure: Exposure,
}

#[derive(Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Exposure {
    Localhost,
    TailscaleServe,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tracing {
    #[serde(default, rename = "engine")]
    pub backend: TracingBackend,
    #[serde(default = "default_tracing_port")]
    #[schemars(range(min = 1024, max = 65535))]
    pub port: u16,
    #[serde(default)]
    pub bind_mode: TracingBindMode,
    #[serde(default = "default_export_timeout")]
    #[schemars(range(min = 200, max = 30000))]
    pub export_timeout_ms: u32,
    #[serde(default = "default_spool_max_mb")]
    #[schemars(range(min = 1, max = 1024))]
    pub spool_max_mb: u32,
    pub primary_host: String,
    #[schemars(range(min = 1))]
    pub retention_max_gb: Option<u32>,
    #[serde(default)]
    pub export_from: BTreeSet<String>,
    pub experiment_id: Option<String>,
    pub ingest_url: Option<String>,
    pub ui_url: Option<String>,
    pub redactor_port: Option<u16>,
    pub remote_state_dir: Option<String>,
}

pub const fn default_tracing_port() -> u16 {
    5000
}

pub const fn default_export_timeout() -> u32 {
    2000
}

pub const fn default_spool_max_mb() -> u32 {
    50
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "TracingEngine")]
pub enum TracingBackend {
    Local,
    KeelHub,
    Langfuse,
    Phoenix,
    #[default]
    Mlflow,
    Otlp,
}

impl TracingBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::KeelHub => "keel-hub",
            Self::Langfuse => "langfuse",
            Self::Phoenix => "phoenix",
            Self::Mlflow => "mlflow",
            Self::Otlp => "otlp",
        }
    }

    pub const fn default_port(self) -> u16 {
        match self {
            Self::Local => 7420,
            Self::KeelHub | Self::Otlp => 4318,
            Self::Langfuse => 3000,
            Self::Phoenix => 6006,
            Self::Mlflow => default_tracing_port(),
        }
    }

    pub const fn protocol(self) -> &'static str {
        match self {
            Self::KeelHub => "http/json",
            _ => "http/protobuf",
        }
    }

    pub const fn ingest_path(self) -> &'static str {
        match self {
            Self::Local => "",
            Self::Langfuse => "/api/public/otel/v1/traces",
            _ => "/v1/traces",
        }
    }
}

#[derive(Debug, Default, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum TracingBindMode {
    #[default]
    TailnetOnly,
    Loopback,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub id: String,
    pub host: String,
    pub kind: ScheduleKind,
    pub cron: String,
    pub thresholds: Option<ScheduleThresholds>,
    pub on_breach: Option<OnBreach>,
    pub dry_run: Option<bool>,
    pub backup_dest: Option<String>,
    pub mlflow_db: Option<String>,
    #[serde(default)]
    pub target_repos: Vec<String>,
    pub emit_skill_proposals: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[schemars(extend("enum" = ["watch-resources", "inspect-clean", "trace-retention", "backpass", "retro", "fork-sync", "ci-health", "tool-update", "state-backup", "notify-eval"]))]
pub enum ScheduleKind {
    WatchResources,
    InspectClean,
    TraceRetention,
    #[serde(alias = "retro")]
    Backpass,
    ForkSync,
    CiHealth,
    ToolUpdate,
    StateBackup,
    NotifyEval,
}

impl ScheduleKind {
    pub fn implemented(&self) -> bool {
        !matches!(self, Self::TraceRetention | Self::ForkSync | Self::CiHealth)
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleThresholds {
    pub max_swap_mb: Option<u32>,
    pub min_free_disk_gb: Option<u32>,
    pub max_orphan_proc_age_min: Option<u32>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnBreach {
    #[serde(default)]
    pub safe_cleanup: bool,
    pub notify_target: Option<CoordinatorBridge>,
}

/// Host housekeeping settings for `keel cleanup`.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Cleanup {
    /// Extra directories to search for Git worktrees, absolute or starting with `~/`.
    /// They only widen discovery. Approval and protection rules stay the same.
    #[schemars(length(max = 32))]
    #[schemars(inner(length(min = 1, max = 4096)))]
    pub worktree_roots: Vec<String>,
}

impl Cleanup {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.worktree_roots.len() <= 32,
            "cleanup.worktree_roots must contain at most 32 entries"
        );
        ensure!(
            self.worktree_roots
                .iter()
                .all(|root| valid_worktree_root(root)),
            "invalid cleanup.worktree_roots path: use an absolute or ~/ path without parent traversal"
        );
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Knowledge {
    pub adapter: KnowledgeAdapter,
    pub source_path: Option<String>,
    pub insertion_policy: InsertionPolicy,
    pub retrieval_policy: RetrievalPolicy,
    #[schemars(range(min = 1))]
    pub max_preload_tokens: Option<u32>,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum KnowledgeAdapter {
    #[default]
    GitMarkdownFts,
    ObsidianVault,
    HybridVector,
    ExternalMcp,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum InsertionPolicy {
    #[default]
    ProposalFirst,
    AutoStaged,
    ReadOnly,
}

#[derive(Debug, Default, Deserialize, JsonSchema, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RetrievalPolicy {
    #[default]
    ExplicitTool,
    TaskScopedPreload,
    Hybrid,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Method {
    /// Local method checkout, relative to this manifest, absolute, or home-relative.
    #[serde(default)]
    pub path: Option<String>,
    /// Directory of local backpass receipts, or a single JSONL file.
    #[serde(default)]
    pub traces_path: Option<String>,
    /// Playbooks directory, relative to this manifest, absolute, or home-relative.
    #[serde(default)]
    pub playbooks_path: Option<String>,
    /// Optional PAK or method kit root directory, relative to this manifest, absolute, or home-relative.
    #[serde(default)]
    pub kit_root: Option<String>,
    /// Additional skill root directories to discover skills from.
    #[serde(default)]
    #[schemars(length(max = 32))]
    #[schemars(inner(length(min = 1, max = 4096)))]
    pub skill_roots: Vec<String>,
}

pub type MethodConfig = Method;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Glass {
    pub adapter: GlassAdapter,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum GlassAdapter {
    Omnigent,
    T3code,
    Herdr,
    Terminal,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrontDoor {
    pub adapter: FrontDoorAdapter,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FrontDoorAdapter {
    #[serde(rename = "external-relay", alias = "grok-bot")]
    ExternalRelay,
}

impl FrontDoorAdapter {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ExternalRelay => "external-relay",
        }
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Voice {
    #[serde(default)]
    pub enabled: bool,
    pub provider: VoiceProvider,
    pub transport: VoiceTransport,
    pub coordinator_bridge: CoordinatorBridge,
    pub tier2_policy: Tier2Policy,
}

#[derive(Debug, Deserialize, JsonSchema, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum VoiceProvider {
    OpenaiRealtime,
    GeminiLive,
    GrokVoice,
    Local,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum VoiceTransport {
    KeelUiWebrtc,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CoordinatorBridge {
    #[serde(rename = "coordinator-inbox", alias = "firstmate-inbox")]
    CoordinatorInbox,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Tier2Policy {
    VisualConfirm,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Secrets {
    #[serde(default)]
    pub provider: SecretsProvider,
    /// HTTPS origin of a self-hosted Infisical instance on a Tailscale address.
    pub endpoint: Option<String>,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SecretsProvider {
    #[default]
    Keychain,
    Infisical,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Previews {
    pub adapter: PreviewAdapter,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub exposure: PreviewExposure,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PreviewAdapter {
    TailscaleServe,
}

#[derive(Debug, Default, Deserialize, JsonSchema, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PreviewExposure {
    #[default]
    TailnetOnly,
}

pub fn load(path: &Path) -> Result<Fleet> {
    Ok(load_document(path)?.0)
}

pub fn load_document(path: &Path) -> Result<(Fleet, serde_yaml_ng::Value)> {
    let (mut fleet, document) = parse_document(&read_source(path)?)?;
    fleet.set_config_path(path)?;
    Ok((fleet, document))
}

pub fn load_with_source(path: &Path) -> Result<(Fleet, String)> {
    let body = read_source(path)?;
    let mut fleet = parse(&body)?;
    fleet.set_config_path(path)?;
    Ok((fleet, body))
}

fn read_source(path: &Path) -> Result<String> {
    let file = open_regular(path, OpenOptions::new().read(true), false).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            anyhow::anyhow!("config file not found: {}", path.display())
        } else {
            anyhow::Error::new(error)
                .context("open fleet config (requires a regular, non-symlink file)")
        }
    })?;
    ensure!(
        file.metadata()?.len() <= MAX_CONFIG_BYTES as u64,
        "fleet config exceeds 1 MiB"
    );
    let body = read_bounded(file, MAX_CONFIG_BYTES).context("read fleet config")?;
    ensure!(body.len() <= MAX_CONFIG_BYTES, "fleet config exceeds 1 MiB");
    String::from_utf8(body).context("fleet config must be UTF-8")
}

pub fn parse(body: &str) -> Result<Fleet> {
    Ok(parse_document(body)?.0)
}

pub fn parse_factory(body: &str, fleet: &Fleet) -> Result<ProjectFactory> {
    ensure!(
        body.len() <= MAX_FACTORY_MANIFEST_BYTES,
        "hub factory manifest exceeds 64 KiB"
    );
    check_yaml(body)?;
    let factory: ProjectFactory = serde_yaml_ng::from_str(body)
        .map_err(|error| yaml_diagnostic("invalid factory field or duplicate key", &error))?;
    factory.validate(fleet)?;
    Ok(factory)
}

pub fn parse_document(body: &str) -> Result<(Fleet, serde_yaml_ng::Value)> {
    ensure!(body.len() <= MAX_CONFIG_BYTES, "fleet config exceeds 1 MiB");
    check_yaml(body)?;
    // A YAML mapping rejects duplicate keys before deserialization into a Rust map.
    let document: serde_yaml_ng::Value = serde_yaml_ng::from_str(body)
        .map_err(|error| yaml_diagnostic("invalid YAML or duplicate mapping key", &error))?;
    ensure!(
        document
            .get("schema_version")
            .and_then(serde_yaml_ng::Value::as_str)
            == Some("2"),
        "schema_version must be the string \"2\""
    );
    let mut fleet: Fleet = serde_yaml_ng::from_str(body).map_err(|error| {
        yaml_diagnostic(
            "unknown field, missing field, or invalid field value",
            &error,
        )
    })?;
    // Keep the source document intact for config edits. Its key presence
    // distinguishes an omitted override from an explicit null.
    if let Some(defaults) = &fleet.session_backend {
        for (id, host) in &mut fleet.hosts {
            if let Some(config) = &mut host.session_backend {
                let fields = &document["hosts"][id.as_str()]["session_backend"];
                if fields.get("default").is_none() {
                    config.default = defaults.default;
                }
                if fields.get("herdr_bin").is_none() {
                    config.herdr_bin.clone_from(&defaults.herdr_bin);
                }
                if fields.get("rex_url").is_none() {
                    config.rex_url.clone_from(&defaults.rex_url);
                }
                if fields.get("idle_detach_secs").is_none() {
                    config.idle_detach_secs = defaults.idle_detach_secs;
                }
            }
        }
    }
    if let Some(tracing) = &mut fleet.topology.tracing
        && document["topology"]["tracing"].get("port").is_none()
    {
        tracing.port = tracing.backend.default_port();
    }
    fleet.validate()?;
    // FNV-1a identifies the exact source revision for receipts.
    let digest = body.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    fleet.config_digest = format!("fnv1a64:{digest:016x}");
    Ok((fleet, document))
}

fn yaml_diagnostic(reason: &str, error: &serde_yaml_ng::Error) -> anyhow::Error {
    // Parser messages can contain keys or values supplied by the manifest.
    match error.location() {
        Some(location) => anyhow::anyhow!(
            "{reason} at line {}, column {}",
            location.line(),
            location.column()
        ),
        None => anyhow::anyhow!("{reason}"),
    }
}

pub fn check_yaml(body: &str) -> Result<()> {
    check_yaml_structure(body, true)
}

pub fn check_yaml_structure(body: &str, strict_scalars: bool) -> Result<()> {
    let mut parser = Parser::new_from_str(body);
    let mut depth = 0;
    let mut documents = 0;
    for _ in 0..MAX_YAML_EVENTS {
        let (event, mark) = parser.next_token().map_err(|error| {
            anyhow::anyhow!(
                "invalid fleet YAML syntax at line {}",
                error.marker().line()
            )
        })?;
        match event {
            Event::StreamEnd => return Ok(()),
            Event::DocumentStart => {
                documents += 1;
                ensure!(
                    documents == 1,
                    "fleet config must contain one YAML document"
                );
            }
            Event::Scalar(text, _, 0, None) if strict_scalars => {
                ensure!(
                    text != "<<" && !["$(", "${", "`"].iter().any(|token| text.contains(token)),
                    "merge keys and shell interpolation are forbidden at line {}",
                    mark.line()
                );
                ensure!(
                    !text.split(['/', '\\']).any(|component| component == "..")
                        && !text.chars().any(char::is_control),
                    "path traversal and control characters are forbidden at line {}",
                    mark.line()
                );
            }
            Event::Scalar(_, _, 0, None) => (),
            Event::MappingStart(0, None) | Event::SequenceStart(0, None) => {
                depth += 1;
                ensure!(depth <= 32, "fleet config nesting exceeds 32 levels");
            }
            Event::MappingEnd | Event::SequenceEnd => depth -= 1,
            Event::Scalar(..)
            | Event::Alias(..)
            | Event::MappingStart(..)
            | Event::SequenceStart(..) => {
                bail!(
                    "YAML anchors, aliases and tags are forbidden at line {}",
                    mark.line()
                );
            }
            _ => (),
        }
    }
    bail!("fleet config contains too many YAML events (limit: {MAX_YAML_EVENTS})")
}

/// Validate one Spec 54 host or placement tag (`^[a-z0-9][a-z0-9-]{0,31}$`).
pub fn valid_host_tag(tag: &str) -> bool {
    (1..=32).contains(&tag.len())
        && tag
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && tag
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn valid_id(id: &str) -> bool {
    id.len() <= 63
        && id.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub fn valid_ssh(identity: &str) -> bool {
    let (user, host) = identity.split_once('@').unzip();
    let host = host.unwrap_or(identity);
    identity.len() <= 253
        && user.is_none_or(|user| {
            user.as_bytes()
                .first()
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
                && user
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        })
        && host
            .as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_alphanumeric() || (user.is_none() && *c == b'_'))
        && host.bytes().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.') || (c == b'_' && user.is_none())
        })
}

pub(crate) fn is_loopback_origin(endpoint: &str) -> bool {
    let Some(authority) = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"))
    else {
        return false;
    };
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

pub fn hub_origin(primary: &str, connection: &Connection, port: u16) -> String {
    let address = match connection {
        Connection::Local {} => primary,
        Connection::Ssh { identity } => identity.rsplit('@').next().unwrap_or(primary),
    };
    format!("https://{address}:{port}")
}

fn valid_tracing_endpoint(endpoint: &str) -> bool {
    if endpoint.len() > 512 {
        return false;
    }
    let Some(authority) = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"))
    else {
        return false;
    };
    let valid_port = |port: &str| {
        port.bytes().all(|c| c.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|p| p != 0)
    };
    if let Some(address) = authority.strip_prefix('[') {
        return address.split_once(']').is_some_and(|(address, suffix)| {
            address.parse::<Ipv6Addr>().is_ok()
                && (suffix.is_empty() || suffix.strip_prefix(':').is_some_and(valid_port))
        });
    }
    let (host, port) = authority.split_once(':').unzip();
    let host = host.unwrap_or(authority);
    port.is_none_or(valid_port)
        && host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label.starts_with(|c: char| c.is_ascii_alphanumeric())
                && label.ends_with(|c: char| c.is_ascii_alphanumeric())
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

pub fn valid_factory_path(path: &str) -> bool {
    (1..=4096).contains(&path.len())
        && !path.split(['/', '\\']).any(|part| part == "..")
        && !path.chars().any(char::is_control)
}

/// A scan root that means the same directory from any working directory.
pub fn valid_worktree_root(path: &str) -> bool {
    valid_factory_path(path) && (path.starts_with('/') || path.starts_with("~/"))
}

impl AiDlcConfig {
    fn validate(&self) -> Result<()> {
        for (field, command) in [
            ("verify_cmd", &self.verify_cmd),
            ("ship_cmd", &self.ship_cmd),
            ("plan_cmd", &self.plan_cmd),
        ] {
            ensure!(
                command.as_deref().is_none_or(|command| {
                    !command.trim().is_empty()
                        && command.chars().count() <= 512
                        && !command.chars().any(char::is_control)
                }),
                "invalid factory ai_dlc {field}"
            );
        }
        ensure!(
            self.mechanism != AiDlcMechanism::Custom
                || self.verify_cmd.is_some()
                || self.plan_cmd.is_some(),
            "custom factory ai_dlc requires verify_cmd or plan_cmd"
        );
        ensure!(
            self.required_artifacts.len() <= 16,
            "factory ai_dlc allows at most 16 required_artifacts"
        );
        ensure!(
            self.required_artifacts.iter().all(|path| {
                valid_factory_path(path)
                    && !path.starts_with('/')
                    && !path.starts_with("~/")
                    && !path.contains('\\')
                    && !matches!(path.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
                    && Path::new(path)
                        .components()
                        .any(|part| matches!(part, std::path::Component::Normal(_)))
            }),
            "factory ai_dlc required_artifacts must use repository-relative paths"
        );
        Ok(())
    }
}

fn valid_deploy_url(url: &str) -> bool {
    if url.len() > 2048
        || url.contains(['@', '\\', '?', '#'])
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = &url[..scheme.len() + 3 + rest.find('/').unwrap_or(rest.len())];
    (authority.starts_with("https://")
        || authority.starts_with("http://127.0.0.1:")
        || authority.starts_with("http://localhost:"))
        && valid_tracing_endpoint(authority)
}

pub fn valid_source_url(value: &str) -> bool {
    if value.is_empty()
        || value.len() > 2048
        || value.contains(['@', '\\'])
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
        || value.split(['/', '\\']).any(|part| part == "..")
    {
        return false;
    }
    if let Some((scheme, rest)) = value.split_once("://") {
        let valid_scheme = !scheme.is_empty()
            && scheme
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_lowercase)
            && scheme.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'.' | b'-')
            });
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        return valid_scheme && !authority.is_empty();
    }
    true
}

pub fn valid_agent_profile_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
}

fn valid_experiment_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

impl ProjectFactory {
    pub fn ai_dlc_mechanism(&self) -> AiDlcMechanism {
        self.ai_dlc
            .as_ref()
            .map_or(AiDlcMechanism::KeelNative, |config| config.mechanism)
    }

    pub fn effective_verify_cmd(&self) -> Option<&str> {
        self.ai_dlc
            .as_ref()
            .and_then(|config| config.verify_cmd.as_deref())
            .or(self.gate_command.as_deref())
    }

    pub fn declared_path(&self, path: &str) -> PathBuf {
        match &self.source_dir {
            Some(dir) if !path.starts_with("~/") => dir.join(path),
            _ => PathBuf::from(path),
        }
    }

    fn validate(&self, fleet: &Fleet) -> Result<()> {
        let slug = |value: &str| {
            (1..=64).contains(&value.len())
                && value.bytes().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_')
                })
        };
        ensure!(slug(&self.id), "invalid factory ID");
        ensure!(slug(&self.label), "invalid factory label");
        ensure!(
            (1..=32).contains(&self.repos.len()),
            "factory repos must contain 1 to 32 entries"
        );
        ensure!(
            self.repos.iter().all(|path| valid_factory_path(path)),
            "factory repos must use paths without parent traversal or control characters"
        );
        ensure!(
            self.context_hub.as_deref().is_none_or(valid_factory_path),
            "invalid factory context_hub path"
        );
        ensure!(
            self.host_affinity
                .as_ref()
                .is_none_or(|id| fleet.hosts.contains_key(id)),
            "factory host_affinity references an unknown host"
        );
        for (name, profile) in [
            ("coder_profile", &self.coder_profile),
            ("reviewer_profile", &self.reviewer_profile),
        ] {
            if let Some(id) = profile {
                ensure!(valid_agent_profile_id(id), "invalid factory {name} ID");
                ensure!(
                    fleet.agent_profiles.is_empty()
                        || fleet.agent_profiles.iter().any(|profile| profile.id == *id),
                    "factory {name} references an unknown agent profile"
                );
            }
        }
        ensure!(
            self.gate_command
                .as_ref()
                .is_none_or(|command| (1..=4096).contains(&command.len())),
            "invalid factory gate_command"
        );
        if let Some(config) = &self.ai_dlc {
            config.validate()?;
        }
        ensure!(
            self.deploy_url.as_deref().is_none_or(valid_deploy_url),
            "factory deploy_url must be a safe HTTPS or loopback HTTP URL"
        );
        ensure!(
            self.trace_experiment_id
                .as_deref()
                .is_none_or(valid_experiment_id),
            "invalid factory trace_experiment_id"
        );
        Ok(())
    }
}

impl Fleet {
    pub fn resolve_harness(&self, name: &str) -> Option<HarnessDefinition> {
        if let Some(entry) = self
            .harnesses
            .as_ref()
            .and_then(|registry| registry.get(name))
        {
            return Some(entry.clone());
        }
        let (args, prompt, resume) = match name {
            "claude" => (&["-p"][..], None, Some("--resume")),
            "codex" => (&["exec"][..], None, None),
            "agy" => (&[][..], Some("--prompt"), Some("--resume")),
            "opencode" => (&["run"][..], None, Some("--continue")),
            "kiro" => (&["chat", "--no-interactive"][..], None, None),
            "grok" => (&[][..], Some("--prompt"), None),
            _ => return None,
        };
        Some(HarnessDefinition {
            command: std::iter::once(name)
                .chain(args.iter().copied())
                .map(str::to_owned)
                .collect(),
            provider: None,
            prompt_flag: prompt.map(str::to_owned),
            resume_flag: resume.map(str::to_owned),
            transcript_glob: (name == "agy")
                .then(|| "~/.gemini/antigravity-cli/brain/*/transcript.jsonl".into()),
        })
    }

    fn set_config_path(&mut self, path: &Path) -> Result<()> {
        if !self.factories.is_empty() {
            let parent = path
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let source_dir = parent
                .canonicalize()
                .context("resolve the fleet config directory")?;
            for factory in &mut self.factories {
                factory.source_dir = Some(source_dir.to_owned());
            }
        }
        self.config_path = Some(path.to_owned());
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        if let Some(registry) = &self.harnesses {
            ensure!(
                registry.len() <= 64,
                "harnesses must contain at most 64 entries"
            );
            for (name, entry) in registry {
                ensure!(valid_agent_profile_id(name), "invalid harness name");
                entry.validate()?;
            }
        }
        if let Some(pipeline) = &self.pipeline {
            pipeline.validate()?;
        }
        if let Some(config) = &self.session_backend {
            config.validate()?;
        }
        ensure!(
            self.source_override.len() <= 64,
            "source_override must contain at most 64 entries"
        );
        for (component, entry) in &self.source_override {
            ensure!(
                valid_agent_profile_id(component)
                    && !component.starts_with('.')
                    && !component.starts_with('-'),
                "invalid source_override component name"
            );
            if let Some(track) = &entry.track {
                ensure!(
                    matches!(track.as_str(), "upstream" | "fork"),
                    "source_override track must be \"upstream\" or \"fork\""
                );
            }
            if let Some(fork) = &entry.fork {
                ensure!(
                    valid_source_url(fork),
                    "source_override fork must be a valid URL/ref without whitespace, control characters, or embedded credentials"
                );
            }
        }
        ensure!(
            self.agent_profiles.len() <= 16,
            "agent_profiles must contain at most 16 entries"
        );
        let mut profile_ids = BTreeSet::new();
        for profile in &self.agent_profiles {
            ensure!(
                valid_agent_profile_id(&profile.id) && profile_ids.insert(&profile.id),
                "invalid or duplicate agent profile ID"
            );
            ensure!(
                (1..=64).contains(&profile.label.chars().count()),
                "agent profile label must be 1 to 64 characters"
            );
            if let Some(path) = &profile.config_dir {
                ensure!(
                    (3..=128).contains(&path.len())
                        && path.starts_with("~/")
                        && !path.contains("..")
                        && path[2..].bytes().all(|byte| byte.is_ascii_alphanumeric()
                            || matches!(byte, b'.' | b'_' | b'/' | b'-')),
                    "agent profile config_dir must be a safe ~/ path"
                );
            }
        }
        let mut factory_ids = BTreeSet::new();
        for (index, factory) in self.factories.iter().enumerate() {
            factory
                .validate(self)
                .with_context(|| format!("factory entry {}", index + 1))?;
            ensure!(factory_ids.insert(&factory.id), "duplicate factory ID");
        }
        ensure!(
            (1..=MAX_HOSTS).contains(&self.hosts.len()),
            "hosts must contain 1 to 128 entries"
        );
        let mut locals = 0;
        for (index, (id, host)) in self.hosts.iter().enumerate() {
            let number = index + 1;
            if let Some(config) = &host.session_backend {
                config
                    .validate()
                    .with_context(|| format!("host entry {number}"))?;
            }
            ensure!(
                valid_id(id) && id != "all",
                "invalid host ID in host entry {number}"
            );
            match &host.connection {
                Connection::Local {} => locals += 1,
                Connection::Ssh { identity } => ensure!(
                    self.rung >= Rung::Two && valid_ssh(identity),
                    "host entry {number}: SSH needs Rung 2 or 3 and a valid SSH alias or user@host"
                ),
            }
            ensure!(
                host.profile != Profile::LinuxWorker || self.rung == Rung::Three,
                "host entry {number}: linux-worker requires Rung 3"
            );
            ensure!(
                host.tracing_endpoint
                    .as_deref()
                    .is_none_or(valid_tracing_endpoint),
                "host {id}: tracing_endpoint must be an HTTP(S) URL with a host and optional port"
            );
            for capability in &host.capabilities {
                ensure!(
                    capability.minimum_rung() <= self.rung,
                    "host entry {number}: capability {capability:?} requires a higher rung"
                );
            }
            if let Some(path) = &host.coordinator_checkout {
                ensure!(
                    path.len() <= 4096
                        && path
                            .strip_prefix("~/")
                            .or_else(|| path.strip_prefix('/'))
                            .is_some_and(|relative| {
                                !relative.is_empty()
                                    && !relative.split('/').any(|part| part == "..")
                            })
                        && !path.chars().any(char::is_control),
                    "host {id}: coordinator_checkout must be an absolute or ~/ path without parent traversal or control characters"
                );
            }
            ensure!(
                host.tags.len() <= MAX_HOST_TAGS,
                "host {id}: tags must contain at most {MAX_HOST_TAGS} entries"
            );
            let mut seen_tags = BTreeSet::new();
            for tag in &host.tags {
                ensure!(
                    valid_host_tag(tag),
                    "host {id}: invalid tag '{tag}' (expected ^[a-z0-9][a-z0-9-]{{0,31}}$)"
                );
                ensure!(
                    seen_tags.insert(tag.as_str()),
                    "host {id}: duplicate tag '{tag}'"
                );
            }
            ensure!(
                host.workspace_roots.len() <= keel::workspace_roots::MAX_ROOTS,
                "host {id}: workspace_roots must contain at most {} entries",
                keel::workspace_roots::MAX_ROOTS
            );
            for root in &host.workspace_roots {
                ensure!(
                    keel::workspace_roots::valid_root_entry(root),
                    "host {id}: invalid workspace_roots entry '{root}' (use an absolute or ~/ path without parent traversal)"
                );
            }
            host.resources
                .validate()
                .with_context(|| format!("host entry {number}: invalid resources"))?;
        }
        ensure!(locals <= 1, "at most one host may have a local connection");
        if self.rung == Rung::One {
            ensure!(
                self.hosts.len() == 1 && locals == 1,
                "Rung 1 requires one local host"
            );
            ensure!(
                self.topology.control_plane.is_none()
                    && self.topology.tracing.as_ref().is_none_or(|tracing| {
                        tracing.bind_mode == TracingBindMode::Loopback
                            && tracing.export_from.is_empty()
                    })
                    && self.schedules.is_empty()
                    && self
                        .glass
                        .as_ref()
                        .is_none_or(|glass| glass.adapter == GlassAdapter::Terminal)
                    && !self.front_door.as_ref().is_some_and(|item| item.enabled)
                    && !self.voice.as_ref().is_some_and(|item| item.enabled)
                    && !self.previews.as_ref().is_some_and(|item| item.enabled),
                "Rung 1 permits only local loopback tracing and does not enable fleet schedules or adapters"
            );
        }
        if self.rung == Rung::Two {
            ensure!(
                self.hosts.len() <= 2
                    && self
                        .hosts
                        .values()
                        .filter(|host| host.profile == Profile::Station)
                        .count()
                        == 1,
                "Rung 2 supports one station and an optional laptop"
            );
        }
        self.validate_references()
    }

    fn validate_references(&self) -> Result<()> {
        let require_host = |host: &str, field: &str| {
            ensure!(
                self.hosts.contains_key(host),
                "{field} references an unknown host"
            );
            Ok(())
        };
        if let Some(control) = &self.topology.control_plane {
            require_host(&control.host, "topology.control_plane.host")?;
            if let Some(url) = &control.url {
                ensure!(
                    url.starts_with("https://") && valid_tracing_endpoint(url),
                    "control_plane.url must be an HTTPS origin without credentials or path"
                );
            }
            if let Some(label) = &control.label {
                ensure!(
                    !label.trim().is_empty()
                        && label.chars().count() <= 64
                        && !label.chars().any(char::is_control),
                    "control_plane.label must contain 1 to 64 printable characters"
                );
            }
            if let Some(adapter) = &control.adapter {
                ensure!(
                    valid_agent_profile_id(adapter),
                    "control_plane.adapter must contain 1 to 64 characters from a-z, 0-9, dot, underscore, or hyphen"
                );
            }
        }
        if let Some(tracing) = &self.topology.tracing {
            require_host(&tracing.primary_host, "topology.tracing.primary_host")?;
            ensure!(
                tracing.backend != TracingBackend::KeelHub
                    || tracing.bind_mode == TracingBindMode::TailnetOnly,
                "keel-hub requires tailnet-only tracing"
            );
            ensure!(
                tracing.backend != TracingBackend::Local
                    || (matches!(
                        self.hosts[&tracing.primary_host].connection,
                        Connection::Local {}
                    ) && tracing.export_from.is_empty()),
                "local tracing requires a local host without exporters"
            );
            ensure!(
                matches!(
                    tracing.backend,
                    TracingBackend::Mlflow | TracingBackend::Otlp
                ) || (tracing.experiment_id.is_none() && tracing.redactor_port.is_none()),
                "experiment_id and redactor_port require MLflow-compatible tracing"
            );
            ensure!(
                tracing.backend != TracingBackend::Local
                    || (tracing.ingest_url.is_none() && tracing.ui_url.is_none()),
                "local tracing cannot use external routes"
            );
            if let Some(id) = &tracing.experiment_id {
                ensure!(
                    valid_experiment_id(id),
                    "tracing.experiment_id must be 1-32 ASCII letters, digits, hyphens or underscores"
                );
            }
            for (label, url) in [
                ("ingest_url", &tracing.ingest_url),
                ("ui_url", &tracing.ui_url),
            ] {
                if let Some(url) = url {
                    ensure!(
                        valid_tracing_endpoint(url) && url.starts_with("https://"),
                        "tracing.{label} must be an HTTPS origin without credentials or path"
                    );
                }
            }
            if let Some(port) = tracing.redactor_port {
                ensure!(
                    port != 0 && port != tracing.port,
                    "tracing.redactor_port must be nonzero and differ from tracing.port"
                );
            }
            if let Some(dir) = &tracing.remote_state_dir {
                ensure!(
                    dir.starts_with('/')
                        && dir != "/"
                        && !dir.ends_with('\\')
                        && !dir.chars().any(char::is_whitespace)
                        && !dir.chars().any(char::is_control)
                        && !dir.split('/').any(|part| part == ".." || part == "."),
                    "tracing.remote_state_dir must be an absolute POSIX path without dot segments or whitespace"
                );
            }
            ensure!(
                tracing.retention_max_gb != Some(0),
                "trace retention must be positive"
            );
            ensure!(tracing.port >= 1024, "tracing.port must be at least 1024");
            ensure!(
                (200..=30_000).contains(&tracing.export_timeout_ms),
                "tracing.export_timeout_ms must be between 200 and 30000"
            );
            ensure!(
                (1..=1024).contains(&tracing.spool_max_mb),
                "tracing.spool_max_mb must be between 1 and 1024"
            );
            ensure!(
                tracing.bind_mode != TracingBindMode::Loopback || tracing.export_from.is_empty(),
                "loopback tracing cannot serve remote exporters"
            );
            if !tracing.export_from.is_empty()
                && let Some(origin) = tracing
                    .ingest_url
                    .as_ref()
                    .or(self.hosts[&tracing.primary_host].tracing_endpoint.as_ref())
            {
                ensure!(
                    !is_loopback_origin(origin),
                    "remote exporters require a reachable tracing origin, not loopback"
                );
            }
            for host in &tracing.export_from {
                require_host(host, "topology.tracing.export_from")?;
                ensure!(
                    *host != tracing.primary_host,
                    "trace export source cannot be its primary host"
                );
            }
        }
        ensure!(
            self.schedules.len() <= 128,
            "schedules must contain at most 128 entries"
        );
        let mut ids = BTreeSet::new();
        for (index, schedule) in self.schedules.iter().enumerate() {
            let number = index + 1;
            ensure!(
                valid_id(&schedule.id) && ids.insert(&schedule.id),
                "invalid or duplicate schedule ID in schedule entry {number}"
            );
            if schedule.host != "all" {
                require_host(&schedule.host, "schedules.host")?;
            }
            schedule
                .validate()
                .with_context(|| format!("schedule entry {number}"))?;
        }
        ensure!(
            self.knowledge.max_preload_tokens != Some(0),
            "knowledge.max_preload_tokens must be positive"
        );
        for (field, path) in [
            (
                "knowledge.source_path",
                self.knowledge.source_path.as_deref(),
            ),
            (
                "method.path",
                self.method
                    .as_ref()
                    .and_then(|method| method.path.as_deref()),
            ),
            (
                "method.traces_path",
                self.method
                    .as_ref()
                    .and_then(|method| method.traces_path.as_deref()),
            ),
        ] {
            if let Some(path) = path {
                ensure!(
                    !path.trim().is_empty() && path.len() <= 4096,
                    "{field} must be 1 to 4096 bytes"
                );
            }
        }
        if let Some(method) = &self.method {
            if let Some(kit_root) = &method.kit_root {
                ensure!(
                    !kit_root.trim().is_empty() && valid_factory_path(kit_root),
                    "invalid method.kit_root path"
                );
            }
            ensure!(
                method.skill_roots.len() <= 32,
                "method.skill_roots must contain at most 32 entries"
            );
            for skill_root in &method.skill_roots {
                ensure!(
                    !skill_root.trim().is_empty() && valid_factory_path(skill_root),
                    "invalid method.skill_roots path"
                );
            }
        }
        if let Some(cleanup) = &self.cleanup {
            cleanup.validate()?;
        }
        if let Some(notifications) = &self.notifications {
            notifications.validate()?;
        }
        Ok(())
    }
}

pub fn valid_notify_env_name(name: &str) -> bool {
    name.starts_with("KEEL_NOTIFY_")
        && (13..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationRole {
    #[default]
    Auto,
    Notifier,
    ProducerOnly,
}

#[derive(
    Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    WorkerNeedsInput,
    GuardBlocked,
    ApprovalPending,
    JobFinished,
    LaneFinished,
    HostHealthCritical,
    HostOffline,
    Test,
}

impl NotificationKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WorkerNeedsInput => "worker_needs_input",
            Self::GuardBlocked => "guard_blocked",
            Self::ApprovalPending => "approval_pending",
            Self::JobFinished => "job_finished",
            Self::LaneFinished => "lane_finished",
            Self::HostHealthCritical => "host_health_critical",
            Self::HostOffline => "host_offline",
            Self::Test => "test",
        }
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Deserialize,
    JsonSchema,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum NotificationSeverity {
    #[default]
    Info,
    Warn,
    Critical,
}

impl NotificationSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Critical => "critical",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationChannelKind {
    OsDesktop,
    Webhook,
    StudioUi,
}

impl NotificationChannelKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OsDesktop => "os_desktop",
            Self::Webhook => "webhook",
            Self::StudioUi => "studio_ui",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WebhookPreset {
    #[default]
    Generic,
    Slack,
    Discord,
    Ntfy,
}

impl WebhookPreset {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Slack => "slack",
            Self::Discord => "discord",
            Self::Ntfy => "ntfy",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationKindsConfig {
    pub worker_needs_input: bool,
    pub guard_blocked: bool,
    pub approval_pending: bool,
    pub job_finished: bool,
    pub lane_finished: bool,
    pub host_health_critical: bool,
    pub host_offline: bool,
}

impl Default for NotificationKindsConfig {
    fn default() -> Self {
        Self {
            worker_needs_input: true,
            guard_blocked: true,
            approval_pending: true,
            job_finished: true,
            lane_finished: true,
            host_health_critical: true,
            host_offline: true,
        }
    }
}

impl NotificationKindsConfig {
    pub const fn enabled_for(&self, kind: NotificationKind) -> bool {
        match kind {
            NotificationKind::WorkerNeedsInput => self.worker_needs_input,
            NotificationKind::GuardBlocked => self.guard_blocked,
            NotificationKind::ApprovalPending => self.approval_pending,
            NotificationKind::JobFinished => self.job_finished,
            NotificationKind::LaneFinished => self.lane_finished,
            NotificationKind::HostHealthCritical => self.host_health_critical,
            NotificationKind::HostOffline => self.host_offline,
            NotificationKind::Test => true,
        }
    }
}

fn default_quiet_start() -> String {
    "22:00".into()
}

fn default_quiet_end() -> String {
    "07:00".into()
}

fn default_quiet_timezone() -> String {
    "UTC".into()
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct QuietHoursConfig {
    pub enabled: bool,
    #[serde(default = "default_quiet_start")]
    #[schemars(regex(pattern = r"^([01][0-9]|2[0-3]):[0-5][0-9]$"))]
    pub start: String,
    #[serde(default = "default_quiet_end")]
    #[schemars(regex(pattern = r"^([01][0-9]|2[0-3]):[0-5][0-9]$"))]
    pub end: String,
    #[serde(default = "default_quiet_timezone")]
    #[schemars(length(min = 1, max = 64))]
    pub timezone: String,
    #[serde(default = "default_true")]
    pub allow_critical: bool,
}

impl Default for QuietHoursConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            start: default_quiet_start(),
            end: default_quiet_end(),
            timezone: default_quiet_timezone(),
            allow_critical: true,
        }
    }
}

fn valid_hhmm(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
        && ((b[0] - b'0') * 10 + (b[1] - b'0')) < 24
        && ((b[3] - b'0') * 10 + (b[4] - b'0')) < 60
}

fn valid_timezone_name(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && !text.contains("..")
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+' | b':'))
}

const fn default_rate_max() -> u32 {
    10
}

const fn default_rate_window() -> u64 {
    300
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationRateLimitConfig {
    #[serde(default = "default_rate_max")]
    #[schemars(range(min = 1, max = 1000))]
    pub max_per_window: u32,
    #[serde(default = "default_rate_window")]
    #[schemars(range(min = 10, max = 86400))]
    pub window_secs: u64,
    #[serde(default = "default_true")]
    pub digest_on_burst: bool,
}

impl Default for NotificationRateLimitConfig {
    fn default() -> Self {
        Self {
            max_per_window: default_rate_max(),
            window_secs: default_rate_window(),
            digest_on_burst: true,
        }
    }
}

const fn default_retry_max_attempts() -> u32 {
    3
}

const fn default_retry_base_backoff_ms() -> u64 {
    1000
}

const fn default_retry_max_backoff_ms() -> u64 {
    30_000
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationRetryConfig {
    #[serde(default = "default_retry_max_attempts")]
    #[schemars(range(min = 1, max = 10))]
    pub max_attempts: u32,
    #[serde(default = "default_retry_base_backoff_ms")]
    #[schemars(range(min = 1, max = 60000))]
    pub base_backoff_ms: u64,
    #[serde(default = "default_retry_max_backoff_ms")]
    #[schemars(range(min = 1, max = 300000))]
    pub max_backoff_ms: u64,
}

impl Default for NotificationRetryConfig {
    fn default() -> Self {
        Self {
            max_attempts: default_retry_max_attempts(),
            base_backoff_ms: default_retry_base_backoff_ms(),
            max_backoff_ms: default_retry_max_backoff_ms(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotificationChannelConfig {
    #[schemars(length(min = 1, max = 63), regex(pattern = r"^[a-z][a-z0-9-]{0,62}$"))]
    pub id: String,
    pub kind: NotificationChannelKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub min_severity: NotificationSeverity,
    #[serde(default)]
    #[schemars(length(max = 16))]
    pub kinds: Vec<NotificationKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<WebhookPreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(
        length(min = 13, max = 64),
        regex(pattern = r"^KEEL_NOTIFY_[A-Z0-9_]+$")
    )]
    pub url_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(
        length(min = 13, max = 64),
        regex(pattern = r"^KEEL_NOTIFY_[A-Z0-9_]+$")
    )]
    pub token_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(
        length(min = 13, max = 64),
        regex(pattern = r"^KEEL_NOTIFY_[A-Z0-9_]+$")
    )]
    pub auth_header_env: Option<String>,
}

impl NotificationChannelConfig {
    fn validate(&self) -> Result<()> {
        ensure!(
            valid_id(&self.id),
            "invalid notification channel id '{}'",
            self.id
        );
        ensure!(
            self.kinds.len() <= 16,
            "notification channel '{}' has too many kind filters",
            self.id
        );
        match self.kind {
            NotificationChannelKind::Webhook => {
                let url_env = self
                    .url_env
                    .as_deref()
                    .with_context(|| format!("webhook channel '{}' requires url_env", self.id))?;
                ensure!(
                    valid_notify_env_name(url_env),
                    "webhook channel '{}' url_env must be a KEEL_NOTIFY_* env var name, never an inline URL",
                    self.id
                );
                if let Some(token_env) = self.token_env.as_deref() {
                    ensure!(
                        valid_notify_env_name(token_env),
                        "webhook channel '{}' token_env must be a KEEL_NOTIFY_* env var name, never an inline token",
                        self.id
                    );
                }
                if let Some(auth_header_env) = self.auth_header_env.as_deref() {
                    ensure!(
                        valid_notify_env_name(auth_header_env),
                        "webhook channel '{}' auth_header_env must be a KEEL_NOTIFY_* env var name, never an inline header value",
                        self.id
                    );
                }
            }
            NotificationChannelKind::OsDesktop | NotificationChannelKind::StudioUi => {
                ensure!(
                    self.preset.is_none()
                        && self.url_env.is_none()
                        && self.token_env.is_none()
                        && self.auth_header_env.is_none(),
                    "non-webhook channel '{}' cannot set preset, url_env, token_env, or auth_header_env",
                    self.id
                );
            }
        }
        Ok(())
    }
}

const fn default_cooldown_secs() -> u64 {
    300
}

pub const DEFAULT_WORKER_NEEDS_INPUT_GRACE_SECS: u64 = 20;

const fn default_worker_needs_input_grace_secs() -> u64 {
    DEFAULT_WORKER_NEEDS_INPUT_GRACE_SECS
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Notifications {
    pub enabled: bool,
    pub role: NotificationRole,
    #[serde(default = "default_cooldown_secs")]
    #[schemars(range(min = 0, max = 86400))]
    pub cooldown_secs: u64,
    #[serde(default = "default_worker_needs_input_grace_secs")]
    #[schemars(range(min = 0, max = 300))]
    pub worker_needs_input_grace_secs: u64,
    pub notify_on_recovery: bool,
    pub kinds: NotificationKindsConfig,
    pub quiet_hours: QuietHoursConfig,
    pub rate_limit: NotificationRateLimitConfig,
    pub retry: NotificationRetryConfig,
    #[schemars(length(max = 16))]
    pub channels: Vec<NotificationChannelConfig>,
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            enabled: false,
            role: NotificationRole::Auto,
            cooldown_secs: default_cooldown_secs(),
            worker_needs_input_grace_secs: default_worker_needs_input_grace_secs(),
            notify_on_recovery: false,
            kinds: NotificationKindsConfig::default(),
            quiet_hours: QuietHoursConfig::default(),
            rate_limit: NotificationRateLimitConfig::default(),
            retry: NotificationRetryConfig::default(),
            channels: Vec::new(),
        }
    }
}

impl Notifications {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.cooldown_secs <= 86400,
            "notifications.cooldown_secs must be 0 to 86400"
        );
        ensure!(
            self.worker_needs_input_grace_secs <= 300,
            "notifications.worker_needs_input_grace_secs must be 0 to 300"
        );
        ensure!(
            valid_hhmm(&self.quiet_hours.start) && valid_hhmm(&self.quiet_hours.end),
            "notifications.quiet_hours start/end must be HH:MM (00:00 to 23:59)"
        );
        ensure!(
            valid_timezone_name(&self.quiet_hours.timezone),
            "notifications.quiet_hours.timezone must be a safe IANA zone or UTC offset"
        );
        ensure!(
            (1..=1000).contains(&self.rate_limit.max_per_window),
            "notifications.rate_limit.max_per_window must be 1 to 1000"
        );
        ensure!(
            (10..=86400).contains(&self.rate_limit.window_secs),
            "notifications.rate_limit.window_secs must be 10 to 86400"
        );
        ensure!(
            (1..=10).contains(&self.retry.max_attempts),
            "notifications.retry.max_attempts must be 1 to 10"
        );
        ensure!(
            (1..=60_000).contains(&self.retry.base_backoff_ms)
                && (1..=300_000).contains(&self.retry.max_backoff_ms)
                && self.retry.max_backoff_ms >= self.retry.base_backoff_ms,
            "notifications.retry backoff bounds must be positive with max_backoff_ms >= base_backoff_ms"
        );
        ensure!(
            self.channels.len() <= 16,
            "notifications.channels must contain at most 16 entries"
        );
        let mut seen = BTreeSet::new();
        for ch in &self.channels {
            ensure!(
                seen.insert(ch.id.as_str()),
                "duplicate notification channel id '{}'",
                ch.id
            );
            ch.validate()?;
        }
        Ok(())
    }
}

impl Resources {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.max_concurrent_workers > 0 && self.worker_idle_timeout_s > 0,
            "max_concurrent_workers and worker_idle_timeout_s must be positive"
        );
        ensure!(
            self.min_free_disk_gb > 0
                && self.red_free_disk_gb != Some(0)
                && self.critical_disk_bytes() < u64::from(self.min_free_disk_gb) * GIB,
            "red_free_disk_gb must be positive and below min_free_disk_gb"
        );
        ensure!(
            self.max_swap_mb > 0 && self.critical_swap_bytes() > u64::from(self.max_swap_mb) * MIB,
            "red_swap_mb must exceed positive max_swap_mb"
        );
        ensure!(
            self.max_ram_used_percent > 0
                && self.max_ram_used_percent < self.red_ram_used_percent
                && self.red_ram_used_percent <= 100,
            "RAM thresholds must increase within 1 to 100 percent"
        );
        ensure!(
            self.yellow_max_background_workers <= self.max_concurrent_workers,
            "yellow_max_background_workers must not exceed max_concurrent_workers"
        );
        if let Some(ceiling) = self.cold_swap_ceiling_mb {
            ensure!(
                ceiling > self.max_swap_mb,
                "cold_swap_ceiling_mb must exceed max_swap_mb"
            );
        }
        Ok(())
    }
}

impl Schedule {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.cron.len() <= 128
                && self.cron.split_ascii_whitespace().count() == 5
                && self
                    .cron
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"*/ ,?-".contains(&c)),
            "cron requires five fields"
        );
        ensure!(
            self.kind == ScheduleKind::WatchResources
                || (self.thresholds.is_none() && self.on_breach.is_none()),
            "thresholds and on_breach apply to watch-resources"
        );
        ensure!(
            self.kind == ScheduleKind::Backpass
                || (self.target_repos.is_empty() && self.emit_skill_proposals.is_none()),
            "target_repos and emit_skill_proposals apply to backpass"
        );
        ensure!(
            self.kind == ScheduleKind::StateBackup
                || (self.backup_dest.is_none() && self.mlflow_db.is_none()),
            "backup_dest and mlflow_db apply to state-backup"
        );
        for path in [&self.backup_dest, &self.mlflow_db].into_iter().flatten() {
            let relative = path.trim_start_matches("~/");
            ensure!(
                !relative.trim().is_empty()
                    && path.len() <= 4096
                    && relative
                        .bytes()
                        .all(|byte| { byte.is_ascii_alphanumeric() || b"/._- ".contains(&byte) }),
                "backup paths contain unsupported scheduler characters"
            );
        }
        if let Some(thresholds) = &self.thresholds {
            ensure!(
                thresholds.min_free_disk_gb != Some(0)
                    && thresholds.max_orphan_proc_age_min != Some(0),
                "disk and process-age thresholds must be positive"
            );
        }
        Ok(())
    }
}

pub fn canonical_schema() -> Result<String> {
    let mut schema = serde_json::to_value(schema_for!(Fleet))?;
    schema["$id"] = "urn:keel:fleet:v2".into();
    schema["properties"]["hosts"]["propertyNames"] =
        serde_json::json!({"pattern": "^[a-z][a-z0-9-]{0,62}$", "not": {"const": "all"}});
    Ok(format!("{}\n", serde_json::to_string_pretty(&schema)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = "schema_version: '2'\nrung: 1\nhosts:\n  laptop:\n    profile: laptop\n    connection: {kind: local}\n    capabilities: [core]\n";

    #[test]
    fn cleanup_worktree_roots_accept_only_unambiguous_paths() {
        let parse_roots = |roots: &str| parse(&format!("{MINIMAL}cleanup: {{{roots}}}\n"));
        for good in [
            "",
            "worktree_roots: []",
            "worktree_roots: ['~/pool', /data/slots]",
        ] {
            assert!(parse_roots(good).is_ok(), "{good}");
        }
        for bad in [
            "pool",
            "./pool",
            "../pool",
            "~/a/../b",
            "/a/..",
            "~other/pool",
            "~",
            "",
        ] {
            assert!(
                parse_roots(&format!("worktree_roots: ['{bad}']")).is_err(),
                "{bad:?}"
            );
        }
        let many = |count: usize| format!("worktree_roots: [{}]", vec!["/p"; count].join(","));
        assert!(parse_roots(&many(32)).is_ok());
        assert!(parse_roots(&many(33)).is_err());
        assert!(parse_roots("other: true").is_err());
    }

    #[test]
    fn example_and_minimal_manifest_validate() {
        assert_eq!(parse(MINIMAL).unwrap().rung, Rung::One);
        assert_eq!(
            parse(include_str!("../examples/fleet-v2.example.yaml"))
                .unwrap()
                .rung,
            Rung::Three
        );
    }

    #[test]
    fn rejects_open_or_ambiguous_yaml() {
        for invalid in [
            MINIMAL.replace("'2'", "2"),
            MINIMAL.replace("rung: 1", "rung: 4"),
            MINIMAL.replace("kind: local", "kind: local, identity: test"),
            MINIMAL.replace("kind: local", "kind: local, owner: test"),
            MINIMAL.replace("profile: laptop", "profile: laptop\n    extra: true"),
            MINIMAL.replace("profile: laptop", "profile: &p laptop"),
            MINIMAL.replace("profile: laptop", "profile: !!str laptop"),
            MINIMAL.replace("profile: laptop", "profile: laptop\n    profile: laptop"),
            format!("{MINIMAL}  laptop: {{profile: laptop, connection: {{kind: local}}}}\n"),
            format!("{MINIMAL}knowledge: {{'<<': {{}}}}\n"),
            format!("{MINIMAL}knowledge: {{source_path: '~/../outside'}}\n"),
            format!("{MINIMAL}knowledge: {{source_path: '~/$(whoami)'}}\n"),
            format!("{MINIMAL}knowledge: {{source_path: '~/${{HOME}}'}}\n"),
            format!("{MINIMAL}knowledge: {{source_path: '~/`whoami`'}}\n"),
            format!("{MINIMAL}knowledge: {{source_path: \"~/\\x24(whoami)\"}}\n"),
            format!("{MINIMAL}---\n{MINIMAL}"),
            "x".repeat(MAX_CONFIG_BYTES + 1),
        ] {
            assert!(parse(&invalid).is_err(), "admitted: {invalid}");
        }
    }

    #[test]
    fn checks_rungs_host_references_and_budget_order() {
        let example = include_str!("../examples/fleet-v2.example.yaml");
        for invalid in [
            MINIMAL.replace("[core]", "[core, coordinator]"),
            MINIMAL.replace("[core]", "[core, collector]"),
            MINIMAL.replace("kind: local", "kind: ssh, identity: worker"),
            MINIMAL.replace("profile: laptop", "profile: linux-worker"),
            example.replace("primary_host: station", "primary_host: absent"),
            example.replace("export_from: [laptop, worker]", "export_from: [station]"),
            example.replace("host: station", "host: absent"),
            example.replace("identity: worker.example", "identity: '-oProxyCommand=bad'"),
            example.replace("min_free_disk_gb: 20", "min_free_disk_gb: 0"),
        ] {
            assert!(parse(&invalid).is_err(), "admitted: {invalid}");
        }
    }

    #[test]
    fn tracing_endpoint_requires_an_http_origin() {
        let with_endpoint = |endpoint: &str| {
            MINIMAL.replace(
                "capabilities: [core]",
                &format!("capabilities: [core]\n    tracing_endpoint: '{endpoint}'"),
            )
        };
        for endpoint in [
            "https://collector.example",
            "http://[fd00::1]:4318",
            "http://127.0.0.1:4318",
        ] {
            assert!(parse(&with_endpoint(endpoint)).is_ok(), "{endpoint}");
        }
        for endpoint in [
            "file://collector.example",
            "http://",
            "https://-collector.example",
            "http://collector.example:",
            "https://collector.example:65536",
            "http://user@collector.example",
            "https://collector.example?x=y",
            "http://collector.example ABC",
            "http://[not-an-ip]:4318",
        ] {
            assert!(parse(&with_endpoint(endpoint)).is_err(), "{endpoint}");
        }
    }

    #[test]
    fn checked_in_schema_matches_generator() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("schema/fleet-v2.json");
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            canonical_schema().unwrap()
        );
    }
}
