use std::collections::BTreeMap;
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, IsTerminal, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, TryLockError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    HostReport, ProbeResult, accounts, actions, adapters, advise, control, coordinators, decisions,
    diagnostic_deadline, diagnostic_inspect_until, diagnostic_reports_until, front_door, governor,
    hosts, housekeep, jobs, local_file, local_host, method, probe, projects, quota, schedule,
    schema, sessions, slo_status, traces, tracing, voice,
};

const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_CONCURRENT_REQUESTS: usize = 48;
const STATUS_TTL: Duration = Duration::from_secs(15);
const INSPECT_TTL: Duration = Duration::from_secs(60);
const METHOD_QUOTA_TTL: Duration = Duration::from_secs(30);
// Limit the time any client can spend delivering headers or receiving a reply.
const SOCKET_DEADLINE: Duration = Duration::from_secs(3);
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self' ws: wss:; img-src 'self' data:; font-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

struct EmbeddedAsset {
    path: &'static str,
    media_type: &'static str,
    raw: &'static [u8],
    br: &'static [u8],
    gzip: &'static [u8],
}

include!("../ui-dist/assets.rs");

fn accepted_encoding(header: Option<&String>, wanted: &str) -> bool {
    header.is_some_and(|header| {
        header.split(',').any(|part| {
            let mut fields = part.trim().split(';');
            fields.next() == Some(wanted)
                && fields.all(|field| {
                    field
                        .trim()
                        .strip_prefix("q=")
                        .and_then(|value| value.parse::<f32>().ok())
                        .is_some_and(|quality| quality > 0.0 && quality <= 1.0)
                })
        })
    })
}

fn studio_asset(
    stream: &mut impl Write,
    request: &Request,
    cookie: &str,
) -> Option<io::Result<()>> {
    let lookup = if request.path == "/favicon.ico" {
        "/icon-192.png"
    } else {
        request.path.as_str()
    };
    let asset = STUDIO_ASSETS.iter().find(|asset| asset.path == lookup)?;
    let encoding = request.headers.get("accept-encoding");
    let (body, extra) = if accepted_encoding(encoding, "br") {
        (
            asset.br,
            "Vary: Accept-Encoding\r\nContent-Encoding: br\r\n",
        )
    } else if accepted_encoding(encoding, "gzip") {
        (
            asset.gzip,
            "Vary: Accept-Encoding\r\nContent-Encoding: gzip\r\n",
        )
    } else {
        (asset.raw, "Vary: Accept-Encoding\r\n")
    };
    let cache = if asset.path.starts_with("/assets/") {
        "Cache-Control: public, max-age=31536000, immutable\r\n"
    } else {
        "Cache-Control: no-store\r\n"
    };
    Some(write_response_headers(
        stream,
        Reply::Ok,
        asset.media_type,
        body,
        request.head,
        &format!("{cache}{extra}{cookie}"),
    ))
}

// Two event clients leave six request slots for API and asset traffic. The
// heartbeat detects closed peers; the lease bounds shutdown and resource use.
const EVENT_HEARTBEAT: Duration = Duration::from_secs(15);
const EVENT_LEASE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct FleetEvents {
    state: Mutex<(u64, BTreeMap<String, u64>)>,
    changed: Condvar,
    active: AtomicUsize,
}

fn strip_volatile_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("cached");
            map.remove("probe_duration_ms");
            for v in map.values_mut() {
                strip_volatile_fields(v);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_volatile_fields(item);
            }
        }
        _ => {}
    }
}

impl FleetEvents {
    fn publish(&self, path: &str, mut value: Value) {
        // The response bytes are already encoded. Reuse the owned tree for change detection.
        strip_volatile_fields(&mut value);
        let mut hash = DefaultHasher::new();
        value.hash(&mut hash);
        if let Ok(mut state) = self.state.lock() {
            let fingerprint = hash.finish();
            if (state.1.contains_key(path) || state.1.len() < 32)
                && let Some(prev) = state.1.insert(path.to_owned(), fingerprint)
                && prev != fingerprint
            {
                state.0 = state.0.wrapping_add(1);
                self.changed.notify_all();
            }
        }
    }

    fn stream(&self, stream: &mut impl Write) -> io::Result<()> {
        if self
            .active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < 6).then_some(n + 1)
            })
            .is_err()
        {
            return write_error(stream, Reply::Unavailable, false);
        }
        let result = self.send_events(stream);
        self.active.fetch_sub(1, Ordering::Release);
        result
    }

    fn send_events(&self, stream: &mut impl Write) -> io::Result<()> {
        let mut seen = self
            .state
            .lock()
            .map_err(|_| io::Error::other("event state unavailable"))?
            .0;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Security-Policy: {CSP}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\nretry: 1000\n: connected\n\n"
        )?;
        stream.flush()?;
        let started = Instant::now();
        while started.elapsed() < EVENT_LEASE {
            let state = self
                .state
                .lock()
                .map_err(|_| io::Error::other("event state unavailable"))?;
            let (state, timeout) = self
                .changed
                .wait_timeout_while(state, EVENT_HEARTBEAT, |state| state.0 == seen)
                .map_err(|_| io::Error::other("event state unavailable"))?;
            let revision = state.0;
            drop(state);
            if timeout.timed_out() {
                writeln!(stream, ": heartbeat\n")?;
            } else {
                writeln!(stream, "data: {{\"revision\":{revision}}}\n")?;
                seen = revision;
            }
            stream.flush()?;
        }
        writeln!(stream, "event: lease-end\ndata: {{}}\n")?;
        stream.flush()?;
        Ok(())
    }
}

#[derive(Args)]
#[command(
    after_help = "Watch starts read-only. Reserve CLI control takes an operator lease.\nThe lease alone does not enable browser input.\n\nExamples:\n  keel ui\n  keel ui --read-only --bind 127.0.0.1:7421"
)]
pub struct Options {
    /// Use an offline fleet with in-memory actions.
    #[arg(long)]
    pub demo: bool,
    /// Read this fleet YAML instead of the user config.
    #[arg(long)]
    pub(super) config: Option<PathBuf>,
    /// Loopback address:port.
    #[arg(long, default_value = "127.0.0.1:7420")]
    bind: SocketAddr,
    /// Print one overview as JSON and exit.
    #[arg(long)]
    pub once_json: bool,
    /// Stop when the controlling stdin pipe closes.
    #[arg(long, conflicts_with = "once_json")]
    shutdown_on_eof: bool,
    /// Disable all Studio controls.
    #[arg(long)]
    read_only: bool,
    /// Allow tailnet actions with KEEL_TAILNET_TOKEN.
    #[arg(long)]
    allow_tailnet_actions: bool,
    /// Enable configured experimental voice.
    #[arg(long)]
    enable_voice: bool,
}

#[derive(Default, Serialize)]
struct FindingGroup<'a> {
    count: usize,
    estimated_reclaimable_bytes: u64,
    sample_paths: Vec<&'a str>,
}

const PATH_SAMPLES_PER_KIND: usize = 8;

fn inspection(fleet: Option<&schema::Fleet>, deadline: Instant) -> Value {
    let mut reclaimable = 0u64;
    let inspect: Vec<_> = diagnostic_inspect_until(fleet, deadline)
        .into_iter()
        .map(|report| match report.result {
            ProbeResult::Available { data } => {
                reclaimable = reclaimable.saturating_add(data.estimated_reclaimable_bytes);
                let mut groups = BTreeMap::<_, FindingGroup<'_>>::new();
                for finding in &data.findings {
                    let group = groups.entry(finding.kind).or_default();
                    group.count += 1;
                    if let Some(bytes) = finding.estimated_reclaimable_bytes {
                        group.estimated_reclaimable_bytes =
                            group.estimated_reclaimable_bytes.saturating_add(bytes);
                    }
                    if group.sample_paths.len() < PATH_SAMPLES_PER_KIND {
                        group.sample_paths.push(&finding.path);
                    }
                }
                let kinds: BTreeMap<_, _> = groups
                    .iter()
                    .map(|(&kind, group)| (kind, group.count))
                    .collect();
                let mut entry = json!({
                    "id": report.id, "findings": kinds, "finding_groups": groups,
                    "error_count": data.errors.len(),
                    "estimated_reclaimable_bytes": data.estimated_reclaimable_bytes
                });
                if let Some(obj) = entry.as_object_mut() {
                    if let Some(installed) = data.keel_installed {
                        obj.insert("keel_installed".into(), json!(installed));
                    }
                    if let Some(reason) = data.unavailable_reason {
                        obj.insert("unavailable_reason".into(), json!(reason));
                    }
                    if let Some(source) = data.source {
                        obj.insert("source".into(), json!(source));
                    }
                }
                entry
            }
            ProbeResult::Unavailable { error } => {
                let reason = crate::inspect::classify_unavailable_reason(
                    report.connection == "ssh",
                    None,
                    &error,
                );
                json!({
                    "id": report.id,
                    "unavailable": true,
                    "unavailable_reason": reason,
                    "error": jobs::redact(&error),
                })
            }
        })
        .collect();
    json!({"hosts": inspect, "estimated_reclaimable_bytes": reclaimable})
}

pub(crate) fn host_metadata(fleet: Option<&schema::Fleet>, topology: &schema::Topology) -> Value {
    let defaults = schema::Resources::default();
    let entries: BTreeMap<_, _> = hosts(fleet)
        .map(|host| {
            let model = host.model;
            let resources = model.map_or(&defaults, |model| &model.resources);
            let mut roles = Vec::new();
            if topology.control_plane.as_ref().is_some_and(|plane| plane.omnigent_host == host.id) {
                roles.push("control_plane");
            }
            if let Some(tracing) = &topology.tracing {
                if tracing.primary_host == host.id {
                    roles.push("trace_store");
                }
                if tracing.export_from.contains(host.id) {
                    roles.push("trace_exporter");
                }
            }
            (host.id, json!({
                "profile": model.map(|model| model.profile),
                "connection_kind": if host.local { "local" } else { "ssh" },
                "capabilities": model.map(|model| &model.capabilities).into_iter().flatten().collect::<Vec<_>>(),
                "resources": resources,
                "swap_red_bytes": resources.critical_swap_bytes(),
                "cold_swap_ceiling_bytes": resources.cold_swap_ceiling_mb.map(|mb| u64::from(mb) * schema::MIB),
                "roles": roles
            }))
        })
        .collect();
    json!(entries)
}

fn adapter_layer_and_description(slot: &str) -> (&'static str, &'static str) {
    match slot {
        "glass" => ("delivery", "Present the worker runtime to the operator."),
        "knowledge" => (
            "knowledge",
            "Retrieve project knowledge through the selected index.",
        ),
        "front_door" => (
            "visibility",
            "Route operator requests to the coordinator inbox.",
        ),
        "voice" => (
            "visibility",
            "Use experimental WebRTC signaling with separate visual confirmation.",
        ),
        "secrets" => ("guardrails", "Select the provider for runtime credentials."),
        _ => (
            "visibility",
            "Define private routes to local preview servers.",
        ),
    }
}

// Probe bounded adapter readiness (`Mode::Check`) and project onto the console's layer map.
fn adapter_summary(fleet: Option<&schema::Fleet>) -> Vec<Value> {
    adapters::live_choices(fleet)
        .into_iter()
        .map(|adapter| {
            let (layer, description) = adapter_layer_and_description(adapter.slot);
            // Project experimental voice onto contract-only in Studio until the UI handles experimental badges.
            let status = if fleet.is_some() {
                match adapter.status {
                    adapters::Status::Experimental => adapters::Status::ContractOnly,
                    other => other,
                }
            } else {
                adapters::Status::Disabled
            };
            // Expose selection metadata only. The descriptor can contain launch arguments.
            let provider = (adapter.slot == "voice")
                .then(|| adapter.descriptor.get("provider"))
                .flatten();
            let insertion_policy = (adapter.slot == "knowledge")
                .then(|| adapter.descriptor.get("insertion_policy"))
                .flatten();
            let detail = if fleet.is_some() {
                adapter.detail
            } else {
                "No fleet manifest loaded"
            };
            json!({
                "slot": adapter.slot,
                "layer": layer,
                "description": description,
                "status": status,
                "live_status": adapter.live_status,
                "choice": fleet.and(adapter.choice),
                "provider": fleet.and(provider),
                "insertion_policy": fleet.and(insertion_policy),
                "safety_invariant": adapter.safety_invariant,
                "detail": detail
            })
        })
        .collect()
}

fn adapters_health_report(fleet: Option<&schema::Fleet>) -> Value {
    let rows: Vec<Value> = adapters::live_choices(fleet)
        .into_iter()
        .map(|adapter| {
            let (layer, description) = adapter_layer_and_description(adapter.slot);
            json!({
                "slot": adapter.slot,
                "layer": layer,
                "description": description,
                "choice": adapter.choice,
                "status": adapter.status,
                "live_status": adapter.live_status,
                "safety_invariant": adapter.safety_invariant,
                "detail": adapter.detail,
            })
        })
        .collect();
    json!({ "adapters": rows })
}

fn tool_matrix(status: &[HostReport<probe::System>]) -> BTreeMap<&'static str, Value> {
    probe::TOOLS
        .iter()
        .map(|&name| {
            let mut first = None;
            let mut drift = false;
            let hosts: BTreeMap<_, _> = status
                .iter()
                .map(|host| {
                    let tool = match &host.result {
                        ProbeResult::Available { data } => {
                            data.tools.as_ref().and_then(|tools| tools.get(name))
                        }
                        ProbeResult::Unavailable { .. } => None,
                    };
                    if let Some(version) = tool.and_then(|tool| tool.version.as_deref()) {
                        drift |= *first.get_or_insert(version) != version;
                    }
                    (&host.id, tool)
                })
                .collect();
            (name, json!({"hosts": hosts, "drift": drift}))
        })
        .collect()
}

fn shell(fleet: Option<&schema::Fleet>) -> Value {
    let topology_defaults = schema::Topology::default();
    let topology = fleet.map_or(&topology_defaults, |fleet| &fleet.topology);
    let rung = fleet.map(|fleet| fleet.rung);
    json!({
        "meta": {
            "version": env!("CARGO_PKG_VERSION"), "config_loaded": fleet.is_some(),
            "rung": rung
        },
        "hosts_meta": host_metadata(fleet, topology),
        "topology": topology,
        "adapters": adapter_summary(fleet),
        "schedules": fleet.map_or_else(Vec::new, schedule::overview)
    })
}

fn status(fleet: Option<&schema::Fleet>, diagnostics: &Diagnostics) -> Value {
    let status = &diagnostics.reports;
    let host = local_host(fleet);
    let defaults = schema::Resources::default();
    let policy = host.model.map_or(&defaults, |model| &model.resources);
    let fallback = probe::Metrics::default();
    let metrics = match status.first().map(|report| &report.result) {
        Some(ProbeResult::Available { data }) => &data.metrics,
        _ => &fallback,
    };
    let mut value = json!({
        "status": {"hosts": status},
        "governor": governor::evaluate(metrics, policy),
        "tool_matrix": tool_matrix(status)
    });
    if let Some(rows) = value["status"]["hosts"].as_array_mut() {
        for row in rows {
            if let Some(peer) = row["id"]
                .as_str()
                .and_then(|id| diagnostics.peer_health.get(id))
            {
                row["tailscale_health"] = json!(peer);
            }
        }
    }
    value
}

fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

struct Snapshot<T = Value> {
    manifest_digest: Option<String>,
    source: Option<String>,
    completed: Instant,
    value: T,
    probe_duration_ms: u64,
}

impl<T> Snapshot<T> {
    fn same_manifest(&self, manifest: &Manifest) -> bool {
        self.manifest_digest.as_deref() == manifest.digest()
            && self.source.as_deref() == manifest.source()
    }

    fn fresh(&self, manifest: &Manifest, ttl: Duration) -> bool {
        self.same_manifest(manifest) && self.completed.elapsed() < ttl
    }
}

impl<T: Serialize> Snapshot<T> {
    fn response(&self, cached: bool) -> Value {
        self.with_metadata(json!(self.value), cached)
    }

    fn with_metadata(&self, mut value: Value, cached: bool) -> Value {
        value["cached"] = json!(cached);
        value["probe_duration_ms"] = json!(self.probe_duration_ms);
        value
    }
}

#[derive(Default, Serialize)]
struct Diagnostics {
    reports: Vec<HostReport<probe::System>>,
    peer_health: crate::host::PeerHealth,
}

type DiagnosticSnapshot = Snapshot<Diagnostics>;

