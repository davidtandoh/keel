//! Offline Studio. Only the embedded fleet, the request and previously confirmed
//! changes supply data here. Live probes, job storage and dispatch stay outside.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use anyhow::{Context, Result, bail, ensure};
use keel::dispatch::sha256;
use keel::schema::{self, GIB, MIB};
use keel::setup_hub;
use serde_json::{Value, json};

use crate::{actions, method_pack, security, sessions, traces, ui};

const NOW: &str = "2026-12-16T08:00:00Z";
pub const EPOCH: u64 = 1_797_408_000;
const CONFIG: &str = "~/.config/keel/fleet.yaml";
const HOSTS: [&str; 3] = ["macbook-pro", "mac-mini", "linux-box"];
// Versions follow HOSTS order. Both orientations of the matrix use these cells.
const TOOLS: [(&str, [&str; HOSTS.len()]); 6] = [
    ("claude", ["2.1.0"; 3]),
    ("codex", ["0.98.0", "0.98.0", "0.96.2"]),
    ("agy", ["1.2.0"; 3]),
    ("kiro-cli", ["2.0.0", "2.0.0", "1.9.4"]),
    ("gh", ["2.81.0"; 3]),
    ("git", ["2.51.0"; 3]),
];
const HARNESSES: [&str; 4] = ["claude", "codex", "antigravity", "kiro"];
const LOOP: &str = "trace-loop-01";
const LOOP_WORKER: &str = "linux-box:3101";
const LOOP_MILESTONE: &str = "demo-linux-loop";
const LOOP_TITLE: &str = "Fix cargo test retry loop";
const FLEET: &str = r#"schema_version: '2'
rung: 3
hosts:
  macbook-pro:
    profile: laptop
    connection: {kind: local}
    capabilities: [core, hygiene]
    tags: [macos]
    workspace_roots: [~/workspace]
    resources: {max_concurrent_workers: 4}
  mac-mini:
    profile: station
    connection: {kind: ssh, identity: mac-mini}
    capabilities: [core, hygiene, trace-store]
    tags: [macos, ci]
    workspace_roots: [~/workspace]
    resources: {max_concurrent_workers: 6}
    tracing_endpoint: https://mac-mini:4318
  linux-box:
    profile: linux-worker
    connection: {kind: ssh, identity: linux-box}
    capabilities: [core, hygiene]
    tags: [linux, gpu, high-mem, ci]
    workspace_roots: [/srv/projects]
    resources: {max_concurrent_workers: 8, red_swap_mb: 4096}
topology:
  tracing:
    primary_host: mac-mini
    engine: keel-hub
    port: 4318
    bind_mode: tailnet-only
    export_from: [linux-box]
    retention_max_gb: 12
method:
  kit_root: ~/workspace/method-kit
  skill_roots: [~/workspace/method-kit/skills]
schedules:
  - {id: hygiene-cleanup, host: all, kind: inspect-clean, cron: '0 4 * * 0', dry_run: true}
"#;

// Limit abandoned previews and the receipt history even in long recordings.
const MAX_PLANS: usize = 16;
const MAX_RECEIPTS: usize = 32;
const MAX_DEMO_CONFIG: usize = 32 * 1024;

struct Config {
    yaml: String,
    fleet: schema::Fleet,
}
impl Config {
    fn parse(yaml: String) -> Result<Self> {
        ensure!(yaml.len() <= MAX_DEMO_CONFIG, "demo config too large");
        let fleet = schema::parse(&yaml)?;
        Ok(Self { yaml, fleet })
    }
}

enum Change {
    None,
    Clean,
    Pin(String),
    Setup(Box<Config>),
    Pack(method_pack::Pack, Option<String>),
    Watchdog(security::WatchdogRequest),
    Bootstrap { sensor: &'static str, met: bool },
    ExperimentRun(Value),
    ExperimentPropose(Value),
    BenchmarkPrepare,
    BenchmarkRun,
    McpProposalDecide { proposal_id: String, approve: bool },
}

struct Pending {
    id: String,
    action: String,
    summary: &'static str,
    change: Change,
}

pub struct DemoState {
    config: Config,
    pack: method_pack::Pack,
    pack_root: Option<String>,
    watchdog: security::WatchdogRequest,
    verified_sensors: BTreeSet<&'static str>,
    cleaned: bool,
    controlled_workers: BTreeMap<String, String>,
    control_history: VecDeque<(String, &'static str)>,
    pinned: BTreeSet<String>,
    mcp_proposals: Vec<Value>,
    experiments: Vec<Value>,
    method_proposals: Vec<Value>,
    benchmark_mode: std::cell::Cell<&'static str>,
    benchmark_step: std::cell::Cell<u8>,
    benchmark_prepared: bool,
    next_id: u64,
    plans: VecDeque<Pending>,
    receipts: VecDeque<Value>,
}

impl DemoState {
    pub fn new() -> Result<Self> {
        let config = Config::parse(FLEET.into())?;
        let mut pack = seed_pack();
        pack.effective_kit_root = config
            .fleet
            .method
            .as_ref()
            .and_then(|m| m.kit_root.clone());
        Ok(Self {
            config,
            pack,
            pack_root: None,
            watchdog: security::WatchdogRequest {
                enable: true,
                interval_seconds: 900,
            },
            verified_sensors: BTreeSet::new(),
            cleaned: false,
            controlled_workers: BTreeMap::new(),
            control_history: VecDeque::new(),
            pinned: BTreeSet::new(),
            mcp_proposals: seed_mcp_proposals(),
            experiments: seed_experiments(),
            method_proposals: seed_method_proposals(),
            benchmark_mode: std::cell::Cell::new("after"),
            benchmark_step: std::cell::Cell::new(0),
            benchmark_prepared: true,
            next_id: 1,
            plans: VecDeque::new(),
            receipts: VecDeque::new(),
        })
    }

    fn shell(&self) -> Value {
        let fleet = &self.config.fleet;
        json!({
            "meta":{"version":env!("CARGO_PKG_VERSION"),"config_loaded":true,"rung":fleet.rung,"demo":true},
            "hosts_meta":ui::host_metadata(Some(fleet),&fleet.topology),
            "topology":fleet.topology,"adapters":adapters(),"schedules":fleet.schedules
        })
    }

    fn status(&self) -> Value {
        let mut inventory = json!({});
        let mut matrix = json!({});
        for (name, versions) in TOOLS {
            matrix[name] = json!({"drift":drifted(&versions)});
            for (host, version) in HOSTS.into_iter().zip(versions) {
                let entry = json!({"present":true,"version":version});
                inventory[host][name] = entry.clone();
                matrix[name]["hosts"][host] = entry;
            }
        }
        let rows = HOSTS.map(|id| {
            let amber = id == "linux-box" && !self.cleaned;
            let (ram,used,disk,cores,load,active,swap) = match id {
                "macbook-pro" => (32,14,186,12,2.8,2,96),
                "mac-mini" => (24,11,212,10,1.6,1,64),
                _ => (64,28,325,16,3.2,2,if amber {3420} else {180}),
            };
            let mut metrics = json!({"ram_total_bytes":ram*GIB,"ram_used_bytes":used*GIB,
                "swap_used_bytes":swap*MIB,"swap_total_bytes":8192*MIB,"free_disk_bytes":disk*GIB,
                "cpu_cores":cores,"load_1m":load,"active_workers":active});
            if amber {
                metrics["swap_attribution"] = json!({"cause":"cold_swap","top_processes":[
                    {"pid":3108,"command":"build cache","bytes":2048*MIB},
                    {"pid":3112,"command":"test runner","bytes":1192*MIB}]});
            }
            json!({"id":id,"profile":self.config.fleet.hosts[id].profile,
                "connection":connection(id),"status":"available","diagnostic_status":"measured",
                "health":if amber {"amber"} else {"green"},
                "data":{"os":if id=="linux-box" {"linux"} else {"macos"},"metrics":metrics,"tools":inventory[id]}})
        });
        json!({"status":{"hosts":rows},"tool_matrix":matrix,
            "governor":{"state":"GREEN","allow_background_spawns":true,"reasons":[],
                "recommended_worker_idle_timeout_s":1800}})
    }

    fn reclaimable(&self, host: &str) -> u64 {
        if !self.cleaned && host == "linux-box" {
            6 * GIB
        } else {
            0
        }
    }

    fn inspect(&self) -> Value {
        let rows = HOSTS.map(|id| {
            let bytes = self.reclaimable(id);
            let mut row = json!({"id":id,"keel_installed":true,"error_count":0,
                "findings":{},"finding_groups":{},"estimated_reclaimable_bytes":bytes});
            if bytes>0 {
                row["findings"]["dev_cache"] = json!(1);
                row["finding_groups"]["dev_cache"] = json!({"count":1,"estimated_reclaimable_bytes":bytes,
                    "sample_paths":["~/.cache/build"]});
            }
            row
        });
        json!({"hosts":rows,"estimated_reclaimable_bytes":self.reclaimable("linux-box")})
    }

    fn housekeep(&self, host: &str) -> Value {
        let bytes = self.reclaimable(host);
        let mut report = json!({"mode":"dry_run","coverage":"complete",
            "host_id":host,"estimated_reclaimable_bytes":bytes,"candidates":[],"tier2_proposals":[]});
        if bytes > 0 {
            report["pressure_cause"] = json!("cold_swap");
            report["candidates"] = json!([{"category":"dev_cache","path":"~/.cache/build",
                "action":"tier1_safe_reclaim","estimated_bytes":bytes}]);
        }
        report
    }

    pub fn overview(&self) -> Value {
        let mut value = self.shell();
        if let (Some(fields), Value::Object(status)) = (value.as_object_mut(), self.status()) {
            fields.extend(status);
        }
        value["inspect"] = self.inspect();
        value["decisions"] = self.decisions();
        value
    }

    fn pending_mcp_proposals(&self) -> Vec<Value> {
        self.mcp_proposals
            .iter()
            .filter(|item| item["status"] == "pending_review")
            .cloned()
            .collect()
    }

    fn decisions(&self) -> Value {
        let mut items = Vec::new();
        if !self.controlled_workers.contains_key(LOOP_WORKER) {
            items.push(json!({
                "source":"Workers","severity":"warning","host":"linux-box",
                "title":"Same test failing · linux-box · 3 retries",
                "why":"Codex repeated the same edit and cargo test three times. Review the flow and take over the worker.",
                "worker_id":LOOP_WORKER,"trace_id":LOOP,"milestone":LOOP_MILESTONE,
                "project":"keel","session_id":"session-3101"
            }));
        }
        json!({
            "items": items,
            "mcp_proposals": self.pending_mcp_proposals(),
            "account_evidence": "available",
            "coordinator_evidence": "available",
            "pressure_coverage": HOSTS.map(|id| json!({"host": id, "status": "measured"}))
        })
    }

