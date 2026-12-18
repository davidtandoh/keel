mod obsidian;

use std::env;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use crate::probe::local_executable;
use crate::process::bounded_output;
use crate::schema::{
    CoordinatorBridge, Fleet, FrontDoor, GlassAdapter, Knowledge, KnowledgeAdapter, PreviewAdapter,
    PreviewExposure, Previews, Secrets, SecretsProvider, Tier2Policy, Voice, VoiceTransport,
};

// A CLI version probe should finish without waiting for a service or user input.
const GLASS_PROBE_SECONDS: u64 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    List,
    Check,
    Render,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Disabled,
    Configured,
    Ready,
    Unavailable,
    ContractOnly,
    Experimental,
    PolicyViolation,
}

#[derive(Serialize)]
pub struct Report {
    pub adapters: [Adapter; 6],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub adapter_alignment: Vec<crate::component::AdapterAlignment>,
}

impl Report {
    pub fn violates_policy(&self) -> bool {
        self.adapters
            .iter()
            .any(|adapter| adapter.status == Status::PolicyViolation)
            || self.adapter_alignment.iter().any(|row| !row.aligned)
    }
}

#[derive(Serialize)]
pub struct Adapter {
    pub slot: &'static str,
    pub choice: Option<&'static str>,
    pub status: Status,
    pub safety_invariant: &'static str,
    pub detail: &'static str,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub descriptor: Value,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Configured => "configured",
            Self::Ready => "ready",
            Self::Unavailable => "unavailable",
            Self::ContractOnly => "contract-only",
            Self::Experimental => "experimental",
            Self::PolicyViolation => "policy-violation",
        }
    }
}

pub fn report(fleet: &Fleet, config: &Path, mode: Mode) -> Report {
    describe(Some(fleet), Some(config), mode)
}

#[cfg_attr(not(any(test, feature = "ui")), expect(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AdapterChoice {
    pub slot: &'static str,
    pub choice: Option<&'static str>,
    pub status: Status,
    pub live_status: &'static str,
    pub safety_invariant: &'static str,
    pub detail: &'static str,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub descriptor: Value,
}

#[cfg_attr(not(any(test, feature = "ui")), expect(dead_code))]
fn live_status_label(status: Status) -> &'static str {
    match status {
        Status::Ready => "ready",
        Status::Configured | Status::ContractOnly | Status::Experimental => "configured",
        Status::Unavailable | Status::PolicyViolation => "missing_prereq",
        Status::Disabled => "disabled",
    }
}

/// Probe live adapter readiness via bounded `Mode::Check` tool, path, and endpoint checks.
#[cfg_attr(not(any(test, feature = "ui")), expect(dead_code))]
pub fn live_choices(fleet: Option<&Fleet>) -> Vec<AdapterChoice> {
    let config = fleet.and_then(|fleet| fleet.config_path.as_deref());
    describe(fleet, config, Mode::Check)
        .adapters
        .into_iter()
        .map(|mut adapter| {
            if adapter.slot == "knowledge"
                && let Some(fleet) = fleet
                && !matches!(fleet.knowledge.adapter, KnowledgeAdapter::ObsidianVault)
                && let Some(source) = fleet.knowledge.source_path.as_deref()
            {
                let base = config.unwrap_or_else(|| Path::new("fleet.yaml"));
                let present = config_relative_path(source, base)
                    .ok()
                    .and_then(|path| crate::managed_fs::directory(&path).ok().flatten())
                    .is_some();
                if present {
                    adapter.status = Status::Ready;
                    adapter.detail = "Knowledge source directory is present";
                } else {
                    adapter.status = Status::Unavailable;
                    adapter.detail = "Knowledge source directory is missing or symlinked";
                }
            }
            AdapterChoice {
                slot: adapter.slot,
                choice: adapter.choice,
                status: adapter.status,
                live_status: live_status_label(adapter.status),
                safety_invariant: adapter.safety_invariant,
                detail: adapter.detail,
                descriptor: adapter.descriptor,
            }
        })
        .collect()
}

fn describe(fleet: Option<&Fleet>, config: Option<&Path>, mode: Mode) -> Report {
    let defaults = Knowledge::default();
    Report {
        adapters: [
            glass(
                fleet
                    .and_then(|fleet| fleet.glass.as_ref())
                    .map(|glass| &glass.adapter),
                mode,
            ),
            knowledge(
                fleet.map_or(&defaults, |fleet| &fleet.knowledge),
                config,
                mode,
            ),
            front_door(fleet.and_then(|fleet| fleet.front_door.as_ref()), mode),
            voice(fleet.and_then(|fleet| fleet.voice.as_ref())),
            secrets(fleet.and_then(|fleet| fleet.secrets.as_ref()), mode),
            previews(fleet.and_then(|fleet| fleet.previews.as_ref()), mode),
        ],
        adapter_alignment: Vec::new(),
    }
}