#[derive(Default)]
struct Snapshots {
    demo: Option<Mutex<crate::demo_seed::DemoState>>,
    events: FleetEvents,
    slo: Mutex<Option<Arc<Snapshot>>>,
    factories: Mutex<Option<Arc<Snapshot>>>,
    workers: Mutex<Option<Arc<Snapshot>>>,
    worker_activity_busy: AtomicBool,
    worker_activity: Mutex<BTreeMap<(String, u32), (Instant, Value)>>,
    ci: Mutex<Option<Arc<Snapshot>>>,
    front_door: Mutex<Option<Arc<Snapshot>>>,
    status: Mutex<Option<Arc<DiagnosticSnapshot>>>,
    doctor: Mutex<Option<Arc<Snapshot>>>,
    network: Mutex<Option<Arc<Snapshot>>>,
    inspect: Mutex<Option<Arc<Snapshot>>>,
    method: Mutex<Option<Arc<Snapshot>>>,
    retro: Mutex<Option<Arc<Snapshot>>>,
    method_evidence: Mutex<Option<Arc<Snapshot>>>,
    housekeep: Mutex<Option<Arc<Snapshot>>>,
    housekeep_hosts: Mutex<BTreeMap<String, Arc<Snapshot>>>,
    quota: Mutex<Option<Arc<Snapshot<quota::Summary>>>>,
    sessions: Mutex<Option<Arc<Snapshot>>>,
    tracing: Mutex<Option<Arc<Snapshot>>>,
    advise: Mutex<Option<Arc<Snapshot>>>,
    traces: Mutex<Option<Arc<Snapshot>>>,
    projects: Mutex<Option<Arc<Snapshot>>>,
    accounts: Mutex<Option<Arc<Snapshot<accounts::Report>>>>,
    coordinators: Mutex<Option<Arc<Snapshot<coordinators::Report>>>>,
    decisions: Mutex<Option<Arc<Snapshot<decisions::Report>>>>,
    diagnostics: Mutex<Option<Arc<DiagnosticSnapshot>>>,
    #[cfg(test)]
    test_home: Option<PathBuf>,
}

impl Snapshots {
    fn slo(&self, state: &Path, manifest: &Manifest, refresh: bool) -> Result<Value> {
        let value = progressive_ttl(&self.slo, manifest, refresh, METHOD_QUOTA_TTL, |fleet| {
            slo_status::collect(state, fleet.and_then(|fleet| fleet.config_path.as_deref()))
                .and_then(|report| Ok(serde_json::to_value(report)?))
                .unwrap_or_else(|_| json!({"status":"unavailable"}))
        })?;
        ensure!(value["status"] != "unavailable", "SLO evidence unavailable");
        Ok(value)
    }

    fn network(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        progressive_ttl(
            &self.network,
            manifest,
            refresh,
            STATUS_TTL,
            |fleet| json!({"hosts": crate::network::collect(fleet)}),
        )
    }

    fn doctor(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        progressive_ttl(&self.doctor, manifest, refresh, STATUS_TTL, |fleet| {
            crate::doctor_json(fleet.and_then(|f| f.config_path.as_deref()))
        })
    }

    fn factories(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        progressive_ttl(
            &self.factories,
            manifest,
            refresh,
            METHOD_QUOTA_TTL,
            crate::factory::list,
        )
    }

    fn ci(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        // Billing evidence changes slowly; limit repeated external API requests.
        progressive_ttl(
            &self.ci,
            manifest,
            refresh,
            Duration::from_secs(300),
            |fleet| json!(crate::ci_budget::collect(fleet)),
        )
    }

    fn workers(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        let start = Instant::now();
        let Some(mut guard) = try_cache(&self.workers)? else {
            return Ok(json!({"status": "pending"}));
        };
        if !refresh && let Some(snapshot) = guard.as_ref().filter(|s| s.fresh(manifest, STATUS_TTL))
        {
            return Ok(snapshot.response(true));
        }
        match crate::worker_roster(manifest.fleet(), None) {
            Ok(roster) => {
                let value = json!(roster);
                let snapshot = Arc::new(Snapshot {
                    manifest_digest: manifest.digest().map(str::to_owned),
                    source: manifest.source().map(str::to_owned),
                    completed: Instant::now(),
                    value,
                    probe_duration_ms: elapsed_ms(start),
                });
                *guard = Some(Arc::clone(&snapshot));
                Ok(snapshot.response(false))
            }
            Err(_) => Ok(json!({"status": "unavailable"})),
        }
    }

    fn front_door(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        progressive_ttl(
            &self.front_door,
            manifest,
            refresh,
            STATUS_TTL,
            front_door::status,
        )
    }
    fn accounts(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        progressive_ttl(
            &self.accounts,
            manifest,
            refresh,
            METHOD_QUOTA_TTL,
            accounts::collect,
        )
    }

    fn coordinators(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        progressive_ttl(
            &self.coordinators,
            manifest,
            refresh,
            METHOD_QUOTA_TTL,
            coordinators::collect,
        )
    }

    fn decisions(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        let accounts = match decisions_operator_evidence(&self.accounts, manifest) {
            Ok(evidence) => evidence,
            Err(()) => return Ok(json!({"status": "pending"})),
        };
        let coordinators = match decisions_operator_evidence(&self.coordinators, manifest) {
            Ok(evidence) => evidence,
            Err(()) => return Ok(json!({"status": "pending"})),
        };
        #[cfg(test)]
        let test_home = self.test_home.as_deref();
        let Some((snapshot, cached)) =
            self.diagnostic_view(&self.decisions, manifest, refresh, |fleet, reports| {
                #[cfg(test)]
                {
                    decisions::collect_with_reports_in(fleet, reports, test_home)
                }
                #[cfg(not(test))]
                {
                    decisions::collect_with_reports(fleet, reports)
                }
            })?
        else {
            return Ok(json!({"status": "pending"}));
        };
        let mut report = snapshot.value.clone();
        decisions::add_operator_evidence(
            &mut report,
            accounts.as_ref().map(|snapshot| &snapshot.value),
            coordinators.as_ref().map(|snapshot| &snapshot.value),
        );
        let housekeep_reclaim = self.cached_housekeep_reclaim(manifest);
        if !housekeep_reclaim.is_empty() {
            for item in &mut report.items {
                if let Some(host_id) = item.id.strip_prefix("host_swap:")
                    && item.action_id.as_deref() != Some("housekeep.safe_reclaim")
                    && let Some(&reclaimable) = housekeep_reclaim.get(host_id)
                    && reclaimable > 0
                {
                    item.action_id = Some("housekeep.safe_reclaim".to_owned());
                    item.action_params = json!({
                        "host": host_id,
                        "estimated_reclaimable_bytes": reclaimable,
                    });
                }
            }
        }
        let mut value = json!(report);
        value["cached"] = json!(cached);
        value["probe_duration_ms"] = json!(snapshot.probe_duration_ms);
        #[cfg(test)]
        let state_dir = match self.test_home.as_deref() {
            Some(home) => Some(home.join(".keel")),
            None => jobs::state_dir().ok(),
        };
        #[cfg(not(test))]
        let state_dir = jobs::state_dir().ok();
        value["mcp_proposals"] = json!(
            state_dir
                .as_deref()
                .map(decisions::mcp_proposals)
                .unwrap_or_default()
        );
        if let Some(items) = value["items"].as_array_mut() {
            for row in report
                .pressure_coverage
                .iter()
                .filter(|row| row.status != "measured")
            {
                items.push(json!({
                    "source": "Pressure coverage",
                    "severity": "info",
                    "host": row.host,
                    "title": format!("Pressure coverage: {}", row.status),
                    "why": "Some memory evidence is unavailable. Review coverage before relying on decision totals."
                }));
            }
            if report.account_evidence != "available" || report.coordinator_evidence != "available"
            {
                items.push(json!({
                    "source": "Operator evidence", "severity": "info", "host": "local",
                    "title": "Operator evidence incomplete",
                    "why": format!("Accounts: {}. Coordinators: {}.", report.account_evidence, report.coordinator_evidence)
                }));
            }
        }
        Ok(value)
    }

    fn status_until(
        &self,
        manifest: &Manifest,
        refresh: bool,
        deadline: Instant,
    ) -> Result<(Arc<DiagnosticSnapshot>, bool)> {
        snapshot(&self.status, STATUS_TTL, manifest, refresh, |fleet| {
            // One optional local sample per cache miss, sharing the diagnostics
            // time budget. Missing peer data must never suppress host reports.
            std::thread::scope(|scope| {
                let peers = fleet.and_then(|fleet| {
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || crate::host::peer_health(fleet))
                        .ok()
                });
                let reports = diagnostic_reports_until(fleet, true, deadline);
                let peer_health = peers.and_then(|task| task.join().ok()).unwrap_or_default();
                Diagnostics {
                    reports,
                    peer_health,
                }
            })
        })
    }

    fn inspect(&self, manifest: &Manifest, refresh: bool) -> Result<(Arc<Snapshot>, bool)> {
        self.inspect_until(manifest, refresh, diagnostic_deadline())
    }

    fn inspect_until(
        &self,
        manifest: &Manifest,
        refresh: bool,
        deadline: Instant,
    ) -> Result<(Arc<Snapshot>, bool)> {
        snapshot(
            &self.inspect,
            INSPECT_TTL,
            manifest,
            refresh,
            |fleet| json!({"inspect": inspection(fleet, deadline)}),
        )
    }

    fn method(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        progressive(&self.method, manifest, refresh, |fleet| {
            json!(method::discover_method(fleet))
        })
    }

    fn retro(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        let value = progressive(&self.retro, manifest, refresh, |fleet| {
            crate::ratchet::retro_overview(fleet)
                .unwrap_or_else(|_| json!({"status":"unavailable"}))
        })?;
        ensure!(value["status"] != "unavailable", "Retro ledger unavailable");
        Ok(value)
    }

    fn housekeep(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        progressive_ttl(&self.housekeep, manifest, refresh, STATUS_TTL, |_| {
            let override_path = std::env::var_os("KEEL_HOUSEKEEP_SNAPSHOT")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            load_housekeep_snapshot(override_path.as_deref())
        })
    }

    fn housekeep_for_host(&self, manifest: &Manifest, host: &str, refresh: bool) -> Result<Value> {
        let start = Instant::now();
        let Some(mut cache) = try_cache(&self.housekeep_hosts)? else {
            return Ok(json!({"status": "pending"}));
        };
        if !refresh && let Some(hit) = cache.get(host).filter(|s| s.fresh(manifest, STATUS_TTL)) {
            return Ok(hit.response(true));
        }
        let host_filter = (host != "all").then_some(host);
        let report = housekeep::collect_fleet_or_host(manifest.fleet(), host_filter, false)?;
        let value = serde_json::to_value(report)?;
        let snapshot = Arc::new(Snapshot {
            manifest_digest: manifest.digest().map(str::to_owned),
            source: manifest.source().map(str::to_owned),
            completed: Instant::now(),
            value,
            probe_duration_ms: elapsed_ms(start),
        });
        if cache.len() >= 32 {
            cache.clear();
        }
        cache.insert(host.to_owned(), Arc::clone(&snapshot));
        Ok(snapshot.response(false))
    }

    fn cached_housekeep_reclaim(&self, manifest: &Manifest) -> BTreeMap<String, u64> {
        let mut reclaim = BTreeMap::new();
        if let Ok(guard) = self.housekeep.try_lock()
            && let Some(snapshot) = guard.as_ref()
            && let Some(bytes) = snapshot.value["estimated_reclaimable_bytes"].as_u64()
            && bytes > 0
        {
            reclaim.insert("local".to_owned(), bytes);
        }
        if let Ok(guard) = self.housekeep_hosts.try_lock() {
            for snapshot in guard.values() {
                if !snapshot.same_manifest(manifest) {
                    continue;
                }
                if let Some(hosts) = snapshot.value["hosts"].as_array() {
                    for row in hosts {
                        if let Some(id) = row["host_id"].as_str()
                            && let Some(bytes) =
                                row["report"]["estimated_reclaimable_bytes"].as_u64()
                            && bytes > 0
                        {
                            reclaim.insert(id.to_owned(), bytes);
                        }
                    }
                }
            }
        }
        reclaim
    }

    fn method_evidence(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        progressive(&self.method_evidence, manifest, refresh, |_| {
            load_method_evidence_default()
        })
    }

    fn quota(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        progressive(&self.quota, manifest, refresh, quota::discover_quota)
    }

    fn sessions(&self, refresh: bool) -> Result<Value> {
        progressive(&self.sessions, &Manifest(None), refresh, |_| {
            sessions::summary().unwrap_or_else(|_| json!({"status": "unavailable"}))
        })
    }

    fn tracing(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        progressive(&self.tracing, manifest, refresh, |fleet| {
            let Some(fleet) = fleet.filter(|fleet| fleet.topology.tracing.is_some()) else {
                return json!({"status": "unconfigured"});
            };
            let Some(config) = fleet.config_path.as_ref() else {
                return json!({"status": "unconfigured"});
            };
            let mut bytes = Vec::new();
            match tracing::status(
                tracing::Options {
                    config: config.clone(),
                    json: true,
                    state_dir: PathBuf::from(".keel"),
                },
                &mut bytes,
            )
            .and_then(|_| Ok(serde_json::from_slice::<Value>(&bytes)?))
            {
                Ok(report) => report,
                Err(_) => json!({"status": "unavailable"}),
            }
        })
    }

    // Check one cache at a time. No view lock is held during a host probe.
    // An in-flight full status already covers pressure, so let the client
    // retry instead of launching a second sample or occupying a request slot.
    fn diagnostic_view<T>(
        &self,
        view: &Mutex<Option<Arc<Snapshot<T>>>>,
        manifest: &Manifest,
        refresh: bool,
        build: impl FnOnce(Option<&schema::Fleet>, &[HostReport<probe::System>]) -> T,
    ) -> Result<Option<(Arc<Snapshot<T>>, bool)>> {
        let start = Instant::now();
        let Some(guard) = try_cache(view)? else {
            return Ok(None);
        };
        if !refresh
            && let Some(hit) = guard
                .as_ref()
                .filter(|s| s.fresh(manifest, METHOD_QUOTA_TTL))
        {
            return Ok(Some((Arc::clone(hit), true)));
        }
        drop(guard);
        let full = if refresh {
            None
        } else {
            let Some(status) = try_cache(&self.status)? else {
                return Ok(None);
            };
            status
                .as_ref()
                .filter(|s| s.fresh(manifest, STATUS_TTL))
                .cloned()
        };
        let reports = if let Some(status) = full {
            status
        } else {
            let Some((reports, _)) =
                progressive_snapshot(&self.diagnostics, manifest, refresh, STATUS_TTL, |fleet| {
                    Diagnostics {
                        reports: crate::diagnostic_reports(fleet, fleet.is_some()),
                        ..Diagnostics::default()
                    }
                })?
            else {
                return Ok(None);
            };
            reports
        };
        let Some(mut cache) = try_cache(view)? else {
            return Ok(None);
        };
        Ok(Some(build_snapshot(
            &mut cache,
            METHOD_QUOTA_TTL,
            manifest,
            refresh,
            start,
            |fleet| build(fleet, &reports.value.reports),
        )))
    }

    fn advise(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        let Some((snapshot, cached)) =
            self.diagnostic_view(&self.advise, manifest, refresh, |fleet, reports| {
                advise::build_with_reports(fleet, reports)
                    .unwrap_or_else(|_| json!({"status": "unavailable"}))
            })?
        else {
            return Ok(json!({"status": "pending"}));
        };
        let mut report = snapshot.response(cached);
        if report["fleet_health"].is_object()
            && let Some(quota) = fresh_operator_evidence(&self.quota, manifest)
        {
            advise::add_operator_quota(&mut report, &quota.value);
        }
        Ok(report)
    }

    fn traces(&self, manifest: &Manifest, refresh: bool, project: Option<&str>) -> Result<Value> {
        let mut report = progressive_ttl(&self.traces, manifest, refresh, STATUS_TTL, |fleet| {
            traces::list_traces(fleet, 20, None)
        })?;
        traces::filter_project(&mut report, project);
        Ok(report)
    }

    fn projects(&self, refresh: bool) -> Result<Value> {
        progressive_ttl(
            &self.projects,
            &Manifest(None),
            refresh,
            METHOD_QUOTA_TTL,
            |_| projects::discover(None).unwrap_or_else(|_| json!({"status":"unavailable"})),
        )
    }

    fn overview(&self, manifest: &Manifest, refresh: bool) -> Result<Value> {
        let start = Instant::now();
        let deadline = diagnostic_deadline();
        let (reports, _) = self.status_until(manifest, refresh, deadline)?;
        let (inspect, _) = self.inspect_until(manifest, refresh, deadline)?;
        let mut overview = shell(manifest.fleet());
        overview["meta"]["probe_duration_ms"] = json!(elapsed_ms(start));
        if let Value::Object(fields) = status(manifest.fleet(), &reports.value) {
            for (key, value) in fields {
                overview[key] = value;
            }
        }
        overview["inspect"] = inspect.value["inspect"].clone();
        Ok(overview)
    }
}

const MAX_EVIDENCE_BYTES: usize = 256 * 1024;
const MAX_AUDIT_BYTES: usize = 1024 * 1024;
const MAX_EVIDENCE_FILES: usize = 32;
const MAX_PROPOSAL_FILES: usize = 64;
const MAX_AUDIT_EVENTS: usize = 256;

fn read_json_object(path: &Path, limit: usize) -> Option<Value> {
    let text = local_file::read_text(path, limit).ok()?;
    local_file::reject_secrets(&text).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value.is_object().then_some(value)
}

fn sorted_json_files(dir: &Path, max_files: usize) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().ok().is_some_and(|ft| ft.is_file())
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| !name.starts_with('.') && name.ends_with(".json"))
        })
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths.truncate(max_files);
    paths
}

fn load_housekeep_snapshot(override_path: Option<&Path>) -> Value {
    if let Some(path) = override_path {
        return read_json_object(path, MAX_AUDIT_BYTES)
            .unwrap_or_else(|| json!({"status": "unavailable"}));
    }
    match housekeep::run_local(&housekeep::dry_run_options()) {
        Ok(mut report) => {
            report.candidates.truncate(64);
            report.refusals.truncate(32);
            report.tier2_proposals.truncate(32);
            serde_json::to_value(report).unwrap_or_else(|_| json!({"status": "unavailable"}))
        }
        Err(_) => json!({"status": "unavailable"}),
    }
}