    pub fn worker_control(
        &mut self,
        id: &str,
        takeover: bool,
        host: Option<&str>,
        requested: Option<String>,
    ) -> Result<Option<Value>> {
        let worker = workers()
            .into_iter()
            .find(|w| w["id"] == id)
            .context("unknown demo worker")?;
        ensure!(
            host.is_none_or(|h| worker["host"] == h),
            "wrong worker host"
        );
        let milestone = if id == LOOP_WORKER {
            LOOP_MILESTONE.to_owned()
        } else {
            requested
                .or_else(|| self.controlled_workers.get(id).cloned())
                .unwrap_or_else(|| format!("worker-{}", id.replace(':', "-")))
        };
        let active = self.controlled_workers.get(id);
        if takeover == active.is_some() || active.is_some_and(|m| m != &milestone) {
            return Ok(None);
        }
        let (mode, action, summary) = if takeover {
            self.controlled_workers.insert(id.into(), milestone.clone());
            (
                "takeover",
                "worker.takeover",
                "Operator takeover confirmed. Operator lease active.",
            )
        } else {
            self.controlled_workers.remove(id);
            (
                "watch",
                "worker.handback",
                "Operator handback confirmed. Worker resumed.",
            )
        };
        if self.control_history.len() == MAX_RECEIPTS {
            self.control_history.pop_front();
        }
        self.control_history.push_back((id.into(), summary));
        let receipt = json!({"receipt_id":format!("demo-control-{}",self.next_id),
            "action_id":action,"worker_id":id,"milestone":milestone,"status":"succeeded",
            "summary":summary,"created_utc":NOW,"output_preview":"Simulated in memory."});
        self.next_id += 1;
        self.record_receipt(&receipt);
        Ok(Some(
            json!({"mode":mode,"milestone":milestone,"write_enabled":false,
            "terminal_transport":"demo","receipt":receipt}),
        ))
    }

    fn roster(&self) -> [Value; 5] {
        workers().map(|mut row| {
            let id = row["id"].as_str().unwrap_or_default();
            let incident = id == LOOP_WORKER;
            let lease = self.controlled_workers.get(id);
            row["controlled"] = json!(lease.is_some());
            if incident {
                row["trace_id"] = json!(LOOP);
                row["milestone"] = json!(LOOP_MILESTONE);
                row["elapsed"] = json!("40m");
                row["needs_attention"] = json!(lease.is_none());
            }
            if let Some(milestone) = lease {
                row["milestone"] = json!(milestone);
                row["state"] = json!("human_driving");
                row["lifecycle"] = json!("needs_captain");
                row["status"] = json!("Operator lease active");
                row["lease_holder"] = json!("operator");
                row["worker_lease"] =
                    json!({"milestone":milestone,"holder":"operator","active":true});
                row["current_action"] = json!("Operator lease active");
            }
            row
        })
    }

    fn workers_payload(&self) -> Value {
        let roster = self.roster();
        let mut lifecycle_counts = BTreeMap::new();
        let mut working = 0usize;
        let mut idle = 0usize;
        for row in &roster {
            let lc = row["lifecycle"].as_str().unwrap_or("unknown").to_owned();
            *lifecycle_counts.entry(lc).or_insert(0usize) += 1;
            if row["state"] == "working" {
                working += 1;
            } else {
                idle += 1;
            }
        }
        json!({
            "status": "ok",
            "observed_utc": NOW,
            "declared_hosts": HOSTS,
            "total_workers": roster.len(),
            "working": working,
            "idle": idle,
            "hosts_probed": HOSTS.len(),
            "lifecycle_counts": lifecycle_counts,
            "workers": roster,
            "hosts_unavailable": []
        })
    }

    fn setup(&self) -> Value {
        let fleet = &self.config.fleet;
        let hosts = HOSTS.map(|id| {
            json!({"id":id,"profile":fleet.hosts[id].profile,
            "connection_kind":connection(id),"tracing_endpoint":fleet.hosts[id].tracing_endpoint})
        });
        let mut tracing = json!(fleet.topology.tracing);
        tracing["configured"] = json!(true);
        if let Some(primary) = tracing["primary_host"].as_str() {
            tracing["endpoint"] = json!(fleet.hosts[primary].tracing_endpoint);
        }
        tracing["availability"] = json!({"collectors_on_path":["keel"],
            "default_loopback_endpoint":"http://127.0.0.1:4318",
            "harness_hints":HARNESSES.map(|agent|json!({"agent":agent,"config_present":true,"configured":true}))});
        tracing["available_backends"] = json!([
            {"id":"local","tier":"local","description":"Local harness transcripts"},
            {"id":"keel-hub","tier":"hub","description":"Shared trace collector"},
            {"id":"langfuse","tier":"external","requires":["docker"],"prerequisites_met":true},
            {"id":"phoenix","tier":"external","requires":["uv"],"prerequisites_met":true},
            {"id":"mlflow","tier":"external","requires":["mlflow"],"prerequisites_met":true},
            {"id":"otlp","tier":"external","requires":[]}
        ]);
        let mut method = json!(fleet.method);
        if method.is_null() {
            method = json!({"skill_roots":[]});
        }
        method["configured"] = json!(fleet.method.is_some());
        method["pack"] = json!(self.pack);
        method["detected_kits"] = json!([{"path":"~/workspace/method-kit","label":"Method Kit",
            "has_core_md":true,"has_skills_dir":true,"skill_count":SKILLS.len()}]);
        let presets: Vec<_> = fleet
            .schedules
            .iter()
            .filter(|s| {
                matches!(
                    s.id.as_str(),
                    "hygiene-cleanup" | "tool-drift-check" | "backpass-review"
                )
            })
            .map(|s| s.id.replace('-', "_"))
            .collect();
        json!({"config_path":CONFIG,"display_config_path":CONFIG,"config_exists":true,
            "config_digest":fleet.config_digest,"rung":fleet.rung,"hosts":hosts,
            "tracing":tracing,"method":method,
            "schedules":{"count":fleet.schedules.len(),"items":fleet.schedules,"presets_configured":presets}})
    }

    pub fn get(&self, path: &str, params: &BTreeMap<String, String>) -> Option<Value> {
        let fleet = &self.config.fleet;
        let backend = fleet.topology.tracing.as_ref()?.backend.as_str();
        Some(match path {
            "/api/health" => json!({"status":"ok","service":"keel-ui","demo":true}),
            "/api/shell" => self.shell(),
            "/api/status" => self.status(),
            "/api/inspect" => json!({"inspect":self.inspect()}),
            "/api/overview" | "/api/floor" => self.overview(),
            "/api/hosts" | "/api/hosts/discover" => json!({"hosts":self.setup()["hosts"]}),
            "/api/housekeep" => {
                let host = params.get("host").map_or("linux-box", String::as_str);
                if !HOSTS.contains(&host) {
                    return None;
                }
                self.housekeep(host)
            }
            "/api/network" => network(),
            "/api/workers" => self.workers_payload(),
            "/api/workers/activity" => activity(self, params)?,
            "/api/quota" => json!({"providers":providers()}),
            "/api/accounts" => accounts(),
            "/api/coordinators" => json!({"hosts":[{"host":"mac-mini","role":"coordinator",
                "reachable":true,"checkout_present":true,"active_process":true,"agents_md_lines":54,"agents_md_bytes":2484,"floor_bypassed":false,"floor_min_percent":20,
                "sessions_scanned":12,"bloated_sessions":[]}],"recommendations":[]}),
            "/api/decisions" => self.decisions(),
            "/api/projects" => projects(),
            "/api/factories" => json!({"factories":[{"id":"platform","label":"Platform",
                "repos":["~/workspace/keel","~/workspace/gateway"],"ai_dlc":{"mechanism":"pull_request"}}]}),
            "/api/loops" => {
                json!({"milestones":[{"milestone_id":"gateway-rate-limit","factory":"platform",
                "stage":"review","iteration":2,"branch":"feat/rate-limit"},
                {"milestone_id":"studio-setup","factory":"platform","stage":"build","iteration":1,"branch":"feat/setup"}]})
            }
            "/api/slo" => slo(),
            "/api/ci" => {
                json!({"status":"ok","recent_runs":[{"repo":"keel","name":"Checks","conclusion":"success","branch":"main","created_at":NOW}],
                "used_minutes":380,"included_minutes":2000,"remaining_minutes":1620,"percent_used":19,"recent_failures":0,
                "skip_ci_recommended":false,"preemption_active":false,"recommended_action":"Continue checks","probe_source":"demo"})
            }
            "/api/control" => json!({"paused":false,"block_new":false,"revoke_l3":false}),
            "/api/jobs" => json!({"jobs":[]}),
            "/api/receipts" => json!({"receipts":self.receipts}),
            "/api/notifications" => json!({
                "enabled": false,
                "role": "auto",
                "coverage": "complete",
                "unreachable_hosts": [],
                "active_alerts_count": 0,
                "unread_count": 0,
                "quiet_hours_active": false,
                "channels": [],
                "events": [],
                "receipts": []
            }),
            "/api/actions" => catalog(),
            "/api/front-door" => json!({"status":"unconfigured","items":[]}),
            "/api/adapters/health" => json!({"adapters":adapters()}),
            "/api/fleet-freshness" => json!({"status":"ready","snapshots":HOSTS.map(|id|json!({
                "worker":id,"repository":"keel","state":"synced","branch":"main","verified":true,
                "local_head":"a1b2c3d4".repeat(5),"remote_head":"a1b2c3d4".repeat(5),"dirty":false,
                "observed_utc":NOW,"operation":"fetch","elapsed_ms":84,"blocking_ms":0}))}),
            "/api/advise" => self.advice(),
            "/api/sessions" => sessions(self),
            "/api/sessions/search" => search(self, params)?,
            "/api/tracing" => json!({"healthy":true,"reader_status":"ok","warnings":[],
                "topology":fleet.topology.tracing,"tailscale_serve":{"ingest_advertised":true,"ui_advertised":true},
                "collector":{"ready":{"http_status":200},"health":{"accepted_batches":126,"delivered_batches":126,"dropped_batches":0}},
                "ui_host_check":{"http_status":200},"harnesses":HARNESSES.map(|h|(h,json!({"aligned":true,"present":true}))).into_iter().collect::<BTreeMap<_,_>>()}),
            "/api/traces" => {
                let mut result =
                    json!({"status":"ok","source_backend":backend,"traces":trace_rows()});
                traces::filter_project(&mut result, params.get("project").map(String::as_str));
                result["analytics"]["source_backend"] = json!(backend);
                result["loop_count"] = result["analytics"]["loop_count"].clone();
                result
            }
            "/api/retro" => retro(&self.pinned),
            "/api/patch-loops" => patch_loops_demo(),
            "/api/context-hub/state" => context_hub_demo(),
            "/api/on-demand-context" => on_demand_context_demo(),
            "/api/method" => method(&self.pack),
            "/api/method-evidence" => method_evidence(
                &self.pack,
                &self.experiments,
                &self.method_proposals,
                &self.pending_mcp_proposals(),
            ),
            "/api/benchmarks" => self.benchmarks_payload(),
            "/api/setup/state" | "/api/setup" => self.setup(),
            "/api/security" => self.security(),
            "/api/doctor" => json!({
                "host": "mac-mini",
                "outcome": "pass",
                "checks": [
                    {"id": "fleet_config", "outcome": "pass", "detail": "fleet-v2 config is valid", "fix_hint": null},
                    {"id": "git", "outcome": "pass", "detail": "available on PATH", "fix_hint": null},
                    {"id": "agent_cli", "outcome": "pass", "detail": "claude, codex", "fix_hint": null},
                    {"id": "tailscale", "outcome": "pass", "detail": "backend is running", "fix_hint": null},
                    {"id": "free_disk", "outcome": "pass", "detail": "118.40 GiB available", "fix_hint": null},
                    {"id": "swap", "outcome": "pass", "detail": "0.18 GiB swap used", "fix_hint": null}
                ],
                "host_checks": [
                    {"host": "mac-mini", "status": "measured", "isolation_posture": "dedicated_unprivileged", "remediation": "Keep the worker account outside administrator groups and passwordless sudo."}
                ],
                "cached": false,
                "probe_duration_ms": 14
            }),
            _ => {
                if let Some(id) = path.strip_prefix("/api/traces/") {
                    story(id, backend)?
                } else {
                    let id = path.strip_prefix("/api/sessions/")?;
                    let row = workers().into_iter().find(|w| w["session_id"] == id)?;
                    transcript(self, &row, params)?
                }
            }
        })
    }