fn glass(adapter: Option<&GlassAdapter>, mode: Mode) -> Adapter {
    let (choice, argv): (_, &[&str]) = match adapter.unwrap_or(&GlassAdapter::Terminal) {
        GlassAdapter::Omnigent => ("omnigent", &["omnigent", "server"]),
        GlassAdapter::T3code => ("t3code", &["t3"]),
        GlassAdapter::Herdr => ("herdr", &["herdr"]),
        GlassAdapter::Terminal => ("terminal", &["sh"]),
    };
    let (status, detail) = if mode != Mode::Check {
        (
            Status::Configured,
            "Launch descriptor for the selected local glass",
        )
    } else {
        match local_executable(argv[0]) {
            None => (Status::Unavailable, "Glass executable is missing"),
            Some(_) if choice == "terminal" => (Status::Ready, "Local shell is available"),
            Some(path) => {
                let mut command = Command::new(path);
                command.arg("--version");
                if bounded_output(&mut command, GLASS_PROBE_SECONDS).is_ok() {
                    (Status::Ready, "Local CLI version probe passed")
                } else {
                    (Status::Unavailable, "Local CLI version probe failed")
                }
            }
        }
    };
    Adapter {
        slot: "glass",
        choice: Some(choice),
        status,
        safety_invariant: "Glass selection preserves fleet state and tool permissions",
        detail,
        descriptor: json!({"argv": argv}),
    }
}

pub fn config_relative_path(source: &str, config: &Path) -> Result<PathBuf> {
    if let Some(relative) = source.strip_prefix("~/") {
        let home = env::var_os("HOME").context("HOME is required for a path starting with ~/")?;
        let home = PathBuf::from(home);
        ensure!(
            home.is_absolute(),
            "Paths starting with ~/ require an absolute HOME"
        );
        return Ok(home.join(relative.trim_start_matches('/')));
    }
    let path = Path::new(source);
    if path.is_absolute() {
        return Ok(path.to_owned());
    }
    let parent = config
        .parent()
        .context("Fleet config has no parent directory")?;
    Ok(parent.join(path))
}

fn knowledge(configured: &Knowledge, config: Option<&Path>, mode: Mode) -> Adapter {
    let (choice, status, detail) = match configured.adapter {
        KnowledgeAdapter::GitMarkdownFts => (
            "git-markdown-fts",
            Status::ContractOnly,
            "Git-backed Markdown with a local full-text index",
        ),
        KnowledgeAdapter::ObsidianVault => (
            "obsidian-vault",
            Status::Configured,
            "Local read-only vault index",
        ),
        KnowledgeAdapter::HybridVector => (
            "hybrid-vector",
            Status::ContractOnly,
            "Git-backed Markdown with an external vector index binding",
        ),
        KnowledgeAdapter::ExternalMcp => (
            "external-mcp",
            Status::ContractOnly,
            "Operator-supplied MCP server binding for knowledge tools",
        ),
    };
    let mut adapter = Adapter {
        slot: "knowledge",
        choice: Some(choice),
        status,
        safety_invariant: "Adapter commands use read-only knowledge access",
        detail,
        descriptor: json!({
            "insertion_policy": configured.insertion_policy,
            "retrieval_policy": configured.retrieval_policy,
            "max_preload_tokens": configured.max_preload_tokens,
        }),
    };
    if matches!(configured.adapter, KnowledgeAdapter::ExternalMcp) {
        adapter.descriptor["protocol"] = json!("mcp");
        adapter.descriptor["server_binding"] = json!("operator-supplied");
    }
    if matches!(configured.adapter, KnowledgeAdapter::ObsidianVault) && mode != Mode::List {
        let index = configured
            .source_path
            .as_deref()
            .context("Obsidian requires knowledge.source_path")
            .and_then(|source| {
                config_relative_path(source, config.context("Fleet config path is required")?)
            })
            .and_then(|path| obsidian::obsidian_vault_scan(&path));
        match index {
            Ok(index) => {
                adapter.status = Status::Ready;
                adapter.detail = "Bounded vault scan completed";
                adapter.descriptor["note_count"] = json!(index.notes.len());
                adapter.descriptor["skipped_oversized"] = json!(index.skipped_oversized);
                adapter.descriptor["skipped_invalid"] = json!(index.skipped_invalid);
                if mode == Mode::Render {
                    adapter.descriptor["index"] = json!(index);
                }
            }
            Err(_) => {
                adapter.status = Status::Unavailable;
                adapter.detail =
                    "Vault scan requires a readable, symlink-free source within scan limits";
            }
        }
    }
    adapter
}