fn arm_rate(accepted: u64, planned: u64) -> f64 {
    if planned == 0 {
        0.0
    } else {
        (accepted as f64 / planned as f64).clamp(0.0, 1.0)
    }
}

fn normalize_experiment(
    value: &Value,
    source_dir: &str,
    file_name: &str,
    file_path: &Path,
) -> Option<Value> {
    let stem = file_name.strip_suffix(".json").unwrap_or(file_name);
    if value["total"]["baseline"].is_object() && value["total"]["challenger"].is_object() {
        let base_arm = &value["total"]["baseline"];
        let chal_arm = &value["total"]["challenger"];
        let base_acc = base_arm["accepted"].as_u64().unwrap_or(0);
        let base_plan = base_arm["planned"].as_u64().unwrap_or(0);
        let chal_acc = chal_arm["accepted"].as_u64().unwrap_or(0);
        let chal_plan = chal_arm["planned"].as_u64().unwrap_or(0);
        let base_label = value["baseline"]["model_revision"]
            .as_str()
            .unwrap_or("Arm A");
        let chal_label = value["challenger"]["model_revision"]
            .as_str()
            .unwrap_or("Arm B");
        let mut cases = Vec::new();
        if let Some(map) = value["cases"].as_object() {
            for (case_id, summary) in map.iter().take(16) {
                cases.push(json!({
                    "id": case_id,
                    "arm_a_accepted": summary["baseline"]["accepted"].as_u64().unwrap_or(0),
                    "arm_a_planned": summary["baseline"]["planned"].as_u64().unwrap_or(0),
                    "arm_b_accepted": summary["challenger"]["accepted"].as_u64().unwrap_or(0),
                    "arm_b_planned": summary["challenger"]["planned"].as_u64().unwrap_or(0),
                }));
            }
        }
        let sample_n = value["sample_n"]
            .as_u64()
            .or_else(|| (base_plan > 0).then_some(base_plan));
        let pilot_label = value["pilot_label"].as_str();
        let base_rate = arm_rate(base_acc, base_plan);
        let chal_rate = arm_rate(chal_acc, chal_plan);
        let pass_rate_delta = value["pass_rate_delta"]
            .as_f64()
            .or_else(|| (base_plan > 0 && chal_plan > 0).then_some(chal_rate - base_rate));
        let suite_path = value["suite_path"].as_str();
        let results_path = value["results_path"].as_str();
        let can_propose = value["can_propose"]
            .as_bool()
            .unwrap_or_else(|| suite_path.is_some() && results_path.is_some());
        return Some(json!({
            "id": value["id"].as_str().unwrap_or(stem),
            "title": value["title"].as_str().unwrap_or(stem),
            "source_dir": source_dir,
            "receipt_file": file_name,
            "provenance": value["evidence"].as_str().unwrap_or("operator_supplied"),
            "pilot_label": pilot_label,
            "sample_n": sample_n,
            "comparison": value["comparison"].as_str().unwrap_or("model"),
            "plan_sha256": value["plan_sha256"].as_str().unwrap_or(""),
            "arm_a": {
                "label": base_label,
                "accepted": base_acc,
                "planned": base_plan,
                "rate": base_rate,
                "median_ms": value["total"]["first_useful"]["baseline_median_ms"]
                    .as_f64()
                    .or_else(|| value["total"]["completion"]["baseline_median_ms"].as_f64()),
                "cost_microdollars": base_arm["total_microdollars"].as_u64(),
            },
            "arm_b": {
                "label": chal_label,
                "accepted": chal_acc,
                "planned": chal_plan,
                "rate": chal_rate,
                "median_ms": value["total"]["first_useful"]["challenger_median_ms"]
                    .as_f64()
                    .or_else(|| value["total"]["completion"]["challenger_median_ms"].as_f64()),
                "cost_microdollars": chal_arm["total_microdollars"].as_u64(),
            },
            "regressions": value["regressions"].as_array().cloned().unwrap_or_default(),
            "cases": cases,
            "l0_lines_saved": value.get("l0_lines_saved").and_then(Value::as_u64),
            "pass_rate_delta": pass_rate_delta,
            "retry_delta": value.get("retry_delta").and_then(Value::as_f64),
            "suite_path": suite_path,
            "results_path": results_path,
            "can_propose": can_propose,
            "cli_command": value["cli_command"]
                .as_str()
                .unwrap_or("keel benchmark score --suite suite.json --results results.json --json"),
        }));
    }
    if value["arm_a"].is_object() && value["arm_b"].is_object() {
        let a = &value["arm_a"];
        let b = &value["arm_b"];
        let a_acc = a["accepted"].as_u64();
        let a_plan = a["planned"].as_u64();
        let b_acc = b["accepted"].as_u64();
        let b_plan = b["planned"].as_u64();
        let a_rate = a["rate"]
            .as_f64()
            .or_else(|| a_acc.zip(a_plan).map(|(x, y)| arm_rate(x, y)));
        let b_rate = b["rate"]
            .as_f64()
            .or_else(|| b_acc.zip(b_plan).map(|(x, y)| arm_rate(x, y)));
        let pass_rate_delta = value["pass_rate_delta"]
            .as_f64()
            .or_else(|| b_rate.zip(a_rate).map(|(br, ar)| br - ar));
        let suite_path = value["case_path"]
            .as_str()
            .or_else(|| value["suite_path"].as_str());
        let results_path = value["score_path"].as_str().or_else(|| file_path.to_str());
        let complete = value["complete"].as_bool().unwrap_or(false);
        let can_propose = value["can_propose"]
            .as_bool()
            .unwrap_or_else(|| complete && suite_path.is_some() && results_path.is_some());
        return Some(json!({
            "id": value["id"].as_str().unwrap_or(stem),
            "title": value["title"].as_str().unwrap_or(stem),
            "source_dir": source_dir,
            "receipt_file": file_name,
            "provenance": value["provenance"].as_str().or_else(|| value["evidence"].as_str()).unwrap_or("pilot"),
            "pilot_label": value["pilot_label"].as_str(),
            "sample_n": value["sample_n"].as_u64().or_else(|| value["n"].as_u64()).or(a_plan),
            "comparison": value["comparison"].as_str().unwrap_or("configuration"),
            "plan_sha256": value["plan_sha256"].as_str().unwrap_or(""),
            "arm_a": {
                "label": a["label"].as_str().unwrap_or("Arm A"),
                "accepted": a_acc,
                "planned": a_plan,
                "rate": a_rate,
                "median_ms": a["median_ms"].as_f64(),
                "median_retries": a["median_retries"].as_f64(),
                "cost_microdollars": a["cost_microdollars"].as_u64(),
            },
            "arm_b": {
                "label": b["label"].as_str().unwrap_or("Arm B"),
                "accepted": b_acc,
                "planned": b_plan,
                "rate": b_rate,
                "median_ms": b["median_ms"].as_f64(),
                "median_retries": b["median_retries"].as_f64(),
                "cost_microdollars": b["cost_microdollars"].as_u64(),
            },
            "regressions": value["regressions"].as_array().cloned().unwrap_or_default(),
            "cases": value["cases"].as_array().cloned().unwrap_or_default(),
            "l0_lines_saved": value.get("l0_lines_saved").and_then(Value::as_u64),
            "pass_rate_delta": pass_rate_delta,
            "retry_delta": value.get("retry_delta").and_then(Value::as_f64),
            "suite_path": suite_path,
            "results_path": results_path,
            "can_propose": can_propose,
            "cli_command": value["cli_command"]
                .as_str()
                .unwrap_or("keel benchmark score --suite suite.json --results results.json --json"),
        }));
    }
    None
}

fn read_audit_events(dir: &Path) -> Vec<Value> {
    let audit_path = dir.join("audit.jsonl");
    let Ok(text) = local_file::read_text(&audit_path, MAX_AUDIT_BYTES) else {
        return Vec::new();
    };
    if local_file::reject_secrets(&text).is_err() {
        return Vec::new();
    }
    let mut parsed: Vec<Value> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    if parsed.len() > MAX_AUDIT_EVENTS {
        parsed.drain(..parsed.len() - MAX_AUDIT_EVENTS);
    }
    parsed
}

fn normalize_proposal_status(raw: &str) -> &'static str {
    match raw {
        "approved" | "approve" => "approved",
        "applied" | "apply" => "applied",
        "rolled_back" | "rolled back" | "rollback" => "rolled_back",
        "rejected" | "reject" => "rejected",
        _ => "pending",
    }
}

fn normalize_proposal_record(value: &Value, file_name: &str, events: &[Value]) -> Option<Value> {
    let stem = file_name.strip_suffix(".json").unwrap_or(file_name);
    if value["key"].is_object() && value["evidence"].is_object() && value["change"].is_object() {
        let case = value["evidence"]["case"].as_str().unwrap_or("case");
        let change_hash = value["key"]["change_sha256"].as_str().unwrap_or("");
        let proposal_hash = value["proposal_hash"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(stem);
        let matching_events: Vec<Value> = events
            .iter()
            .filter(|ev| ev["key"] == value["key"])
            .map(|ev| {
                json!({
                    "action": ev["action"].as_str().unwrap_or("unknown"),
                    "owner": ev["owner"].as_str().unwrap_or("operator"),
                    "decision": ev["decision"].as_u64(),
                    "prior": ev["prior"].as_str().unwrap_or(""),
                    "config_sha256": ev["config_sha256"].as_str().unwrap_or(""),
                    "target": ev["target"].as_str().unwrap_or(""),
                })
            })
            .collect();
        let mut status = "pending";
        for ev in &matching_events {
            if let Some(action) = ev["action"].as_str() {
                status = match action {
                    "approve" => "approved",
                    "reject" => "rejected",
                    "apply" => "applied",
                    "rollback" => "rolled_back",
                    _ => status,
                };
            }
        }
        let affected_items: Vec<String> = if let Some(items) = value["affected_items"].as_array() {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .take(8)
                .collect()
        } else if let Some(target) = value["change"]["target"].as_object() {
            target.keys().take(8).cloned().collect()
        } else {
            vec![case.to_owned()]
        };
        let risk_tier = value["risk_tier"].as_str().unwrap_or("review");
        let origin = value["origin"].as_str().unwrap_or("benchmark");
        return Some(json!({
            "id": stem,
            "proposal_hash": proposal_hash,
            "origin": origin,
            "risk_tier": risk_tier,
            "status": status,
            "case": case,
            "summary": value["summary"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Spec 19 bounded change for `{case}`")),
            "affected_items": affected_items,
            "max_microdollars_per_attempt": value["change"]["max_microdollars_per_attempt"].as_u64(),
            "baseline_sha256": value["key"]["baseline_sha256"].as_str().unwrap_or(""),
            "change_sha256": change_hash,
            "evidence_digest": value["key"]["evidence_digest"].as_str().unwrap_or(""),
            "decision_history": matching_events,
            "cli_commands": {
                "status": format!("keel proposals status --store ~/.keel/proposals --config config.json --id {stem}"),
                "approve": format!("keel proposals approve --store ~/.keel/proposals --config config.json --id {stem} --owner <owner> --decision <n> --dry-run"),
                "apply": "keel proposals apply --store ~/.keel/proposals --config config.json --grant grant.json --dry-run",
                "rollback": "keel proposals rollback --store ~/.keel/proposals --config config.json --grant grant.json --dry-run",
            }
        }));
    }
    if value["origin"].is_string() || value["proposal_hash"].is_string() {
        let id = value["id"].as_str().unwrap_or(stem);
        let proposal_hash = value["proposal_hash"].as_str().unwrap_or(id);
        let status = normalize_proposal_status(value["status"].as_str().unwrap_or("pending"));
        let cli_commands = if value["cli_commands"].is_object() {
            value["cli_commands"].clone()
        } else {
            json!({
                "status": format!("keel proposals status --store ~/.keel/proposals --config config.json --id {id}"),
                "approve": format!("keel proposals approve --store ~/.keel/proposals --config config.json --id {id} --owner <owner> --decision <n> --dry-run"),
                "apply": "keel proposals apply --store ~/.keel/proposals --config config.json --grant grant.json --dry-run",
                "rollback": "keel proposals rollback --store ~/.keel/proposals --config config.json --grant grant.json --dry-run",
            })
        };
        return Some(json!({
            "id": id,
            "proposal_hash": proposal_hash,
            "origin": value["origin"].as_str().unwrap_or("benchmark"),
            "risk_tier": value["risk_tier"].as_str().unwrap_or("review"),
            "status": status,
            "case": value["case"].as_str().unwrap_or(id),
            "summary": value["summary"].as_str().unwrap_or("Proposal receipt"),
            "affected_items": value["affected_items"].as_array().cloned().unwrap_or_default(),
            "max_microdollars_per_attempt": value["max_microdollars_per_attempt"].as_u64(),
            "baseline_sha256": value["baseline_sha256"].as_str().unwrap_or(""),
            "change_sha256": value["change_sha256"].as_str().unwrap_or(""),
            "evidence_digest": value["evidence_digest"].as_str().unwrap_or(""),
            "decision_history": value["decision_history"].as_array().cloned().unwrap_or_default(),
            "cli_commands": cli_commands,
        }));
    }
    None
}

pub(crate) fn load_method_evidence_default() -> Value {
    let dir = std::env::var_os("KEEL_EVIDENCE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| jobs::state_dir().ok());
    load_method_evidence(dir.as_deref())
}

fn load_method_evidence(evidence_dir: Option<&Path>) -> Value {
    let mut experiments = Vec::new();
    let mut proposals = Vec::new();
    let mut audit_events_count = 0usize;
    let has_evidence_dir = evidence_dir.is_some_and(|dir| dir.is_dir());

    if let Some(dir) = evidence_dir.filter(|dir| dir.is_dir()) {
        for sub in ["benchmarks", "experiments"] {
            let sub_dir = dir.join(sub);
            for path in sorted_json_files(&sub_dir, MAX_EVIDENCE_FILES) {
                let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let Some(value) = read_json_object(&path, MAX_EVIDENCE_BYTES) else {
                    continue;
                };
                if let Some(item) = normalize_experiment(&value, sub, file_name, &path) {
                    experiments.push(item);
                }
            }
        }
        let proposals_dir = dir.join("proposals");
        let events = read_audit_events(&proposals_dir);
        audit_events_count = events.len();
        for path in sorted_json_files(&proposals_dir, MAX_PROPOSAL_FILES) {
            let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(value) = read_json_object(&path, MAX_EVIDENCE_BYTES) else {
                continue;
            };
            if let Some(item) = normalize_proposal_record(&value, file_name, &events) {
                proposals.push(item);
            }
        }
    }

    let mcp_proposals = evidence_dir
        .filter(|dir| dir.is_dir())
        .map(decisions::mcp_proposals)
        .unwrap_or_default();

    json!({
        "experiments": experiments,
        "proposals": proposals,
        "mcp_proposals": mcp_proposals,
        "audit_events_count": audit_events_count,
        "has_evidence_dir": has_evidence_dir,
    })
}

// Each probe holds only its own lock, so a cache miss shares one in-flight
// probe across ordinary requests without delaying the shell or the other probe.
fn snapshot<T>(
    cache: &Mutex<Option<Arc<Snapshot<T>>>>,
    ttl: Duration,
    manifest: &Manifest,
    refresh: bool,
    build: impl FnOnce(Option<&schema::Fleet>) -> T,
) -> Result<(Arc<Snapshot<T>>, bool)> {
    let mut cache = cache
        .lock()
        .map_err(|_| anyhow::anyhow!("probe cache unavailable"))?;
    Ok(build_snapshot(
        &mut cache,
        ttl,
        manifest,
        refresh,
        Instant::now(),
        build,
    ))
}

// Duplicate progressive requests yield immediately. At most one method
// scan and one quota probe occupy request slots at the same time.
fn progressive<T: Serialize>(
    cache: &Mutex<Option<Arc<Snapshot<T>>>>,
    manifest: &Manifest,
    refresh: bool,
    build: impl FnOnce(Option<&schema::Fleet>) -> T,
) -> Result<Value> {
    progressive_ttl(cache, manifest, refresh, METHOD_QUOTA_TTL, build)
}

fn progressive_ttl<T: Serialize>(
    cache: &Mutex<Option<Arc<Snapshot<T>>>>,
    manifest: &Manifest,
    refresh: bool,
    ttl: Duration,
    build: impl FnOnce(Option<&schema::Fleet>) -> T,
) -> Result<Value> {
    Ok(
        progressive_snapshot(cache, manifest, refresh, ttl, build)?.map_or_else(
            || json!({"status": "pending"}),
            |(snapshot, cached)| snapshot.response(cached),
        ),
    )
}

fn progressive_snapshot<T>(
    cache: &Mutex<Option<Arc<Snapshot<T>>>>,
    manifest: &Manifest,
    refresh: bool,
    ttl: Duration,
    build: impl FnOnce(Option<&schema::Fleet>) -> T,
) -> Result<Option<(Arc<Snapshot<T>>, bool)>> {
    Ok(try_cache(cache)?
        .map(|mut guard| build_snapshot(&mut guard, ttl, manifest, refresh, Instant::now(), build)))
}

fn try_cache<T>(cache: &Mutex<T>) -> Result<Option<std::sync::MutexGuard<'_, T>>> {
    match cache.try_lock() {
        Ok(guard) => Ok(Some(guard)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Poisoned(_)) => anyhow::bail!("probe cache unavailable"),
    }
}

fn decisions_operator_evidence<T>(
    cache: &Mutex<Option<Arc<Snapshot<T>>>>,
    manifest: &Manifest,
) -> std::result::Result<Option<Arc<Snapshot<T>>>, ()> {
    let guard = match cache.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::WouldBlock) => return Err(()),
        Err(TryLockError::Poisoned(_)) => return Ok(None),
    };
    Ok(guard
        .as_ref()
        .filter(|s| s.same_manifest(manifest))
        .cloned())
}