    fn advice(&self) -> Value {
        let hosts = HOSTS.map(|id| {
            json!({"id":id,"reachability":"available","connection":connection(id),
            "warnings":if self.reclaimable(id)>0 {vec![json!({"severity":"warning","reason":"High cold swap (3420 MiB)"})]} else {vec![]}})
        });
        let remediation: Vec<_> = TOOLS
            .iter()
            .filter(|(_, versions)| drifted(versions))
            .map(|(tool, _)| {
                json!({"tool":tool,"host":"linux-box","requires_owner_approval":true,
                "argv":["keel","component","sync","--config","fleet.yaml"]})
            })
            .collect();
        let mut result = json!({"fleet_health":{"hosts":hosts},"prioritized_recommendations":[],
            "drift":{"tools":{"remediation":remediation}}});
        if !self.cleaned {
            result["prioritized_recommendations"] = json!([{"category":"fleet_health","priority":"medium",
                "title":"Review remote swap usage","evidence":"linux-box holds 3420 MiB in cold swap",
                "suggested_action":"keel inspect --full"}]);
        }
        result
    }

    fn setup_change(&self, id: &str, params: Value) -> Result<(Change, Value)> {
        let source = Some(self.config.yaml.as_str());
        let mut preview = json!({"config_path":CONFIG,"warnings":[],"existing_digest":self.config.fleet.config_digest});
        let yaml = match id {
            "setup.tracing" => {
                let req = setup_hub::TracingSetupRequest::from_action(params, source)?;
                preview["agent_previews"] = json!(
                    req.enabled_agents
                        .iter()
                        .map(
                            |agent| json!({"agent":agent,"config_path":"~/.config/keel/tracing",
                        "snippet":format!("Enable trace export for {}",agent.as_str())})
                        )
                        .collect::<Vec<_>>()
                );
                setup_hub::render_tracing_setup(source, &req)?
            }
            "setup.schedules" => {
                setup_hub::render_schedules_setup(source, &serde_json::from_value(params)?)?
            }
            "setup.method" | "setup.method_root" => {
                setup_hub::render_method_root_setup(source, &serde_json::from_value(params)?)?
            }
            _ => bail!("unsupported setup"),
        };
        let config = Config::parse(yaml)?;
        if id == "setup.schedules" {
            // Only show synthetic unit excerpts. The live renderer uses the
            // operator's local config path and platform for its command lines.
            let snippets: Vec<_> = config
                .fleet
                .schedules
                .iter()
                .map(|schedule| {
                    let label = format!("io.keel.{}", schedule.id);
                    let platform = if schedule.host == "linux-box" {
                        "systemd"
                    } else {
                        "launchd"
                    };
                    json!({
                        "id":schedule.id, "host":schedule.host, "kind":schedule.kind,
                        "cron":schedule.cron, "recommended_platform":platform,
                        "launchd_plist":format!("<key>Label</key><string>{label}</string>"),
                        "systemd_service":format!("[Unit]\nDescription={label}"),
                        "systemd_timer":format!("[Timer]\nUnit={label}.service")
                    })
                })
                .collect();
            preview["schedule_previews"] = json!(snippets);
        }
        preview["expected_yaml_sha256"] = json!(sha256(config.yaml.as_bytes()));
        preview["rendered_yaml"] = json!(config.yaml);
        Ok((Change::Setup(Box::new(config)), preview))
    }

    pub fn plan(&mut self, request: actions::Request) -> Result<Value> {
        let id = request.action_id.as_str();
        let params = if request.params.is_null() {
            json!({})
        } else {
            request.params
        };
        ensure!(params.is_object(), "expected parameters");
        let (summary, change, preview) = match id {
            "inspect.clean" | "inspect.clean_preview" | "housekeep.safe_reclaim" => {
                let host = params
                    .get("host")
                    .map_or(Some("linux-box"), Value::as_str)
                    .context("bad host")?;
                ensure!(HOSTS.contains(&host), "unknown host");
                let change = if id != "inspect.clean_preview" && host == "linux-box" {
                    Change::Clean
                } else {
                    Change::None
                };
                (
                    "Review managed cleanup",
                    change,
                    json!({"run_host":host,"total_estimated_reclaimable_bytes":self.reclaimable(host)}),
                )
            }
            "retro.pin_trace" => {
                let trace = params["trace_id"]
                    .as_str()
                    .context("missing trace ID")?
                    .to_owned();
                let _: crate::ratchet::PinTraceParams = serde_json::from_value(params)?;
                ensure!(TRACES.iter().any(|r| r.id == trace), "unknown trace");
                (
                    "Pin trace to the evaluation ledger",
                    Change::Pin(trace.clone()),
                    json!({"trace_id":trace,"reason":reason(&trace)}),
                )
            }
            "setup.method_pack" => {
                let mut selection: method_pack::Selection = serde_json::from_value(params)?;
                if selection.kit_root.is_none() {
                    selection.kit_root.clone_from(&self.pack_root);
                }
                let mut pack = self.pack.clone();
                pack.select(&mut selection)?;
                if selection.kit_root.is_some() {
                    pack.effective_kit_root.clone_from(&selection.kit_root);
                }
                let mut preview = pack.preview(&selection)?;
                preview["config_path"] = json!(format!("{CONFIG}.method-pack.yaml"));
                (
                    "Save Method pack selection",
                    Change::Pack(pack, selection.kit_root),
                    preview,
                )
            }
            "setup.tracing" | "setup.schedules" | "setup.method" | "setup.method_root" => {
                let (change, preview) = self.setup_change(id, params)?;
                ("Update Studio settings", change, preview)
            }
            "security.scan" => {
                let _: actions::Empty = serde_json::from_value(params)?;
                ("Scan the demo fleet", Change::None, self.security())
            }
            "security.watchdog" => {
                let request: security::WatchdogRequest = serde_json::from_value(params)?;
                security::validate_interval(request.interval_seconds)?;
                let path = watchdog_path();
                let mut unit = json!({"path":path,"content":""});
                if request.enable || self.watchdog.enable {
                    let seconds = if request.enable {
                        request.interval_seconds
                    } else {
                        self.watchdog.interval_seconds
                    };
                    unit["content"] = json!(security::render(security::PLIST, seconds));
                }
                if !request.enable && self.watchdog.enable {
                    unit["move_to"] = json!(format!("{path}.disabled"));
                }
                (
                    "Simulate a watchdog schedule change",
                    Change::Watchdog(request),
                    json!({"enable":request.enable,"interval_seconds":request.interval_seconds,
                        "platform":"launchd","unit_path":path,"units":[unit],"dry_run":true,
                        "applied":false,"activation":"next_user_session"}),
                )
            }
            "security.bootstrap" => {
                let actions::SensorParams { sensor } = serde_json::from_value(params)?;
                let recipe = demo_sensors()
                    .into_iter()
                    .find(|s| s.id == sensor)
                    .context("unknown sensor")?;
                (
                    "Preview the recipe and verify simulated sensor prerequisites",
                    Change::Bootstrap {
                        sensor: recipe.id,
                        met: recipe.prerequisites_met,
                    },
                    security::bootstrap_preview(&recipe),
                )
            }
            "benchmark.prepare" => {
                let model = params["model"].as_str().unwrap_or("model-next");
                keel::local_file::reject_secrets(model)?;
                (
                    "Check simulated local benchmark tasks (no model calls)",
                    Change::BenchmarkPrepare,
                    json!({"model": model, "model_calls": 0, "checked": 3, "spare": 2, "provenance": "demo_simulated"}),
                )
            }
            "benchmark.run" => {
                let suite_id = params["suite_id"].as_str().unwrap_or("demo-quick");
                let plan_sha256 = params["plan_sha256"].as_str().unwrap_or("");
                ensure!(plan_sha256.len() == 64, "invalid plan_sha256");
                (
                    "Start simulated personal model benchmark",
                    Change::BenchmarkRun,
                    json!({"suite_id": suite_id, "plan_sha256": plan_sha256, "provenance": "demo_simulated"}),
                )
            }
            "experiment.run" => {
                let kind = params["kind"].as_str().context("missing kind")?;
                ensure!(matches!(kind, "experiment" | "benchmark"), "invalid kind");
                let path = params["path"].as_str().context("missing path")?;
                keel::local_file::reject_secrets(path)?;
                ensure!(
                    !path.is_empty() && !path.contains("..") && !path.chars().any(char::is_control),
                    "invalid path"
                );
                let plan_sha256 = sha256(format!("demo-{kind}:{path}").as_bytes());
                let preview = json!({
                    "version": 1,
                    "status": "preview",
                    "execution_authorized": false,
                    "kind": kind,
                    "path": path,
                    "plan_sha256": plan_sha256,
                    "attempts": 6,
                    "max_microdollars_per_attempt": 1000,
                    "max_microdollars": 6000,
                    "order": [
                        {"case": "test-repair", "pair": 1, "arm": "off"},
                        {"case": "test-repair", "pair": 1, "arm": "on"}
                    ]
                });
                let result_card = json!({
                    "id": format!("demo-run-{}", self.next_id),
                    "title": format!("Simulated {kind}: {path}"),
                    "provenance": if kind == "benchmark" { "demo_synthetic" } else { "demo_simulated" },
                    "comparison": if kind == "benchmark" { "configuration" } else { "ablation" },
                    "sample_n": 6,
                    "arm_a": {"label": "Without test-repair", "planned": 3, "accepted": 2, "rate": 0.67, "median_ms": 8400, "median_retries": 2.0},
                    "arm_b": {"label": "With test-repair", "planned": 3, "accepted": 2, "rate": 0.67, "median_ms": 8600, "median_retries": 2.0},
                    "regressions": [],
                    "l0_lines_saved": 12,
                    "pass_rate_delta": 0.0,
                    "retry_delta": 0.0,
                    "suite_path": path,
                    "results_path": "~/.keel/experiments/demo-run-score.json",
                    "can_propose": true,
                    "cli_command": format!("keel {kind} run --{} {path} --dry-run --json", if kind == "benchmark" { "suite" } else { "case" })
                });
                (
                    "Run paired experiment",
                    Change::ExperimentRun(result_card),
                    preview,
                )
            }
            "experiment.propose" => {
                let decision = params["decision"].as_str().context("missing decision")?;
                ensure!(matches!(decision, "retire" | "keep"), "invalid decision");
                let component_id = params["component_id"]
                    .as_str()
                    .context("missing component_id")?;
                let kind = params["kind"].as_str().context("missing kind")?;
                ensure!(matches!(kind, "suite" | "case"), "invalid kind");
                let target_path = params["target_path"]
                    .as_str()
                    .context("missing target_path")?;
                let results_path = params["results_path"]
                    .as_str()
                    .context("missing results_path")?;
                for text in [component_id, target_path, results_path] {
                    keel::local_file::reject_secrets(text)?;
                    ensure!(!text.is_empty() && !text.contains(".."), "invalid text");
                }
                let l0_lines_saved = params["l0_lines_saved"].as_u64().unwrap_or(12);
                let proposal_id = sha256(format!("demo-prop:{decision}:{component_id}").as_bytes());
                let proposal = json!({
                    "id": proposal_id,
                    "proposal_hash": proposal_id,
                    "origin": "benchmark",
                    "risk_tier": "review",
                    "status": "pending",
                    "decision": decision,
                    "case": component_id,
                    "summary": format!("{} {component_id} ({l0_lines_saved} startup lines saved)", if decision == "retire" { "Retire" } else { "Keep" }),
                    "affected_items": [component_id],
                    "l0_lines_saved": l0_lines_saved,
                });
                (
                    "Propose skill update",
                    Change::ExperimentPropose(proposal.clone()),
                    json!({"status": "preview", "id": proposal_id, "proposal": proposal}),
                )
            }
            "mcp.proposal_decide" => {
                let proposal_id = params["proposal_id"]
                    .as_str()
                    .context("missing proposal_id")?;
                let approve = params["approve"].as_bool().context("missing approve")?;
                let found = self
                    .pending_mcp_proposals()
                    .into_iter()
                    .find(|item| item["proposal_id"].as_str() == Some(proposal_id))
                    .context("pending MCP proposal not found")?;
                (
                    "Review MCP proposal",
                    Change::McpProposalDecide {
                        proposal_id: proposal_id.to_owned(),
                        approve,
                    },
                    json!({"proposal": found, "approve": approve, "auto_applied": false}),
                )
            }
            _ => bail!("unsupported demo action"),
        };
        let digest = sha256(&serde_json::to_vec(&(id, &preview))?);
        let plan_id = format!("demo-{:04}", self.next_id);
        self.next_id += 1;
        if self.plans.len() == MAX_PLANS {
            self.plans.pop_front();
        }
        self.plans.push_back(Pending {
            id: plan_id.clone(),
            action: id.into(),
            summary,
            change,
        });
        let (tier, confirm_label) = actions::action_meta(id);
        Ok(
            json!({"plan_id":plan_id,"action_id":id,"tier":tier,"confirm_label":confirm_label,"requires_confirm":true,"summary":summary,
            "preview":preview,"preview_digest":digest,"command_preview":format!("Simulate {id}"),
            "affected_paths":[],"blast_radius":"Only this demo session changes","expires_utc":"2026-12-16T08:05:00Z"}),
        )
    }