fn coordinator_descriptor(bridge: &CoordinatorBridge) -> Value {
    json!({
        "mcp_argv": ["keel", "mcp"],
        "mcp_access": "read-only",
        "coordinator_bridge": bridge,
        "backend_agnostic": true,
        "direct_shell": false,
        "tier2_authority": false,
    })
}

fn front_door(configured: Option<&FrontDoor>, mode: Mode) -> Adapter {
    let choice = configured.map(|door| door.adapter.as_str());
    let (status, detail) = match configured {
        Some(door) => executable_status(
            door.enabled,
            mode,
            &[door.adapter.as_str(), crate::front_door::LEGACY_PROGRAM],
        ),
        None => (Status::Disabled, "Adapter is disabled"),
    };
    Adapter {
        slot: "front_door",
        choice,
        status,
        safety_invariant: "Read-only Keel MCP and a coordinator inbox. No direct shell access or Tier-2 authority",
        detail,
        descriptor: if choice.is_some() {
            coordinator_descriptor(&CoordinatorBridge::CoordinatorInbox)
        } else {
            Value::Null
        },
    }
}

fn voice(configured: Option<&Voice>) -> Adapter {
    let mut adapter = Adapter {
        slot: "voice",
        choice: configured.map(|_| "keel-ui-webrtc"),
        status: Status::Disabled,
        safety_invariant: "Tier-2 actions require visual confirmation outside the voice channel",
        detail: "Voice is disabled in the fleet manifest",
        descriptor: Value::Null,
    };
    if let Some(voice) = configured {
        // Adding a schema variant requires an explicit decision at this boundary.
        let VoiceTransport::KeelUiWebrtc = voice.transport;
        let CoordinatorBridge::CoordinatorInbox = voice.coordinator_bridge;
        let Tier2Policy::VisualConfirm = voice.tier2_policy;
        let mut descriptor = coordinator_descriptor(&voice.coordinator_bridge);
        descriptor["provider"] = json!(voice.provider);
        descriptor["transport"] = json!(voice.transport);
        descriptor["tier2_policy"] = json!(voice.tier2_policy);
        adapter.descriptor = descriptor;
        if voice.enabled {
            adapter.status = Status::Experimental;
            adapter.detail = "Experimental WebRTC signaling is available with keel ui --enable-voice. Tier-2 actions require separate visual confirmation";
        }
    }
    adapter
}

fn executable_status(enabled: bool, mode: Mode, programs: &[&str]) -> (Status, &'static str) {
    if !enabled {
        (Status::Disabled, "Adapter is disabled")
    } else if mode != Mode::Check {
        (Status::Configured, "Adapter declared")
    } else if programs
        .iter()
        .any(|program| local_executable(program).is_some())
    {
        (Status::Ready, "Local executable is present on PATH")
    } else {
        (Status::Unavailable, "Local executable is missing from PATH")
    }
}

fn secrets(configured: Option<&Secrets>, mode: Mode) -> Adapter {
    let (choice, program) = match configured.map(|secrets| &secrets.provider) {
        Some(SecretsProvider::Infisical) => ("infisical", "infisical"),
        Some(SecretsProvider::Keychain) | None if cfg!(target_os = "macos") => {
            ("keychain", "security")
        }
        Some(SecretsProvider::Keychain) | None => ("keychain", "secret-tool"),
    };
    let (status, detail) = if choice == "infisical"
        && !configured
            .and_then(|secrets| secrets.endpoint.as_deref())
            .is_some_and(tailnet_https_origin)
    {
        (
            Status::PolicyViolation,
            "Infisical requires an explicit HTTPS origin on a literal Tailscale IP",
        )
    } else {
        executable_status(true, mode, &[program])
    };
    Adapter {
        slot: "secrets",
        choice: Some(choice),
        status,
        safety_invariant: "Check provider prerequisites without fetching or printing secrets",
        detail,
        descriptor: json!({
            "program": program,
            "endpoint_policy": if choice == "infisical" { "tailnet-only" } else { "local" },
        }),
    }
}