fn fresh_operator_evidence<T>(
    cache: &Mutex<Option<Arc<Snapshot<T>>>>,
    manifest: &Manifest,
) -> Option<Arc<Snapshot<T>>> {
    cache
        .try_lock()
        .ok()?
        .as_ref()
        .filter(|s| s.fresh(manifest, METHOD_QUOTA_TTL))
        .cloned()
}

fn build_snapshot<T>(
    cache: &mut Option<Arc<Snapshot<T>>>,
    ttl: Duration,
    manifest: &Manifest,
    refresh: bool,
    start: Instant,
    build: impl FnOnce(Option<&schema::Fleet>) -> T,
) -> (Arc<Snapshot<T>>, bool) {
    if let Some(snapshot) = cache
        .as_ref()
        .filter(|s| !refresh && s.fresh(manifest, ttl))
    {
        return (Arc::clone(snapshot), true);
    }
    let value = build(manifest.fleet());
    let snapshot = Arc::new(Snapshot {
        manifest_digest: manifest.digest().map(str::to_owned),
        source: manifest.source().map(str::to_owned),
        completed: Instant::now(),
        value,
        probe_duration_ms: elapsed_ms(start),
    });
    *cache = Some(Arc::clone(&snapshot));
    (snapshot, false)
}

struct Manifest(Option<(schema::Fleet, String)>);

impl Manifest {
    fn none() -> Self {
        Self(None)
    }

    fn load(path: Option<&Path>) -> Result<Self> {
        let resolved = match path {
            Some(path) => Some(path.to_path_buf()),
            None => crate::discover_config()?,
        };
        Ok(Self(
            resolved
                .as_deref()
                .map(schema::load_with_source)
                .transpose()?,
        ))
    }

    fn fleet(&self) -> Option<&schema::Fleet> {
        self.0.as_ref().map(|(fleet, _)| fleet)
    }

    fn digest(&self) -> Option<&str> {
        self.0
            .as_ref()
            .map(|(fleet, _)| fleet.config_digest.as_str())
    }

    fn source(&self) -> Option<&str> {
        self.0.as_ref().map(|(_, source)| source.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reply {
    Ok,
    BadRequest,
    NotFound,
    MethodNotAllowed,
    Timeout,
    TooLarge,
    InternalError,
    Unavailable,
    Forbidden,
    Conflict,
    PayloadTooLarge,
    NotImplemented,
}

impl Reply {
    fn status(self) -> &'static str {
        match self {
            Self::Ok => "200 OK",
            Self::BadRequest => "400 Bad Request",
            Self::NotFound => "404 Not Found",
            Self::MethodNotAllowed => "405 Method Not Allowed",
            Self::Timeout => "408 Request Timeout",
            Self::TooLarge => "431 Request Header Fields Too Large",
            Self::InternalError => "500 Internal Server Error",
            Self::Unavailable => "503 Service Unavailable",
            Self::Forbidden => "403 Forbidden",
            Self::Conflict => "409 Conflict",
            Self::PayloadTooLarge => "413 Payload Too Large",
            Self::NotImplemented => "501 Not Implemented",
        }
    }
}

struct Request {
    path: String,
    head: bool,
    refresh: bool,
    query: Option<String>,
    method: String,
    host: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmInput {
    plan_id: String,
}

fn read_request<R: Read>(
    stream: &mut R,
    read_only: bool,
    set_timeout: impl Fn(&R, Option<Duration>) -> io::Result<()>,
) -> Result<Request, Reply> {
    let deadline = Instant::now() + SOCKET_DEADLINE;
    let mut bytes = [0; MAX_REQUEST_BYTES * 2];
    let mut length = 0;
    while length < bytes.len() {
        let time_left = deadline.saturating_duration_since(Instant::now());
        if time_left.is_zero() {
            return Err(Reply::Timeout);
        }
        set_timeout(stream, Some(time_left)).map_err(|_| Reply::BadRequest)?;
        let start = length.saturating_sub(3);
        match stream.read(&mut bytes[length..]) {
            Ok(0) => return Err(Reply::BadRequest),
            Ok(read) => length += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return Err(Reply::Timeout);
            }
            Err(_) => return Err(Reply::BadRequest),
        }
        if let Some(end) = bytes[start..length]
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
        {
            let header_end = start + end + 4;
            if header_end > MAX_REQUEST_BYTES {
                return Err(Reply::TooLarge);
            }
            let header =
                std::str::from_utf8(&bytes[..header_end - 4]).map_err(|_| Reply::BadRequest)?;
            let mut request = parse_request(header)?;
            if request.method == "POST" {
                if read_only {
                    return Err(Reply::MethodNotAllowed);
                }
                let worker_post = request.path.starts_with("/api/workers/")
                    && (request.path.ends_with("/takeover")
                        || request.path.ends_with("/handback")
                        || request.path.ends_with("/nudge"));
                if !matches!(
                    request.path.as_str(),
                    "/api/actions/plan"
                        | "/api/actions/confirm"
                        | "/api/voice/session"
                        | "/api/hosts/probe"
                ) && !(request.path.starts_with("/api/jobs/")
                    && request.path.ends_with("/cancel"))
                    && !worker_post
                {
                    return Err(Reply::MethodNotAllowed);
                }
                let received = length;
                let body_length = request
                    .headers
                    .get("content-length")
                    .ok_or(Reply::BadRequest)?
                    .parse::<usize>()
                    .map_err(|_| Reply::BadRequest)?;
                if body_length > MAX_REQUEST_BYTES {
                    return Err(Reply::PayloadTooLarge);
                }
                let available = received.saturating_sub(header_end).min(body_length);
                request
                    .body
                    .extend_from_slice(&bytes[header_end..header_end + available]);
                while request.body.len() < body_length {
                    let time_left = deadline.saturating_duration_since(Instant::now());
                    if time_left.is_zero() {
                        return Err(Reply::Timeout);
                    }
                    set_timeout(stream, Some(time_left)).map_err(|_| Reply::BadRequest)?;
                    let remaining = body_length - request.body.len();
                    let mut chunk = vec![0; remaining.min(4096)];
                    match stream.read(&mut chunk) {
                        Ok(0) => return Err(Reply::BadRequest),
                        Ok(n) => request.body.extend_from_slice(&chunk[..n]),
                        Err(_) => return Err(Reply::BadRequest),
                    }
                }
                request.body.truncate(body_length);
            }
            return Ok(request);
        }
        if length >= MAX_REQUEST_BYTES {
            return Err(Reply::TooLarge);
        }
    }
    Err(Reply::TooLarge)
}

fn allowed_loopback(ip: IpAddr) -> bool {
    matches!(
        ip,
        IpAddr::V4(Ipv4Addr::LOCALHOST) | IpAddr::V6(Ipv6Addr::LOCALHOST)
    )
}

fn local_authority(authority: &str) -> bool {
    if let Ok(address) = authority.parse::<SocketAddr>() {
        return allowed_loopback(address.ip());
    }
    if authority == "[::1]" {
        return true;
    }
    let name = match authority.rsplit_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() => name,
        Some(_) => return false,
        None => authority,
    };
    let name = name.to_ascii_lowercase();
    if matches!(name.as_str(), "localhost" | "127.0.0.1") {
        return true;
    }
    // Serve's HTTPS proxy can preserve the public Host. External DNS cannot
    // choose arbitrary addresses in the Tailscale-managed domain.
    name.strip_suffix(".ts.net").is_some_and(|part| {
        part.split('.').count() >= 2
            && part.split('.').all(|label| {
                !label.is_empty()
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
    })
}

fn parse_request(header: &str) -> Result<Request, Reply> {
    let mut lines = header.split("\r\n");
    let mut request = lines.next().ok_or(Reply::BadRequest)?.split(' ');
    let method = request.next().ok_or(Reply::BadRequest)?;
    let path = request.next().ok_or(Reply::BadRequest)?;
    if request.next() != Some("HTTP/1.1")
        || request.next().is_some()
        || !path.starts_with('/')
        || path.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(Reply::BadRequest);
    }
    let mut headers = BTreeMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(Reply::BadRequest)?;
        let value = value.trim_matches([' ', '\t']);
        let key = name.to_ascii_lowercase();
        if key == "transfer-encoding"
            || key.is_empty()
            || headers.insert(key, value.to_owned()).is_some()
        {
            return Err(Reply::BadRequest);
        }
    }
    let host = headers.get("host").ok_or(Reply::BadRequest)?.clone();
    if !local_authority(&host) {
        return Err(Reply::BadRequest);
    }
    if method != "POST"
        && headers
            .get("content-length")
            .is_some_and(|value| value != "0")
    {
        return Err(Reply::BadRequest);
    }
    let head = match method {
        "GET" => false,
        "HEAD" => true,
        "POST" => false,
        _ => return Err(Reply::MethodNotAllowed),
    };
    let (path, refresh, query) = match path.split_once('?') {
        Some(("/api/workers/activity", query)) => {
            ("/api/workers/activity", false, Some(query.to_owned()))
        }
        Some(("/api/housekeep", "refresh=1")) => ("/api/housekeep", true, None),
        Some(("/api/housekeep", query)) => ("/api/housekeep", false, Some(query.to_owned())),
        Some((path, "refresh=1")) => {
            if !matches!(
                path,
                "/api/status"
                    | "/api/doctor"
                    | "/api/inspect"
                    | "/api/overview"
                    | "/api/method"
                    | "/api/retro"
                    | "/api/method-evidence"
                    | "/api/housekeep"
                    | "/api/quota"
                    | "/api/sessions"
                    | "/api/tracing"
                    | "/api/security"
                    | "/api/advise"
                    | "/api/traces"
                    | "/api/projects"
                    | "/api/factories"
                    | "/api/ci"
                    | "/api/workers"
                    | "/api/network"
                    | "/api/accounts"
                    | "/api/coordinators"
                    | "/api/decisions"
                    | "/api/loops"
                    | "/api/slo"
                    | "/api/setup/state"
                    | "/api/adapters/health"
            ) {
                return Err(Reply::NotFound);
            }
            (path, true, None)
        }
        Some((path, query))
            if matches!(
                path,
                "/api/sessions/search" | "/api/traces" | "/api/workers/activity"
            ) || path.starts_with("/api/sessions/") =>
        {
            (path, false, Some(query.to_owned()))
        }
        Some(_) => return Err(Reply::BadRequest),
        None => (path, false, None),
    };
    Ok(Request {
        path: path.to_owned(),
        head,
        refresh,
        query,
        method: method.to_owned(),
        host,
        headers,
        body: Vec::new(),
    })
}

fn write_response(
    stream: &mut impl Write,
    reply: Reply,
    media_type: &str,
    body: &[u8],
    head: bool,
) -> io::Result<()> {
    write_response_headers(stream, reply, media_type, body, head, "")
}

fn write_response_headers(
    stream: &mut impl Write,
    reply: Reply,
    media_type: &str,
    body: &[u8],
    head: bool,
    extra: &str,
) -> io::Result<()> {
    let allow = if reply == Reply::MethodNotAllowed {
        "Allow: GET, HEAD\r\n"
    } else {
        ""
    };
    let cache_header = if extra.contains("Cache-Control:") {
        ""
    } else {
        "Cache-Control: no-store\r\n"
    };
    write!(
        stream,
        "HTTP/1.1 {}\r\nContent-Type: {media_type}\r\nContent-Length: {}\r\nContent-Security-Policy: {CSP}\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\n{cache_header}Connection: close\r\n{allow}{extra}\r\n",
        reply.status(),
        body.len()
    )?;
    if !head {
        stream.write_all(body)?;
    }
    Ok(())
}

fn write_error(stream: &mut impl Write, reply: Reply, head: bool) -> io::Result<()> {
    let body = if reply == Reply::NotFound {
        b"Not found"
    } else {
        reply.status().as_bytes()
    };
    write_response(stream, reply, "text/plain", body, head)
}

fn query_pairs(raw: Option<&str>) -> Result<BTreeMap<String, String>, Reply> {
    let mut pairs = BTreeMap::new();
    if let Some(raw) = raw {
        for part in raw.split('&') {
            let (key, value) = part.split_once('=').ok_or(Reply::BadRequest)?;
            if key.is_empty() || pairs.contains_key(key) {
                return Err(Reply::BadRequest);
            }
            let mut bytes = Vec::new();
            let mut chars = value.bytes();
            while let Some(byte) = chars.next() {
                match byte {
                    b'%' => {
                        let hi = chars
                            .next()
                            .and_then(|b| (b as char).to_digit(16))
                            .ok_or(Reply::BadRequest)?;
                        let lo = chars
                            .next()
                            .and_then(|b| (b as char).to_digit(16))
                            .ok_or(Reply::BadRequest)?;
                        bytes.push(((hi << 4) | lo) as u8);
                    }
                    b'+' => bytes.push(b' '),
                    _ => bytes.push(byte),
                }
                if bytes.len() > 256 {
                    return Err(Reply::BadRequest);
                }
            }
            let value = String::from_utf8(bytes).map_err(|_| Reply::BadRequest)?;
            if value.bytes().any(|b| b == 0 || b.is_ascii_control()) {
                return Err(Reply::BadRequest);
            }
            pairs.insert(key.to_owned(), value);
        }
    }
    Ok(pairs)
}

fn worker_activity_query(query: Option<&str>) -> Result<(String, u32), Reply> {
    let params = query_pairs(query)?;
    let host = params.get("host").ok_or(Reply::BadRequest)?;
    let raw_pid = params.get("pid").ok_or(Reply::BadRequest)?;
    if params.len() != 2
        || host.len() > 64
        || !schema::valid_id(host)
        || raw_pid.is_empty()
        || !raw_pid.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(Reply::BadRequest);
    }
    let pid = raw_pid.parse::<u32>().map_err(|_| Reply::BadRequest)?;
    if pid == 0 {
        return Err(Reply::BadRequest);
    }
    Ok((host.clone(), pid))
}

fn worker_activity_api(
    snapshots: &Snapshots,
    config: Option<&Path>,
    query: Option<&str>,
) -> Result<Value, Reply> {
    let (host, pid) = worker_activity_query(query)?;
    let manifest = Manifest::load(config).map_err(|_| Reply::InternalError)?;
    if !manifest
        .fleet()
        .map_or(host == "local", |fleet| fleet.hosts.contains_key(&host))
    {
        return Err(Reply::BadRequest);
    }
    let key = (host.clone(), pid);
    if let Ok(cache) = snapshots.worker_activity.try_lock()
        && let Some((at, value)) = cache.get(&key)
        && at.elapsed() < Duration::from_secs(2)
    {
        return Ok(value.clone());
    }
    // At most one slow activity probe can occupy a request slot. Other routes
    // retain capacity even when many tabs poll an unreachable SSH host.
    if snapshots
        .worker_activity_busy
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(Reply::Unavailable);
    }
    let result = crate::workers::activity(manifest.fleet(), &host, pid)
        .and_then(|activity| Ok(serde_json::to_value(activity)?))
        .map_err(|_| Reply::InternalError);
    if let Ok(value) = &result
        && let Ok(mut cache) = snapshots.worker_activity.try_lock()
    {
        cache.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(2));
        if cache.len() >= 32 {
            cache.clear();
        }
        cache.insert(key, (Instant::now(), value.clone()));
    }
    snapshots
        .worker_activity_busy
        .store(false, Ordering::Release);
    result
}

fn session_api(path: &str, query: Option<&str>) -> Result<Value, Reply> {
    let params = query_pairs(query)?;
    let home = sessions::home().map_err(|_| Reply::InternalError)?;
    if path == "/api/sessions/search" {
        if params
            .keys()
            .any(|k| !matches!(k.as_str(), "q" | "harness" | "limit"))
        {
            return Err(Reply::BadRequest);
        }
        let q = params
            .get("q")
            .filter(|q| !q.is_empty())
            .ok_or(Reply::BadRequest)?;
        let limit = params
            .get("limit")
            .map(|n| n.parse::<usize>())
            .transpose()
            .map_err(|_| Reply::BadRequest)?
            .unwrap_or(10);
        if limit == 0 || limit > 25 {
            return Err(Reply::BadRequest);
        }
        let rows = sessions::search(&home, q, params.get("harness").map(String::as_str), limit)
            .map_err(|_| Reply::BadRequest)?;
        Ok(json!({"hits":rows}))
    } else {
        if params.keys().any(|k| !matches!(k.as_str(), "from" | "to")) {
            return Err(Reply::BadRequest);
        }
        let id = path.strip_prefix("/api/sessions/").ok_or(Reply::NotFound)?;
        let Some((harness, stem)) = id.split_once(':') else {
            return Err(Reply::BadRequest);
        };
        if !matches!(harness, "claude" | "codex" | "antigravity")
            || stem.is_empty()
            || stem.len() > 160
            || !stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Reply::BadRequest);
        }
        let from = params
            .get("from")
            .map(|n| n.parse::<usize>())
            .transpose()
            .map_err(|_| Reply::BadRequest)?
            .unwrap_or(0);
        let to = params
            .get("to")
            .map(|n| n.parse::<usize>())
            .transpose()
            .map_err(|_| Reply::BadRequest)?;
        let turns =
            sessions::read(&home, id, from, to, 32 * 1024).map_err(|_| Reply::BadRequest)?;
        Ok(json!(turns))
    }
}