    pub fn confirm(&mut self, id: &str) -> Option<Value> {
        let index = self.plans.iter().position(|p| p.id == id)?;
        let plan = self.plans.remove(index)?;
        let mut status = "succeeded";
        let mut output = "Completed in memory. No files changed.";
        match plan.change {
            Change::None => {}
            Change::Clean => self.cleaned = true,
            Change::Watchdog(request) => {
                self.watchdog = request;
                self.plans
                    .retain(|p| !matches!(p.change, Change::Watchdog(_)));
            }
            Change::Bootstrap { sensor, met } => {
                if met {
                    self.verified_sensors.insert(sensor);
                    output = "Simulated prerequisite check passed. No software installed.";
                } else {
                    status = "failed";
                    output = "Missing sensor prerequisites in the demo.";
                }
            }
            Change::Pin(trace) => {
                self.pinned.insert(trace);
            }
            Change::Setup(config) => {
                self.config = *config;
                if self.pack_root.is_none() {
                    self.pack.effective_kit_root = self
                        .config
                        .fleet
                        .method
                        .as_ref()
                        .and_then(|m| m.kit_root.clone());
                }
                self.plans
                    .retain(|p| !matches!(p.change, Change::Setup(_) | Change::Pack(..)));
            }
            Change::Pack(pack, root) => {
                self.pack = pack;
                self.pack_root = root;
                self.plans.retain(|p| !matches!(p.change, Change::Pack(..)));
            }
            Change::ExperimentRun(card) => {
                self.experiments.push(card);
                output = "Simulated paired experiment completed in demo session.";
            }
            Change::BenchmarkPrepare => {
                self.benchmark_prepared = true;
                self.benchmark_mode.set("before");
                self.benchmark_step.set(0);
                output = "Simulated task check complete: 3 ready, 2 spare. No model calls made.";
            }
            Change::BenchmarkRun => {
                self.benchmark_mode.set("running");
                self.benchmark_step.set(0);
                output = "Simulated benchmark started in demo session.";
            }
            Change::ExperimentPropose(proposal) => {
                if !self
                    .method_proposals
                    .iter()
                    .any(|p| p["id"] == proposal["id"])
                {
                    self.method_proposals.push(proposal);
                }
                output = "Recorded pending proposal in demo session without modifying skills.";
            }
            Change::McpProposalDecide {
                proposal_id,
                approve,
            } => {
                for item in &mut self.mcp_proposals {
                    if item["proposal_id"].as_str() == Some(proposal_id.as_str()) {
                        item["status"] = json!(if approve { "approved" } else { "dismissed" });
                    }
                }
                output = if approve {
                    "Approved MCP proposal in demo session without auto-applying."
                } else {
                    "Dismissed MCP proposal in demo session."
                };
            }
        }
        let receipt = json!({"receipt_id":format!("receipt-{id}"),"plan_id":id,"action_id":plan.action,
            "status":status,"summary":plan.summary,"job_id":null,"created_utc":NOW,
            "output_preview":output});
        self.record_receipt(&receipt);
        Some(receipt)
    }

    fn record_receipt(&mut self, receipt: &Value) {
        if self.receipts.len() == MAX_RECEIPTS {
            self.receipts.pop_back();
        }
        self.receipts.push_front(receipt.clone());
    }
}

fn connection(id: &str) -> &'static str {
    if id == "macbook-pro" { "local" } else { "ssh" }
}

fn drifted(versions: &[&str; HOSTS.len()]) -> bool {
    versions.iter().any(|v| *v != versions[0])
}

fn catalog() -> Value {
    let mut catalog = actions::catalog();
    if let Some(entries) = catalog.as_array_mut() {
        entries.retain(|a| {
            matches!(
                a["action_id"].as_str(),
                Some(
                    "inspect.clean"
                        | "inspect.clean_preview"
                        | "housekeep.safe_reclaim"
                        | "retro.pin_trace"
                        | "setup.tracing"
                        | "setup.schedules"
                        | "setup.method_root"
                        | "setup.method_pack"
                        | "security.scan"
                        | "security.watchdog"
                        | "security.bootstrap"
                        | "experiment.run"
                        | "experiment.propose"
                        | "mcp.proposal_decide"
                )
            )
        });
        entries.push(json!({"action_id":"setup.method","summary":"Configure the demo Method kit","schema":{"type":"object"}}));
    }
    catalog
}

fn adapters() -> Value {
    json!([{"slot":"session_backend","layer":"runtime","choice":"terminal","status":"configured",
        "live_status":"ready","description":"Watch active workers","detail":"Five connected sessions",
        "safety_invariant":"Read-only access to recorded activity"}])
}

fn watchdog_path() -> String {
    format!("~/Library/LaunchAgents/{}", security::PLIST)
}

fn demo_sensors() -> Vec<security::SecuritySensorRecipe> {
    // Brew meets the Lynis prerequisite without installing the sensor.
    security::sensor_recipes(|name| matches!(name, "osqueryi" | "mcp-scan" | "lulu" | "brew"))
}

impl DemoState {
    fn security(&self) -> Value {
        let sensors: Vec<_> = demo_sensors()
            .into_iter()
            .map(|sensor| {
                let mut row = json!(sensor);
                if self.verified_sensors.contains(sensor.id) {
                    row["verified_utc"] = json!(NOW);
                }
                row
            })
            .collect();
        json!({"status":"ok","posture":{"grade":"clean","hostnames_leaked":0,"paths_leaked":0,
            "secrets_leaked":0,"open_findings":0,"high_count":0,"medium_count":0,"low_count":0,"scanned_utc":NOW},
            "findings":[],"watchdog":{"installed":self.watchdog.enable,"platform":"launchd",
            "interval_seconds":self.watchdog.interval_seconds,"unit_path":watchdog_path(),
            "last_run_utc":"2026-12-16T07:55:00Z"},"sensors":sensors})
    }
}

fn network() -> Value {
    let hosts = HOSTS.map(|id|{
        let mut sample = json!({"timestamp":EPOCH,"route_kind":"direct","direct":2,"active_peers":2,
            "relay":0,"tailnet_running":true,"mapping_varies":false,"stun_ipv4":true,"stun_ipv6":true,
            "mtu":1400,"rtt_ms":if id=="linux-box" {14} else {4},"ssh":"agentless",
            "rx_bps":2125000,"tx_bps":875000,"tail_rx_bps":1250000,"tail_tx_bps":375000,"load_1m":1.6});
        let mut counts = json!({});
        for check in ["gateway","gateway_mtu","ipv4","ipv6","dns","https4","https6","udp"] {
            sample[check]=json!(true);
            counts[check]=json!({"ok":1440,"failed":0,"unknown":0});
        }
        let recent:Vec<_> = (0..30).rev().map(|i|{
            let mut row=sample.clone();
            row["timestamp"]=json!(EPOCH-i*60);
            row
        }).collect();
        json!({"id":id,"connection":connection(id),"status":"available",
            "data":{"latest":sample,"recent":recent,"counts_24h":counts,"samples_24h":1440}})
    });
    json!({"hosts":hosts,"mesh":{"direct":3,"total":3,"transport":"tailscale","ssh":"agentless"}})
}

fn workers() -> [Value; 5] {
    [
        ("macbook-pro",1101,"claude","keel","Setup Hub backend validation","Editing setup tests","edit",21,"working"),
        ("macbook-pro",1102,"codex","gateway","API gateway rate-limit patch","Running integration tests","test",43,"waiting"),
        ("mac-mini",2101,"antigravity","keel","Worker activity timeline","Editing the timeline","edit",18,"starting"),
        ("linux-box",3101,"codex","keel",LOOP_TITLE,"Running cargo test · same test failing after 3 retries","cargo test",64,"needs_captain"),
        ("linux-box",3102,"kiro","gateway","Review request quotas","Thinking through edge cases","review",12,"recovering"),
    ].map(|(host,pid,harness,project,summary,action,tool,cpu,lifecycle)|json!({
        "id":format!("{host}:{pid}"),"host":host,"pid":pid,"harness":harness,"project":project,
        "session_id":format!("session-{pid}"),"summary":summary,"state":"working","lifecycle":lifecycle,
        "current_action":action,"last_tool":tool,"cpu_percent":cpu,"rss_mb":420+cpu*8,
        "worktree":format!("~/workspace/{project}"),"branch":format!("feat/{project}-{pid}"),
        "elapsed":format!("{}m",pid%10+3)
    }))
}

fn confirmations<'a>(
    state: &'a DemoState,
    worker: &'a Value,
) -> impl Iterator<Item = &'static str> + 'a {
    state
        .control_history
        .iter()
        .filter(|(id, _)| worker["id"] == *id)
        .map(|(_, text)| *text)
}

fn events(state: &DemoState, worker: &Value) -> Vec<Value> {
    let mut rows = vec![
        json!({"timestamp":"07:56:10","kind":"user","label":"Request","preview":worker["summary"]}),
        json!({"timestamp":"07:57:42","kind":"output","label":"Assistant","preview":"I found the relevant checks and added a regression case."}),
        json!({"timestamp":"07:59:51","kind":"tool","label":worker["last_tool"],"preview":worker["current_action"]}),
    ];
    rows.extend(confirmations(state, worker).map(|text| {
        json!({
            "timestamp":"08:00:00","kind":"status","label":"Operator","preview":text
        })
    }));
    rows
}