// A DNS suffix alone cannot distinguish a private Serve endpoint from a public Funnel.
fn tailnet_https_origin(endpoint: &str) -> bool {
    let Some(authority) = endpoint.strip_prefix("https://") else {
        return false;
    };
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if let Some(bracketed) = authority.strip_prefix('[') {
        return bracketed.split_once(']').is_some_and(|(host, port)| {
            host.parse::<Ipv6Addr>()
                .is_ok_and(|ip| ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0])
                && (port.is_empty() || port.strip_prefix(':').is_some_and(valid_origin_port))
        });
    }

    let (host, port) = authority
        .split_once(':')
        .map_or((authority, None), |(host, port)| (host, Some(port)));
    host.parse::<Ipv4Addr>().is_ok_and(|ip| {
        let [first, second, ..] = ip.octets();
        first == 100 && (64..=127).contains(&second)
    }) && port.is_none_or(valid_origin_port)
}

fn valid_origin_port(port: &str) -> bool {
    port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|port| port != 0)
}

fn previews(configured: Option<&Previews>, mode: Mode) -> Adapter {
    let (status, detail) = executable_status(
        configured.is_some_and(|previews| previews.enabled),
        mode,
        &["tailscale"],
    );
    Adapter {
        slot: "previews",
        choice: configured.map(|configured| match configured.adapter {
            PreviewAdapter::TailscaleServe => "tailscale-serve",
        }),
        status,
        safety_invariant: "Tailnet-only HTTPS routes proxy a loopback target",
        detail,
        descriptor: configured
            .map(|config| json!({"exposure": config.exposure, "argv_prefix": ["tailscale", "serve"]}))
            .unwrap_or(Value::Null),
    }
}

#[derive(Serialize)]
pub struct PreviewRoute<'a> {
    exposure: &'a PreviewExposure,
    path: String,
    argv: [String; 5],
    pub command: String,
}

pub fn preview_route<'a>(fleet: &'a Fleet, branch: &str, port: u16) -> Result<PreviewRoute<'a>> {
    let preview = fleet
        .previews
        .as_ref()
        .context("Previews are not configured")?;
    let PreviewAdapter::TailscaleServe = preview.adapter;
    let PreviewExposure::TailnetOnly = preview.exposure;
    ensure!(preview.enabled, "Previews are disabled");
    ensure!(port >= 1024, "Preview port must be between 1024 and 65535");
    ensure!(safe_branch(branch), "Branch is invalid for a preview route");
    let path = format!("/previews/{branch}");
    let argv = [
        "tailscale".into(),
        "serve".into(),
        "--bg".into(),
        format!("--set-path={path}"),
        format!("http://127.0.0.1:{port}"),
    ];
    Ok(PreviewRoute {
        exposure: &preview.exposure,
        path,
        command: argv.join(" "),
        argv,
    })
}

fn safe_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 200
        && branch != "HEAD"
        && !branch.starts_with('-')
        && !branch.ends_with('.')
        && !branch.contains("..")
        && branch.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with(".lock")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_tailnet_origins_without_dns_or_credentials() {
        for endpoint in [
            "https://100.64.0.1",
            "https://100.127.255.254:443/",
            "https://[fd7a:115c:a1e0::2]:443",
        ] {
            assert!(tailnet_https_origin(endpoint), "{endpoint}");
        }
        for endpoint in [
            "https://100.63.0.1",
            "https://100.128.0.1",
            "https://[fd7a:115c:a1e1::2]",
            "https://100.64.0.1:0",
            "https://100.64.0.1:65536",
            "https://100.64.0.1/path",
            "https://100.64.0.1?query",
            "https://[fd7a:115c:a1e0::1]@public.example",
        ] {
            assert!(!tailnet_https_origin(endpoint), "{endpoint}");
        }
    }

    #[test]
    fn checks_branch_components_and_shell_characters() {
        for branch in ["feature/review-1.2", "release_v2", "A"] {
            assert!(safe_branch(branch), "{branch}");
        }
        for branch in [
            "", "-flag", ".hidden", "a//b", "a/.", "a.lock/b", "a/b.lock", "a.", "a/..", "a b",
            "a&b", "a#b", "HEAD",
        ] {
            assert!(!safe_branch(branch), "{branch}");
        }
    }

    #[test]
    fn live_choices_returns_all_six_slots() {
        let rows = live_choices(None);
        assert_eq!(rows.len(), 6);
        assert!(
            rows.iter()
                .any(|row| row.slot == "front_door" && row.live_status == "disabled")
        );
    }
}