struct UiSecurity {
    token: String,
    read_only: bool,
    allow_tailnet_actions: bool,
    tailnet_token: Option<String>,
    port: u16,
    voice_enabled: bool,
}

fn same_secret(left: &str, right: &str) -> bool {
    let mut diff = left.len() ^ right.len();
    for index in 0..left.len().max(right.len()) {
        diff |= usize::from(
            left.as_bytes().get(index).copied().unwrap_or(0)
                ^ right.as_bytes().get(index).copied().unwrap_or(0),
        );
    }
    diff == 0
}

fn forwarded(request: &Request) -> bool {
    request.host.ends_with(".ts.net")
        || request
            .headers
            .keys()
            .any(|key| key.starts_with("x-forwarded-") || key.starts_with("tailscale-user-"))
}

fn loopback_host(request: &Request, security: &UiSecurity) -> bool {
    let port = security.port;
    ["127.0.0.1", "localhost", "[::1]"]
        .iter()
        .any(|name| request.host == format!("{name}:{port}"))
}

fn cookie_matches(request: &Request, token: &str) -> bool {
    request.headers.get("cookie").is_some_and(|cookies| {
        cookies
            .split(';')
            .map(str::trim)
            .filter_map(|part| part.strip_prefix("keel_token="))
            .any(|value| same_secret(value, token))
    })
}

fn local_origin(request: &Request) -> bool {
    request
        .headers
        .get("origin")
        .is_some_and(|origin| origin == &format!("http://{}", request.host))
}

fn authorized(request: &Request, security: &UiSecurity) -> bool {
    if security.read_only {
        return false;
    }
    if forwarded(request) {
        return security.allow_tailnet_actions
            && security.tailnet_token.as_ref().is_some_and(|token| {
                request
                    .headers
                    .get("authorization")
                    .and_then(|value| value.strip_prefix("Bearer "))
                    .is_some_and(|value| same_secret(value, token))
            });
    }
    strict_local_authorized(request, security)
}

fn strict_local_authorized(request: &Request, security: &UiSecurity) -> bool {
    !security.read_only
        && !forwarded(request)
        && loopback_host(request, security)
        && local_origin(request)
        && cookie_matches(request, &security.token)
        && request
            .headers
            .get("x-keel-token")
            .is_some_and(|token| same_secret(token, &security.token))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostProbeInput {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    profile: Option<schema::Profile>,
    identity: String,
    #[serde(default)]
    host: Option<String>,
}

fn handle_host_probe(config: Option<&Path>, body: &[u8]) -> Result<Value, Value> {
    let input: HostProbeInput =
        serde_json::from_slice(body).map_err(|_| json!({"error": "invalid probe payload"}))?;
    let identity = input.identity.trim();
    if !schema::valid_ssh(identity) {
        return Err(json!({"error": "invalid SSH destination"}));
    }
    let manifest = Manifest::load(config)
        .map_err(|e| json!({"error": format!("failed to load fleet config: {e:#}")}))?;
    let fleet = manifest.fleet();
    let host_part = input
        .host
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| identity.rsplit('@').next().unwrap_or(identity));
    let id = input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| keel::discover::sanitize_id(host_part));
    let profile = input.profile.unwrap_or(schema::Profile::LinuxWorker);
    let target_config =
        crate::resolve_target_config(config).map_err(|e| json!({"error": format!("{e:#}")}))?;
    let already_in_fleet = fleet.is_some_and(|f| f.hosts.contains_key(&id));
    let yaml_preview = if already_in_fleet {
        None
    } else {
        Some(
            keel::discover::render_fleet_addition(manifest.source(), &id, profile, identity, &[])
                .map_err(|e| json!({"error": format!("{e:#}")}))?,
        )
    };
    let (probe, _) = crate::host::probe_candidate(identity, Some(host_part))
        .map_err(|e| json!({"error": format!("SSH probe failed: {e:#}")}))?;
    Ok(json!({
        "probe": probe,
        "id": id,
        "profile": profile,
        "identity": identity,
        "host": host_part,
        "config_path": target_config,
        "yaml_preview": yaml_preview,
        "already_in_fleet": already_in_fleet,
    }))
}

fn is_strict_local_action(action_id: &str) -> bool {
    matches!(
        action_id,
        "fleet.init"
            | "catalog.init"
            | "tracing.auth_init"
            | "host.onboard"
            | "host.tune_resources"
            | "setup.tracing"
            | "setup.schedules"
            | "setup.method_root"
            | "setup.method_pack"
            | "security.watchdog"
            | "security.bootstrap"
            | "fleet.deploy_self_release"
            | "experiment.run"
            | "experiment.propose"
            | "mcp.proposal_decide"
    )
}

fn housekeep_api(
    snapshots: &Snapshots,
    config: Option<&Path>,
    query: Option<&str>,
    refresh: bool,
) -> Result<Value, Reply> {
    let Some(raw) = query else {
        return snapshots
            .housekeep(&Manifest::none(), refresh)
            .map_err(|_| Reply::InternalError);
    };
    let params = query_pairs(Some(raw))?;
    if params
        .keys()
        .any(|k| !matches!(k.as_str(), "host" | "refresh"))
    {
        return Err(Reply::BadRequest);
    }
    let extra_refresh = match params.get("refresh").map(String::as_str) {
        Some("1") => true,
        Some(_) => return Err(Reply::BadRequest),
        None => false,
    };
    let effective_refresh = refresh || extra_refresh;
    let Some(host) = params.get("host").map(String::as_str) else {
        return snapshots
            .housekeep(&Manifest::none(), effective_refresh)
            .map_err(|_| Reply::InternalError);
    };
    if host != "all" && !schema::valid_id(host) {
        return Err(Reply::BadRequest);
    }
    let manifest = Manifest::load(config).map_err(|_| Reply::InternalError)?;
    if host != "all"
        && !manifest
            .fleet()
            .map_or(host == "local", |fleet| fleet.hosts.contains_key(host))
    {
        return Err(Reply::BadRequest);
    }
    snapshots
        .housekeep_for_host(&manifest, host, effective_refresh)
        .map_err(|_| Reply::InternalError)
}

fn api_json(stream: &mut impl Write, result: Result<Value, Reply>, head: bool) -> io::Result<()> {
    match result {
        Ok(value) => write_response(
            stream,
            Reply::Ok,
            "application/json",
            &serde_json::to_vec(&value).unwrap_or_default(),
            head,
        ),
        Err(reply) => write_error(stream, reply, head),
    }
}

fn reliability_status(
    request: &Request,
    state: &Path,
    config: Option<&Path>,
    snapshots: &Snapshots,
) -> Result<Value> {
    if request.path == "/api/control" {
        Ok(serde_json::to_value(control::read(state)?)?)
    } else {
        snapshots.slo(state, &Manifest::load(config)?, request.refresh)
    }
}

fn demo_api(
    request: &Request,
    security: &UiSecurity,
    demo: &Mutex<crate::demo_seed::DemoState>,
    events: &FleetEvents,
) -> Result<Value, Reply> {
    let path = request.path.as_str();
    if request.method == "POST" {
        if !strict_local_authorized(request, security) {
            return Err(Reply::Forbidden);
        }
        let mut state = demo.lock().map_err(|_| Reply::InternalError)?;
        if path == "/api/actions/plan" {
            let input = serde_json::from_slice(&request.body).map_err(|_| Reply::BadRequest)?;
            return state.plan(input).map_err(|_| Reply::BadRequest);
        }
        let result = if path == "/api/actions/confirm" {
            let input: ConfirmInput =
                serde_json::from_slice(&request.body).map_err(|_| Reply::BadRequest)?;
            state.confirm(&input.plan_id).ok_or(Reply::Conflict)?
        } else if let Some(rest) = path.strip_prefix("/api/workers/") {
            let (worker, action, input) = parse_worker_control(rest, &request.body)?;
            if action == "nudge" {
                return Err(Reply::MethodNotAllowed);
            }
            let milestone = input
                .milestone
                .as_deref()
                .map(|m| valid_explicit_milestone(m).ok_or(Reply::BadRequest))
                .transpose()?;
            state
                .worker_control(
                    &worker,
                    action == "takeover",
                    input.host.as_deref(),
                    milestone,
                )
                .map_err(|_| Reply::BadRequest)?
                .ok_or(Reply::Conflict)?
        } else {
            return Err(Reply::MethodNotAllowed);
        };
        drop(state);
        if let Ok(mut changed) = events.state.lock() {
            changed.0 = changed.0.wrapping_add(1);
            events.changed.notify_all();
        }
        return Ok(result);
    }
    let params = query_pairs(request.query.as_deref())?;
    demo.lock()
        .map_err(|_| Reply::InternalError)?
        .get(path, &params)
        .ok_or(Reply::NotFound)
}