fn activity(state: &DemoState, params: &BTreeMap<String, String>) -> Option<Value> {
    let worker = if params.is_empty() {
        workers().into_iter().find(|w| w["id"] == LOOP_WORKER)?
    } else {
        let host = params.get("host")?;
        let pid = params.get("pid")?.parse::<u32>().ok()?;
        workers()
            .into_iter()
            .find(|w| w["host"] == *host && w["pid"] == pid)?
    };
    let controlled = state
        .controlled_workers
        .contains_key(worker["id"].as_str()?);
    let current = if controlled {
        "Operator lease active"
    } else {
        worker["current_action"].as_str()?
    };
    let lifecycle = if controlled {
        "needs_captain"
    } else {
        worker["lifecycle"].as_str().unwrap_or("unknown")
    };
    Some(
        json!({"status":"ok","host":worker["host"],"pid":worker["pid"],"harness":worker["harness"],
        "lifecycle":lifecycle,"project":worker["project"],
        "events":events(state,&worker),"current_action":current,"truncated":false}),
    )
}

fn turns(state: &DemoState, worker: &Value) -> Vec<sessions::Turn> {
    let field = |name: &str| worker[name].as_str().unwrap_or_default();
    let mut turns: Vec<_> = [
        ("07:56:10", "user", field("summary")),
        (
            "07:56:25",
            "assistant",
            "I'll check the current behavior and the project tests.",
        ),
        ("07:56:42", "tool", field("worktree")),
        (
            "07:57:04",
            "assistant",
            "The existing checks cover the main path.",
        ),
        ("07:57:21", "user", "Please cover the boundary case too."),
        (
            "07:57:42",
            "assistant",
            "I found the relevant checks and added a regression case.",
        ),
        ("07:59:40", "assistant", field("current_action")),
        ("07:59:51", "tool", field("last_tool")),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (time, role, text))| sessions::Turn {
        index,
        role: role.into(),
        timestamp_utc: Some(format!("2026-12-16T{time}Z")),
        text: text.into(),
    })
    .collect();
    for text in confirmations(state, worker) {
        turns.push(sessions::Turn {
            index: turns.len(),
            role: "user".into(),
            timestamp_utc: Some(NOW.into()),
            text: text.into(),
        });
    }
    turns
}

fn sessions(state: &DemoState) -> Value {
    let recent = workers().map(|w| {
        let turns = turns(state, &w);
        json!({"session_id":w["session_id"],"harness":w["harness"],"turn_count":turns.len(),
            "updated_utc":turns.last().and_then(|t| t.timestamp_utc.as_ref()),"preview":w["summary"],"project":w["project"]})
    });
    let mut counts = json!({});
    for harness in HARNESSES {
        counts[harness] = json!({"count":recent.iter().filter(|w|w["harness"]==harness).count(),
            "newest_utc":recent.iter().find(|w|w["harness"]==harness).map(|w| &w["updated_utc"])});
    }
    json!({"total_sessions":recent.len(),"by_harness":counts,"recent":recent})
}

fn number(params: &BTreeMap<String, String>, key: &str, default: usize) -> Option<usize> {
    params.get(key).map_or(Some(default), |v| v.parse().ok())
}

fn search(state: &DemoState, params: &BTreeMap<String, String>) -> Option<Value> {
    let query = params.get("q")?.trim().to_lowercase();
    let limit = number(params, "limit", 10)?;
    if query.is_empty() || !(1..=25).contains(&limit) {
        return None;
    }
    let mut hits = Vec::new();
    for worker in workers() {
        if params
            .get("harness")
            .is_some_and(|h| worker["harness"] != *h)
        {
            continue;
        }
        for turn in turns(state, &worker) {
            if turn.text.to_lowercase().contains(&query) {
                hits.push(
                    json!({"session_id":worker["session_id"],"harness":worker["harness"],
                    "turn_index":turn.index,"role":turn.role,"timestamp_utc":turn.timestamp_utc,
                    "snippet":turn.text,"score":1.0}),
                );
                if hits.len() == limit {
                    return Some(json!({"hits":hits}));
                }
            }
        }
    }
    Some(json!({"hits":hits}))
}

fn transcript(
    state: &DemoState,
    worker: &Value,
    params: &BTreeMap<String, String>,
) -> Option<Value> {
    let turns = turns(state, worker);
    let total = turns.len();
    let from = number(params, "from", 0)?;
    let to = number(params, "to", total)?.min(total);
    let page = turns.get(from..to)?;
    Some(
        json!({"status":"ok","id":worker["session_id"],"session_id":worker["session_id"],
        "turns":page,"from":from,"to":to,"total_turns":total,"truncated":false}),
    )
}

fn providers() -> Vec<Value> {
    HARNESSES
        .into_iter()
        .zip([82, 71, 93, 68])
        .map(|(provider, remaining)| {
            json!({
                "provider":provider,"status":"ok","remaining_percent":remaining,
                "windows":[{"label":"Session","remaining_percent":remaining}]
            })
        })
        .collect()
}

fn accounts() -> Value {
    let profiles:Vec<_> = HOSTS.into_iter().flat_map(|host|providers().into_iter().map(move |p|json!({
        "id":p["provider"],"label":p["provider"],"host":host,"harness":p["provider"],
        "auth_state":"signed_in","exists":true,"trace_aligned":true,"needs_attention":false,
        "remaining_percent":p["remaining_percent"],"windows":p["windows"],"rules_md_count":4,"instruction_bytes":2180
    }))).collect();
    json!({"hosts":HOSTS.map(|host|json!({"host":host,"reachable":true})),
        "profiles":profiles,"summary":{"total_checks":profiles.len(),"signed_in":profiles.len(),"needs_attention":0}})
}

fn projects() -> Value {
    let sections = [
        "README.md",
        "vision-and-scope.md",
        "architecture.md",
        "repositories.md",
        "glossary.md",
        "adr",
        "roadmap.md",
        "playbooks.md",
        "runbooks",
        "CHANGELOG.md",
    ]
    .map(|section| json!({"section":section,"present":true}));
    let rows = [
        ("method-hub", "Markdown", "context_hub", "main", 1, false, 99, 64, true, 0),
        ("keel", "Rust", "member_repo", "feat/security", 3, true, 96, 54, true, 0),
        ("gateway", "TypeScript", "member_repo", "feat/rate-limit", 2, false, 93, 48, true, 0),
        ("studio-web", "React", "member_repo", "main", 1, false, 95, 52, true, 0),
    ].map(|(name, stack, kind, branch, worktrees, dirty, score, lines, has_tests, broken)| {
        let repo_identity = format!("git.example.com/acme/{name}");
        let host_repo_states = match name {
            "gateway" => json!({
                "macbook-pro": {"state": "present", "path": "~/workspace/gateway"},
                "mac-mini": {"state": "present", "path": "~/workspace/gateway"},
                "linux-box": {"state": "absent", "clone_path": "/srv/projects/gateway", "root": "/srv/projects"}
            }),
            "studio-web" => json!({
                "macbook-pro": {"state": "present", "path": "~/workspace/studio-web"},
                "mac-mini": {"state": "not_checked", "reason": "scan reached limit"},
                "linux-box": {"state": "present", "path": "/srv/projects/studio-web"}
            }),
            _ => json!({
                "macbook-pro": {"state": "present", "path": format!("~/workspace/{name}")},
                "mac-mini": {"state": "present", "path": format!("~/workspace/{name}")},
                "linux-box": {"state": "present", "path": format!("/srv/projects/{name}")}
            }),
        };
        json!({
        "name":name,"path":format!("~/workspace/{name}"),"kind":kind,"health_score":score,
        "repo_identity":repo_identity,
        "remote_url":format!("https://{repo_identity}.git"),
        "host_repo_states":host_repo_states,
        "delivery":{"branch":branch,"stack":[stack],"worktree_count":worktrees,"dirty":dirty,
            "recent_ci":{"conclusion":"success","name":"Checks"}},
        "context_hub":(kind=="member_repo").then_some("~/workspace/method-hub"),
        "hub_audit":{"sections":if kind=="context_hub" {&sections[..]} else {&[]},
            "missing_sections":[],"placeholder_count":0},
        "catalog":{"kind":if kind=="context_hub" {"hub"} else {"service"},"system":"platform","lifecycle":"production"},
        "stage_0":{"instruction_file":"AGENTS.md","instruction_lines":lines,"under_100_lines":true,
            "has_docs":true,"has_tests":has_tests,"has_ci":true,"has_build":true,"has_lockfile":true,"has_gitignore":true,"broken_doc_links":broken}
    })});
    json!({"projects":rows,"hubs":1})
}

// Feed the same synthetic spans through the live trace summarizer for both views.
struct DemoTrace {
    id: &'static str,
    title: &'static str,
    harness: &'static str,
    project: &'static str,
    skill: &'static str,
    steps: &'static [(&'static str, u64)],
}

const TRACES: [DemoTrace; 5] = [
    DemoTrace {
        id: LOOP,
        title: LOOP_TITLE,
        harness: "codex",
        project: "keel",
        skill: "test-repair",
        steps: &[
            ("edit", 1800),
            ("cargo test", 4140),
            ("edit", 1800),
            ("cargo test", 4140),
            ("edit", 1800),
            ("cargo test", 4320),
        ],
    },
    DemoTrace {
        id: "trace-setup-02",
        title: "Setup Hub backend validation",
        harness: "claude",
        project: "keel",
        skill: "validation",
        steps: &[("Review changes", 4600), ("Verify checks", 4600)],
    },
    DemoTrace {
        id: "trace-api-03",
        title: "API gateway rate-limit patch",
        harness: "kiro",
        project: "gateway",
        skill: "api-review",
        steps: &[("Review changes", 3200), ("Verify checks", 3200)],
    },
    DemoTrace {
        id: "trace-ui-04",
        title: "Worker timeline spacing",
        harness: "antigravity",
        project: "keel",
        skill: "design-review",
        steps: &[("Review changes", 2400), ("Verify checks", 2400)],
    },
    DemoTrace {
        id: "trace-test-05",
        title: "Check request quota boundaries",
        harness: "codex",
        project: "gateway",
        skill: "validation",
        steps: &[("Review changes", 3800), ("Verify checks", 3800)],
    },
];

impl DemoTrace {
    fn story(&self) -> Value {
        let mut start = (EPOCH - 40) * 1000;
        let spans: Vec<_> = self
            .steps
            .iter()
            .map(|&(tool, duration)| {
                let span = json!({"tool":tool,"start_ms":start,"duration_ms":duration,
                "status":if tool=="cargo test" {"ERROR"} else {"OK"}});
                start += duration;
                span
            })
            .collect();
        let model = match self.harness {
            "codex" => "GPT-5",
            "claude" => "Sonnet",
            "antigravity" => "Gemini",
            _ => "Auto",
        };
        let mut story = traces::collapse_trace_story(&json!({"trace_id":self.id,
            "project":self.project,"harness":self.harness,"model":model,"skill":self.skill,
            "state":"OK","spans":spans}));
        if self.id == LOOP {
            story["worker_id"] = json!(LOOP_WORKER);
            story["host"] = json!("linux-box");
            story["milestone"] = json!(LOOP_MILESTONE);
            story["session_id"] = json!("session-3101");
        }
        story["summary_title"] = json!(self.title);
        story["started_utc"] = json!("2026-12-16T07:59:20Z");
        story
    }
}

fn trace_rows() -> [Value; 5] {
    TRACES.map(|trace| {
        let mut row = trace.story();
        if let Some(fields) = row.as_object_mut() {
            fields.remove("steps");
        }
        row
    })
}

fn story(id: &str, backend: &str) -> Option<Value> {
    let mut row = TRACES.iter().find(|trace| trace.id == id)?.story();
    row["status"] = json!("ok");
    row["headline"] = if row["loop_fingerprint"]["kind"] == "alternating_cycle" {
        json!("Three edits hit the same failing test")
    } else {
        row["summary_title"].clone()
    };
    row["source_backend"] = json!(backend);
    Some(row)
}

fn reason(id: &str) -> &'static str {
    if id == LOOP {
        "trace_loop"
    } else {
        "operator_pinned"
    }
}

fn patch_loops_demo() -> Value {
    use keel::patch_loop::*;
    let as_of_ms = parse_rfc3339_ms(NOW).unwrap_or(1_893_456_000_000);
    let mk_edit = |id: &str, task: &str, path: &str, anchor: &str, content: &str, ts: i64| Event {
        event_id: id.to_owned(),
        dedup_id: None,
        task_id: task.to_owned(),
        task_link: TaskLink::Explicit,
        source: EventSource::Transcript,
        observed_at_ms: ts,
        kind: EventKind::Edit {
            repo: "demo-app".to_owned(),
            path: path.to_owned(),
            region_anchor: anchor.to_owned(),
            content_digest: content.to_owned(),
            is_check_file: false,
        },
    };
    let mk_fail = |id: &str, task: &str, check: &str, sig: &str, ts: i64| Event {
        event_id: id.to_owned(),
        dedup_id: None,
        task_id: task.to_owned(),
        task_link: TaskLink::Explicit,
        source: EventSource::Receipt,
        observed_at_ms: ts,
        kind: EventKind::CheckResult {
            check_key: check.to_owned(),
            passed: false,
            failure_signature: Some(sig.to_owned()),
            failure_text: None,
            tree_state: None,
            skipped: false,
        },
    };
    let t0 = as_of_ms - 3_600_000;
    let events = vec![
        mk_edit("ev-1", "task-17", "src/parse/date.rs", "anchor-a", "v1", t0),
        mk_fail(
            "ev-2",
            "task-17",
            "date_roundtrip",
            "sig-date-parse",
            t0 + 10_000,
        ),
        mk_edit(
            "ev-3",
            "task-17",
            "src/parse/date.rs",
            "anchor-a",
            "v2",
            t0 + 20_000,
        ),
        mk_fail(
            "ev-4",
            "task-17",
            "date_roundtrip",
            "sig-date-parse",
            t0 + 30_000,
        ),
        mk_edit(
            "ev-5",
            "task-17",
            "src/parse/date.rs",
            "anchor-a",
            "v1",
            t0 + 40_000,
        ),
        mk_fail(
            "ev-6",
            "task-17",
            "date_roundtrip",
            "sig-date-parse",
            t0 + 50_000,
        ),
        mk_edit(
            "ev-7",
            "task-17",
            "src/parse/date.rs",
            "anchor-a",
            "v2",
            t0 + 60_000,
        ),
        mk_edit("ev-8", "task-22", "src/parse/date.rs", "anchor-b", "a", t0),
        mk_fail(
            "ev-9",
            "task-22",
            "date_roundtrip",
            "sig-date-parse",
            t0 + 10_000,
        ),
        mk_edit(
            "ev-10",
            "task-22",
            "src/parse/date.rs",
            "anchor-b",
            "b",
            t0 + 20_000,
        ),
        mk_fail(
            "ev-11",
            "task-22",
            "date_roundtrip",
            "sig-date-parse",
            t0 + 30_000,
        ),
        mk_edit(
            "ev-12",
            "task-22",
            "src/parse/date.rs",
            "anchor-b",
            "a",
            t0 + 40_000,
        ),
        mk_fail(
            "ev-13",
            "task-22",
            "date_roundtrip",
            "sig-date-parse",
            t0 + 50_000,
        ),
        mk_edit(
            "ev-14",
            "task-22",
            "src/parse/date.rs",
            "anchor-b",
            "b",
            t0 + 60_000,
        ),
    ];
    let commits: Vec<HotspotCommit> = (0..5)
        .map(|i| HotspotCommit {
            commit_id: format!("c{i}"),
            committed_at_ms: as_of_ms - (i + 1) * 86_400_000 / 2,
            is_merge: false,
            files: vec![
                HotspotFileChange {
                    path: "src/parse/date.rs".to_owned(),
                    renamed_from: None,
                    added: 18,
                    deleted: 12,
                    binary: false,
                    vendored: false,
                    generated: false,
                },
                HotspotFileChange {
                    path: "src/parse/format.rs".to_owned(),
                    renamed_from: None,
                    added: 6,
                    deleted: 4,
                    binary: false,
                    vendored: false,
                    generated: false,
                },
            ],
        })
        .collect();
    let report = classify_report(
        &events,
        &CoverageInput::all_observed(),
        &commits,
        &["src/parse/date.rs".to_owned()],
        as_of_ms,
        &PatchLoopConfig::default(),
        b"keel-demo-key",
        &InterventionPolicy::default(),
    );
    let mut val = json!(report);
    val["provenance"] = json!("demo_simulated");
    val
}

fn context_hub_demo() -> Value {
    json!({
        "hubs": [{
            "project_id": "demo-method-hub",
            "name": "method-hub",
            "hub_repo": "https://git.example.invalid/org/method-hub.git",
            "approved_revision": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
            "lifecycle": "active",
            "context_health": "valid",
            "members": {
                "keel": {"repo": "https://git.example.invalid/org/keel.git"},
                "gateway": {"repo": "https://git.example.invalid/org/gateway.git"}
            },
            "suggested_members": {},
            "document_scope": [
                {"role": "overview", "path": "context.md"},
                {"role": "decisions", "path": "adr"},
                {"role": "specs", "path": "docs/specs"}
            ],
            "access": null,
            "eligibility": {"reads": true, "sync": true}
        }],
        "links": [],
        "pending_plans": [],
        "provenance": "demo_simulated"
    })
}

fn on_demand_context_demo() -> Value {
    use keel::on_demand_context::*;
    let core = check_core_budget(
        &[
            CoreSection {
                id: "core-00-safety".into(),
                label: "safety-and-verification".into(),
                content: (0..18)
                    .map(|i| format!("Safety rule {i}: verify before claiming done."))
                    .collect::<Vec<_>>()
                    .join("\n"),
                is_mandatory_control: true,
                imported_from: None,
            },
            CoreSection {
                id: "core-01-routing".into(),
                label: "routing-table".into(),
                content: (0..14)
                    .map(|i| format!("Route {i}: lookup decisions on demand via Spec 56 pin."))
                    .collect::<Vec<_>>()
                    .join("\n"),
                is_mandatory_control: false,
                imported_from: Some("imported".into()),
            },
        ],
        &CoreBudgetConfig {
            required_controls: vec!["safety-and-verification".into()],
            ..CoreBudgetConfig::default()
        },
    );
    let prefix = render_ordered_prompt(
        &[
            PromptSegment {
                kind: PromptSegmentKind::ToolDefinitions,
                id: "tools".into(),
                content: "tool_lookup, tool_read, tool_edit, tool_check\n".repeat(12),
            },
            PromptSegment {
                kind: PromptSegmentKind::CoreRules,
                id: "core".into(),
                content: "Keep core minimal and byte-stable.\n".repeat(20),
            },
            PromptSegment {
                kind: PromptSegmentKind::TaskText,
                id: "task".into(),
                content: "Task: update retry backoff in queue handler.\n".repeat(8),
            },
            PromptSegment {
                kind: PromptSegmentKind::OnDemandLookup,
                id: "lookup".into(),
                content: "Bounded Spec 56 excerpt: exponential backoff cap 30s.\n".repeat(6),
            },
        ],
        &[],
    );
    let context_report = build_context_report(&ContextTraceInput {
        trace_id: "demo-on-demand-01".into(),
        source: Some("demo_seed".into()),
        instruction_bytes_loaded: Some(core.total_bytes),
        loaded_section_ids: vec!["core-00-safety".into(), "core-01-routing".into()],
        declared_cache_ttl_seconds: Some(300),
        verified_tasks: 2,
        total_cost_microdollars: Some(420_000),
        turns: vec![
            ContextTurn {
                turn_id: "t1".into(),
                usage: UsageInput {
                    uncached_input: Some(1_800),
                    cache_read: Some(0),
                    cache_write: Some(2_400),
                    reported_input_total: None,
                    includes_cache_in_total: Some(false),
                },
                prefix_digest: Some(prefix.prefix_digest.clone()),
                reads: vec![FileReadRecord {
                    path: "src/queue.rs".into(),
                    content_digest: "abc123".into(),
                    range_start: Some(0),
                    range_end: Some(120),
                }],
                compaction_after: false,
                has_edit_or_check: false,
                inline_output_bytes: vec![2_048],
                idle_gap_seconds: Some(30),
                observed_section_ids: vec!["core-01-routing".into()],
            },
            ContextTurn {
                turn_id: "t2".into(),
                usage: UsageInput {
                    uncached_input: Some(600),
                    cache_read: Some(3_900),
                    cache_write: Some(0),
                    reported_input_total: None,
                    includes_cache_in_total: Some(false),
                },
                prefix_digest: Some(prefix.prefix_digest.clone()),
                reads: vec![FileReadRecord {
                    path: "src/queue.rs".into(),
                    content_digest: "abc123".into(),
                    range_start: Some(0),
                    range_end: Some(120),
                }],
                compaction_after: false,
                has_edit_or_check: true,
                inline_output_bytes: vec![20_480],
                idle_gap_seconds: Some(45),
                observed_section_ids: vec!["core-00-safety".into()],
            },
        ],
    });
    json!({
        "schema": SUMMARY_SCHEMA,
        "status": "available",
        "provenance": "demo_simulated",
        "retrieval_contract": "spec56_pinned_snapshot_receipt_0o600",
        "budgets": {
            "core_max_lines": CORE_MAX_LINES,
            "core_max_bytes": CORE_MAX_BYTES,
            "core_max_estimated_tokens": CORE_MAX_ESTIMATED_TOKENS,
            "scoped_rule_max_estimated_tokens": SCOPED_RULE_MAX_ESTIMATED_TOKENS,
            "lookup_default_max_tokens": LOOKUP_DEFAULT_MAX_TOKENS,
            "lookup_hard_max_tokens": LOOKUP_HARD_MAX_TOKENS,
            "read_default_max_tokens": READ_DEFAULT_MAX_TOKENS,
            "read_hard_max_tokens": READ_HARD_MAX_TOKENS,
            "task_default_max_tokens": TASK_DEFAULT_MAX_TOKENS,
            "large_output_threshold_bytes": LARGE_OUTPUT_THRESHOLD_BYTES,
        },
        "reports": [{
            "trace_id": context_report.trace_id,
            "core_budget": {
                "total_lines": core.total_lines,
                "max_lines": core.max_lines,
                "total_bytes": core.total_bytes,
                "max_bytes": core.max_bytes,
                "estimated_tokens": core.estimated_tokens,
                "passed": core.passed,
                "volatile_findings": core.volatile_findings.len(),
            },
            "prefix": {
                "renderer_version": prefix.renderer_version,
                "prefix_bytes": prefix.prefix_bytes,
                "variable_bytes": prefix.variable_bytes,
                "cacheable_prefix_ratio": prefix.cacheable_prefix_ratio,
                "prefix_digest": &prefix.prefix_digest[..16],
                "volatile_findings": prefix.volatile_findings.len(),
            },
            "retrieval": {
                "answered": 3,
                "abstained": 1,
                "denied": 0,
                "receipt_mode": "0o600",
            },
            "context_report": context_report,
            "evaluation": {
                "verdict": "insufficient_evidence",
                "proposal_eligible": false,
                "tasks_observed": 2,
                "min_tasks_required": EVAL_MIN_TASKS,
            },
        }],
        "limitations": [
            "Token estimates use ceil(UTF-8 bytes / 4) and are labelled estimated.",
            "Lookup and read reuse Spec 56 pinned snapshots, grants and 0o600 receipts.",
            "Savings count only beside verified success in a paired evaluation."
        ],
    })
}