fn handle<S: Read + Write>(
    mut stream: S,
    config: Option<&Path>,
    snapshots: &Snapshots,
    security: &UiSecurity,
    set_read_timeout: impl Fn(&S, Option<Duration>) -> io::Result<()>,
) -> io::Result<()> {
    let request = match read_request(&mut stream, security.read_only, &set_read_timeout) {
        Ok(request) => request,
        Err(reply) => return write_error(&mut stream, reply, false),
    };
    let Request {
        ref path,
        head,
        refresh,
        ref query,
        ..
    } = request;
    // Keep authentication, static assets and the event stream shared. Nothing
    // else in demo mode can fall through to a live probe or control handler.
    if let Some(demo) = &snapshots.demo
        && (request.method == "POST"
            || (path.starts_with("/api/")
                && !matches!(path.as_str(), "/api/auth/session" | "/api/events")))
    {
        return api_json(
            &mut stream,
            demo_api(&request, security, demo, &snapshots.events),
            head,
        );
    }
    if request.method == "POST" && matches!(path.as_str(), "/api/loops" | "/api/factories") {
        return write_error(&mut stream, Reply::MethodNotAllowed, false);
    }
    if request.method == "POST" && path == "/api/voice/session" && !security.voice_enabled {
        return write_response(
            &mut stream,
            Reply::Forbidden,
            "application/json",
            br#"{"error":"Voice broker disabled. Start keel ui with --enable-voice."}"#,
            false,
        );
    }
    if request.method == "POST" {
        if security.read_only {
            return write_error(&mut stream, Reply::MethodNotAllowed, false);
        }
        if path == "/api/hosts/probe" {
            if !strict_local_authorized(&request, security) {
                return write_error(&mut stream, Reply::Forbidden, false);
            }
            return match handle_host_probe(config, &request.body) {
                Ok(value) => api_json(&mut stream, Ok(value), false),
                Err(error_json) => write_response(
                    &mut stream,
                    Reply::BadRequest,
                    "application/json",
                    &serde_json::to_vec(&error_json).unwrap_or_default(),
                    false,
                ),
            };
        }
        if !authorized(&request, security) {
            return write_error(&mut stream, Reply::Forbidden, false);
        }
        if path == "/api/voice/session" {
            let result = serde_json::from_slice::<voice::Offer>(&request.body)
                .map_err(|_| Reply::BadRequest)
                .and_then(|offer| voice::exchange(offer).map_err(|_| Reply::BadRequest));
            return api_json(&mut stream, result, false);
        }
        let state = match jobs::state_dir() {
            Ok(state) => state,
            Err(_) => return write_error(&mut stream, Reply::InternalError, false),
        };
        if path == "/api/actions/plan" {
            let Ok(input) = serde_json::from_slice::<actions::Request>(&request.body) else {
                return write_error(&mut stream, Reply::BadRequest, false);
            };
            if is_strict_local_action(&input.action_id)
                && !strict_local_authorized(&request, security)
            {
                return write_error(&mut stream, Reply::Forbidden, false);
            }
            let security_plan = input.action_id.starts_with("security.");
            let result = actions::plan_action(config, input, &state)
                .map(|plan| {
                    let (tier, confirm_label) = actions::action_meta(&plan.action_id);
                    let mut out = json!({
                        "plan_id": plan.plan_id, "action_id": plan.action_id,
                        "tier": tier, "confirm_label": confirm_label,
                        "summary": plan.summary, "command_preview": plan.command_preview,
                        "blast_radius": plan.blast_radius, "affected_paths": plan.affected_paths,
                        "expires_utc": plan.expires_utc, "requires_confirm": plan.requires_confirm
                    });
                    if let Some(preview) = plan.preview {
                        out["preview"] = preview;
                    }
                    if plan.action_id == "setup.method_pack" {
                        out["preview_digest"] = json!(plan.preview_digest);
                    }
                    out
                })
                .map_err(|error| {
                    // Plan storage errors can include the operator's home directory.
                    if security_plan {
                        json!({"error":"Unable to prepare security action. Check parameters and local file ownership."})
                    } else {
                        json!({"error": format!("{error:#}")})
                    }
                });
            return match result {
                Ok(value) => api_json(&mut stream, Ok(value), false),
                Err(err) => write_response(
                    &mut stream,
                    Reply::BadRequest,
                    "application/json",
                    &serde_json::to_vec(&err).unwrap_or_default(),
                    false,
                ),
            };
        }
        if path == "/api/actions/confirm" {
            let Ok(input) = serde_json::from_slice::<ConfirmInput>(&request.body) else {
                return write_error(&mut stream, Reply::BadRequest, false);
            };
            if actions::plan_action_id(&input.plan_id, &state)
                .is_ok_and(|action_id| is_strict_local_action(&action_id))
                && !strict_local_authorized(&request, security)
            {
                return write_error(&mut stream, Reply::Forbidden, false);
            }
            let result = match config {
                Some(_) => actions::confirm_action_with_config(&input.plan_id, &state, config),
                None => actions::confirm_action(&input.plan_id, &state),
            }
            .map_err(|error| {
                if error.to_string().contains("consumed") {
                    Reply::Conflict
                } else {
                    Reply::BadRequest
                }
            })
            .map(|receipt| {
                if matches!(
                    receipt.action_id.as_str(),
                    "retro.pin_trace" | "retro.run" | "backpass.run"
                ) && let Ok(mut cache) = snapshots.retro.lock()
                {
                    *cache = None;
                }
                if matches!(
                    receipt.action_id.as_str(),
                    "experiment.run" | "experiment.propose" | "mcp.proposal_decide"
                ) && let Ok(mut cache) = snapshots.method_evidence.lock()
                {
                    *cache = None;
                }
                if receipt.action_id == "mcp.proposal_decide"
                    && let Ok(mut cache) = snapshots.decisions.lock()
                {
                    *cache = None;
                }
                json!(receipt)
            });
            return api_json(&mut stream, result, false);
        }
        let result = if let Some(id) = path
            .strip_prefix("/api/jobs/")
            .and_then(|rest| rest.strip_suffix("/cancel"))
        {
            jobs::cancel(&state, id)
                .map(|job| json!(job))
                .map_err(|_| Reply::BadRequest)
        } else if let Some(rest) = path.strip_prefix("/api/workers/") {
            handle_worker_control_with(rest, &request.body, Some(snapshots), config)
        } else {
            Err(Reply::MethodNotAllowed)
        };
        return api_json(&mut stream, result, false);
    }
    if snapshots.demo.is_some() && path == "/demo-clock.js" {
        // The Network and Overview views measure receipt age with Date.now().
        // Keep filming time fixed without weakening the page's script policy.
        let clock = format!("Date.now = () => {};", crate::demo_seed::EPOCH * 1000);
        return write_response(
            &mut stream,
            Reply::Ok,
            "text/javascript",
            clock.as_bytes(),
            head,
        );
    }
    if path == "/" {
        let cookie =
            if !security.read_only && !forwarded(&request) && loopback_host(&request, security) {
                format!(
                    "Set-Cookie: keel_token={}; HttpOnly; SameSite=Strict; Path=/\r\n",
                    security.token
                )
            } else {
                String::new()
            };
        if snapshots.demo.is_some() {
            let Some(index) = STUDIO_ASSETS.iter().find(|asset| asset.path == "/") else {
                return write_error(&mut stream, Reply::InternalError, head);
            };
            let page = String::from_utf8_lossy(index.raw).replacen(
                "</head>",
                r#"<script src="/demo-clock.js"></script></head>"#,
                1,
            );
            return write_response_headers(
                &mut stream,
                Reply::Ok,
                index.media_type,
                page.as_bytes(),
                head,
                &cookie,
            );
        }
        return studio_asset(&mut stream, &request, &cookie)
            .unwrap_or_else(|| write_error(&mut stream, Reply::InternalError, head));
    }
    if path == "/api/auth/session" {
        let value = if security.read_only {
            json!({"interactive":false,"mode":"read_only","csrf_token":null})
        } else if forwarded(&request) && !security.allow_tailnet_actions {
            json!({"interactive":false,"mode":"tailnet_read_only","csrf_token":null})
        } else if !forwarded(&request)
            && loopback_host(&request, security)
            && cookie_matches(&request, &security.token)
            && request
                .headers
                .get("origin")
                .is_none_or(|_| local_origin(&request))
        {
            json!({"interactive":true,"mode":"local_interactive","csrf_token":security.token})
        } else {
            json!({"interactive":false,"mode":"token_required","csrf_token":null})
        };
        let mut value = value;
        if security.voice_enabled {
            value["voice_enabled"] = json!(true);
        }
        return api_json(&mut stream, Ok(value), head);
    }
    if matches!(path.as_str(), "/api/control" | "/api/slo") {
        let result = jobs::state_dir()
            .and_then(|state| reliability_status(&request, &state, config, snapshots));
        return api_json(&mut stream, result.map_err(|_| Reply::InternalError), head);
    }
    if path == "/api/security" {
        let result = crate::security::scan(config)
            .and_then(|report| Ok(serde_json::to_value(report)?))
            .map_err(|_| Reply::InternalError);
        return api_json(&mut stream, result, head);
    }
    if path == "/api/setup/state" {
        let home = sessions::home().ok();
        let explicit_cfg = config.and_then(|p| crate::managed_fs::absolute(p).ok());
        let result = keel::setup_hub::inspect_state(explicit_cfg.as_deref(), home.as_deref())
            .and_then(|state| Ok(serde_json::to_value(state)?))
            .map_err(|_| Reply::InternalError);
        return api_json(&mut stream, result, head);
    }
    if path == "/api/adapters/health" {
        let result = Manifest::load(config)
            .map(|manifest| adapters_health_report(manifest.fleet()))
            .map_err(|_| Reply::InternalError);
        return api_json(&mut stream, result, head);
    }
    if path == "/api/housekeep" {
        return api_json(
            &mut stream,
            housekeep_api(snapshots, config, query.as_deref(), refresh),
            head,
        );
    }
    if path == "/api/actions" {
        return api_json(&mut stream, Ok(actions::catalog()), head);
    }
    if path == "/api/hosts/discover" {
        let result = Manifest::load(config)
            .and_then(|manifest| {
                Ok(serde_json::to_value(crate::host::discover_local(
                    manifest.fleet(),
                ))?)
            })
            .map_err(|_| Reply::InternalError);
        return api_json(&mut stream, result, head);
    }
    if path == "/api/fleet-freshness" {
        return api_json(&mut stream, Ok(crate::fleet_freshness::report()), head);
    }
    if path == "/api/receipts" {
        let state = jobs::state_dir();
        return api_json(
            &mut stream,
            state
                .and_then(|state| actions::list_receipts(&state, 50))
                .map(|rows| json!({"receipts":rows}))
                .map_err(|_| Reply::InternalError),
            head,
        );
    }
    if path == "/api/jobs" {
        let state = jobs::state_dir();
        return api_json(
            &mut stream,
            state
                .and_then(|state| jobs::list(&state, 128))
                .map(|rows| json!({"jobs":rows}))
                .map_err(|_| Reply::InternalError),
            head,
        );
    }
    if let Some(id) = path.strip_prefix("/api/jobs/") {
        let result = jobs::state_dir()
            .and_then(|state| {
                if let Some(id) = id.strip_suffix("/logs") {
                    jobs::logs(&state, id, 8192).map(|log| json!({"job_id":id,"log":log}))
                } else {
                    jobs::get(&state, id)
                }
            })
            .map_err(|_| Reply::BadRequest);
        return api_json(&mut stream, result, head);
    }
    if head
        && matches!(
            path.as_str(),
            "/api/traces" | "/api/projects" | "/api/factories"
        )
    {
        return write_error(&mut stream, Reply::MethodNotAllowed, false);
    }
    if path == "/api/workers/activity" {
        if head {
            return write_error(&mut stream, Reply::MethodNotAllowed, false);
        }
        return api_json(
            &mut stream,
            worker_activity_api(snapshots, config, query.as_deref()),
            false,
        );
    }
    if let Some(raw_id) = path
        .strip_prefix("/api/workers/")
        .and_then(|rest| rest.strip_suffix("/terminal"))
    {
        if head {
            return write_error(&mut stream, Reply::MethodNotAllowed, false);
        }
        if request
            .headers
            .get("origin")
            .is_some_and(|_| !local_origin(&request))
        {
            return write_error(&mut stream, Reply::Forbidden, false);
        }
        let is_ws = request
            .headers
            .get("upgrade")
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
        let Some(ws_key) = request
            .headers
            .get("sec-websocket-key")
            .map(String::as_str)
            .filter(|k| !k.trim().is_empty())
        else {
            return write_error(&mut stream, Reply::BadRequest, false);
        };
        if !is_ws {
            return write_error(&mut stream, Reply::BadRequest, false);
        }
        let Some(worker_id) = decode_worker_segment(raw_id) else {
            return write_error(&mut stream, Reply::BadRequest, false);
        };
        let manifest = Manifest::load(config).ok();
        let fleet = manifest.as_ref().and_then(|m| m.fleet());
        return keel::terminal_ws::serve(&mut stream, ws_key, &worker_id, fleet, set_read_timeout);
    }
    if path == "/api/traces" {
        let result = query_pairs(query.as_deref()).and_then(|params| {
            let manifest = Manifest::load(config).map_err(|_| Reply::InternalError)?;
            snapshots
                .traces(
                    &manifest,
                    refresh,
                    params.get("project").map(String::as_str),
                )
                .map_err(|_| Reply::InternalError)
        });
        return api_json(&mut stream, result, head);
    }
    if path == "/api/sessions/search"
        || path.starts_with("/api/sessions/")
        || path.starts_with("/api/traces/")
    {
        if head {
            return write_error(&mut stream, Reply::MethodNotAllowed, false);
        }
        let value = if path.starts_with("/api/sessions/") {
            session_api(path, query.as_deref())
        } else {
            let id = path.trim_start_matches("/api/traces/");
            if !traces::valid_id(id) {
                Err(Reply::BadRequest)
            } else {
                Manifest::load(config)
                    .map_err(|_| Reply::InternalError)
                    .and_then(|m| {
                        traces::get_trace_story(m.fleet(), id).map_err(|_| Reply::InternalError)
                    })
            }
        };
        return match value {
            Ok(value) => write_response(
                &mut stream,
                Reply::Ok,
                "application/json",
                &serde_json::to_vec(&value).unwrap_or_default(),
                false,
            ),
            Err(reply) => write_error(&mut stream, reply, false),
        };
    }
    if path == "/api/events" {
        if head {
            return write_error(&mut stream, Reply::MethodNotAllowed, false);
        }
        return snapshots.events.stream(&mut stream);
    }
    if let Some(result) = studio_asset(&mut stream, &request, "") {
        return result;
    }
    let (media_type, body): (&str, &[u8]) = match path.as_str() {
        "/api/health" => (
            "application/json",
            br#"{"status":"ok","service":"keel-ui"}"#,
        ),
        "/api/shell"
        | "/api/status"
        | "/api/doctor"
        | "/api/inspect"
        | "/api/overview"
        | "/api/method"
        | "/api/retro"
        | "/api/method-evidence"
        | "/api/housekeep"
        | "/api/quota"
        | "/api/sessions"
        | "/api/tracing"
        | "/api/advise"
        | "/api/projects"
        | "/api/accounts"
        | "/api/coordinators"
        | "/api/decisions"
        | "/api/loops"
        | "/api/front-door"
        | "/api/factories"
        | "/api/ci"
        | "/api/workers"
        | "/api/network" => {
            let independent = matches!(
                path.as_str(),
                "/api/sessions"
                    | "/api/projects"
                    | "/api/loops"
                    | "/api/housekeep"
                    | "/api/method-evidence"
            );
            let result = if independent {
                Ok(Manifest::none())
            } else {
                Manifest::load(config)
            }
            .and_then(|manifest| {
                let value = match path.as_str() {
                    "/api/shell" => shell(manifest.fleet()),
                    "/api/doctor" => snapshots.doctor(&manifest, refresh)?,
                    "/api/method" => snapshots.method(&manifest, refresh)?,
                    "/api/retro" => snapshots.retro(&manifest, refresh)?,
                    "/api/method-evidence" => snapshots.method_evidence(&manifest, refresh)?,
                    "/api/housekeep" => snapshots.housekeep(&manifest, refresh)?,
                    "/api/quota" => snapshots.quota(&manifest, refresh)?,
                    "/api/sessions" => snapshots.sessions(refresh)?,
                    "/api/tracing" => snapshots.tracing(&manifest, refresh)?,
                    "/api/projects" => snapshots.projects(refresh)?,
                    "/api/accounts" => snapshots.accounts(&manifest, refresh)?,
                    "/api/coordinators" => snapshots.coordinators(&manifest, refresh)?,
                    "/api/decisions" => snapshots.decisions(&manifest, refresh)?,
                    "/api/front-door" => snapshots.front_door(&manifest, refresh)?,
                    "/api/factories" => snapshots.factories(&manifest, refresh)?,
                    "/api/ci" => snapshots.ci(&manifest, refresh)?,
                    "/api/workers" => snapshots.workers(&manifest, refresh)?,
                    "/api/network" => snapshots.network(&manifest, refresh)?,
                    "/api/loops" => crate::loop_engine::list_read_only()?,
                    "/api/advise" => snapshots.advise(&manifest, refresh)?,
                    "/api/status" => {
                        let (snapshot, cached) =
                            snapshots.status_until(&manifest, refresh, diagnostic_deadline())?;
                        snapshot.with_metadata(status(manifest.fleet(), &snapshot.value), cached)
                    }
                    "/api/inspect" => {
                        let (snapshot, cached) = snapshots.inspect(&manifest, refresh)?;
                        snapshot.response(cached)
                    }
                    _ => snapshots.overview(&manifest, refresh)?,
                };
                let body = serde_json::to_vec(&value)?;
                let settled = !matches!(
                    value.get("status").and_then(Value::as_str),
                    Some("pending" | "unavailable")
                );
                if path != "/api/network" && settled {
                    snapshots.events.publish(path, value);
                }
                Ok(body)
            });
            return match result {
                Ok(body) => write_response(&mut stream, Reply::Ok, "application/json", &body, head),
                Err(_) => write_response(
                    &mut stream,
                    Reply::InternalError,
                    "application/json",
                    br#"{"error":"Could not load fleet overview. Check the fleet config."}"#,
                    head,
                ),
            };
        }
        _ => return write_error(&mut stream, Reply::NotFound, head),
    };
    write_response(&mut stream, Reply::Ok, media_type, body, head)
}

#[derive(Deserialize)]
struct WorkerControlInput {
    #[serde(default)]
    reason: String,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    milestone: Option<String>,
    #[serde(default)]
    continuation: Option<String>,
    #[serde(default)]
    force: bool,
}

fn sanitize_milestone_key(raw: &str) -> Option<String> {
    let key: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = key.trim_matches('-');
    (!trimmed.is_empty() && trimmed.len() <= 64).then(|| trimmed.to_owned())
}

fn decode_worker_segment(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn valid_explicit_milestone(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b' '))
    {
        return None;
    }
    sanitize_milestone_key(trimmed).filter(|key| {
        key.len() >= 2 && key.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

fn derive_adhoc_milestone_key(worker_id: &str) -> Option<String> {
    let suffix = sanitize_milestone_key(worker_id)?;
    let combined = format!("worker-{suffix}");
    let truncated: String = combined.chars().take(64).collect();
    let trimmed = truncated.trim_end_matches('-');
    (trimmed.len() >= 2).then(|| trimmed.to_owned())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkerLeaseKind {
    LoopLeased,
    AdHoc,
    Unknown,
}

fn detect_worker_lease(
    worker_id: &str,
    snapshots: Option<&Snapshots>,
    config: Option<&Path>,
) -> WorkerLeaseKind {
    let Some((host, raw_pid)) = worker_id.split_once(':') else {
        return WorkerLeaseKind::Unknown;
    };
    let Ok(pid) = raw_pid.parse::<u32>() else {
        return WorkerLeaseKind::Unknown;
    };
    if pid == 0 {
        return WorkerLeaseKind::Unknown;
    }
    let Some(snapshots) = snapshots else {
        return WorkerLeaseKind::Unknown;
    };
    let loops = crate::loop_engine::list_read_only().ok();
    let find_in_roster = |roster: &Value| -> Option<(bool, Option<String>)> {
        roster["workers"]
            .as_array()?
            .iter()
            .find(|w| w["host"].as_str() == Some(host) && w["pid"].as_u64() == Some(u64::from(pid)))
            .map(|w| {
                let has_lease = w["has_loop_lease"].as_bool().unwrap_or(false)
                    || w["harness"].as_str() == Some("keel-loop");
                let branch = w["branch"].as_str().map(str::to_owned);
                (has_lease, branch)
            })
    };
    let found = if let Ok(guard) = snapshots.workers.try_lock()
        && let Some(snap) = guard.as_ref()
        && let Some(hit) = find_in_roster(&snap.value)
    {
        Some(hit)
    } else if let Ok(manifest) = Manifest::load(config)
        && manifest
            .fleet()
            .map_or(host == "local", |fleet| fleet.hosts.contains_key(host))
        && let Ok(roster) = crate::worker_roster(manifest.fleet(), Some(host))
        && let Ok(roster_val) = serde_json::to_value(roster)
        && let Some(hit) = find_in_roster(&roster_val)
    {
        Some(hit)
    } else {
        None
    };

    let Some((has_lease, branch)) = found else {
        return WorkerLeaseKind::Unknown;
    };
    if has_lease {
        return WorkerLeaseKind::LoopLeased;
    }
    if let Some(branch) = branch.as_deref()
        && let Some(loops) = loops.as_ref()
        && loops["milestones"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["branch"].as_str() == Some(branch))
        })
    {
        return WorkerLeaseKind::LoopLeased;
    }
    WorkerLeaseKind::AdHoc
}

#[cfg(test)]
fn handle_worker_control(rest: &str, body: &[u8]) -> std::result::Result<Value, Reply> {
    handle_worker_control_with(rest, body, None, None)
}

fn parse_worker_control<'a>(
    rest: &'a str,
    body: &[u8],
) -> Result<(String, &'a str, WorkerControlInput), Reply> {
    let (raw_id, action) = if let Some(id) = rest.strip_suffix("/takeover") {
        (id, "takeover")
    } else if let Some(id) = rest.strip_suffix("/handback") {
        (id, "handback")
    } else if let Some(id) = rest.strip_suffix("/nudge") {
        (id, "nudge")
    } else {
        return Err(Reply::MethodNotAllowed);
    };
    let worker_id = decode_worker_segment(raw_id).ok_or(Reply::BadRequest)?;
    if worker_id.is_empty()
        || worker_id.len() > 96
        || worker_id.contains('/')
        || worker_id.contains('\\')
        || worker_id.contains("..")
    {
        return Err(Reply::BadRequest);
    }
    let input = if body.is_empty() {
        WorkerControlInput {
            reason: String::new(),
            host: None,
            milestone: None,
            continuation: None,
            force: false,
        }
    } else {
        serde_json::from_slice::<WorkerControlInput>(body).map_err(|_| Reply::BadRequest)?
    };
    Ok((worker_id, action, input))
}

fn handle_worker_control_with(
    rest: &str,
    body: &[u8],
    snapshots: Option<&Snapshots>,
    config: Option<&Path>,
) -> std::result::Result<Value, Reply> {
    let (worker_id, action, input) = parse_worker_control(rest, body)?;
    if action == "nudge" {
        // Fail closed until an authenticated live session sender is wired from
        // the HTTP handler; never write a synthetic Sent receipt to the ledger.
        return Err(Reply::NotImplemented);
    }
    let lease_kind = detect_worker_lease(&worker_id, snapshots, config);
    let milestone = match input.milestone.as_deref() {
        Some(raw) => valid_explicit_milestone(raw).ok_or(Reply::BadRequest)?,
        None => match lease_kind {
            WorkerLeaseKind::AdHoc => {
                derive_adhoc_milestone_key(&worker_id).ok_or(Reply::BadRequest)?
            }
            WorkerLeaseKind::Unknown if action == "handback" => {
                let derived = derive_adhoc_milestone_key(&worker_id).ok_or(Reply::BadRequest)?;
                let ledger = sessions::home()
                    .map_err(|_| Reply::BadRequest)?
                    .join(".keel/milestones")
                    .join(&derived)
                    .join("takeover.jsonl");
                if keel::managed_fs::regular_file(&ledger)
                    .ok()
                    .flatten()
                    .is_some()
                {
                    derived
                } else {
                    return Err(Reply::BadRequest);
                }
            }
            WorkerLeaseKind::LoopLeased | WorkerLeaseKind::Unknown => {
                return Err(Reply::BadRequest);
            }
        },
    };
    if action == "takeover" && lease_kind == WorkerLeaseKind::AdHoc {
        let dir = sessions::home()
            .map_err(|_| Reply::BadRequest)?
            .join(".keel/milestones")
            .join(&milestone);
        keel::managed_fs::create_private_directory(&dir).map_err(|_| Reply::BadRequest)?;
    }
    let gate =
        keel::takeover::TakeoverGate::for_milestone(&milestone).map_err(|_| Reply::BadRequest)?;
    let reason = if input.reason.trim().is_empty() {
        if lease_kind == WorkerLeaseKind::AdHoc {
            if action == "takeover" {
                "Operator takeover".to_owned()
            } else {
                "Operator handback".to_owned()
            }
        } else {
            format!("ui {action}")
        }
    } else {
        input.reason.trim().chars().take(240).collect()
    };
    let host = input
        .host
        .as_deref()
        .filter(|h| !h.trim().is_empty())
        .or_else(|| worker_id.split(':').next())
        .unwrap_or("local");
    match action {
        "takeover" => gate
            .start(
                &worker_id,
                host,
                keel::session_backend::SessionBackendKind::Herdr,
                &reason,
            )
            .map(|receipt| {
                // Interactive browser PTY WebSocket streaming is not wired on
                // this server yet; report write_enabled: false so the UI never
                // claims live browser driving without an attached terminal.
                json!({
                    "write_enabled": false,
                    "terminal_transport": "cli_only",
                    "mode": "takeover",
                    "milestone": milestone,
                    "receipt": receipt,
                })
            })
            .map_err(|err| {
                if err.to_string().contains("already in takeover") {
                    Reply::Conflict
                } else {
                    Reply::BadRequest
                }
            }),
        "handback" => gate
            .handback(&worker_id, &reason, input.continuation, input.force)
            .map(|receipt| {
                json!({
                    "write_enabled": false,
                    "mode": "watch",
                    "milestone": milestone,
                    "receipt": receipt,
                })
            })
            .map_err(|_| Reply::BadRequest),
        _ => Err(Reply::NotImplemented),
    }
}