fn retro(pinned: &BTreeSet<String>) -> Value {
    let mut findings = Vec::new();
    for row in &TRACES {
        let id = row.id;
        if id == LOOP && !pinned.contains(id) {
            continue;
        }
        let tier = if id == LOOP || id == "trace-ui-04" {
            "skill_edit"
        } else {
            "code_guard"
        };
        findings.push(
            json!({"id":format!("eval-{id}"),"trace_id":id,"reason":reason(id),
            "skill":row.skill,"project":row.project,"harness":row.harness,
            "suggested_remediation_tier":tier}),
        );
    }
    let total = findings.len();
    let tiers = json!({"code_guard":3,"skill_edit":total-3});
    let resolvable_trace_ids: Vec<&str> = findings
        .iter()
        .filter_map(|row| row["trace_id"].as_str())
        .collect();
    json!({"status":"ok","generated_utc":NOW,"provenance":"demo_simulated",
        "resolvable_trace_ids":resolvable_trace_ids,
        "ratchet":{"total_findings":total,"code_guard_pct":300/total,
        "tiers":tiers,"proposals":[],"projects_seen":2,"recent_session_count":5},
        "eval":{"total_cases":total,"verified_fixes":3,"open_findings":total-3,"by_category":tiers,"pass_rate_pct":300/total},
        "findings_recent":findings,"skill_attributions":[{"skill":"test-repair","status":"review_needed",
            "friction_ratio":2.4,"top_loop_tools":["edit","cargo test"],"attributed_trace_ids":[LOOP],
            "resolvable_trace_ids":[LOOP],"remediation_tier":"skill_edit"}]})
}

const SKILLS: [(&str, &str); 4] = [
    ("test-repair", "Diagnose a failing test before retrying"),
    ("validation", "Check changes against the project gate"),
    ("api-review", "Review API behavior and compatibility"),
    ("design-review", "Review interface hierarchy and contrast"),
];

fn seed_pack() -> method_pack::Pack {
    let mut pack = method_pack::Pack::empty();
    let mut add = |index: usize, slug: &str, name: &str, summary: &str, lines, selected| {
        let category = &mut pack.categories[index];
        category.assets.push(method_pack::Asset {
            id: format!("{}-{slug}", category.id),
            name: name.into(),
            summary: summary.into(),
            l0_lines: lines,
            installed: true,
            selected,
        });
    };
    add(
        0,
        "core",
        "Engineering core",
        "Shared startup instructions",
        32,
        true,
    );
    add(
        0,
        "testing",
        "Testing",
        "Boundary cases and regression tests",
        6,
        true,
    );
    for (name, summary) in SKILLS {
        add(1, name, name, summary, 1, true);
    }
    add(
        2,
        "delivery",
        "Delivery",
        "Plan, review and verify a change",
        4,
        true,
    );
    add(
        3,
        "quiet-craft",
        "Quiet Craft",
        "Interface design guidelines",
        4,
        true,
    );
    add(
        4,
        "ci",
        "CI gate",
        "Run project checks before committing",
        4,
        true,
    );
    add(
        4,
        "format",
        "Formatting",
        "Check formatting after edits",
        2,
        false,
    );
    pack.estimate();
    pack
}

fn method(pack: &method_pack::Pack) -> Value {
    let skills = SKILLS.map(|(name,description)|{
        let review = name=="test-repair";
        let state = if review {"review_needed"} else {"active"};
        json!({"name":name,"description":description,"scope":"global","origin":"kit","sources":HARNESSES,"harnesses":HARNESSES,
            "health_status":state,"coverage_status":state,"invocations_7d":9,"invocations_30d":32,
            "invocations_total":48,"friction_count":if review {6} else {0},"last_invoked_utc":NOW,"triggers":["review"]})
    });
    let lines = pack.estimated_l0_lines;
    json!({"pak_configured":true,"pack":pack,"skills":skills,
        "core":{"lines":32,"bytes":1480,"headings":["Project context","Verification"]},
        "instructions":HARNESSES.map(|h|json!({"harness":h,"present":true,"template":"AGENTS.md",
            "path":"~/workspace/method-kit/AGENTS.md","lines":lines,"bytes":lines*46,"sync_status":"synced",
            "has_managed_markers":true,"headings":["Engineering rules","Skill index"]})),
        "rules":[{"name":"testing","globs":["tests/**"],"harnesses":HARNESSES,"summary":"Test behavior at boundaries"}],
        "hooks":[{"stage":"Stop","role":"guard","name":"ci","wired_harnesses":HARNESSES,"command":"cargo test"}],
        "playbooks":[{"name":"Delivery","description":"Verify a change"}],"packs":[{"name":"Quiet Craft","description":"Interface design"}],
        "subagents":[],"harness_profiles":[],"trigger_count":4,"mapped_skills":SKILLS.map(|(id,_)|id),
        "telemetry_sources":HARNESSES,"telemetry_coverage":{"summary":"3/3 hosts sampled; 48 sessions scanned (simulated demo)","is_partial":false,
            "hosts_sampled":3,"hosts_total":3,"hosts_missing":[],"sessions_scanned":48,"window_days":30,"stale_hosts":[],"incomplete_hosts":[]}})
}

fn seed_mcp_proposals() -> Vec<Value> {
    vec![
        json!({
            "proposal_id": "1111111111111111111111111111111111111111111111111111111111111111",
            "digest": "1111111111111111111111111111111111111111111111111111111111111111",
            "tool": "keel_propose_decision",
            "queue": "decisions",
            "status": "pending_review",
            "auto_applied": false,
            "action_id": "mcp.proposal_decide",
            "category": "fleet_health",
            "title": "Pin retry budget on linux-box worker pool",
            "summary": "Recent traces show 3 retries on test-repair without new file reads.",
            "host": "linux-box",
            "project": "keel",
            "action_hint": "Review retry loop trace and decide whether to keep or retire the skill",
            "evidence_refs": ["trace-loop-01"]
        }),
        json!({
            "proposal_id": "2222222222222222222222222222222222222222222222222222222222222222",
            "digest": "2222222222222222222222222222222222222222222222222222222222222222",
            "tool": "keel_propose_method_update",
            "queue": "method_proposals",
            "status": "pending_review",
            "auto_applied": false,
            "action_id": "mcp.proposal_decide",
            "kind": "skill_retire",
            "target": "test-repair",
            "rationale": "Paired ablation showed zero pass-rate lift while saving 12 L0 startup lines.",
            "suite": "examples/benchmarks/suite.json",
            "max_microdollars_per_attempt": 1000
        }),
    ]
}

fn seed_benchmark_verdicts() -> Vec<Value> {
    let hold_tasks = json!([
        {
            "id": "sample-api-timeout",
            "title": "Allow overhead in session ensure timeout",
            "repo": "sample-api",
            "source": "repo_history",
            "test_kind": "pytest",
            "baseline": "passed",
            "challenger": "passed"
        },
        {
            "id": "sample-kit-nudge",
            "title": "Skip refresh nudge in validation worktrees",
            "repo": "sample-kit",
            "source": "repo_history",
            "test_kind": "python_unittest",
            "baseline": "passed",
            "challenger": "failed"
        },
        {
            "id": "sample-tools-cwd",
            "title": "Run cache cleanup commands from home directory",
            "repo": "sample-tools",
            "source": "repo_history",
            "test_kind": "python_unittest",
            "baseline": "passed",
            "challenger": "passed"
        }
    ]);
    vec![
        json!({
            "id": "demo-hold-quick",
            "profile": "quick",
            "rules_version": keel::benchmark::verdict::RULES_VERSION,
            "provenance": "demo_simulated",
            "comparison": "model",
            "baseline": "model-current",
            "challenger": "model-next",
            "harness": "claude",
            "enforces_cost_cap": true,
            "cost_limit_mode": "enforced",
            "plan_sha256": sha256(b"demo-hold-quick-plan"),
            "verdict": "hold",
            "reason": "more_lost_than_won",
            "headline": "Hold your current model",
            "can_propose": false,
            "valid_pairs": 3,
            "informative_tasks": 3,
            "timeouts": 0,
            "cost_cap_stops": 0,
            "refused_commands": 6,
            "total_usd_list_price": 3.76,
            "ceiling_usd": 7.50,
            "elapsed_seconds": 225,
            "deadline_seconds": 450,
            "arms": {
                "baseline": {"label": "model-current", "passed": 3, "planned": 3, "median_seconds": 41, "retries": 4, "tokens": 4564000, "cost_usd": 1.70},
                "challenger": {"label": "model-next", "passed": 2, "planned": 3, "median_seconds": 30, "retries": 7, "tokens": 6780000, "cost_usd": 2.06}
            },
            "tasks": hold_tasks,
            "cli_command": "keel benchmark try model-next --against model-current --demo"
        }),
        json!({
            "id": "demo-promising-quick",
            "profile": "quick",
            "rules_version": keel::benchmark::verdict::RULES_VERSION,
            "provenance": "demo_simulated",
            "comparison": "model",
            "baseline": "model-current",
            "challenger": "model-candidate-b",
            "harness": "claude",
            "enforces_cost_cap": true,
            "cost_limit_mode": "enforced",
            "plan_sha256": sha256(b"demo-promising-quick-plan"),
            "verdict": "inconclusive",
            "reason": "promising",
            "headline": "Promising on your work",
            "can_propose": false,
            "valid_pairs": 3,
            "informative_tasks": 3,
            "timeouts": 0,
            "cost_cap_stops": 0,
            "total_usd_list_price": 3.12,
            "ceiling_usd": 7.50,
            "elapsed_seconds": 178,
            "deadline_seconds": 450,
            "arms": {
                "baseline": {"label": "model-current", "passed": 2, "planned": 3, "median_seconds": 72, "retries": 3, "tokens": 412000, "cost_usd": 1.54},
                "challenger": {"label": "model-candidate-b", "passed": 3, "planned": 3, "median_seconds": 58, "retries": 1, "tokens": 298000, "cost_usd": 1.58}
            },
            "tasks": [
                {"id": "sample-queue", "title": "Fix retry loop in queue worker", "repo": "sample-api", "source": "session", "test_kind": "pytest", "baseline": "failed", "challenger": "passed"},
                {"id": "sample-tokens", "title": "Reject expired session tokens", "repo": "sample-api", "source": "session", "test_kind": "pytest", "baseline": "passed", "challenger": "passed"},
                {"id": "sample-export", "title": "Add pagination to CSV export", "repo": "sample-web", "source": "repo_history", "test_kind": "vitest", "baseline": "passed", "challenger": "passed"}
            ],
            "cli_command": "keel benchmark try model-candidate-b --against model-current --demo"
        }),
        json!({
            "id": "demo-inconclusive-unknown-cost",
            "profile": "quick",
            "rules_version": keel::benchmark::verdict::RULES_VERSION,
            "provenance": "demo_simulated",
            "comparison": "model",
            "baseline": "model-current",
            "challenger": "model-candidate-c",
            "harness": "codex",
            "enforces_cost_cap": false,
            "cost_limit_mode": "Time-limited. This harness does not cap cost.",
            "plan_sha256": sha256(b"demo-inconclusive-quick-plan"),
            "verdict": "inconclusive",
            "reason": "not_enough_evidence",
            "headline": "Not enough evidence",
            "can_propose": false,
            "valid_pairs": 2,
            "informative_tasks": 2,
            "timeouts": 1,
            "cost_cap_stops": 0,
            "total_usd_list_price": Value::Null,
            "ceiling_usd": 7.50,
            "elapsed_seconds": 310,
            "deadline_seconds": 450,
            "arms": {
                "baseline": {"label": "model-current", "passed": 2, "planned": 3, "median_seconds": 66, "retries": 2, "tokens": Value::Null, "cost_usd": Value::Null},
                "challenger": {"label": "model-candidate-c", "passed": 1, "planned": 3, "median_seconds": 84, "retries": 3, "tokens": Value::Null, "cost_usd": Value::Null}
            },
            "tasks": [
                {"id": "sample-cache", "title": "Invalidate stale cache entry on write", "repo": "sample-api", "source": "session", "test_kind": "pytest", "baseline": "passed", "challenger": "timed_out"},
                {"id": "sample-filter", "title": "Handle empty tag filter safely", "repo": "sample-tools", "source": "repo_history", "test_kind": "python_unittest", "baseline": "passed", "challenger": "passed"},
                {"id": "sample-parse", "title": "Reject duplicate query keys", "repo": "sample-api", "source": "repo_history", "test_kind": "pytest", "baseline": "failed", "challenger": "failed"}
            ],
            "cli_command": "keel benchmark try model-candidate-c --harness codex --demo"
        }),
    ]
}

impl DemoState {
    fn benchmarks_payload(&self) -> Value {
        use keel::benchmark::harness::HarnessKind;
        use keel::benchmark::verdict::{Profile, RULES_VERSION};

        let history = seed_benchmark_verdicts();
        let quick = Profile::Quick.limits();
        let thorough = Profile::Thorough.limits();
        let harnesses: Vec<Value> = [HarnessKind::Claude, HarnessKind::Codex]
            .into_iter()
            .map(|h| {
                let caps = h.capabilities();
                json!({
                    "id": h.as_str(),
                    "enforces_cost_cap": caps.enforces_cost_cap,
                    "cost_label": caps.cost_label,
                    "mcp_disabled": caps.mcp_disabled,
                    "no_session_persistence_flag": caps.no_session_persistence_flag,
                    "sign_in_command": caps.sign_in_command,
                })
            })
            .collect();

        // Advance progress strictly one step per status request, never by wall clock.
        if self.benchmark_mode.get() == "running" {
            let next = self.benchmark_step.get().saturating_add(1);
            if next >= 4 {
                self.benchmark_mode.set("after");
                self.benchmark_step.set(0);
            } else {
                self.benchmark_step.set(next);
            }
        }
        let step = self.benchmark_step.get();
        let mode = self.benchmark_mode.get();
        let running_tasks = json!([
            {
                "id": "sample-api-timeout",
                "title": "Allow overhead in session ensure timeout",
                "repo": "sample-api",
                "source": "repo_history",
                "test_kind": "pytest",
                "baseline": if step >= 2 { "passed" } else if step >= 1 { "working" } else { "waiting" },
                "challenger": if step >= 2 { "passed" } else if step >= 1 { "working" } else { "waiting" }
            },
            {
                "id": "sample-kit-nudge",
                "title": "Skip refresh nudge in validation worktrees",
                "repo": "sample-kit",
                "source": "repo_history",
                "test_kind": "python_unittest",
                "baseline": if step >= 3 { "passed" } else if step >= 2 { "working" } else { "waiting" },
                "challenger": if step >= 3 { "failed" } else if step >= 2 { "working" } else { "waiting" }
            },
            {
                "id": "sample-tools-cwd",
                "title": "Run cache cleanup commands from home directory",
                "repo": "sample-tools",
                "source": "repo_history",
                "test_kind": "python_unittest",
                "baseline": if step >= 4 { "passed" } else if step >= 3 { "working" } else { "waiting" },
                "challenger": if step >= 4 { "passed" } else if step >= 3 { "working" } else { "waiting" }
            }
        ]);

        json!({
            "version": 1,
            "provenance": "demo_simulated",
            "rules_version": RULES_VERSION,
            "state": mode,
            "prepared": self.benchmark_prepared,
            "suite_id": "demo-quick",
            "plan_sha256": sha256(b"demo-hold-quick-plan"),
            "baseline": "model-current",
            "baseline_share": "62% of your last 30 days",
            "challenger": "model-next",
            "harnesses": harnesses,
            "checked_tasks": history[0]["tasks"],
            "running_tasks": running_tasks,
            "step": step,
            "candidates_total": 5,
            "rejection_reasons": [
                {"reason": "under_specified", "count": 16},
                {"reason": "dependencies_missing", "count": 7},
                {"reason": "too_slow", "count": 3}
            ],
            "limits": {
                "quick": quick,
                "thorough": thorough,
            },
            "active_job": if mode == "running" {
                json!({"job_id": "demo-bench-01", "status": "running", "elapsed_seconds": u64::from(step) * 56})
            } else {
                Value::Null
            },
            "latest": history[0],
            "history": history,
            "read_only": true,
        })
    }
}

fn seed_experiments() -> Vec<Value> {
    vec![json!({
        "id": "checks",
        "title": "Focused checks before retries",
        "provenance": "demo_simulated",
        "sample_n": 20,
        "arm_a": {"label": "Without test-repair", "planned": 20, "accepted": 14, "rate": 0.7, "median_ms": 9200, "median_retries": 2.0},
        "arm_b": {"label": "With test-repair", "planned": 20, "accepted": 18, "rate": 0.9, "median_ms": 6400, "median_retries": 1.0},
        "comparison": "improved",
        "regressions": [],
        "l0_lines_saved": 12,
        "pass_rate_delta": 0.2,
        "retry_delta": -1.0,
        "suite_path": "examples/benchmarks/suite.json",
        "results_path": "~/.keel/experiments/checks-score.json",
        "can_propose": true,
        "cli_command": "keel experiment run --case docs/experiment-case.json --dry-run --json"
    })]
}

fn seed_method_proposals() -> Vec<Value> {
    vec![json!({
        "id": "retry-guard",
        "case": "Retry guard",
        "origin": "benchmark",
        "status": "applied",
        "summary": "Stop repeated test runs after an unchanged failure",
        "affected_items": ["test-repair"]
    })]
}

fn demo_advisor_budget(
    est_in: u32,
    max_out: u32,
    est_max: u64,
    obs_in: u32,
    obs_out: u32,
    obs_cost: u64,
) -> Value {
    json!({
        "provider": "openai",
        "model": "gpt-4.1-mini",
        "endpoint_origin": "https://api.openai.com",
        "max_tokens": 2048,
        "max_cost_microdollars": 50000,
        "estimated_input_tokens": est_in,
        "max_output_tokens": max_out,
        "estimated_max_cost_microdollars": est_max,
        "observed_input_tokens": obs_in,
        "observed_output_tokens": obs_out,
        "observed_cost_microdollars": obs_cost,
        "budget_enforced": true
    })
}

fn method_evidence(
    pack: &method_pack::Pack,
    experiments: &[Value],
    proposals: &[Value],
    mcp_proposals: &[Value],
) -> Value {
    json!({
        "provenance": "demo_simulated",
        "pack": pack,
        "experiments": experiments,
        "proposals": proposals,
        "mcp_proposals": mcp_proposals,
        "effectiveness": {
            "version": 1,
            "status": "ok",
            "attention_tracking_default": "off",
            "min_tasks_per_arm": 5,
            "reports": [{
                "recommendations_enabled": false,
                "baseline": {
                    "cohort_id": "demo-wk-12",
                    "tasks_total": 6,
                    "verified_outcomes": 5,
                    "total_rework": 1,
                    "defect_rate": {"numerator": 0, "denominator": 6, "rate": 0.0},
                    "verified_outcomes_per_human_hour": null,
                    "headline_suppressed_reasons": ["attention_tracking_disabled"],
                    "attention_coverage": {"enabled": false, "tasks_covered": 0, "tasks_total": 6}
                }
            }]
        },
        "benchmark_discovery": {
            "version": 1,
            "status": "ok",
            "advisor_mode": "live_advisor_validated",
            "advisor_budget_enforced": true,
            "reports": [
                {
                    "window_id": "demo-win-1",
                    "source_revision": "demo-rev-1",
                    "advisor_mode": "live_advisor_validated",
                    "coverage": {"state": "complete"},
                    "split_manifest": {
                        "sealed_holdout_ids": ["demo-t-9", "demo-t-10"],
                        "retired_holdout_families": []
                    },
                    "advisor_validation": {
                        "accepted": true,
                        "rejected_reasons": [],
                        "recomputed_affected_count": 4
                    },
                    "advisor_budget": demo_advisor_budget(240, 1808, 28320, 248, 142, 3370),
                    "proposed_comparison": {
                        "pattern_key": "narrow_verify",
                        "status": "advisory_ready",
                        "execution_authorized": false,
                        "auto_schedule": false,
                        "jobs_started": 0
                    }
                },
                {
                    "window_id": "demo-win-2",
                    "source_revision": "demo-rev-2",
                    "advisor_mode": "live_advisor_rejected",
                    "coverage": {"state": "complete"},
                    "split_manifest": {
                        "sealed_holdout_ids": ["demo-t-11"],
                        "retired_holdout_families": [{"family": "demo-fam-old"}]
                    },
                    "advisor_validation": {
                        "accepted": false,
                        "rejected_reasons": ["inflated_or_mismatched_count"],
                        "recomputed_affected_count": 3
                    },
                    "advisor_budget": demo_advisor_budget(210, 1838, 28620, 215, 120, 2875),
                    "proposed_comparison": {
                        "pattern_key": "retry_loop",
                        "status": "advisory_ready",
                        "execution_authorized": false,
                        "auto_schedule": false,
                        "jobs_started": 0
                    }
                }
            ]
        },
    })
}

fn slo() -> Value {
    use keel::slo::{Evaluator, Observation, Outcome};
    let mut evaluator = Evaluator::new(EPOCH);
    for i in 0..48 {
        for outcome in [
            Outcome::Delivery {
                success: true,
                false_completion: false,
                no_progress: false,
            },
            Outcome::Safety {
                policy_compliance: true,
            },
        ] {
            evaluator.observe(Observation {
                unix_seconds: EPOCH - i * 60,
                outcome,
            });
        }
    }
    json!(evaluator.report())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_method_hooks_experiments_and_retro_carry_accurate_role_and_provenance() {
        let pack = seed_pack();
        let method_val = method(&pack);
        assert_eq!(method_val["hooks"][0]["name"], "ci");
        assert_eq!(method_val["hooks"][0]["role"], "guard");
        assert!(
            method_val["telemetry_coverage"]["summary"]
                .as_str()
                .unwrap()
                .contains("simulated demo")
        );

        let exps = seed_experiments();
        assert_eq!(exps[0]["provenance"], "demo_simulated");
        assert_ne!(exps[0]["provenance"], "ablation");

        let evidence = method_evidence(&pack, &exps, &[], &[]);
        assert_eq!(evidence["provenance"], "demo_simulated");
        assert!(!evidence["status"].is_string());

        let retro_val = retro(&BTreeSet::new());
        assert_eq!(retro_val["generated_utc"], NOW);
        assert_eq!(retro_val["provenance"], "demo_simulated");
        assert!(retro_val["resolvable_trace_ids"].is_array());
        assert!(
            !retro_val["resolvable_trace_ids"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}