struct RequestSlot(Arc<AtomicUsize>);

impl RequestSlot {
    fn acquire(active: &Arc<AtomicUsize>) -> Option<Self> {
        active
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < MAX_CONCURRENT_REQUESTS).then_some(count + 1)
            })
            .ok()?;
        Some(Self(Arc::clone(active)))
    }
}

impl Drop for RequestSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    ensure!(
        allowed_loopback(options.bind.ip()),
        "UI bind address must be loopback"
    );
    let snapshots = Snapshots {
        demo: options
            .demo
            .then(crate::demo_seed::DemoState::new)
            .transpose()?
            .map(Mutex::new),
        ..Snapshots::default()
    };
    let config = options.config.as_deref().filter(|_| !options.demo);
    if options.once_json {
        let overview = if let Some(demo) = &snapshots.demo {
            demo.lock()
                .map_err(|_| anyhow::anyhow!("demo unavailable"))?
                .overview()
        } else {
            snapshots.overview(&Manifest::load(config)?, false)?
        };
        keel::json_value(out, &overview)?;
        return Ok(ExitCode::SUCCESS);
    }
    let listener = TcpListener::bind(options.bind).map_err(|error| {
        let hint = if error.kind() == io::ErrorKind::AddrInUse {
            ". Try another port with --bind 127.0.0.1:<port>"
        } else {
            ""
        };
        anyhow::anyhow!(
            "bind Keel Studio listener at {}: {error}{hint}",
            options.bind
        )
    })?;
    let address = listener.local_addr()?;
    let mut random = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let security = UiSecurity {
        token: random.iter().map(|byte| format!("{byte:02x}")).collect(),
        read_only: options.read_only,
        allow_tailnet_actions: options.allow_tailnet_actions && !options.demo,
        tailnet_token: (!options.demo)
            .then(|| std::env::var("KEEL_TAILNET_TOKEN").ok())
            .flatten()
            .filter(|token| token.len() >= 24),
        port: address.port(),
        voice_enabled: options.enable_voice && !options.demo,
    };
    let stopped = Arc::new(AtomicBool::new(false));
    if options.shutdown_on_eof {
        let stopped = Arc::clone(&stopped);
        std::thread::spawn(move || {
            let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
            stopped.store(true, Ordering::Release);
            // Wake accept with a local connection so shutdown needs no polling.
            let _ = TcpStream::connect(address);
        });
    }
    let mode = if security.read_only {
        "(read-only)"
    } else {
        "local loopback controls enabled (pass --read-only to lock)"
    };
    if io::stdout().is_terminal() {
        writeln!(out, "Keel Studio listening on http://{address}")?;
        writeln!(out, "{mode}")?;
        if !security.read_only {
            writeln!(
                out,
                "Watch starts read-only. Reserve CLI control takes an operator lease."
            )?;
        }
    } else {
        // Supervisors use this address-only line as a readiness signal.
        writeln!(out, "Listening on http://{address}")?;
        eprintln!("Keel Studio {mode}");
    }
    out.flush()?;
    let active = Arc::new(AtomicUsize::new(0));
    let snapshots = &snapshots;
    let security = &security;
    std::thread::scope(|scope| -> Result<()> {
        for incoming in listener.incoming() {
            if stopped.load(Ordering::Acquire) {
                break;
            }
            let mut stream = incoming.context("accept Keel Studio request")?;
            let Some(slot) = RequestSlot::acquire(&active) else {
                if stream.set_write_timeout(Some(SOCKET_DEADLINE)).is_ok() {
                    let _ = write_error(&mut stream, Reply::Unavailable, false);
                }
                continue;
            };
            std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let _slot = slot;
                    // Client disconnects and timeouts end one request.
                    if stream.set_write_timeout(Some(SOCKET_DEADLINE)).is_ok() {
                        let _ = handle(
                            &mut stream,
                            config,
                            snapshots,
                            security,
                            |stream, timeout| stream.set_read_timeout(timeout),
                        );
                        let _ = stream.shutdown(Shutdown::Write);
                    }
                })
                .context("start Ops Console request worker")?;
        }
        Ok(())
    })?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    #[test]
    fn decisions_never_wait_on_a_busy_cache_or_use_expired_status() -> Result<()> {
        let snapshots = Snapshots::default();
        let manifest = Manifest(None);
        let mut status = snapshots.status.lock().unwrap();
        assert_eq!(snapshots.decisions(&manifest, false)?["status"], "pending");
        *status = Some(Arc::new(Snapshot {
            manifest_digest: None,
            source: None,
            completed: Instant::now() - STATUS_TTL,
            value: Diagnostics::default(),
            probe_duration_ms: 1,
        }));
        drop(status);
        let _diagnostics = snapshots.diagnostics.lock().unwrap();
        assert_eq!(snapshots.decisions(&manifest, false)?["status"], "pending");
        assert!(snapshots.decisions.try_lock().unwrap().is_none());
        Ok(())
    }

    #[test]
    fn operator_snapshots_require_same_manifest_and_recent_observation() {
        let manifest = Manifest(None);
        let snapshot = |source, completed| {
            Arc::new(Snapshot {
                manifest_digest: None,
                source,
                completed,
                value: 42,
                probe_duration_ms: 0,
            })
        };
        let now = Instant::now();
        let fresh = Mutex::new(Some(snapshot(None, now)));
        assert_eq!(
            fresh_operator_evidence(&fresh, &manifest).unwrap().value,
            42
        );
        let other_manifest = Mutex::new(Some(snapshot(Some("fixture-other".into()), now)));
        assert!(fresh_operator_evidence(&other_manifest, &manifest).is_none());
        let expired = Mutex::new(Some(snapshot(None, now - METHOD_QUOTA_TTL)));
        assert!(fresh_operator_evidence(&expired, &manifest).is_none());
    }

    use super::*;

    #[test]
    fn interactive_root_serves_studio_and_keeps_auth_cookie() -> Result<()> {
        let snapshots = Snapshots::default();
        let security = UiSecurity {
            token: "fixture-token".to_owned(),
            read_only: false,
            allow_tailnet_actions: false,
            tailnet_token: None,
            port: 7420,
            voice_enabled: false,
        };
        let message = "GET / HTTP/1.1\r\nHost: localhost:7420\r\n\r\n";
        let mut stream = io::Cursor::new(message.as_bytes().to_vec());
        handle(&mut stream, None, &snapshots, &security, |_, _| Ok(()))?;
        let response = &stream.get_ref()[message.len()..];
        let split = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .context("headers")?;
        assert!(
            std::str::from_utf8(&response[..split])?.contains(
                "Set-Cookie: keel_token=fixture-token; HttpOnly; SameSite=Strict; Path=/"
            )
        );
        assert_eq!(
            &response[split + 4..],
            include_bytes!("../ui-dist/index.html")
        );
        Ok(())
    }

    #[test]
    fn studio_assets_serve_strict_csp_and_negotiated_bytes() -> Result<()> {
        for asset in STUDIO_ASSETS {
            for (encoding, expected) in [
                ("br", asset.br),
                ("gzip", asset.gzip),
                ("br;q=0", asset.raw),
            ] {
                for method in ["GET", "HEAD"] {
                    let request = parse_request(&format!(
                        "{method} {} HTTP/1.1\r\nHost: localhost\r\nAccept-Encoding: {encoding}",
                        asset.path
                    ))
                    .map_err(|_| anyhow::anyhow!("invalid asset request"))?;
                    let mut output = Vec::new();
                    studio_asset(&mut output, &request, "").context("asset route")??;
                    let split = output
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .context("headers")?;
                    let headers = std::str::from_utf8(&output[..split])?;
                    assert!(headers.contains(&format!("Content-Security-Policy: {CSP}")));
                    assert!(headers.contains(&format!("Content-Type: {}", asset.media_type)));
                    assert!(headers.contains(&format!("Content-Length: {}", expected.len())));
                    assert!(headers.contains("Vary: Accept-Encoding"));
                    assert_eq!(
                        &output[split + 4..],
                        if method == "HEAD" { &[] } else { expected }
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn ci_http_cache_and_methods_work_without_a_listener() -> Result<()> {
        let snapshots = Snapshots::default();
        let cfg_path = std::env::temp_dir()
            .canonicalize()?
            .join(format!("keel-ui-ci-{}.yaml", jobs::new_id()?));
        std::fs::write(
            &cfg_path,
            "schema_version: '2'\nrung: 1\nhosts: {local: {profile: laptop, connection: {kind: local}}}\n",
        )?;
        let security = UiSecurity {
            token: String::new(),
            read_only: false,
            allow_tailnet_actions: false,
            tailnet_token: None,
            port: 7420,
            voice_enabled: false,
        };
        let request = |method, path| -> Result<(String, Value)> {
            let message = format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost:7420\r\nContent-Length: 0\r\n\r\n"
            );
            let length = message.len();
            let mut stream = io::Cursor::new(message.into_bytes());
            handle(
                &mut stream,
                Some(&cfg_path),
                &snapshots,
                &security,
                |_, _| Ok(()),
            )?;
            let response = std::str::from_utf8(&stream.get_ref()[length..])?;
            let (headers, body) = response.split_once("\r\n\r\n").context("HTTP response")?;
            let status = headers.split_whitespace().nth(1).context("HTTP status")?;
            Ok((
                status.to_owned(),
                serde_json::from_str(body).unwrap_or(Value::Null),
            ))
        };
        let (status, first) = request("GET", "/api/ci")?;
        assert_eq!(status, "200");
        assert_eq!(first["cached"], false);
        assert_eq!(first["status"], "unavailable");
        assert!(first["recent_runs"].is_array());
        assert_eq!(request("GET", "/api/ci")?.1["cached"], true);
        assert_eq!(request("GET", "/api/ci?refresh=1")?.1["cached"], false);
        assert_eq!(request("POST", "/api/ci")?.0, "405");
        let _ = std::fs::remove_file(&cfg_path);
        Ok(())
    }

    #[test]
    fn workers_http_cache_and_methods_work_without_a_listener() -> Result<()> {
        let snapshots = Snapshots::default();
        let cfg_path = std::env::temp_dir()
            .canonicalize()?
            .join(format!("keel-ui-workers-{}.yaml", jobs::new_id()?));
        std::fs::write(
            &cfg_path,
            "schema_version: '2'\nrung: 1\nhosts: {local: {profile: laptop, connection: {kind: local}}}\n",
        )?;
        let security = UiSecurity {
            token: String::new(),
            read_only: false,
            allow_tailnet_actions: false,
            tailnet_token: None,
            port: 7420,
            voice_enabled: false,
        };
        let request = |method, path| -> Result<(String, Value)> {
            let message = format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost:7420\r\nContent-Length: 0\r\n\r\n"
            );
            let length = message.len();
            let mut stream = io::Cursor::new(message.into_bytes());
            handle(
                &mut stream,
                Some(&cfg_path),
                &snapshots,
                &security,
                |_, _| Ok(()),
            )?;
            let response = std::str::from_utf8(&stream.get_ref()[length..])?;
            let (headers, body) = response.split_once("\r\n\r\n").context("HTTP response")?;
            let status = headers.split_whitespace().nth(1).context("HTTP status")?;
            Ok((
                status.to_owned(),
                serde_json::from_str(body).unwrap_or(Value::Null),
            ))
        };
        assert_eq!(request("GET", "/api/fleet-freshness")?.0, "200");
        assert_eq!(request("POST", "/api/fleet-freshness")?.0, "405");
        let (status, first) = request("GET", "/api/workers")?;
        assert_eq!(status, "200");
        assert_eq!(first["cached"], false);
        assert_eq!(first["hosts_probed"], 1);
        assert!(first["workers"].is_array());
        assert_eq!(request("GET", "/api/workers")?.1["cached"], true);
        assert_eq!(request("GET", "/api/workers?refresh=1")?.1["cached"], false);
        assert_eq!(request("POST", "/api/workers")?.0, "405");
        snapshots
            .worker_activity
            .lock()
            .map_err(|_| anyhow::anyhow!("cache lock"))?
            .insert(
                ("local".to_owned(), 42),
                (Instant::now(), json!({"pid":42,"events":[]})),
            );
        snapshots
            .worker_activity_busy
            .store(true, Ordering::Release);
        assert_eq!(
            request("GET", "/api/workers/activity?host=local&pid=42")?.1["pid"],
            42
        );
        assert_eq!(
            request("GET", "/api/workers/activity?host=local&pid=43")?.0,
            "503"
        );
        assert_eq!(request("GET", "/api/shell")?.0, "200");
        snapshots
            .worker_activity_busy
            .store(false, Ordering::Release);

        for path in [
            "/api/workers/activity",
            "/api/workers/activity?host=local",
            "/api/workers/activity?refresh=1",
            "/api/workers/activity?pid=1",
            "/api/workers/activity?host=local&pid=0",
            "/api/workers/activity?host=local&pid=4294967296",
            "/api/workers/activity?host=local&pid=-1",
            "/api/workers/activity?host=local&pid=%2B1",
            "/api/workers/activity?host=bad%2Fhost&pid=1",
            "/api/workers/activity?host=unknown&pid=1",
            "/api/workers/activity?host=local&pid=1&pid=2",
        ] {
            assert_eq!(request("GET", path)?.0, "400", "{path}");
        }
        assert_eq!(
            request("POST", "/api/workers/activity?host=local&pid=1")?.0,
            "405"
        );
        assert_eq!(
            worker_activity_query(Some("host=local&pid=42")).ok(),
            Some(("local".to_owned(), 42))
        );
        let _ = std::fs::remove_file(&cfg_path);

        Ok(())
    }

    #[test]
    fn reliability_endpoints_are_read_only_and_slo_is_cached() -> Result<()> {
        let snapshots = Snapshots::default();
        let state = std::env::temp_dir()
            .canonicalize()?
            .join(format!("keel-ui-test-{}", jobs::new_id()?));
        let parse = |method, path| {
            let message =
                format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n");
            read_request(&mut message.as_bytes(), false, |_, _| Ok(()))
        };
        for path in ["/api/control", "/api/slo"] {
            assert!(matches!(parse("POST", path), Err(Reply::MethodNotAllowed)));
        }
        let control =
            parse("GET", "/api/control").map_err(|reply| anyhow::anyhow!("{}", reply.status()))?;
        let slo =
            parse("GET", "/api/slo").map_err(|reply| anyhow::anyhow!("{}", reply.status()))?;
        assert_eq!(
            reliability_status(&control, &state, None, &snapshots)?["paused"],
            false
        );
        let first = reliability_status(&slo, &state, None, &snapshots)?;
        assert_eq!(first["sample_sufficiency"], "low");
        assert_eq!(first["cached"], false);
        assert_eq!(
            reliability_status(&slo, &state, None, &snapshots)?["cached"],
            true
        );
        assert!(!state.exists());
        Ok(())
    }

    #[test]
    fn factory_snapshot_respects_refresh_and_manifest_changes() -> Result<()> {
        let snapshots = Snapshots::default();
        let empty = Manifest(None);
        assert_eq!(snapshots.factories(&empty, false)?["cached"], false);
        assert_eq!(snapshots.factories(&empty, false)?["cached"], true);

        let request = parse_request("GET /api/factories?refresh=1 HTTP/1.1\r\nHost: localhost")
            .map_err(|_| anyhow::anyhow!("factory refresh request rejected"))?;
        assert_eq!(request.path, "/api/factories");
        assert_eq!(
            snapshots.factories(&empty, request.refresh)?["cached"],
            false
        );

        let source = "schema_version: '2'
rung: 1
hosts: {local: {profile: laptop, connection: {kind: local}}}
factories:
  - id: product-alpha
    label: product-alpha
    repos: [repo-one]
    ai_dlc: {mechanism: custom, verify_cmd: 'make verify'}
";
        let manifest = Manifest(Some((schema::parse(source)?, source.into())));
        let snapshot = snapshots.factories(&manifest, false)?;
        assert_eq!(snapshot["cached"], false);
        assert_eq!(snapshot["factories"][0]["id"], "product-alpha");
        assert_eq!(snapshot["factories"][0]["ai_dlc"]["mechanism"], "custom");
        assert_eq!(
            snapshot["factories"][0]["ai_dlc"]["verify_cmd"],
            "make verify"
        );
        Ok(())
    }

    #[test]
    fn fleet_events_ignore_volatile_cached_and_duration_fields() -> Result<()> {
        let events = FleetEvents::default();
        events.publish(
            "/api/status",
            json!({"nested":[{"cached":false,"probe_duration_ms":42,"state":"GREEN"}]}),
        );
        let rev1 = events.state.lock().map_err(|_| anyhow::anyhow!("lock"))?.0;
        events.publish(
            "/api/status",
            json!({"nested":[{"cached":true,"probe_duration_ms":1,"state":"GREEN"}]}),
        );
        let rev2 = events.state.lock().map_err(|_| anyhow::anyhow!("lock"))?.0;
        assert_eq!(
            rev1, rev2,
            "volatile cached/duration must not bump revision"
        );
        events.publish(
            "/api/status",
            json!({"nested":[{"cached":true,"probe_duration_ms":2,"state":"YELLOW"}]}),
        );
        let rev3 = events.state.lock().map_err(|_| anyhow::anyhow!("lock"))?.0;
        assert_eq!(rev3, rev2 + 1, "real state change must bump revision");
        Ok(())
    }

    #[test]
    fn worker_control_rejects_traversal_missing_milestone_and_unwired_nudge() {
        assert_eq!(
            handle_worker_control("../escape/takeover", b"{}"),
            Err(Reply::BadRequest)
        );
        assert_eq!(
            handle_worker_control("host:42/takeover", b"{}"),
            Err(Reply::BadRequest)
        );
        assert_eq!(
            handle_worker_control("host:42/nudge", br#"{"milestone":"m1"}"#),
            Err(Reply::NotImplemented)
        );
        assert_eq!(
            handle_worker_control("host:42/unknown", b"{}"),
            Err(Reply::MethodNotAllowed)
        );
    }

    #[test]
    fn housekeep_and_method_evidence_http_routes_and_loaders() -> Result<()> {
        let root = std::env::temp_dir().join(format!("keel-ui-v6p-{}", jobs::new_id()?));
        std::fs::create_dir_all(root.join("benchmarks"))?;
        std::fs::create_dir_all(root.join("experiments"))?;
        std::fs::create_dir_all(root.join("proposals"))?;

        let hk_file = root.join("housekeep.json");
        std::fs::write(
            &hk_file,
            serde_json::to_string(&json!({
                "mode": "dry_run",
                "tier": "observe",
                "coverage": "complete",
                "elapsed_ms": 12,
                "estimated_reclaimable_bytes": 4096,
                "reclaimed_bytes": 0,
                "pressure_cause": "none",
                "categories": [],
                "candidates": [{"category":"regenerable_caches","path":"~/.cache/pnpm","estimated_bytes":4096,"action":"tier1_safe_reclaim","reclaimed":false}],
                "refusals": [],
                "tier2_proposals": []
            }))?,
        )?;
        let hk_snap = load_housekeep_snapshot(Some(&hk_file));
        assert_eq!(hk_snap["mode"], "dry_run");
        assert_eq!(hk_snap["estimated_reclaimable_bytes"], 4096);
        assert_eq!(hk_snap["candidates"][0]["category"], "regenerable_caches");

        std::fs::write(
            root.join("experiments/pilot.json"),
            serde_json::to_string(&json!({
                "id": "pilot-v01",
                "title": "Prompt compression pilot",
                "pilot_label": "Pilot v0.1",
                "sample_n": 1,
                "provenance": "pilot",
                "arm_a": {"label": "Baseline", "accepted": 1, "planned": 1},
                "arm_b": {"label": "Challenger", "accepted": 1, "planned": 1}
            }))?,
        )?;

        let prop_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let key = json!({
            "baseline_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "change_sha256": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
            "evidence_digest": "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
        });
        std::fs::write(
            root.join(format!("proposals/{prop_id}.json")),
            serde_json::to_string(&json!({
                "key": key,
                "evidence": {
                    "epoch": 1,
                    "case": "review",
                    "score_sha256": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                    "baseline": [3, 3],
                    "challenger": [1, 3]
                },
                "change": {
                    "case": "review",
                    "max_microdollars_per_attempt": 120000,
                    "target": {"model_revision": "baseline-001", "effort": "high"}
                },
                "prior": {"model_revision": "challenger-002"}
            }))?,
        )?;
        std::fs::write(
            root.join("proposals/audit.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::to_string(&json!({
                    "action": "approve",
                    "config_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "prior": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "owner": "operator",
                    "decision": 1,
                    "key": key,
                    "proposal_sha256": prop_id,
                    "target": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
                }))?,
                serde_json::to_string(&json!({
                    "action": "apply",
                    "config_sha256": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                    "prior": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "owner": "operator",
                    "decision": 1,
                    "key": key,
                    "proposal_sha256": prop_id,
                    "target": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
                }))?
            ),
        )?;

        let evidence = load_method_evidence(Some(&root));
        assert_eq!(evidence["experiments"].as_array().map(Vec::len), Some(1));
        assert_eq!(evidence["experiments"][0]["pilot_label"], "Pilot v0.1");
        assert_eq!(evidence["experiments"][0]["sample_n"], 1);
        assert_eq!(evidence["proposals"].as_array().map(Vec::len), Some(1));
        assert_eq!(evidence["proposals"][0]["status"], "applied");
        assert_eq!(evidence["proposals"][0]["origin"], "benchmark");
        assert_eq!(evidence["proposals"][0]["risk_tier"], "review");
        assert_eq!(evidence["audit_events_count"], 2);

        let snapshots = Snapshots::default();
        let security = UiSecurity {
            token: String::new(),
            read_only: false,
            allow_tailnet_actions: false,
            tailnet_token: None,
            port: 7420,
            voice_enabled: false,
        };
        let request = |method, path| -> Result<(String, Value)> {
            let message = format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost:7420\r\nContent-Length: 0\r\n\r\n"
            );
            let length = message.len();
            let mut stream = io::Cursor::new(message.into_bytes());
            handle(&mut stream, None, &snapshots, &security, |_, _| Ok(()))?;
            let response = std::str::from_utf8(&stream.get_ref()[length..])?;
            let (headers, body) = response.split_once("\r\n\r\n").context("HTTP response")?;
            let status = headers.split_whitespace().nth(1).context("HTTP status")?;
            Ok((
                status.to_owned(),
                serde_json::from_str(body).unwrap_or(Value::Null),
            ))
        };

        let (status, first_ev) = request("GET", "/api/method-evidence")?;
        assert_eq!(status, "200");
        assert_eq!(first_ev["cached"], false);
        assert!(first_ev["experiments"].is_array());
        assert!(first_ev["proposals"].is_array());
        assert_eq!(request("GET", "/api/method-evidence")?.1["cached"], true);
        assert_eq!(
            request("GET", "/api/method-evidence?refresh=1")?.1["cached"],
            false
        );
        assert_eq!(request("POST", "/api/method-evidence")?.0, "405");

        let (hk_status, first_hk) = request("GET", "/api/housekeep")?;
        assert_eq!(hk_status, "200");
        assert_eq!(first_hk["cached"], false);
        assert_eq!(request("GET", "/api/housekeep")?.1["cached"], true);
        assert_eq!(request("POST", "/api/housekeep")?.0, "405");

        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn setup_state_adapters_health_and_housekeep_host_routes() -> Result<()> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("keel-ui-wave2a-{}", jobs::new_id()?));
        std::fs::create_dir_all(&root)?;
        let cfg = root.join("fleet.yaml");
        std::fs::write(
            &cfg,
            "schema_version: '2'\nrung: 3\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n  worker: {profile: linux-worker, connection: {kind: ssh, identity: worker.example}}\nglass: {adapter: terminal}\n",
        )?;

        let snapshots = Snapshots::default();
        let security = UiSecurity {
            token: String::new(),
            read_only: false,
            allow_tailnet_actions: false,
            tailnet_token: None,
            port: 7420,
            voice_enabled: false,
        };
        let request = |method, path| -> Result<(String, Value)> {
            let message = format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost:7420\r\nContent-Length: 0\r\n\r\n"
            );
            let length = message.len();
            let mut stream = io::Cursor::new(message.into_bytes());
            handle(
                &mut stream,
                Some(&cfg),
                &snapshots,
                &security,
                |_, _| Ok(()),
            )?;
            let response = std::str::from_utf8(&stream.get_ref()[length..])?;
            let (headers, body) = response.split_once("\r\n\r\n").context("HTTP response")?;
            let status = headers.split_whitespace().nth(1).context("HTTP status")?;
            Ok((
                status.to_owned(),
                serde_json::from_str(body).unwrap_or(Value::Null),
            ))
        };

        let (code, state) = request("GET", "/api/setup/state")?;
        assert_eq!(code, "200");
        assert_eq!(state["config_exists"], true);
        assert_eq!(state["hosts"].as_array().map(Vec::len), Some(2));
        assert_eq!(request("POST", "/api/setup/state")?.0, "405");

        let (code, adapters) = request("GET", "/api/adapters/health")?;
        assert_eq!(code, "200");
        assert_eq!(adapters["adapters"].as_array().map(Vec::len), Some(6));
        assert_eq!(adapters["adapters"][0]["live_status"], "ready");
        assert_eq!(request("POST", "/api/adapters/health")?.0, "405");

        let (code, shell) = request("GET", "/api/shell")?;
        assert_eq!(code, "200");
        assert_eq!(shell["adapters"][0]["live_status"], "ready");
        assert!(shell["adapters"][0]["detail"].is_string());
        assert_eq!(shell["adapters"][0]["layer"], "delivery");

        let (code, hk_local) = request("GET", "/api/housekeep?host=local")?;
        assert_eq!(code, "200");
        assert_eq!(hk_local["cached"], false);
        assert_eq!(hk_local["hosts"].as_array().map(Vec::len), Some(1));
        assert_eq!(hk_local["hosts"][0]["host_id"], "local");
        assert_eq!(
            request("GET", "/api/housekeep?host=local")?.1["cached"],
            true
        );
        assert_eq!(request("GET", "/api/housekeep?host=missing")?.0, "400");
        assert_eq!(request("GET", "/api/housekeep?bad=1")?.0, "400");

        let (code, doctor) = request("GET", "/api/doctor")?;
        assert_eq!(code, "200");
        assert_eq!(doctor["cached"], false);
        assert!(doctor["checks"].is_array());
        assert!(matches!(
            doctor["outcome"].as_str(),
            Some("pass" | "warn" | "fail")
        ));
        assert_eq!(request("GET", "/api/doctor")?.1["cached"], true);
        assert_eq!(request("GET", "/api/doctor?refresh=1")?.1["cached"], false);
        assert_eq!(request("POST", "/api/doctor")?.0, "405");

        let (code, catalog) = request("GET", "/api/actions")?;
        assert_eq!(code, "200");
        let items = catalog.as_array().context("catalog array")?;
        assert!(items.iter().any(|item| item["action_id"] == "fleet.init"));
        assert!(items.iter().any(|item| item["action_id"] == "catalog.init"));
        assert!(
            items
                .iter()
                .any(|item| item["action_id"] == "tracing.auth_init")
        );
        for item in items {
            assert!(
                matches!(
                    item["tier"].as_str(),
                    Some("immediate" | "preview" | "confirm")
                ),
                "missing tier on {item}"
            );
            assert!(
                item["confirm_label"]
                    .as_str()
                    .is_some_and(|label| !label.is_empty()),
                "missing confirm_label on {item}"
            );
        }

        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn decisions_retains_same_manifest_operator_evidence_and_waits_when_locked() -> Result<()> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("keel-ui-decisions-{}", jobs::new_id()?));
        std::fs::create_dir_all(&root)?;
        let snapshots = Snapshots {
            test_home: Some(root.clone()),
            ..Snapshots::default()
        };
        let source_a = "schema_version: '2'\nrung: 1\nhosts: {local: {profile: laptop, connection: {kind: local}}}\n";
        let source_b = "schema_version: '2'\nrung: 1\nhosts: {other: {profile: laptop, connection: {kind: local}}}\n";
        let manifest_a = Manifest(Some((schema::parse(source_a)?, source_a.into())));
        let manifest_b = Manifest(Some((schema::parse(source_b)?, source_b.into())));

        *snapshots.status.lock().unwrap() = Some(Arc::new(Snapshot {
            manifest_digest: manifest_a.digest().map(str::to_owned),
            source: manifest_a.source().map(str::to_owned),
            completed: Instant::now(),
            value: Diagnostics::default(),
            probe_duration_ms: 1,
        }));
        let expired_accounts = accounts::Report {
            generated_utc: "2026-12-15T00:00:00Z".into(),
            summary: accounts::Summary::default(),
            profiles: vec![accounts::ProfileCheck {
                host: "local".into(),
                id: "work".into(),
                harness: "claude".into(),
                label: "Work".into(),
                config_dir: None,
                exists: true,
                rules_md_count: 0,
                instruction_bytes: 0,
                trace_aligned: true,
                alternate_dirs: Vec::new(),
                path_drift: false,
                pak_drifted: false,
                auth_state: "sign_in_required".into(),
                remaining_percent: None,
                windows: Vec::new(),
                floor_untrusted: false,
                needs_attention: true,
                recovery_command: None,
                remediation: None,
            }],
            hosts: vec![accounts::HostCheck {
                host: "local".into(),
                reachable: true,
            }],
        };
        *snapshots.accounts.lock().unwrap() = Some(Arc::new(Snapshot {
            manifest_digest: manifest_a.digest().map(str::to_owned),
            source: manifest_a.source().map(str::to_owned),
            completed: Instant::now() - METHOD_QUOTA_TTL - Duration::from_secs(10),
            value: expired_accounts,
            probe_duration_ms: 1,
        }));

        // Even after METHOD_QUOTA_TTL expires, same-manifest accounts stay in decisions.
        let report = snapshots.decisions(&manifest_a, false)?;
        assert_eq!(report["account_evidence"], "available");
        assert_eq!(report["total"], 1);

        // When accounts is actively locked (refreshing), decisions yields pending instead of dropping items.
        let lock = snapshots.accounts.lock().unwrap();
        assert_eq!(
            snapshots.decisions(&manifest_a, false)?["status"],
            "pending"
        );
        drop(lock);

        // Switching to a different manifest digest never leaks manifest_a's cached accounts.
        *snapshots.status.lock().unwrap() = Some(Arc::new(Snapshot {
            manifest_digest: manifest_b.digest().map(str::to_owned),
            source: manifest_b.source().map(str::to_owned),
            completed: Instant::now(),
            value: Diagnostics::default(),
            probe_duration_ms: 1,
        }));
        let report_b = snapshots.decisions(&manifest_b, false)?;
        assert_eq!(report_b["account_evidence"], "unavailable");
        assert_eq!(report_b["total"], 0);
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn worker_takeover_allows_adhoc_omitted_milestone_and_guards_loop_leases() -> Result<()> {
        let root = std::env::temp_dir().join(format!("keel-ui-takeover-{}", jobs::new_id()?));
        std::fs::create_dir_all(&root)?;
        let snapshots = Snapshots::default();
        *snapshots.workers.lock().unwrap() = Some(Arc::new(Snapshot {
            manifest_digest: None,
            source: None,
            completed: Instant::now(),
            value: json!({
                "workers": [
                    { "host": "local", "pid": 123, "harness": "codex", "has_loop_lease": false },
                    { "host": "local", "pid": 456, "harness": "keel-loop", "has_loop_lease": true }
                ]
            }),
            probe_duration_ms: 1,
        }));

        // Ad-hoc worker allows omitted milestone + empty reason, and explicit invalid milestone still fails.
        assert_eq!(
            handle_worker_control_with(
                "local:123/takeover",
                br#"{"milestone":"../escape"}"#,
                Some(&snapshots),
                None,
            ),
            Err(Reply::BadRequest)
        );
        assert_eq!(
            handle_worker_control_with(
                "local:123/takeover",
                br#"{"milestone":""}"#,
                Some(&snapshots),
                None,
            ),
            Err(Reply::BadRequest)
        );
        // Loop-leased worker still requires explicit milestone.
        assert_eq!(
            handle_worker_control_with("local:456/takeover", b"{}", Some(&snapshots), None,),
            Err(Reply::BadRequest)
        );

        let security = UiSecurity {
            token: "tok".into(),
            read_only: false,
            allow_tailnet_actions: true,
            tailnet_token: Some("tailnet-secret-token-12345".into()),
            port: 7420,
            voice_enabled: false,
        };
        // Verify strict loopback enforcement on setup.* and host.tune_resources and fleet.deploy_self_release.
        for action_id in [
            "fleet.init",
            "catalog.init",
            "tracing.auth_init",
            "setup.tracing",
            "setup.schedules",
            "setup.method_root",
            "host.tune_resources",
            "fleet.deploy_self_release",
        ] {
            let payload = json!({"action_id": action_id, "params": {}}).to_string();
            let message = format!(
                "POST /api/actions/plan HTTP/1.1\r\nHost: studio.example.ts.net\r\nAuthorization: Bearer tailnet-secret-token-12345\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            );
            let len = message.len();
            let mut stream = io::Cursor::new(message.into_bytes());
            handle(&mut stream, None, &snapshots, &security, |_, _| Ok(()))?;
            let response = std::str::from_utf8(&stream.get_ref()[len..])?;
            assert!(
                response.starts_with("HTTP/1.1 403 Forbidden"),
                "{action_id}: {response}"
            );
        }

        std::fs::remove_dir_all(&root)?;
        Ok(())
    }
}
