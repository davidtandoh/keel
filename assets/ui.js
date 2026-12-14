"use strict";

// Data, words and panels for the workshop console. stage.js owns geometry and
// motion. Every label on screen comes from an /api/* response or from the
// fixed vocabulary below, and every node is built with textContent.

const byId = (id) => document.getElementById(id);
const GIB = 1024 ** 3;
const MIB = 1024 ** 2;
const gib = (bytes) => bytes == null ? "Unavailable" : `${(bytes / GIB).toFixed(1)} GiB`;
const storage = (bytes) => bytes >= GIB ? gib(bytes)
  : bytes >= MIB ? `${(bytes / MIB).toFixed(1)} MiB` : `${bytes.toLocaleString()} B`;
const plural = (count, word) => `${count} ${word}${count === 1 ? "" : "s"}`;
const words = (text) => text.replaceAll("_", " ");
const short = (text, limit = 26) => text.length > limit ? `${text.slice(0, limit - 1)}…` : text;
const roleNames = {control_plane: "Control Plane", trace_store: "Trace Store", trace_exporter: "Trace Exporter"};
const layerNames = {delivery: "Delivery", knowledge: "Knowledge", visibility: "Visibility", guardrails: "Guardrails", runtime: "Runtime"};
const componentNames = {
  glass: "Glass", knowledge: "Knowledge", tracing: "Tracing", schedules: "Schedules", fleet: "Fleet",
  governor: "Governor", secrets: "Secrets", front_door: "Front Door", voice: "Voice", previews: "Previews"
};
const harnessNames = {
  claude: "Claude", codex: "Codex", gemini: "Gemini", kiro: "Kiro", "kiro-cli": "Kiro", agy: "Antigravity", antigravity: "Antigravity"
};
const HARNESS_TOOLS = ["claude", "codex", "agy", "kiro-cli"];
const quotaStates = {
  ok: ["OK", "good"], low: ["Low", "warn"], auth_required: ["Auth", "bad"], unavailable: ["n/a", ""]
};
const priorities = {high: ["High", "bad", "H"], medium: ["Medium", "warn", "M"], low: ["Low", "", "L"]};
const healthStates = {
  active: ["Active", "good"], review_needed: ["Review Needed", "warn"], dormant: ["Dormant", ""], unobserved: ["Unobserved", ""]
};
const methodStages = ["SessionStart", "PreToolUse", "PostToolUse", "Stop"];
const L0_BUDGET_LINES = 200;
const adapterCommand = "keel adapter check --config fleet.yaml";
const statusCommand = "keel status --config fleet.yaml";
const ui = {
  snapshot: null, probing: true, view: "floor", quota: null, tracing: null, advise: null, method: null,
  sessions: null, sessionsNote: "Scanning session vault…", hookFilter: "all", span: 24, motion: {}, cell: null, restore: null,
  accounts: null, mates: null, decisions: null, traces: null, trace: null, projects: null, bench: "all", pane: "skills",
  session: null, jobs: null, tools: {}, seq: 0, zoomed: false,
  factories: [], factory: "", loops: [], frontDoor: null,
  workers: null, workerHost: "", workingOnly: false, ci: null
};

function element(tag, text, cssClass) {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  if (cssClass) node.className = cssClass;
  return node;
}

function svg(tag, attributes = {}, text) {
  const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [name, value] of Object.entries(attributes)) node.setAttribute(name, value);
  if (text !== undefined) node.textContent = text;
  return node;
}

function button(label, action, cssClass) {
  const node = element("button", label, cssClass);
  node.type = "button";
  node.addEventListener("click", action);
  return node;
}

const pill = (text, tone = "") => element("span", text, `pill ${tone}`);

function metric(label, value) {
  const node = element("div");
  node.append(element("dt", label), element("dd", value));
  return node;
}

function values(rows) {
  const list = element("dl", undefined, "values");
  list.append(...rows.filter(([, value]) => value != null && value !== "").map(([label, value]) => metric(label, value)));
  return list;
}

function tags(...nodes) {
  const row = element("div", undefined, "tags");
  row.append(...nodes.filter(Boolean));
  return row;
}

function bullets(items, cssClass = "") {
  const list = element("ul", undefined, cssClass);
  list.append(...items.map((item) => element("li", item)));
  return list;
}

function command(text) {
  const row = element("div", undefined, "command");
  const code = element("code", text);
  const copy = button("Copy", async () => {
    try {
      await navigator.clipboard.writeText(text);
      byId("copy-status").textContent = `Copied ${text}`;
      copy.textContent = "Copied";
    } catch {
      const range = document.createRange();
      range.selectNodeContents(code);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      byId("copy-status").textContent = "Command selected. Use your keyboard to copy.";
      copy.textContent = "Selected";
    }
  });
  copy.setAttribute("aria-label", `Copy ${text}`);
  row.append(code, copy);
  return row;
}

// Quote one argument for display in a copyable shell command.
const shellWord = (arg) => /^[\w./:=@%+-]+$/.test(arg) ? arg : `'${arg.replaceAll("'", "'\\''")}'`;

function gaugeRow(label, value, gauge, action) {
  const row = action ? button(undefined, action, "gauge-row") : element("div", undefined, "gauge-row");
  const line = element("span", undefined, "gauge-line");
  line.append(element("span", label), element("span", value));
  row.append(line, barGauge({...gauge, label: `${label}: ${value}`}));
  return row;
}

// --- Inspector drawer ------------------------------------------------------

function openDrawer(eyebrow, title, nodes) {
  stopWorkerActivity();
  const drawer = byId("drawer");
  if (!drawer.classList.contains("is-open")) ui.restore = document.activeElement;
  byId("drawer-eyebrow").textContent = eyebrow;
  byId("drawer-title").textContent = title;
  const body = byId("drawer-body");
  body.replaceChildren(...nodes.filter(Boolean));
  body.scrollTop = 0;
  drawer.inert = false;
  drawer.classList.add("is-open");
  if (document.activeElement !== byId("floor-ink")) byId("drawer-close").focus({preventScroll: true});
  ui.seq += 1;
  return ui.seq;
}

function closeDrawer() {
  stopWorkerActivity();
  const drawer = byId("drawer");
  if (!drawer.classList.contains("is-open")) return false;
  ui.seq += 1;
  drawer.classList.remove("is-open");
  drawer.inert = true;
  if (ui.restore?.isConnected) ui.restore.focus({preventScroll: true});
  return true;
}

// --- Fleet model -----------------------------------------------------------

function toolLabel(tool) {
  if (!tool) return "Offline";
  return tool.version ?? (tool.present ? "Present" : "Missing");
}

// Every bar fills towards its RED limit, and the tones use the governor
// thresholds. A full bar always means the limit is reached.
function hardware(host, meta) {
  const {ram_used_bytes: ramUsed, ram_total_bytes: ramTotal, swap_used_bytes: swap, free_disk_bytes: disk} = host.data.metrics;
  const limits = meta.resources;
  const floor = limits.min_free_disk_gb * GIB;
  const diskRed = limits.red_free_disk_gb == null ? floor / 2 : limits.red_free_disk_gb * GIB;
  const ram = ramUsed == null || !ramTotal ? null : ramUsed / ramTotal;
  const gauge = (key, name, value, measured, ratio, red, yellow, labels, reference) => {
    const [tone, word] = measured == null ? ["pending", "Unavailable"]
      : red ? ["bad", labels[0]] : yellow ? ["warn", labels[1]] : ["good", "OK"];
    return {key, name, value, ratio: measured == null ? 0 : clamp(ratio), tone, word, reference};
  };
  return [
    gauge("ram", "RAM", ram == null ? gib(null) : `${gib(ramUsed)} / ${gib(ramTotal)}`, ram, ram / (limits.red_ram_used_percent / 100),
      ram * 100 >= limits.red_ram_used_percent, ram * 100 >= limits.max_ram_used_percent, ["RAM RED", "RAM high"],
      `${limits.red_ram_used_percent}% RED limit`),
    gauge("swap", "Swap", gib(swap), swap, swap / meta.swap_red_bytes, swap > meta.swap_red_bytes, swap > limits.max_swap_mb * MIB,
      ["Swap RED", "Swap high"], `${Math.round(meta.swap_red_bytes / MIB)} MiB RED limit`),
    gauge("disk", "Disk free", gib(disk), disk, diskRed / disk, disk < diskRed, disk < floor, ["Disk RED", "Below floor"],
      `${limits.min_free_disk_gb} GiB floor`)
  ];
}

function hostHealth(host, gauges) {
  if (!host.data && !host.error) return ui.probing ? ["Probing…", "pending"] : ["Unknown", "pending"];
  if (!host.data) return ["Offline", "bad"];
  const red = gauges.find(({tone}) => tone === "bad");
  return red ? [red.word, "bad"] : ["Online", "good"];
}

const traceStore = (tracing) => `${tracing.engine === "otlp" ? "OTLP" : "MLflow"} · ${
  tracing.retention_max_gb == null ? "no cap declared" : `${tracing.retention_max_gb} GiB cap`}`;

// The stage reads this view. It holds words and ratios, and no geometry.
function hostView(host, meta) {
  const {topology: {tracing}, governor, tool_matrix: matrix} = ui.snapshot;
  const gauges = host.data ? hardware(host, meta) : [];
  const [health, tone] = hostHealth(host, gauges);
  const local = meta.connection_kind === "local";
  const state = local ? governor?.state : null;
  const red = state === "RED" || gauges.some((gauge) => gauge.tone === "bad");
  const alerts = gauges.filter((gauge) => ["warn", "bad"].includes(gauge.tone)).map((gauge) => gauge.word);
  if (state === "YELLOW" || (state === "RED" && !alerts.length)) alerts.push(`Governor ${state}`);
  if (red) alerts.push("Dispatch paused");
  const profile = meta.profile ?? "No profile";
  const roles = meta.roles.map((role) => roleNames[role]);
  const open = local && governor ? governor.allow_background_spawns : null;
  const slots = meta.resources.max_concurrent_workers;
  const redactor = tracing?.redactor_port ?? null;
  const {load_1m: load, cpu_cores: cores, active_workers: active = null} = host.data?.metrics ?? {};
  const busy = load != null && cores ? load / cores : null;
  const engine = load == null ? null : {ratio: clamp(busy), tone: busy == null ? "muted" : busy >= 1 ? "bad" : busy >= 0.7 ? "warn" : "good",
    text: `Load ${load.toFixed(2)}${cores ? ` / ${plural(cores, "core")}` : ""}`};
  const issues = hostIssues(host.id);
  const signIn = (ui.accounts?.profiles ?? []).some((entry) => entry.host === host.id && entry.needs_attention);
  const outline = red ? "bad" : alerts.length || issues.length ? "warn" : "";
  const gaugeText = gauges.map((gauge) => `${gauge.name} ${gauge.value}`);
  const live = [engine?.text, active == null ? null : `${active} active`].filter(Boolean).join(" · ");
  return {
    id: host.id, title: short(host.id), profile, roles: meta.roles, capabilities: meta.capabilities, health, tone, red, outline,
    offline: !host.data && Boolean(host.error || !ui.probing),
    plate: [[`${profile} · ${health}`, tone], [roles.join(" · "), ""], [live, ""], [alerts.join(" · "), outline]].filter(([text]) => text),
    tip: [host.id, `${profile} · ${health}`, ...gaugeText, live, ...roles, ...alerts, ...issues.map(({label}) => label)].filter(Boolean),
    load: engine, issues,
    badge: host.data && signIn ? ["Online · sign-in/config needed", "warn"]
      : !host.data && host.error ? ["Host unreachable", "bad"] : null,
    gauges: host.data ? Object.fromEntries(gauges.map((gauge) => [gauge.key, {ratio: gauge.ratio, tone: gauge.tone, text: `${gauge.name} ${gauge.value}`}])) : null,
    workers: {max: slots, open, active, text: `${active == null ? "" : `${active} active · `}${plural(slots, "worker slot")} · ${
      open == null ? "admission not probed" : open ? "admission open" : "admission held"}`},
    harnesses: HARNESS_TOOLS.map((name) => {
      const tool = matrix?.[name]?.hosts[host.id];
      return {name, present: Boolean(tool?.present), label: tool?.present ? harnessNames[name] : `${harnessNames[name]} absent`};
    }),
    trace: tracing?.primary_host === host.id ? "primary" : tracing?.export_from.includes(host.id) ? "export" : "none",
    redactor: redactor != null,
    words: {
      loopback: "Loopback 127.0.0.1",
      redactor: redactor != null ? `Redactor filter valve · 127.0.0.1:${redactor}` : "No redactor declared · raw OTLP",
      stamp: redactor != null ? "[REDACTED]" : "",
      valveTip: redactor != null ? ["Redactor filter valve", `127.0.0.1:${redactor}`, "Traces leave the loopback zone redacted"]
        : ["No redactor declared", "Traces leave this host unfiltered"],
      collector: tracing ? `Collector · :${redactor ?? tracing.port}` : "",
      store: tracing ? `Trace store · ${traceStore(tracing)}` : "",
      control: "Omnigent · control plane",
      capabilities: meta.capabilities.join(" · ")
    },
    summary: [host.id, profile, health, ...roles, ...gaugeText, live, ...alerts, ...issues.map(({label}) => label)].filter(Boolean).join(", ")
  };
}

function mapLinks(views, {control_plane: plane, tracing}) {
  const links = [];
  const known = new Map(views.map((view) => [view.id, view]));
  if (plane?.exposure === "tailscale-serve") {
    for (const {id} of views) {
      if (id !== plane.omnigent_host) {
        links.push({from: id, to: plane.omnigent_host, type: "control", label: "Tailscale Serve",
          tip: ["Control plane", `${id} → ${plane.omnigent_host}`, "Tailscale Serve"]});
      }
    }
  }
  // Execution trust runs one way, from this host towards the hosts it reaches over SSH.
  const local = views.find(({offline, id}) => ui.snapshot.hosts_meta[id].connection_kind === "local" && !offline);
  for (const {id, profile, red} of views) {
    if (local && ui.snapshot.hosts_meta[id].connection_kind === "ssh" && profile !== "laptop") {
      const paused = local.red || red;
      links.push({from: local.id, to: id, type: "ssh", paused, label: paused ? "SSH exec · Dispatch paused" : "SSH exec",
        tip: ["SSH execution, one way", `${local.id} → ${id}`, paused ? "Dispatch paused" : "Dispatch open"]});
    }
  }
  if (tracing) {
    for (const id of tracing.export_from) {
      if (id === tracing.primary_host) continue;
      const still = [id, tracing.primary_host].some((end) => known.get(end)?.red || known.get(end)?.offline);
      links.push({from: id, to: tracing.primary_host, type: "trace", still, label: "OTel traces",
        tip: ["OTLP trace stream", `${id} → ${tracing.primary_host}`, tracing.redactor_port != null ? "Redacted at the loopback valve" : "No redactor declared",
          still ? "Stream held" : "Stream flowing"]});
    }
  }
  return links.filter(({from, to}) => known.has(from) && known.has(to));
}

function declaredHosts(metadata) {
  return Object.keys(metadata).sort((a, b) =>
    Number(metadata[b].connection_kind === "local") - Number(metadata[a].connection_kind === "local"));
}

const windowSummary = (windows) => (windows ?? []).map((w) => `${w.label} ${w.remaining_percent}%`).join(" · ");

function providerView(row) {
  const name = harnessNames[row.provider] ?? row.provider;
  const percent = Number.isFinite(row.remaining_percent) ? Math.round(clamp(row.remaining_percent / 100) * 100) : null;
  const cached = row.status === "stale";
  const [label, tone] = cached
    ? [percent == null ? "Cached" : `${percent}%`, percent != null && percent <= 20 ? "warn" : ""]
    : quotaStates[row.status] ?? quotaStates.unavailable;
  const windowsSummary = windowSummary(row.windows);
  // Without a percentage the level falls back to the reported status.
  const level = percent != null ? percent / 100 : {ok: 1, low: 0.12}[row.status] ?? 0;
  const reading = cached ? (percent == null ? "Cached" : `${percent}% · cached`)
    : percent != null ? `${percent}% left` : {ok: "Quota OK", low: "Quota low", auth_required: "Auth required"}[row.status] ?? "Unavailable";
  return {id: row.provider, label: name, status: row.status, short: label, tone, percent, level, locked: row.status === "auth_required",
    reading, windowsSummary, plate: [[reading, tone]], tip: [name, reading, windowsSummary, row.detail, row.recovery_hint].filter(Boolean), row};
}

// Advisor findings that point at one node on the floor.
function floorAlerts() {
  const alerts = [];
  const seen = new Set();
  for (const rec of ui.advise?.prioritized_recommendations ?? []) {
    const [, tone, mark] = priorities[rec.priority] ?? priorities.low;
    for (const target of recommendationTargets(rec)) {
      const key = `${target.kind}:${target.id}`;
      if (seen.has(key)) continue;
      seen.add(key);
      alerts.push({...target, tone: tone || "muted", mark});
    }
  }
  return alerts;
}

function recommendationTargets(rec) {
  const hosts = ui.advise?.fleet_health?.hosts ?? [];
  if (rec.category === "provider_auth") return [{kind: "provider", id: rec.evidence.split(" ")[0]}];
  if (rec.category !== "fleet_health") return [];
  const remote = rec.title.includes("remote");
  return hosts.filter((host) => remote
    ? host.connection === "ssh" && (host.reachability === "unavailable" || host.warnings.length)
    : host.connection === "local").map((host) => ({kind: "host", id: host.id}));
}

function renderFloor() {
  const snap = ui.snapshot;
  if (!snap) return;
  const {status, hosts_meta: metadata, topology} = snap;
  const reports = new Map(status?.hosts.map((host) => [host.id, host]));
  const hosts = declaredHosts(metadata).map((id) => reports.get(id) ?? {id});
  const views = hosts.map((host) => hostView(host, metadata[host.id]));
  const links = mapLinks(views, topology);
  const serve = ui.tracing?.tailscale_serve;
  const manifolds = [];
  if (topology.tracing) {
    const advertised = serve ? serve.ingest_advertised : null;
    const tone = advertised == null ? "" : advertised ? "good" : "warn";
    const reading = advertised == null ? "Tailnet ingest VIP" : advertised ? "Ingest VIP advertised" : "Ingest VIP not advertised";
    manifolds.push({kind: "trace", title: "Trace manifold", tone, plate: [[reading, tone]],
      tip: ["Trace manifold", reading, `Collector on ${topology.tracing.primary_host}`]});
  }
  if (topology.control_plane?.exposure === "tailscale-serve") {
    manifolds.push({kind: "control", title: "Control manifold", tone: "", plate: [["Tailscale Serve", ""]],
      tip: ["Control manifold", `Omnigent on ${topology.control_plane.omnigent_host}`, "Tailscale Serve"]});
  }
  const providers = (ui.quota?.providers ?? []).map(providerView);
  const gh = Object.values(snap.tool_matrix?.gh?.hosts ?? {}).filter((tool) => tool?.present).length;
  const model = {
    hosts: views, links, manifolds, providers, alerts: floorAlerts(),
    github: gh ? {label: "GitHub", plate: [[`gh on ${plural(gh, "host")}`, ""]], tip: ["GitHub", `gh CLI present on ${plural(gh, "host")}`]} : null,
    words: {tailnet: "Private tailnet overlay", external: "External API edge"}
  };
  model.signature = JSON.stringify([views.map((view) => [view.id, view.profile, view.roles, view.capabilities.length, view.workers.max,
    view.trace, view.redactor, view.harnesses.map(({present}) => present)]), links.map(({type, from, to}) => [type, from, to]),
  manifolds.map(({kind}) => kind), providers.map(({id, locked}) => [id, locked]), Boolean(gh), model.alerts]);
  ui.floor = model;
  Floor.setModel(model);

  const online = hosts.filter((host) => host.data).length;
  byId("host-count").textContent = status ? `${online} / ${hosts.length} hosts online` : `${plural(hosts.length, "host")} declared`;
  byId("host-rail").replaceChildren(...views.map((view) => {
    const chip = button(view.title, () => {
      Floor.focus(view.id);
      Floor.select("host", view.id);
      hostInspector(view.id);
    }, view.badge?.[1] ?? view.outline);
    if (view.badge) chip.append(element("b", view.issues.length, `count ${view.badge[1]}`));
    chip.setAttribute("aria-label", `Fly to ${view.summary}`);
    return chip;
  }));
  // Day 0: a single host opens straight into its engine bay.
  byId("day0").hidden = views.length !== 1;
  if (views.length === 1 && !ui.zoomed) {
    ui.zoomed = true;
    Floor.focus(views[0].id);
  }
  const reading = element("ul");
  const plane = topology.control_plane;
  if (plane) {
    const exposure = plane.exposure === "tailscale-serve" ? "Tailscale Serve" : "loopback";
    reading.append(element("li", `Control plane · Omnigent on ${plane.omnigent_host} via ${exposure}.`));
  }
  for (const {type, from, to, label, paused} of links) {
    if (type === "ssh") reading.append(element("li", `Execution · ${from} reaches ${to} over SSH, one way.${paused ? " Dispatch paused." : ""}`));
    if (type === "trace") reading.append(element("li", `Observation · ${from} sends ${label} to ${to} · ${traceStore(topology.tracing)}.`));
  }
  if (topology.tracing && !links.some(({type}) => type === "trace")) {
    reading.append(element("li", `Observation · ${topology.tracing.primary_host} is the trace store. No remote exporters declared.`));
  }
  for (const view of views) reading.append(element("li", `Host · ${view.summary}.`));
  for (const provider of providers) reading.append(element("li", `Provider · ${provider.label}, ${provider.reading}.`));
  byId("reading-path").replaceChildren(reading);
}

function hostInspector(id) {
  const snap = ui.snapshot;
  const meta = snap.hosts_meta[id];
  const host = snap.status?.hosts.find((entry) => entry.id === id) ?? {id};
  const view = ui.floor.hosts.find((entry) => entry.id === id);
  const subtitle = [meta.connection_kind.toUpperCase(), host.data?.os, host.data?.arch,
    host.data && host.data.hostname !== id ? host.data.hostname : null].filter(Boolean).join(" · ");
  const nodes = [tags(pill(view.health, view.tone), pill(view.profile), ...meta.roles.map((role) => pill(roleNames[role]))),
    element("p", subtitle, "hint")];
  if (view.issues.length) {
    nodes.push(element("h3", "Sign-in and hygiene callouts"));
    for (const issue of view.issues) {
      const card = element("article", undefined, `card ${issue.tone}`);
      card.append(tags(pill(issue.label, issue.tone), pill(issue.detail)));
      if (issue.command) card.append(command(issue.command));
      nodes.push(card);
    }
    nodes.push(tags(button("Open accounts matrix", () => showView("matrix")), button("Open coordinator hygiene", () => showPane("mates"))));
  }
  if (host.data) {
    const {load_1m: load, cpu_cores: cores} = host.data.metrics;
    if (view.load) {
      nodes.push(element("h3", "Live engine telemetry"), gaugeRow("Load, 1 min", `${load.toFixed(2)} / ${cores ? plural(cores, "core") : "cores unknown"}`,
        {ratio: view.load.ratio, tone: view.load.tone === "good" ? "" : view.load.tone, mark: 1}));
    }
    nodes.push(element("h3", "Chassis gauges"));
    for (const gauge of hardware(host, meta)) {
      nodes.push(gaugeRow(gauge.name, gauge.value, {ratio: gauge.ratio, tone: gauge.tone === "good" ? "" : gauge.tone, mark: 1}),
        element("p", `${gauge.word} · ${gauge.reference}`, `hint ${gauge.tone === "good" ? "" : gauge.tone}`));
    }
    nodes.push(element("p", "Each bar fills towards its RED limit.", "hint"));
  } else {
    nodes.push(element("p", !host.error && ui.probing ? "Waiting for host metrics…" : "Host probe unavailable.", "hint"));
  }
  const advice = ui.advise?.fleet_health?.hosts.find((entry) => entry.id === id);
  if (advice?.warnings.length) {
    nodes.push(element("h3", "Advisor evidence"), bullets(advice.warnings.map((warning) => `${warning.severity} · ${warning.reason}`)));
  }
  nodes.push(element("h3", "Worker slots"), values([
    ["Active agent processes", view.workers.active], ["Concurrent workers", meta.resources.max_concurrent_workers],
    ["Admission", view.workers.open == null ? "Not probed from this console" : view.workers.open ? "Open" : "Held · Dispatch paused"],
    ["Worker idle timeout", `${meta.resources.worker_idle_timeout_s} s`],
    ["Free disk floor", `${meta.resources.min_free_disk_gb} GiB`]
  ]), element("h3", "Capabilities"),
  meta.capabilities.length ? tags(...meta.capabilities.map((capability) => pill(capability))) : element("p", "None declared", "hint"));
  if (host.data?.tools) {
    const details = element("details");
    details.append(element("summary", `Tools (${Object.keys(host.data.tools).length})`),
      values(Object.entries(host.data.tools).map(([name, tool]) => [name, toolLabel(tool)])));
    nodes.push(details);
  }
  nodes.push(element("h3", "Check from the CLI"), command(statusCommand));
  if (meta.connection_kind === "local") nodes.push(command("keel governor status --config fleet.yaml"));
  nodes.push(button(Floor.focused === id ? "Back to fleet" : "Fly into engine bay", () => {
    Floor.focus(Floor.focused === id ? null : id);
    hostInspector(id);
  }));
  openDrawer("Host engine bay", id, nodes);
}

function linkInspector(key) {
  const link = ui.floor.links.find(({type, from, to}) => `${type}:${from}>${to}` === key);
  if (!link) return;
  const titles = {control: "Control-plane beam", ssh: "SSH execution conduit", trace: "Trace stream conduit"};
  const nodes = [values([["From", link.from], ["To", link.to], ["Carries", link.label]]),
    bullets(link.tip.slice(2).filter(Boolean))];
  if (link.type === "trace") nodes.push(button("Open the trace conduit", () => showView("flows")), command("keel tracing status --config fleet.yaml"));
  else nodes.push(command(statusCommand));
  openDrawer("Conduit", titles[link.type], nodes);
}

function providerInspector(id) {
  const provider = (ui.quota?.providers ?? []).map(providerView).find((entry) => entry.id === id);
  if (!provider) return;
  const nodes = [tags(pill(provider.reading, provider.tone))];
  const windows = provider.row.windows ?? [];
  if (windows.length) {
    for (const w of windows) {
      const label = w.resets_at ? `${w.label} · resets ${w.resets_at}` : w.label;
      nodes.push(gaugeRow(label, `${w.remaining_percent}%`,
        {ratio: w.remaining_percent / 100, tone: w.remaining_percent <= 20 ? "warn" : provider.tone}));
    }
  } else {
    nodes.push(gaugeRow("Remaining", provider.percent == null ? "Percentage not reported" : `${provider.percent}%`,
      {ratio: provider.level, tone: provider.tone}));
  }
  nodes.push(element("p", provider.row.detail, "hint"));
  if (provider.row.recovery_hint) nodes.push(element("h3", "Recovery"), element("p", provider.row.recovery_hint));
  const profiles = (ui.accounts?.profiles ?? []).filter((profile) => profile.harness === id);
  nodes.push(element("h3", "Across the fleet"), ...profiles.map((profile) => {
    const [auth] = authStates[profile.auth_state] ?? authStates.unavailable;
    const remaining = profile.remaining_percent == null ? "Quota unavailable" : `${profile.remaining_percent}%`;
    return listRow(`${profile.host} · ${profile.label}`, undefined,
      [auth, remaining, windowSummary(profile.windows)].filter(Boolean).join(" · "));
  }));
  if (!profiles.length) nodes.push(element("p", "No matching account evidence.", "hint"));
  nodes.push(element("h3", "Check from the CLI"), command("quota-axi --json --no-credential-refresh"));
  openDrawer("Provider quota", provider.label, nodes);
}

function pickFloor(kind, id) {
  if (kind === "host") hostInspector(id);
  else if (kind === "link") linkInspector(id);
  else if (kind === "provider") providerInspector(id);
  else if (kind === "valve" || kind === "manifold") traceInspector(kind === "valve" ? "valve" : id === "trace" ? "manifold" : "control");
  else if (kind === "github") {
    const hosts = Object.entries(ui.snapshot.tool_matrix?.gh?.hosts ?? {});
    openDrawer("External API edge", "GitHub", [values(hosts.map(([host, tool]) => [host, toolLabel(tool)])),
      element("p", "The gh CLI reaches the GitHub API outside the tailnet boundary.", "hint")]);
  }
}

// --- Instrument strip ------------------------------------------------------

const instruments = {};

function renderGovernor() {
  const governor = ui.snapshot.governor;
  const state = byId("state");
  if (!governor) {
    state.textContent = ui.probing ? "Checking…" : "Unavailable";
    state.className = "figure pending";
    instruments.governor(0, "pending", null);
    return;
  }
  const tone = {GREEN: "good", YELLOW: "warn", RED: "bad"}[governor.state];
  const local = ui.floor?.hosts.find(({id}) => ui.snapshot.hosts_meta[id].connection_kind === "local");
  const pressure = Math.max(0, ...Object.values(local?.gauges ?? {}).map(({ratio}) => ratio));
  // The needle always rests inside the zone that the governor reports.
  const needle = {GREEN: 0.06 + 0.5 * pressure, YELLOW: 0.63 + 0.19 * pressure, RED: 0.93}[governor.state];
  state.textContent = governor.state;
  state.className = `figure ${tone}`;
  byId("state-note").textContent = governor.allow_background_spawns ? "Worker admission open" : "Dispatch paused · admission held";
  instruments.governor(needle, tone, governor.allow_background_spawns);
}

function governorInspector() {
  const governor = ui.snapshot?.governor;
  if (!governor) return;
  const metrics = governor.metrics ?? {};
  openDrawer("Governor", `Local governor ${governor.state}`, [
    tags(pill(governor.state, {GREEN: "good", YELLOW: "warn", RED: "bad"}[governor.state]),
      pill(governor.allow_background_spawns ? "Background spawns allowed" : "Dispatch paused", governor.allow_background_spawns ? "good" : "bad")),
    governor.reasons.length ? bullets(governor.reasons) : element("p", "No resource pressure reported.", "hint"),
    values([["RAM used", gib(metrics.ram_used_bytes)], ["RAM total", gib(metrics.ram_total_bytes)], ["Swap used", gib(metrics.swap_used_bytes)],
      ["Disk free", gib(metrics.free_disk_bytes)], ["Recommended worker idle timeout", `${governor.recommended_worker_idle_timeout_s} s`]]),
    element("h3", "Safety invariant"), element("p", "Background spawns are allowed only when the local governor is GREEN.", "hint"),
    element("h3", "Check from the CLI"), command("keel governor status --config fleet.yaml"), command("keel inspect --clean --dry-run")
  ]);
}

function lockGlyph() {
  const glyph = svg("svg", {class: "lock", viewBox: "0 0 16 16", "aria-hidden": "true"});
  glyph.append(svg("path", {d: "M4.5 7V5a3.5 3.5 0 0 1 7 0v2M3 7h10v7H3z"}));
  return glyph;
}

function renderQuota(result) {
  ui.quota = result;
  const rows = result.providers.map(providerView).map((provider) => {
    const row = button(undefined, () => providerInspector(provider.id), "fuel-row");
    const reading = element("b", provider.percent != null ? `${provider.row.stale || provider.status === "stale" ? "~" : ""}${provider.percent}%` : provider.short, provider.tone);
    if (provider.locked) reading.prepend(lockGlyph(), " ");
    row.append(element("span", provider.label, "name"),
      barGauge({ratio: provider.level, tone: provider.tone, label: `${provider.label} ${provider.reading}`}), reading);
    row.title = provider.tip.join(" · ");
    return row;
  });
  byId("quota-strip").replaceChildren(...(rows.length ? rows : [element("span", "No provider quota evidence.", "hint")]));
  renderFloor();
}

function tracingState() {
  const result = ui.tracing;
  if (!result) return ["Checking…", "pending", "Trace pipeline"];
  if (result.status === "unconfigured") return ["Unconfigured", "pending", "No trace store declared"];
  if (result.status) return ["Unavailable", "bad", "Tracing status probe failed"];
  return result.healthy ? ["Healthy", "good", "Pipeline delivering"] : ["Degraded", "warn", plural(result.warnings.length, "warning")];
}

function renderTracing(result) {
  ui.tracing = result;
  const [label, tone, note] = tracingState();
  const state = byId("tracing-state");
  state.textContent = label;
  state.className = `figure ${tone}`;
  byId("tracing-note").textContent = note;
  byId("tracing-lamp").setAttribute("class", `lamp ${tone}`);
  renderConduit();
  renderFloor();
}

function renderTriage(result) {
  ui.advise = result;
  const recs = result.prioritized_recommendations ?? [];
  for (const control of byId("triage").children) {
    const count = recs.filter((rec) => rec.priority === control.dataset.priority).length;
    control.lastElementChild.textContent = count;
    control.disabled = !count;
    control.classList.toggle("has-findings", count > 0);
    control.setAttribute("aria-label", `${plural(count, "finding")} at ${control.dataset.priority} priority`);
  }
  byId("triage-note").textContent = result.status ? "Advisor unavailable."
    : recs.length ? "Select a severity to jump to the evidence." : "No recommendations from sampled evidence.";
  renderFloor();
  renderMemory();
}

// Move the console to the node that one recommendation is about.
function jumpTo(rec) {
  const view = {fleet_health: "floor", provider_auth: "floor", tool_drift: "matrix", backpass_hygiene: "flows"}[rec.category] ?? "method";
  showView(view);
  const [target] = recommendationTargets(rec);
  if (!target) return;
  Floor.focus(target.kind === "host" ? target.id : null);
  Floor.select(target.kind, target.id);
}

function recommendationEvidence(rec) {
  const advise = ui.advise;
  const nodes = [];
  if (rec.category === "tool_drift") {
    for (const fix of advise.drift.tools.remediation) {
      nodes.push(element("p", `${fix.tool}${fix.host ? ` on ${fix.host}` : " across the fleet"}${fix.requires_owner_approval ? " · owner approval required" : ""}`, "hint"),
        command(fix.argv.map(shellWord).join(" ")));
    }
  } else if (rec.category === "instruction_drift") {
    nodes.push(bullets(advise.drift.instructions.map(({harness, path}) => `${harnessNames[harness] ?? harness} · ${path}`), "paths"));
  } else if (rec.category === "skill_review") {
    nodes.push(tags(...advise.method_and_skills.review_needed_skills.map((name) => pill(name, "warn"))));
  } else if (rec.category === "skill_retirement") {
    nodes.push(tags(...advise.method_and_skills.dormant_skill_sample.map((name) => pill(name))));
  } else if (rec.category === "kb_curation") {
    for (const proposal of ui.method?.kb?.pending ?? []) nodes.push(element("p", proposal.title, "hint"), command(proposal.approve_command));
  } else if (rec.category === "fleet_health") {
    for (const host of advise.fleet_health.hosts) {
      for (const warning of host.warnings) nodes.push(element("p", `${host.id} · ${warning.severity} · ${warning.reason}`, "hint"));
      if (host.reachability === "unavailable") nodes.push(element("p", `${host.id} · probe unavailable`, "hint bad"));
    }
  }
  return nodes;
}

function triage(priority, current = 0) {
  const recs = ui.advise.prioritized_recommendations.filter((rec) => rec.priority === priority);
  if (!recs.length) return;
  const [label, tone] = priorities[priority];
  jumpTo(recs[current]);
  openDrawer("Advisor triage", `${label} priority · ${plural(recs.length, "finding")}`, recs.map((rec, index) => {
    const card = element("article", undefined, `card ${tone} ${index === current ? "is-current" : ""}`);
    card.append(tags(pill(label, tone), pill(words(rec.category))), element("h4", rec.title), element("p", rec.evidence, "hint"));
    // A suggested action is copyable only when it is a keel command.
    card.append(rec.suggested_action.startsWith("keel ") ? command(rec.suggested_action) : element("p", rec.suggested_action));
    card.append(...recommendationEvidence(rec));
    if (index !== current) card.append(button("Show on console", () => triage(priority, index)));
    return card;
  }));
}

// --- Flows: trace conduit --------------------------------------------------

function conduitModel() {
  const declared = ui.snapshot?.topology.tracing;
  const report = ui.tracing && !ui.tracing.status ? ui.tracing : null;
  const topology = report?.topology ?? declared;
  const harnesses = report?.harnesses ?? {claude: null, codex: null};
  const sources = Object.entries(harnesses).map(([name, state]) => {
    const [sub, tone] = !state ? ["Not probed", ""] : state.aligned ? ["Aligned", "good"] : state.present ? ["Misaligned", "warn"] : ["No config", "bad"];
    return {id: `harness:${name}`, title: harnessNames[name] ?? name, sub, tone, live: Boolean(state?.aligned)};
  });
  const flowing = sources.some(({live}) => live);
  const port = topology?.redactor_port;
  const serve = report?.tailscale_serve;
  const ready = report?.collector.ready.http_status === 200;
  const health = report?.collector.health ?? {};
  const count = (value) => Number(value ?? 0).toLocaleString();
  const ingest = Boolean(serve?.ingest_advertised);
  const check = report?.ui_host_check?.http_status;
  const hops = [
    {id: "valve", glyph: "valve", title: "Redactor filter valve", sub: port != null ? `127.0.0.1:${port}` : "Not declared",
      tone: !topology ? "" : port != null ? "good" : "warn", live: flowing, redacts: port != null, stamp: port != null ? "[REDACTED]" : ""},
    {id: "manifold", glyph: "manifold", title: "Tailnet manifold", sub: !serve ? "Ingest VIP" : ingest ? "Ingest VIP advertised" : "Ingest VIP not advertised",
      tone: !serve ? "" : ingest ? "good" : "warn", live: flowing && ingest},
    {id: "collector", glyph: "collector", title: "Collector", sub: !report ? "Not probed" : ready ? "Ready" : "Not ready",
      tone: !report ? "" : ready ? "good" : "bad", live: flowing && ingest && ready,
      // Counters appear only when the collector reports them.
      badges: health.delivered_batches != null ? [[`accepted ${count(health.accepted_batches)}`, ""], [`delivered ${count(health.delivered_batches)}`, "good"],
        [`dropped ${count(health.dropped_batches)}`, health.dropped_batches ? "bad" : ""]] : []}
  ];
  const through = hops[2].live;
  const store = report?.storage_diagnostics;
  const branches = [
    {id: "store", glyph: "store", title: "Trace store", sub: topology ? `${topology.engine === "otlp" ? "OTLP" : "MLflow"} · :${topology.port}` : "Not declared",
      tone: store ? {healthy: "good", watch: "warn", oversized: "bad"}[store.status] ?? "" : "", live: through,
      badges: store?.db_bytes != null ? [[storage(store.db_bytes), ""]] : []},
    {id: "ui", glyph: "screen", title: "Trace UI", sub: !serve ? "UI VIP" : serve.ui_advertised ? "UI VIP advertised" : "UI VIP not advertised",
      tone: !serve ? "" : serve.ui_advertised ? "good" : "warn", live: through && [200, 401].includes(check),
      badges: check != null ? [[`Host check ${check}`, [200, 401].includes(check) ? "good" : "warn"]] : []}
  ];
  return {sources, hops, branches, report, topology};
}

function renderConduit() {
  if (!ui.snapshot) return;
  const model = conduitModel();
  const diagram = conduitDiagram(model, traceInspector);
  ui.motion.conduit = diagram;
  byId("trace-conduit").replaceChildren(diagram.root);
  const [label, , note] = tracingState();
  const health = model.report?.collector.health;
  byId("trace-status").textContent = health?.accepted_batches != null
    ? `${label} · accepted ${health.accepted_batches} · delivered ${health.delivered_batches ?? "–"} · dropped ${health.dropped_batches ?? "–"}`
    : `${label} · ${note}`;
  Motion.kick();
}

function traceInspector(id) {
  const {sources, hops, branches, report, topology} = conduitModel();
  const tracing = "keel tracing status --config fleet.yaml";
  if (id === "control") {
    const plane = ui.snapshot.topology.control_plane;
    return openDrawer("Tailnet manifold", "Control manifold", [values([["Omnigent host", plane.omnigent_host], ["Exposure", plane.exposure]]),
      element("p", "Every host reaches the control plane through this private tailnet service.", "hint"), command(statusCommand)]);
  }
  const entry = [...sources, ...hops, ...branches].find((hop) => hop.id === id);
  if (!entry) return undefined;
  const nodes = [tags(pill(entry.sub, entry.tone), ...(entry.badges ?? []).map(([text, tone]) => pill(text, tone)))];
  if (id.startsWith("harness:")) {
    const state = report?.harnesses[id.slice(8)];
    nodes.push(values([["Config present", state ? String(state.present) : "Not probed"], ["Aligned with manifest", state ? String(state.aligned) : "Not probed"],
      ["Tracking URI", state?.tracking_uri], ["Experiment", state?.experiment_id]]));
  } else if (id === "valve") {
    nodes.push(element("p", topology?.redactor_port != null
      ? "Harness spans enter this loopback listener, are redacted, and only then leave the host."
      : "No redactor port is declared, so spans leave the host without a redacting ingress.", "hint"),
    values([["Loopback listener", topology?.redactor_port != null ? `127.0.0.1:${topology.redactor_port}` : "Not declared"],
      ["Exporting hosts", topology?.export_from.join(", ")]]));
  } else if (id === "manifold") {
    nodes.push(values([["Ingest URL", topology?.ingest_url], ["Ingest advertised", report ? String(report.tailscale_serve.ingest_advertised ?? false) : "Not probed"],
      ["Tailscale Serve", report ? (report.tailscale_serve.available ? "Available" : "Unavailable") : "Not probed"]]));
  } else if (id === "collector") {
    const {ready, health} = report?.collector ?? {};
    nodes.push(values([["Primary host", topology?.primary_host], ["Ready", ready?.http_status], ["Health", health?.http_status],
      ["Accepted batches", health?.accepted_batches], ["Delivered batches", health?.delivered_batches], ["Dropped batches", health?.dropped_batches]]));
  } else if (id === "store") {
    const store = report?.storage_diagnostics;
    nodes.push(values([["Engine", topology?.engine], ["Port", topology?.port], ["Experiment", topology?.experiment_id],
      ["Retention", ui.snapshot.topology.tracing ? traceStore(ui.snapshot.topology.tracing) : null],
      ["Database size", store?.db_bytes != null ? storage(store.db_bytes) : null]]));
    if (store?.note) nodes.push(element("p", store.note, "hint"));
  } else {
    nodes.push(values([["UI URL", topology?.ui_url], ["UI advertised", report ? String(report.tailscale_serve.ui_advertised ?? false) : "Not probed"],
      ["Host header check", report?.ui_host_check?.http_status]]));
  }
  if (report?.warnings.length) nodes.push(element("h3", "Warnings"), bullets(report.warnings));
  nodes.push(element("h3", "Check from the CLI"), command(tracing));
  if (!topology) nodes.push(element("p", "Declare topology.tracing in the fleet manifest to light this pipeline.", "hint"));
  return openDrawer("Trace conduit", entry.title, nodes);
}

// --- Flows: L0 / L1 / L2 memory funnel --------------------------------------

function instructionRows() {
  const method = ui.method;
  if (!method) return [];
  const rows = method.instructions.filter((row) => row.present).map((row) => ({
    key: `${row.harness}:${row.template}`, name: `${harnessNames[row.harness] ?? row.harness} · ${row.template}`, lines: row.lines, row
  }));
  if (method.core) rows.unshift({key: "core", name: "Shared source · core.md", lines: method.core.lines, row: {...method.core, path: "core.md"}});
  return rows;
}

function sessionCoverage() {
  const harnesses = ui.sessions?.by_harness;
  return ["claude", "codex", "antigravity"].map((name) => ({
    name, label: harnessNames[name], count: harnesses?.[name]?.count ?? null, newest: harnesses?.[name]?.newest_utc ?? null
  }));
}

function renderMemory() {
  const method = ui.method;
  const hygiene = ui.advise?.backpass_hygiene;
  const rows = instructionRows();
  const over = rows.filter(({lines}) => lines > L0_BUDGET_LINES).length;
  const skills = method?.skills ?? [];
  const tally = (state) => skills.filter((skill) => skill.health_status === state).length;
  const coverage = sessionCoverage();
  const total = ui.sessions?.total_sessions;
  byId("memory-pyramid").replaceChildren(pyramidDiagram([
    {id: "l0", name: "L0", note: method ? String(rows.length) : "…", tone: over ? "warn" : "", label: `L0 hot instructions, ${plural(over, "file")} over budget`},
    {id: "l1", name: "L1", note: method ? String(skills.length) : "…", label: `L1 skills, ${skills.length} installed`},
    {id: "l2", name: "L2", note: total != null ? total.toLocaleString() : "–", label: "L2 verbatim session vault"}
  ], memoryInspector));

  const scale = L0_BUDGET_LINES * 2;
  const l0 = rows.map(({name, lines, row}) => gaugeRow(name, `${lines} / ${L0_BUDGET_LINES} ln`,
    {ratio: lines / scale, tone: lines >= scale ? "bad" : lines > L0_BUDGET_LINES ? "warn" : "", mark: 0.5}, () => instructionInspector(name, row)));
  if (hygiene) l0.push(element("p", `${plural(hygiene.oversized_instructions, "oversized file")} · ${plural(hygiene.l0_candidates, "L0 candidate")}`, "hint mono"));
  byId("memory-l0").replaceChildren(...(rows.length ? l0
    : [element("p", method ? "No installed instruction files found." : "Waiting for method metadata…", "hint")]));

  const l1 = [];
  if (skills.length) {
    const parts = [["active", "Active", "good"], ["dormant", "Dormant", "quiet"], ["review_needed", "High-friction", "warn"], ["unobserved", "Unobserved", "cool"]]
      .map(([state, label, tone]) => ({state, tone, weight: tally(state), label: `${label} · ${tally(state)}`}));
    const legend = element("div", undefined, "legend-row");
    for (const {tone, label} of parts) {
      const item = element("span");
      item.append(element("i", undefined, `swatch ${tone}`), label);
      legend.append(item);
    }
    const friction = skills.reduce((sum, skill) => sum + skill.friction_count, 0);
    const calls = skills.reduce((sum, skill) => sum + skill.invocations_total, 0);
    l1.push(segBar(parts, "Skills by health", () => showView("method")), legend,
      gaugeRow("Tool-loop friction", calls ? `${friction} per ${calls.toLocaleString()} calls` : "No sampled invocations",
        {ratio: calls ? friction / calls : 0, tone: friction ? "warn" : ""}, () => memoryInspector("l1")));
    if (hygiene) l1.push(element("p", `Backpass · ${plural(hygiene.high_friction_skills, "high-friction skill")} · ${plural(hygiene.dormant_skills, "dormant skill")}`, "hint mono"));
  } else {
    l1.push(element("p", method ? "No installed skills found." : "Waiting for method metadata…", "hint"));
  }
  byId("memory-l1").replaceChildren(...l1);

  const most = Math.max(1, ...coverage.map(({count}) => count ?? 0));
  const l2 = coverage.map(({name, label, count, newest}) => gaugeRow(label,
    count == null ? "–" : `${plural(count, "session")}${newest ? ` · ${newest.slice(0, 10)}` : ""}`,
    {ratio: (count ?? 0) / most, tone: count ? "good" : ""}, () => sessionInspector(name)));
  l2.push(tags(pill("[REDACTED]", "good"), element("span", ui.sessions ? "Bounded, redacted previews only" : ui.sessionsNote, "hint")));
  byId("memory-l2").replaceChildren(...l2);
  byId("memory-status").textContent = !method ? "Collecting evidence…"
    : `${plural(rows.length, "instruction file")} · ${plural(skills.length, "skill")} · ${total != null ? plural(total, "session") : "session vault not reported"}`;
}

function instructionInspector(name, row) {
  const over = row.lines > L0_BUDGET_LINES;
  const nodes = [tags(pill(over ? `${row.lines - L0_BUDGET_LINES} lines over budget` : "Within budget", over ? "warn" : "good"),
    row.sync_status ? pill(projectionLabels[row.sync_status], row.sync_status === "drifted" ? "warn" : "") : null),
  values([["Path", row.path], ["Lines", `${row.lines} of ${L0_BUDGET_LINES} budget`], ["Bytes", row.bytes?.toLocaleString()],
    ["Managed markers", row.has_managed_markers == null ? null : row.has_managed_markers ? "Found" : "Absent"]])];
  if (row.headings?.length) nodes.push(element("h3", "Outline"), bullets(row.headings));
  nodes.push(element("h3", "Check from the CLI"), command("keel backpass hygiene --config fleet.yaml"));
  openDrawer("L0 hot instructions", name, nodes);
}

function sessionInspector(name) {
  const recent = (ui.sessions?.recent ?? []).filter((session) => session.harness === name);
  const coverage = sessionCoverage().find((entry) => entry.name === name);
  const nodes = [tags(pill("[REDACTED]", "good"), pill(coverage.count == null ? "Count unavailable" : plural(coverage.count, "session"))),
    values([["Newest session (UTC)", coverage.newest]])];
  if (!ui.sessions) nodes.push(element("p", ui.sessionsNote, "hint"));
  for (const session of recent) {
    const card = element("article", undefined, "card");
    card.append(element("h4", session.session_id), element("p", `${plural(session.turn_count, "turn")} · ${session.updated_utc ?? "time unknown"}`, "hint"),
      element("p", session.preview, "hint"), button("Open redacted turns", () => sessionDrawer(session.session_id)));
    nodes.push(card);
  }
  nodes.push(element("h3", "Search from the CLI"), command(`keel sessions list --harness ${name}`));
  openDrawer("L2 session vault", coverage.label, nodes);
}

function memoryInspector(tier) {
  if (tier === "l2") return sessionInspector("claude");
  const hygiene = ui.advise?.backpass_hygiene;
  const method = ui.advise?.method_and_skills;
  if (tier === "l0") {
    const rows = instructionRows();
    return openDrawer("Memory funnel", "L0 hot instructions", [
      element("p", `Instruction files load into every session. Each one has a ${L0_BUDGET_LINES}-line budget.`, "hint"),
      values(rows.map(({name, lines}) => [name, `${lines} lines`])),
      hygiene ? values([["Oversized files", hygiene.oversized_instructions], ["L0 candidates", hygiene.l0_candidates]]) : null,
      element("h3", "Check from the CLI"), command("keel backpass hygiene --config fleet.yaml")
    ]);
  }
  return openDrawer("Memory funnel", "L1 skills and backpass", [
    element("p", "Skills load on demand. Backpass telemetry marks the ones that cause friction or go unused.", "hint"),
    method ? values([["Active", method.active_skill_count], ["Review needed", method.review_needed_skill_count],
      ["Dormant", method.dormant_skill_count], ["Unobserved", method.unobserved_skill_count]]) : null,
    hygiene ? values([["High-friction skills", hygiene.high_friction_skills], ["Dormant skills", hygiene.dormant_skills]]) : null,
    method?.review_needed_skills.length ? tags(...method.review_needed_skills.map((name) => pill(name, "warn"))) : null,
    button("Open the skill heatmap", () => showView("method")),
    element("h3", "Check from the CLI"), command("keel backpass hygiene --config fleet.yaml")
  ]);
}

// --- Matrix: drift dots, stack, hygiene and schedules -----------------------

// The reference version is the one most hosts share. A tie has no reference.
function driftCells(tool, hosts) {
  const versions = hosts.map((host) => tool.hosts[host]).filter((entry) => entry?.present).map((entry) => entry.version ?? "");
  const counts = new Map();
  for (const version of versions) counts.set(version, (counts.get(version) ?? 0) + 1);
  const top = Math.max(0, ...counts.values());
  const leaders = [...counts].filter(([, count]) => count === top);
  const reference = leaders.length === 1 ? leaders[0][0] : null;
  return hosts.map((host) => {
    const entry = tool.hosts[host];
    if (!entry) return "offline";
    if (!entry.present) return versions.length ? "missing" : "absent";
    return tool.drift && (entry.version ?? "") !== reference ? "drift" : "present";
  });
}

function renderDots() {
  const snap = ui.snapshot;
  if (!snap?.tool_matrix) return;
  const hosts = declaredHosts(snap.hosts_meta);
  ui.tools = {...snap.tool_matrix};
  for (const host of snap.status?.hosts ?? []) {
    for (const [name, tool] of Object.entries(host.data?.extra_tools ?? {})) {
      const entry = ui.tools[name] ??= {hosts: {}, drift: false};
      entry.hosts[host.id] = tool;
      entry.drift = new Set(Object.values(entry.hosts).filter((item) => item?.present).map((item) => item.version)).size > 1;
    }
  }
  const tools = Object.entries(ui.tools);
  const head = element("tr");
  head.append(element("td"));
  const cells = new Map();
  let drifted = 0, missing = 0;
  for (const [name, tool] of tools) {
    const states = driftCells(tool, hosts);
    cells.set(name, states);
    const flagged = states.some((state) => state === "drift" || state === "missing");
    const column = element("th");
    column.scope = "col";
    column.append(element("span", name, flagged ? "is-drift" : ""));
    head.append(column);
    drifted += Number(states.includes("drift"));
    missing += states.filter((state) => state === "missing").length;
  }
  const body = element("tbody");
  hosts.forEach((host, row) => {
    const line = element("tr");
    const heading = element("th", short(host, 22));
    heading.scope = "row";
    line.append(heading);
    for (const [name] of tools) {
      const state = cells.get(name)[row];
      const cell = element("td");
      const dot = button(undefined, () => {
        ui.cell = `${name}:${host}`;
        renderDots();
        toolInspector(name);
      }, `dot is-${state}`);
      dot.setAttribute("aria-label", `${name} on ${host}: ${state}, ${toolLabel(ui.tools[name].hosts[host])}`);
      dot.setAttribute("aria-pressed", ui.cell === `${name}:${host}`);
      cell.append(dot);
      line.append(cell);
    }
    body.append(line);
  });
  const table = byId("tool-table");
  const focused = table.contains(document.activeElement) ? document.activeElement.getAttribute("aria-label") : null;
  const thead = element("thead");
  thead.append(head);
  table.replaceChildren(thead, body);
  if (focused) [...table.querySelectorAll("button")].find((dot) => dot.getAttribute("aria-label") === focused)?.focus();
  byId("tool-count").textContent = `${plural(drifted, "tool")} drifted · ${missing} missing · ${tools.length} tools × ${plural(hosts.length, "host")}`;
}

function toolInspector(name) {
  const tool = ui.tools[name];
  const fixes = (ui.advise?.drift?.tools.remediation ?? []).filter((fix) => fix.tool === name);
  const nodes = [tags(pill(tool.drift ? "Version drift" : "Aligned", tool.drift ? "warn" : "good")),
    values(Object.entries(tool.hosts).map(([host, entry]) => [host, `${toolLabel(entry)}${entry?.commit && entry.commit !== entry.version ? ` · ${entry.commit.slice(0, 10)}` : ""}`]))];
  if (fixes.length) {
    nodes.push(element("h3", "Remediation"));
    for (const fix of fixes) {
      nodes.push(element("p", `${fix.host ?? "Fleet rollout"}${fix.requires_owner_approval ? " · owner approval required" : ""}`, "hint"),
        command(fix.argv.map(shellWord).join(" ")));
    }
  } else if (tool.drift) {
    nodes.push(element("h3", "Remediation"), command("keel component sync --config fleet.yaml"));
  }
  nodes.push(element("h3", "Check from the CLI"), command(statusCommand));
  openDrawer("Drift matrix", name, nodes);
}

function stackEntries() {
  const {adapters, topology, schedules, governor, hosts_meta: metadata, meta} = ui.snapshot;
  const hostCount = Object.keys(metadata).length;
  return [...adapters, {
    slot: "tracing", layer: "visibility", choice: "OpenTelemetry", status: topology.tracing ? "configured" : "disabled",
    description: "Collect traces from the declared exporters at the primary trace store.",
    safety_invariant: "The console reads the declared routes and retention cap without changing the collector.",
    detail: topology.tracing ? `Trace store on ${topology.tracing.primary_host}.` : "No trace store declared.",
    command: "keel tracing status --config fleet.yaml"
  }, {
    slot: "governor", layer: "guardrails", choice: "keel", status: "configured",
    description: "Evaluate local worker admission from resource measurements.",
    safety_invariant: "Background spawns are allowed only when the local governor is GREEN.",
    detail: governor
      ? `${governor.state} · Background spawns ${governor.allow_background_spawns ? "allowed" : "paused"} · Worker idle timeout ${governor.recommended_worker_idle_timeout_s} s.`
      : (ui.probing ? "Waiting for local resource measurements…" : "Local governor unavailable."),
    reasons: governor?.reasons, command: "keel governor status --config fleet.yaml"
  }, {
    slot: "fleet", layer: "runtime", choice: meta.config_loaded ? `Rung ${meta.rung}` : null, status: meta.config_loaded ? "configured" : "disabled",
    description: "Run workers on the declared hosts within each host's resource limits.",
    safety_invariant: "The console probes hosts read-only and never starts or stops workers.",
    detail: `${plural(hostCount, "declared host")}.`, command: statusCommand
  }, {
    slot: "schedules", layer: "runtime", choice: "launchd / systemd", status: schedules.length ? "configured" : "disabled",
    description: "Describe native timers for maintenance and resource checks.",
    safety_invariant: "The console computes due times without installing or starting timers.",
    detail: `${plural(schedules.length, "declared schedule")}.`, command: "keel schedule next --config fleet.yaml"
  }];
}

function componentInspector(entry) {
  selectStack(entry.slot);
  const status = {configured: ["Configured", "good"], "contract-only": ["Contract", "warn"]}[entry.status] ?? ["Disabled", ""];
  const nodes = [tags(pill(layerNames[entry.layer], `layer-tag layer-${entry.layer}`), pill(...status),
    entry.choice ? pill(entry.choice) : null, entry.provider ? pill(entry.provider) : null),
  element("p", entry.description), entry.detail ? element("p", entry.detail, "hint") : null,
  entry.reasons?.length ? bullets(entry.reasons) : null,
  element("h3", "Safety invariant"), element("p", entry.safety_invariant, "hint"),
  entry.insertion_policy ? element("p", `Insertion policy · ${entry.insertion_policy}`, "hint") : null,
  element("h3", "Check from the CLI"), command(entry.command ?? adapterCommand)];
  openDrawer("Factory stack", componentNames[entry.slot], nodes);
}

function renderStackPanel() {
  const entries = stackEntries();
  const first = !byId("stack").firstChild;
  renderStack(byId("stack"), entries, (slot) => componentInspector(stackEntries().find((entry) => entry.slot === slot)));
  // The stack opens exploded, because that state names every component.
  if (first) toggleStack(byId("stack-toggle"));
}

const hygieneTones = {dev_cache: "brass", broken_git_worktree: "warn", stale_git_worktree: "warn", dead_codex_project: "cool"};

function renderHygiene() {
  const inspect = ui.snapshot.inspect;
  if (!inspect) return;
  const groups = inspect.hosts.flatMap((report) => Object.entries(report.finding_groups ?? {})
    .map(([kind, group]) => ({host: report.id, kind, group, tone: hygieneTones[kind] ?? "quiet"})));
  const sized = groups.some(({group}) => group.estimated_reclaimable_bytes > 0);
  const segments = groups.map((entry) => ({...entry, weight: sized ? entry.group.estimated_reclaimable_bytes : entry.group.count,
    label: `${entry.host} · ${words(entry.kind)} · ${entry.group.count} · ${storage(entry.group.estimated_reclaimable_bytes)}`}));
  const nodes = [];
  const summary = element("p");
  summary.append(element("strong", storage(inspect.estimated_reclaimable_bytes), "figure"), ` estimated reclaimable · bar by ${sized ? "bytes" : "finding count"}`);
  nodes.push(summary);
  if (segments.some(({weight}) => weight)) nodes.push(segBar(segments, "Reclaimable storage by host and finding", findingInspector));
  const chips = element("div", undefined, "chips");
  for (const entry of groups) {
    const chip = button(undefined, () => findingInspector(entry));
    chip.append(element("i", undefined, `swatch ${entry.tone}`), `${short(entry.host, 14)} · ${words(entry.kind)} ${entry.group.count}`);
    chips.append(chip);
  }
  for (const report of inspect.hosts) {
    if (report.unavailable) chips.append(pill(`${report.id} · inspection unavailable`, "bad"));
    else if (report.error_count) chips.append(pill(`${report.id} · ${plural(report.error_count, "probe error")}`, "warn"));
  }
  nodes.push(chips.childElementCount ? chips : element("p", "No findings.", "hint"),
    tags(button("Preview cleanup (Plan → Confirm)", () => planAction("inspect.clean_preview"))));
  byId("hygiene").replaceChildren(...nodes);
}

function findingInspector({host, kind, group}) {
  const nodes = [values([["Host", host], ["Findings", group.count], ["Estimated reclaimable", storage(group.estimated_reclaimable_bytes)]]),
    element("h3", "Sample paths"), bullets(group.sample_paths, "paths")];
  if (group.count > group.sample_paths.length) nodes.push(element("p", `Showing ${group.sample_paths.length} of ${group.count} paths.`, "hint"));
  nodes.push(element("h3", "Preview the cleanup"), command("keel inspect --clean --dry-run"),
    tags(button("Preview cleanup (Plan → Confirm)", () => planAction("inspect.clean_preview")),
      button("Clean managed findings (Plan → Confirm)", () => planAction("inspect.clean"))));
  openDrawer("Hygiene finding", words(kind), nodes);
}

// Expand one five-field cron expression into the minutes it fires, in UTC.
function cronField(expression, low, high) {
  const hits = new Set();
  for (const part of expression.split(",")) {
    const match = /^(\*|\d+)(?:-(\d+))?(?:\/(\d+))?$/.exec(part);
    if (!match) return null;
    const from = match[1] === "*" ? low : Number(match[1]);
    const to = match[1] === "*" ? high : match[2] ? Number(match[2]) : match[3] ? high : from;
    const step = Number(match[3] ?? 1);
    if (!step || from < low || to > high) return null;
    for (let value = from; value <= to; value += step) hits.add(value);
  }
  return hits;
}

function cronFirings(cron, start, hours) {
  const fields = cron.trim().split(/\s+/);
  if (fields.length !== 5) return null;
  const [minute, hour, day, month, weekday] = [[0, 59], [0, 23], [1, 31], [1, 12], [0, 7]].map(([low, high], index) => cronField(fields[index], low, high));
  if (!minute || !hour || !day || !month || !weekday) return null;
  if (weekday.has(7)) weekday.add(0);
  const anyDay = fields[2] === "*", anyWeekday = fields[4] === "*";
  const firings = [];
  for (let offset = 0; offset < hours * 60; offset += 1) {
    const at = new Date(start + offset * 60000);
    if (!minute.has(at.getUTCMinutes()) || !hour.has(at.getUTCHours()) || !month.has(at.getUTCMonth() + 1)) continue;
    const onDay = day.has(at.getUTCDate()), onWeekday = weekday.has(at.getUTCDay());
    // Standard cron treats restricted day fields as alternatives.
    if (anyDay || anyWeekday ? onDay && onWeekday : onDay || onWeekday) firings.push(offset / (hours * 60));
  }
  return firings;
}

function renderSchedules() {
  const {schedules} = ui.snapshot;
  const target = byId("schedules");
  if (!schedules.length) {
    ui.motion.escapement = null;
    return target.replaceChildren(element("p", "No schedules declared in the fleet manifest.", "empty"));
  }
  const hours = ui.span;
  const now = Date.now();
  const start = Math.floor(now / 3600000) * 3600000;
  const ticks = [];
  // Ticks sit on whole UTC hours, so the week view can label each midnight.
  const step = hours > 24 ? 6 : 1;
  for (let hour = (step - new Date(start).getUTCHours() % step) % step; hour <= hours; hour += step) {
    const at = new Date(start + hour * 3600000);
    const label = hours > 24
      ? (at.getUTCHours() === 0 ? at.toLocaleDateString("en-GB", {weekday: "short", day: "2-digit", timeZone: "UTC"}) : null)
      : (at.getUTCHours() % 3 === 0 ? `${String(at.getUTCHours()).padStart(2, "0")}:00` : null);
    ticks.push({at: hour / hours, label});
  }
  const lanes = ["launchd", "systemd"].map((platform) => {
    const jobs = schedules.filter((timer) => Object.values(timer.platforms_by_host).includes(platform));
    const hosts = new Set(jobs.flatMap((timer) => Object.entries(timer.platforms_by_host).filter(([, kind]) => kind === platform).map(([host]) => host)));
    return {name: platform, note: hosts.size ? `${plural(hosts.size, "host")} · ${plural(jobs.length, "job")}` : "no jobs",
      jobs: jobs.map((timer) => {
        const marks = cronFirings(timer.cron, start, hours) ?? [];
        const due = timer.next_due_utc ? (Date.parse(timer.next_due_utc) - start) / (hours * 3600000) : null;
        return {id: timer.id, marks, band: marks.length > 160, next: due != null && due >= 0 && due <= 1 ? due : null,
          tone: timer.dry_run === false ? "warn" : "", label: `${timer.id}, ${timer.kind}, cron ${timer.cron}, ${plural(marks.length, "firing")} in view`};
      })};
  });
  const diagram = escapementDiagram({ticks, lanes, now: (now - start) / (hours * 3600000)}, scheduleInspector);
  ui.motion.escapement = diagram;
  target.replaceChildren(diagram.root);
  Motion.kick();
}

function scheduleInspector(id) {
  const timer = ui.snapshot.schedules.find((entry) => entry.id === id);
  const firings = cronFirings(timer.cron, Date.now(), 24);
  openDrawer("Schedule escapement", timer.id, [
    tags(pill(timer.kind), timer.dry_run == null ? null : pill(timer.dry_run ? "Dry run" : "Dry run off", timer.dry_run ? "good" : "warn")),
    values([["Cron (UTC)", timer.cron], ["Next due (UTC)", timer.next_due_utc?.replace("T", " ").replace("Z", "") ?? "Unavailable"],
      ["Firings in the next 24 h", firings ? firings.length : "Cron not parsed"], ["Target", timer.host === "all" ? "All hosts" : timer.host]]),
    element("h3", "Timer platform by host"), values(Object.entries(timer.platforms_by_host)),
    element("h3", "Check from the CLI"), command("keel schedule next --config fleet.yaml")
  ]);
}

// --- Method: projection fan, hook conveyor and skill heatmap -----------------

function outlineNodes(outline, label) {
  if (!outline) return [];
  return [element("h3", label), values([["Lines", outline.lines], ["Bytes", outline.bytes.toLocaleString()]]),
    outline.headings.length ? bullets(outline.headings) : element("p", "No level-two headings.", "hint")];
}

function projectionInspector(row) {
  const {core, invariants, rules} = ui.method;
  if (!row) {
    return openDrawer("Rule projection", "core.md", [
      core ? null : element("p", "Set method.path in fleet.yaml to compare projections.", "hint"),
      ...outlineNodes(core, "Shared source"),
      invariants ? values([["invariants.json", `${invariants.lines} lines · ${invariants.bytes.toLocaleString()} B`]]) : null,
      element("p", `${plural(rules.length, "path-scoped rule")} project alongside the core.`, "hint"), command("keel method --json")
    ]);
  }
  return openDrawer("Rule projection", `${harnessNames[row.harness] ?? row.harness} · ${row.template}`, [
    tags(pill(projectionLabels[row.sync_status], {synced: "good", drifted: "warn"}[row.sync_status] ?? ""),
      pill(row.has_managed_markers ? "Managed markers found" : "Managed markers absent")),
    values([["Installed path", row.path], ["Present", String(row.present)]]),
    ...(row.present ? outlineNodes(row, "Installed outline") : []), ...outlineNodes(row.source, "Template"),
    element("h3", "Check from the CLI"), command("keel method --json")
  ]);
}

function rulesInspector() {
  const {rules} = ui.method;
  openDrawer("Path-scoped rules", plural(rules.length, "rule"), rules.length ? rules.map((rule) => {
    const card = element("article", undefined, "card");
    card.append(element("h4", rule.name), rule.summary ? element("p", rule.summary, "hint") : "",
      values([["Paths", rule.globs.length ? rule.globs.join(", ") : "All paths"],
        ["Harnesses", rule.harnesses.map((name) => harnessNames[name] ?? name).join(", ") || "—"]]));
    return card;
  }) : [element("p", "No path-scoped rules found.", "hint")]);
}

function hookInspector(stage) {
  const hooks = ui.method.hooks.filter((hook) => hook.stage === stage);
  openDrawer("Hook gate conveyor", stage === "Unknown" ? "Unmapped stage" : stage, hooks.length ? hooks.map((hook) => {
    const guard = hook.role === "guard";
    const card = element("article", undefined, `card ${guard ? "bad" : ""}`);
    card.append(tags(pill(guard ? "Guard gate · blocks on exit 2" : "Advisor tap · annotates only", guard ? "bad" : "")),
      element("h4", hook.name), element("p", `Wired for ${hook.wired_harnesses.map((name) => harnessNames[name] ?? name).join(", ") || "no harness"}`, "hint"));
    return card;
  }) : [element("p", "No hooks at this stage.", "hint")]);
}

function renderConveyor() {
  const {hooks, trigger_count: triggers, mapped_skills: mapped} = ui.method;
  const filter = ui.hookFilter;
  const stages = methodStages.map((name) => {
    const here = hooks.filter((hook) => hook.stage === name);
    const guards = here.filter(({role}) => role === "guard").length;
    const advisors = here.length - guards;
    return {name, guards, advisors, dim: filter === "guard" ? "advisor" : filter === "advisor" ? "guard" : "",
      guardWords: plural(guards, "guard gate"), guardNote: "detent · blocks on exit 2", advisorWords: plural(advisors, "advisor tap"),
      emptyWords: "No hooks", label: `${name}: ${plural(guards, "guard gate")}, ${plural(advisors, "advisor tap")}`};
  });
  const diagram = conveyorDiagram(stages, hookInspector);
  ui.motion.conveyor = diagram;
  byId("method-conveyor").replaceChildren(diagram.root);
  const unmapped = hooks.filter((hook) => hook.stage === "Unknown").length;
  const chips = [["all", "All"], ["guard", "Guards"], ["advisor", "Advisors"]].map(([value, label]) => {
    const chip = button(label, () => {
      ui.hookFilter = value;
      renderConveyor();
    });
    chip.setAttribute("aria-pressed", value === filter);
    return chip;
  });
  if (unmapped) chips.push(button(`Unmapped · ${unmapped}`, () => hookInspector("Unknown")));
  if (triggers) {
    chips.push(button(`Skill routing · ${triggers}`, () => openDrawer("Hook gate conveyor", "Skill routing",
      [element("p", `${plural(triggers, "trigger entry")} route prompts to skills.`, "hint"), tags(...mapped.map((name) => pill(name)))])));
  }
  byId("method-hook-filters").replaceChildren(...chips);
  Motion.kick();
}

const reviewAdvice = {
  review_needed: "Review backpass flags and recent friction before changing this skill.",
  active: "Continue observing recent invocations and friction.",
  dormant: "Check whether this skill still needs startup context or should be archived.",
  unobserved: "Collect local history or backpass receipts before assessing this skill."
};

function skillInspector(skill) {
  const list = (items, empty = "—") => items.length ? items.join(", ") : empty;
  openDrawer("Skill", skill.name, [
    tags(pill(...healthStates[skill.health_status]), ...skill.review_flags.map((flag) => pill(words(flag), "warn"))),
    skill.description ? element("p", skill.description) : null,
    values([["7d / 30d / Total", `${skill.invocations_7d} / ${skill.invocations_30d} / ${skill.invocations_total}`],
      ["Last invoked (UTC)", skill.last_invoked_utc ?? "—"], ["Friction count", skill.friction_count.toLocaleString()],
      ["Observed harnesses", list(skill.harnesses.map((name) => harnessNames[name] ?? name))], ["Catalog sources", list(skill.sources)],
      ["Trigger phrases", list(skill.triggers)]]),
    element("h3", "Review recommendation"), element("p", reviewAdvice[skill.health_status], "hint")
  ]);
}

// Tiles replace the skill table. Tone carries health and depth carries use.
function renderSkills() {
  const query = byId("method-search").value.trim().toLowerCase();
  const all = ui.method.skills;
  let matches = 0;
  const shelves = Object.entries(healthStates).map(([state, [label, tone]]) => {
    const rows = all.filter((skill) => skill.health_status === state).sort((a, b) => b.invocations_30d - a.invocations_30d);
    if (!rows.length && state === "unobserved") return null;
    const shelf = element("section", undefined, `shelf ${tone}`);
    const title = element("h3", label);
    title.append(element("span", rows.length, "mono"));
    const tiles = element("div", undefined, "shelf-tiles");
    for (const skill of rows) {
      const hit = Boolean(query) && [skill.name, skill.description ?? "", ...skill.triggers].some((text) => text.toLowerCase().includes(query));
      matches += Number(hit);
      const uses = skill.invocations_30d;
      const heat = uses >= 30 ? 4 : uses >= 10 ? 3 : uses >= 3 ? 2 : uses >= 1 ? 1 : 0;
      const tile = button(skill.name, () => skillInspector(skill), `skill heat-${heat} ${hit ? "is-match" : query ? "is-dim" : ""}`);
      tile.title = `${skill.name} · ${uses} uses in 30 days`;
      tiles.append(tile);
    }
    if (!rows.length) tiles.append(element("span", "None", "hint"));
    shelf.append(title, tiles);
    return shelf;
  }).filter(Boolean);
  byId("method-shelves").replaceChildren(...shelves);
  byId("method-skill-count").textContent = !all.length ? "No installed skills found."
    : query ? `${matches} of ${plural(all.length, "skill")} match` : plural(all.length, "skill");
}

function catalogInspector(label, items) {
  openDrawer("Method catalog", label, items.length ? items.map((item) => {
    const card = element("article", undefined, "card");
    card.append(element("h4", item.name ?? item.title), item.description ? element("p", item.description, "hint") : "");
    if (item.approve_command) card.append(tags(pill(`${item.id} · ${item.kind}`)), command(item.approve_command));
    return card;
  }) : [element("p", "No entries found.", "hint")]);
}

function renderMethod(result) {
  ui.method = result;
  byId("method-fan").replaceChildren(fanDiagram(result.core, result.instructions, projectionInspector));
  const invariants = result.invariants ? [pill(`invariants.json · ${result.invariants.lines} ln`)] : [];
  byId("method-rules").replaceChildren(button(`Path-scoped rules · ${result.rules.length}`, rulesInspector), ...invariants);
  renderConveyor();
  renderSkills();
  const catalog = [["Playbooks", result.playbooks], ["Stack packs", result.packs], ["Subagents", result.subagents],
    ["Harness profiles", result.harness_profiles]].map(([label, items]) => button(`${label} · ${items.length}`, () => catalogInspector(label, items)));
  if (result.kb) {
    catalog.push(button(`KB queue · ${result.kb.pending.length}`, () => catalogInspector(
      `KB queue · ${result.kb.decisions} decisions · ${result.kb.lessons} lessons`, result.kb.pending)));
  }
  byId("method-catalog").replaceChildren(...catalog);
  byId("method-status").textContent = `${result.cached ? "Cached" : "Updated"} · ${result.telemetry_sources.length
    ? "counts reflect sampled local history" : "no local history observed"}`;
  renderMemory();
}

// --- Shared v2 pieces ---------------------------------------------------------

const mib = (bytes) => `${(bytes / MIB).toFixed(1)} MiB`;
const stamp = (utc) => utc ? utc.replace("T", " ").slice(0, 16) : "time unknown";
const took = (ms) => ms == null ? "–" : ms >= 1000 ? `${(ms / 1000).toFixed(1)} s` : `${Math.round(ms)} ms`;
const runTone = (status) => /fail|error/.test(status) ? "bad" : /succe|ok|complete/.test(status) ? "good" : /run|queue/.test(status) ? "warn" : "";
// A hint that reads as a sentence stays prose. Anything else is a command.
const hintNode = (hint) => /^[A-Z][a-z]+ /.test(hint) ? element("p", hint, "hint") : command(hint);

function banner(tone, title, ...lines) {
  const node = element("div", undefined, `banner ${tone}`);
  node.append(element("strong", title), ...lines.filter(Boolean).map((line) => typeof line === "string" ? element("p", line) : line));
  return node;
}

// Only an http or https address from the API becomes a link.
function ext(url, label = "Open in MLflow UI ↗") {
  if (!/^https?:\/\//.test(url ?? "")) return null;
  const link = element("a", label, "ext");
  Object.assign(link, {href: url, target: "_blank", rel: "noopener noreferrer"});
  return link;
}

function copyButton(text) {
  const control = button("Copy command", async () => {
    try {
      await navigator.clipboard.writeText(text);
      note("copy-status", `Copied ${text}`);
      control.textContent = "Copied";
    } catch {
      openDrawer("Recovery command", "Copy by hand", [command(text)]);
    }
  });
  control.title = text;
  control.setAttribute("aria-label", `Copy ${text}`);
  return control;
}

// A filled dot means present and a hollow ring means missing.
function checks(rows, cssClass = "") {
  const list = element("div", undefined, `checks ${cssClass}`);
  for (const [label, on] of rows) {
    const item = element("span", label, on ? "on" : "");
    item.append(element("i", on ? ", present" : ", missing", "sr-only"));
    list.append(item);
  }
  return list;
}

function listRow(title, tag, sub, action) {
  const row = action ? button(undefined, action, "row") : element("div", undefined, "row");
  const top = element("span", undefined, "row-top");
  top.append(element("span", title), tag ? element("span", tag, "hint") : "");
  row.append(top, sub ? element("span", sub, "hint") : "");
  return row;
}

// --- Console mode, decisions and sign-in health -------------------------------

const modes = {
  local_interactive: ["Interactive", "good", "This loopback console can run guarded actions. Each one needs a plan and an explicit confirm."],
  read_only: ["Read-Only", "", "The console was started with --read-only, so every action is disabled."],
  tailnet_read_only: ["Tailnet Read-Only", "", "This page arrived over the tailnet. Actions run only from the loopback console on the host itself."],
  token_required: ["Read-Only", "", "This page has no session token. Open the console from its loopback address to run actions."]
};
const modeView = () => modes[ui.session?.mode] ?? modes.read_only;

async function loadSession() {
  try {
    ui.session = await fetchJson("/api/auth/session");
  } catch {
    ui.session = {interactive: false, mode: "read_only"};
  }
  const [label, tone] = modeView();
  byId("mode").textContent = label;
  byId("mode").className = `mode ${tone}`;
}

async function post(path, body = {}) {
  const response = await fetch(path, {method: "POST", body: JSON.stringify(body),
    headers: {"Content-Type": "application/json", "X-Keel-Token": ui.session?.csrf_token ?? ""}});
  if (!response.ok) throw Object.assign(new Error(`Request failed (${response.status})`), {status: response.status});
  return response.json();
}

const severities = {urgent: ["Urgent", "bad"], warning: ["Warning", "warn"], info: ["Info", ""]};
const sourceNames = {keel_account: "Account", keel_coordinator: "Coordinator", keel_job: "Job", coordinator_hold: "Hold"};

// Repeats of one ask on one host collapse into a single counted entry.
function grouped(items, key) {
  const groups = new Map();
  for (const item of items) {
    const id = key(item);
    if (groups.has(id)) groups.get(id).count += 1;
    else groups.set(id, {...item, count: 1});
  }
  return [...groups.values()];
}
const inFactory = (item) => {
  if (!ui.factory) return true;
  if (item.factory) return item.factory === ui.factory;
  if (item.source === "keel_loop") {
    const loop = ui.loops.find((entry) => entry.milestone_id === item.id.slice(5));
    return loop?.factory === ui.factory;
  }
  if (!item.project) return false;
  const factory = ui.factories.find((entry) => entry.id === ui.factory);
  return item.project === factory?.id || factory?.repos?.some((repo) => repo.path === item.project
    || repo.path.endsWith(`/${item.project}`)) || false;
};
const decisionGroups = () => grouped((ui.decisions?.items ?? []).filter(inFactory), (item) => [item.severity, item.source, item.host, item.title, item.command_hint].join("|"));

function renderDecisions(result) {
  ui.decisions = result.status ? null : result;
  const visible = (ui.decisions?.items ?? []).filter(inFactory);
  const urgent = visible.filter((item) => item.severity === "urgent").length;
  const warnings = visible.filter((item) => item.severity === "warning").length;
  const count = byId("waiting-count");
  count.textContent = !ui.decisions ? "–" : urgent ? `${urgent} urgent` : warnings ? plural(warnings, "warning") : "clear";
  count.className = `count ${!ui.decisions ? "" : urgent ? "bad" : warnings ? "warn" : "good"}`;
}

// Account decisions arrive as "label: auth_state"; show the state in words.
const decisionTitle = (item) => item.source === "keel_account"
  ? item.title.replace(/: ([a-z_]+)$/, (whole, state) => authStates[state] ? `: ${authStates[state][0]}` : whole) : item.title;

function waitingDrawer() {
  const report = ui.decisions;
  if (!report) return openDrawer("Waiting on you", "Decision queue", [element("p", "The decision queue is still loading or unavailable.", "hint")]);
  return openDrawer("Waiting on you", `${urgentCount()} urgent · ${plural(warningCount(), "warning")}`, decisionGroups().length ? decisionGroups().map((item) => {
    const [label, tone] = severities[item.severity] ?? severities.info;
    const card = element("article", undefined, `card ${tone}`);
    card.append(tags(pill(label, tone), pill(sourceNames[item.source] ?? item.source), pill(item.host), item.count > 1 ? pill(`×${item.count}`) : null),
      element("h4", decisionTitle(item)), element("p", item.why, "hint"));
    if (item.command_hint) card.append(hintNode(item.command_hint));
    if (item.source === "keel_job") card.append(button("Open job", () => jobInspector(item.id.slice(4))));
    return card;
  }) : [element("p", ui.factory ? "No factory-scoped decisions. Select All Factories for the fleet queue." : "Nothing is waiting on you.", "hint"),
    ui.factory ? null : command("keel decisions --json")]);
}
const urgentCount = () => (ui.decisions?.items ?? []).filter((item) => inFactory(item) && item.severity === "urgent").length;
const warningCount = () => (ui.decisions?.items ?? []).filter((item) => inFactory(item) && item.severity === "warning").length;

const authStates = {
  signed_in: ["Signed in", "good"], keychain_locked: ["Keychain locked", "bad"], sign_in_required: ["Sign-in required", "bad"],
  stale: ["Stale · Floor Untrusted", "warn"], missing_profile: ["Missing profile", "bad"], unavailable: ["Unavailable", ""]
};
const authAdvice = {
  signed_in: "Fresh sign-in evidence. Nothing to do.",
  keychain_locked: "The credential store refused a silent read. Unlock it once from a terminal on that host.",
  sign_in_required: "The profile has no valid credentials. Sign in again on that host.",
  stale: "Quota evidence is stale, so the quota floor cannot be trusted until it refreshes.",
  missing_profile: "The declared profile directory does not exist on that host.",
  unavailable: "The quota probe did not answer on that host."
};
const profileFlags = (profile) => [profile.pak_drifted ? "PAK drift" : null, profile.path_drift ? "Path drift" : null,
  profile.trace_aligned ? null : "Trace unaligned"].filter(Boolean);

// Sign-in, quota-floor and session-bloat callouts for one host, worst first.
function hostIssues(id) {
  const issues = [];
  const mate = ui.mates?.hosts.find((entry) => entry.host === id);
  if (mate?.floor_bypassed) {
    issues.push({tone: "bad", label: "Quota Floor Bypassed", detail: `${mate.role} · floor ${mate.floor_min_percent}%`,
      command: ui.mates.recommendations.find((rec) => rec.host === id && rec.kind === "floor_bypassed")?.command_hint});
  }
  for (const profile of ui.accounts?.profiles ?? []) {
    const [label, tone] = authStates[profile.auth_state] ?? authStates.unavailable;
    if (profile.host === id && tone && tone !== "good") issues.push({tone, label, detail: profile.label, command: profile.recovery_command});
  }
  const bloated = mate?.bloated_sessions ?? [];
  if (bloated.length) {
    issues.push({tone: bloated.some((session) => session.bloat_level === "red") ? "bad" : "warn",
      label: plural(bloated.length, "bloated session"), detail: mate.role});
  }
  return issues.sort((a, b) => Number(b.tone === "bad") - Number(a.tone === "bad"));
}

function renderAccounts(result) {
  ui.accounts = result.status ? null : result;
  renderFloor();
  const table = byId("acct-table");
  if (!ui.accounts) {
    table.replaceChildren();
    return note("acct-status", "Account probe unavailable.");
  }
  const {profiles, hosts, summary} = ui.accounts;
  const head = element("tr");
  head.append(element("th", "Profile"), ...hosts.map(({host, reachable}) => {
    const column = element("th", short(host, 22));
    column.scope = "col";
    if (!reachable) column.append(" ", pill("Unreachable", "bad"));
    return column;
  }));
  const body = element("tbody");
  for (const id of new Set(profiles.map((profile) => profile.id))) {
    const line = element("tr");
    const heading = element("th", id);
    heading.scope = "row";
    line.append(heading, ...hosts.map(({host}) => {
      const profile = profiles.find((entry) => entry.host === host && entry.id === id);
      const cell = element("td");
      if (!profile) {
        cell.append(element("span", "–", "hint"));
        return cell;
      }
      const [label, tone] = authStates[profile.auth_state] ?? authStates.unavailable;
      const box = element("div", undefined, "acct-cell");
      box.append(button(`${label}${profile.remaining_percent == null ? "" : ` · ${profile.remaining_percent}%`}`, () => accountInspector(profile), `pill ${tone}`),
        profile.windows?.length > 1 ? element("span", windowSummary(profile.windows), "hint acct-windows") : "",
        ...profileFlags(profile).map((flag) => pill(flag, "warn")), profile.recovery_command ? copyButton(profile.recovery_command) : "");
      cell.append(box);
      return cell;
    }));
    body.append(line);
  }
  const thead = element("thead");
  thead.append(head);
  table.replaceChildren(thead, body);
  const waiting = profiles.filter((profile) => profile.needs_attention).length;
  note("acct-status", `${summary.signed_in} / ${summary.total_checks} signed in · ${waiting} need attention · ${plural(hosts.length, "host")}`);
}

function accountInspector(profile) {
  const [label, tone] = authStates[profile.auth_state] ?? authStates.unavailable;
  openDrawer(`Account · ${profile.host}`, profile.label, [
    tags(pill(label, tone), pill(harnessNames[profile.harness] ?? profile.harness), ...profileFlags(profile).map((flag) => pill(flag, "warn"))),
    element("p", authAdvice[profile.auth_state] ?? authAdvice.unavailable, "hint"),
    values([["Host", profile.host], ["Profile", profile.id], ["Config directory", profile.config_dir ?? "Harness default"],
      ["Quota remaining", profile.remaining_percent == null ? "Not reported" : `${profile.remaining_percent}%`],
      ["Profile directory", profile.exists ? "Present" : "Missing"], ["Rule files", profile.rules_md_count],
      ["Instruction bytes", profile.instruction_bytes.toLocaleString()], ["Trace export", profile.trace_aligned ? "Aligned" : "Not aligned"],
      ["Alternate directories", profile.alternate_dirs.join(", ")]]),
    profile.recovery_command ? element("h3", "Recovery command") : null, profile.recovery_command ? command(profile.recovery_command) : null,
    element("h3", "Check from the CLI"), command("keel accounts --config fleet.yaml --json")
  ]);
}

// --- Method: coordinator and mate hygiene --------------------------------------

const AGENTS_BUDGET_BYTES = 12288;

function showPane(pane) {
  ui.pane = pane;
  for (const control of byId("method-tabs").children) control.setAttribute("aria-pressed", control.dataset.pane === pane);
  byId("pane-skills").hidden = pane !== "skills";
  byId("pane-mates").hidden = pane !== "mates";
  showView("method");
}

function bloatRow(session, host) {
  const row = element("div", undefined, "slug");
  row.append(pill(mib(session.size_bytes), session.bloat_level === "red" ? "bad" : "warn"), session.is_coordinator ? pill("Coordinator") : "",
    element("span", `${host ? `${host} · ` : ""}${session.project_slug.replace(/^-(Users|home)-[^-]+-+/, "")}`));
  row.title = session.project_slug;
  return row;
}

function mateCard(mate) {
  const recs = grouped(ui.mates.recommendations.filter((rec) => rec.host === mate.host), (rec) => rec.kind + rec.severity)
    .sort((a, b) => Number(b.severity === "urgent") - Number(a.severity === "urgent"));
  const card = element("article", undefined, "sheet");
  const head = element("header", undefined, "sheet-head");
  head.append(element("h2", mate.host), pill(mate.role), pill(mate.active_process ? `Active${mate.active_model ? ` · ${mate.active_model}` : ""}` : "Idle"));
  const body = element("div", undefined, "mate-body");
  if (!mate.reachable || !mate.checkout_present) {
    body.append(banner("warn", mate.reachable ? "Coordinator checkout not found" : "Host unreachable", "The hygiene probe could not read this coordinator."));
  }
  if (mate.floor_bypassed) {
    body.append(banner("bad", "Quota Floor Bypassed", `The ${mate.floor_min_percent}% floor has no fresh sign-in evidence, so dispatch can overrun it.`,
      hintNode(recs.find((rec) => rec.kind === "floor_bypassed")?.command_hint ?? "quota-axi --allow-keychain-prompt")));
  } else if (mate.floor_min_percent != null) {
    body.append(tags(pill(`Quota floor ${mate.floor_min_percent}% enforced`, "good")));
  }
  body.append(gaugeRow("AGENTS.md", `${Math.round(mate.agents_md_bytes / 1024)} KiB / 12 KiB · ${mate.agents_md_lines} ln`,
    {ratio: mate.agents_md_bytes / (AGENTS_BUDGET_BYTES * 2), tone: mate.oversized_agents_md ? "bad" : "", mark: 0.5}),
  element("p", mate.oversized_agents_md ? "Over the 12 KiB or 150 line budget. Every coordinator turn pays for it." : "Within the 12 KiB and 150 line budget.",
    `hint ${mate.oversized_agents_md ? "bad" : ""}`));
  const sessions = mate.bloated_sessions;
  body.append(element("h3", `Bloated sessions · ${sessions.length}`));
  if (sessions.length) {
    body.append(...sessions.slice(0, 5).map((session) => bloatRow(session)));
    if (sessions.length > 5) {
      const more = element("details");
      more.append(element("summary", `${sessions.length - 5} more`), ...sessions.slice(5).map((session) => bloatRow(session)));
      body.append(more);
    }
    body.append(element("p", "Amber from 1 MiB, red from 2 MiB.", "hint"));
  } else {
    body.append(element("p", "No session is over 1 MiB.", "hint"));
  }
  body.append(element("h3", `Recommendations · ${recs.length}`));
  recs.forEach((rec, index) => {
    const [label, tone] = severities[rec.severity] ?? severities.info;
    const item = element("article", undefined, `card ${tone}`);
    item.append(tags(pill(`${index + 1} · ${label}`, tone), rec.count > 1 ? pill(`×${rec.count}`) : null), element("h4", rec.title), element("p", rec.detail, "hint"));
    if (rec.command_hint) item.append(hintNode(rec.command_hint));
    body.append(item);
  });
  if (!recs.length) body.append(element("p", "No hygiene recommendations.", "hint"));
  card.append(head, body);
  return card;
}

function renderMates(result) {
  ui.mates = result.status ? null : result;
  renderFloor();
  renderSessionPanel();
  const pane = byId("pane-mates");
  if (!ui.mates) {
    pane.replaceChildren(element("p", "Coordinator probe unavailable.", "empty"));
    return note("mates-status", "Coordinator probe unavailable.");
  }
  const {hosts, recommendations} = ui.mates;
  const urgent = recommendations.filter((rec) => rec.severity === "urgent").length;
  note("mates-status", `${plural(hosts.length, "coordinator host")} · ${urgent} urgent · ${plural(recommendations.length - urgent, "warning")}`);
  pane.replaceChildren(...(hosts.length ? hosts.map(mateCard)
    : [element("p", "No coordinator or mate is declared. Give a host the firstmate or second-mate capability in fleet.yaml.", "empty")]));
}

// --- Flows: trace story and session panel ---------------------------------------

const traceWords = {
  auth_required: ["Trace sign-in required", "Initialize trace authentication on the host, then refresh."],
  unconfigured: ["No trace store declared", "Declare topology.tracing in fleet.yaml, then refresh."],
  unavailable: ["MLflow did not answer", "The trace service did not reply inside the probe deadline. Check the tracing pipeline, then refresh."]
};
const stepKinds = {prompt: "Prompt", llm: "LLM", tool: "Tool", retry_loop: "Retry loop", error: "Error", answer: "Answer"};

function renderTraces(result) {
  ui.traces = result;
  const rows = (result.traces ?? []).filter(inFactory);
  const link = ext(result.mlflow_ui_url);
  byId("mlflow-link").hidden = !link;
  if (link) byId("mlflow-link").href = link.href;
  note("story-status", result.status === "ok" ? plural(rows.length, "trace") : traceWords[result.status]?.[0] ?? "Traces unavailable");
  byId("trace-list").hidden = !rows.length;
  byId("trace-list").replaceChildren(...rows.map((row) => {
    const item = listRow(row.summary_title, `${row.duration_ms ?? "–"} ms`, [`Project: ${row.project ?? "Unreported"}`,
      `Harness: ${row.harness ?? "Unreported"}`, `Model: ${row.model ?? "Unreported"}`,
      plural(row.span_count, "span"), plural(row.tool_calls, "tool call"), row.state].filter(Boolean).join(" · "),
      () => openTrace(row));
    item.setAttribute("aria-pressed", row.trace_id === ui.trace);
    if (row.arize_loop_warning) item.append(pill("Retry loop", "warn"));
    return item;
  }));
  if (rows.some((row) => row.trace_id === ui.trace)) return;
  ui.trace = null;
  const [title, why] = traceWords[result.status] ?? ["Trace stories", rows.length ? "Select a trace to read it as a story of steps."
    : ui.factory ? "No factory-scoped traces were returned. Select All Factories for the fleet trace list." : "MLflow has no traces yet."];
  byId("trace-story").replaceChildren(banner(result.status === "ok" ? "" : "warn", title, why),
    result.status === "auth_required" ? command(result.setup_hint || "keel tracing auth init --config <fleet.yaml> --provision --apply") : "");
}

async function openTrace(row) {
  ui.trace = row.trace_id;
  for (const item of byId("trace-list").children) item.setAttribute("aria-pressed", false);
  const target = byId("trace-story");
  target.replaceChildren(element("p", "Reading the trace…", "hint"));
  let story;
  try {
    story = await fetchJson(`/api/traces/${row.trace_id}`);
  } catch {
    story = {status: "unavailable"};
  }
  if (ui.trace !== row.trace_id) return;
  renderTraces(ui.traces);
  target.replaceChildren(...storyNodes(story, row));
  target.scrollTop = 0;
}

function storyNodes(story, row) {
  if (story.status !== "ok") return [banner("warn", ...(traceWords[story.status] ?? traceWords.unavailable)),
    story.status === "auth_required" ? command(story.setup_hint || "keel tracing auth init --config <fleet.yaml> --provision --apply") : null].filter(Boolean);
  const nodes = [banner(story.arize_loop_warning ? "warn" : "good", story.headline),
    tags(pill(row.summary_title), pill(took(row.duration_ms)), ...[row.project ?? "Project unreported",
      row.harness ?? "Harness unreported", row.model ?? "Model unreported"].map((value) => pill(value)),
    pill(plural(story.steps.length, "step")), pill("[REDACTED]", "good"), ext(story.mlflow_link))];
  if (story.arize_loop_warning) {
    nodes.push(banner("bad", "Arize retry-loop warning", `${story.max_consecutive_retries} consecutive retries. The agent repeated a failing step instead of changing approach.`));
  }
  const list = element("ol", undefined, "steps");
  for (const step of story.steps) {
    const slow = step.step_id === story.slowest_step_id;
    const item = element("li", undefined, `step k-${step.kind} ${slow ? "is-slow" : ""}`);
    item.append(element("span", stepKinds[step.kind] ?? step.kind, "step-kind"), element("span", step.label, "step-label"),
      element("span", `${took(step.duration_ms)} · ${step.pct_of_total}%`, "mono"),
      barGauge({ratio: step.pct_of_total / 100, tone: step.kind === "error" ? "bad" : slow || step.kind === "retry_loop" ? "warn" : "", label: `${step.label}: ${step.pct_of_total}% of the trace`}));
    const marks = [slow ? pill("Slowest step", "warn") : null, step.retry_count ? pill(`${step.retry_count} retries`, "warn") : null,
      step.status === "ok" ? null : pill(step.status, "bad")].filter(Boolean);
    if (marks.length) item.append(tags(...marks));
    if (step.preview) item.append(element("p", step.preview, "hint mono"));
    list.append(item);
  }
  nodes.push(list);
  if (!story.steps.length) nodes.push(element("p", "This trace has no prompt, model, tool or answer spans.", "hint"));
  return nodes;
}

function renderSessionPanel() {
  const recent = element("div");
  recent.append(element("h3", "Recent"), ...(ui.sessions?.recent ?? []).map((session) => listRow(
    `${harnessNames[session.harness] ?? session.harness} · ${plural(session.turn_count, "turn")}`, stamp(session.updated_utc),
    session.preview || session.session_id, () => sessionDrawer(session.session_id))));
  if (!ui.sessions) recent.append(listRow(ui.sessionsNote));
  const rows = (ui.mates?.hosts ?? []).flatMap((mate) => mate.bloated_sessions.map((session) => [session, mate.host]))
    .sort((a, b) => b[0].size_bytes - a[0].size_bytes);
  const bloated = element("div");
  bloated.append(element("h3", `Bloated · ${rows.length}`), ...rows.slice(0, 12).map(([session, host]) => bloatRow(session, host)));
  if (!rows.length) bloated.append(listRow(ui.mates ? "No session is over 1 MiB." : "Waiting for the coordinator probe…"));
  byId("sess-list").replaceChildren(recent, bloated);
}

// Bounded, redacted turns of one session, for the drawer and the palette.
async function sessionNodes(id, from, mark, page) {
  let result;
  try {
    result = await fetchJson(`/api/sessions/${id}?from=${from}&to=${from + 40}`);
  } catch {
    return [banner("warn", "Session unavailable", "The transcript could not be read.")];
  }
  const nodes = [tags(pill("[REDACTED]", "good"), pill(`Turns ${result.from}–${result.to} of ${result.total_turns}`),
    result.truncated ? pill("Byte cap reached", "warn") : null)];
  for (const turn of result.turns) {
    const card = element("article", undefined, `turn ${turn.role === "user" ? "user" : ""} ${turn.index === mark ? "is-current" : ""}`);
    card.append(element("p", `${turn.index} · ${turn.role}${turn.timestamp_utc ? ` · ${stamp(turn.timestamp_utc)}` : ""}`, "eyebrow"),
      element("pre", short(turn.text, 1600)));
    nodes.push(card);
  }
  nodes.push(tags(result.from > 0 ? button("Earlier turns", () => page(Math.max(0, result.from - 40))) : null,
    result.to < result.total_turns ? button("Later turns", () => page(result.to)) : null), command(`keel sessions read ${id} --from ${result.from}`));
  return nodes;
}

async function sessionDrawer(id, from = 0) {
  const eyebrow = "L2 session · redacted turns";
  const seq = openDrawer(eyebrow, id, [element("p", "Loading redacted turns…", "hint")]);
  const nodes = await sessionNodes(id, from, undefined, (next) => sessionDrawer(id, next));
  if (ui.seq === seq) openDrawer(eyebrow, id, nodes);
}

// --- Search palette --------------------------------------------------------------

const palette = {rows: [], at: 0, seq: 0, view: 0, timer: 0, harness: ""};

function markPalette(index) {
  const count = palette.rows.length;
  palette.at = count ? (index + count) % count : 0;
  palette.rows.forEach((row, at) => row.classList.toggle("is-active", at === palette.at));
  palette.rows[palette.at]?.scrollIntoView({block: "nearest"});
}

function drawPalette(groups, message) {
  const nodes = [];
  palette.rows = [];
  for (const [label, rows] of groups) {
    if (!rows.length) continue;
    nodes.push(element("h3", label), ...rows);
    palette.rows.push(...rows);
  }
  byId("palette-results").replaceChildren(...nodes);
  note("palette-note", message);
  markPalette(0);
}

async function paletteSession(id, from, mark) {
  const view = byId("palette-view");
  const token = palette.view += 1;
  view.hidden = false;
  byId("palette-body").classList.add("has-view");
  view.replaceChildren(element("p", "Loading redacted turns…", "hint"));
  const nodes = await sessionNodes(id, from, mark, (next) => paletteSession(id, next, mark));
  if (token !== palette.view) return;
  view.replaceChildren(element("h4", id), ...nodes);
  view.scrollTop = 0;
  view.querySelector(".is-current")?.scrollIntoView({block: "center"});
}

function searchPalette() {
  const query = byId("palette-input").value.trim();
  const needle = query.toLowerCase();
  const leave = (action) => () => {
    byId("palette").close();
    action();
  };
  window.clearTimeout(palette.timer);
  const seq = palette.seq += 1;
  if (!needle) {
    return drawPalette([["Recent sessions", (ui.sessions?.recent ?? []).map((session) => listRow(
      `${harnessNames[session.harness] ?? session.harness} · ${plural(session.turn_count, "turn")}`, stamp(session.updated_utc),
      session.preview || session.session_id, () => paletteSession(session.session_id, 0)))]],
    "Type to search session turns, projects and open decisions. Previews are redacted.");
  }
  const projects = (ui.projects?.projects ?? []).filter((project) => project.name.toLowerCase().includes(needle)).slice(0, 6)
    .map((project) => listRow(project.name, projectKinds[project.kind]?.[0], `Health ${project.health_score} · ${project.delivery.branch ?? "no branch"}`,
      leave(() => {
        showView("projects");
        projectInspector(project);
      })));
  const decisions = decisionGroups().filter((item) => `${item.title} ${item.host} ${item.why}`.toLowerCase().includes(needle)).slice(0, 5)
    .map((item) => listRow(decisionTitle(item), item.host, item.why, leave(waitingDrawer)));
  const local = [["Projects", projects], ["Waiting on you", decisions]];
  drawPalette(local, "Searching sessions…");
  palette.timer = window.setTimeout(async () => {
    let hits = null;
    try {
      hits = (await fetchJson(`/api/sessions/search?q=${encodeURIComponent(query)}&limit=12${palette.harness ? `&harness=${palette.harness}` : ""}`)).hits;
    } catch {
      // A query without a word is rejected. The local results stay.
    }
    if (seq !== palette.seq) return;
    const sessions = (hits ?? []).map((hit) => listRow(`${harnessNames[hit.harness] ?? hit.harness} · turn ${hit.turn_index} · ${hit.role}`,
      stamp(hit.timestamp_utc), short(hit.snippet.replace(/\s+/g, " "), 150),
      () => paletteSession(hit.session_id, Math.max(0, hit.turn_index - 2), hit.turn_index)));
    drawPalette([...local, ["Session turns", sessions]], hits
      ? `${plural(sessions.length, "session hit")} · ${plural(projects.length, "project")} · ${plural(decisions.length, "decision")}`
      : "Session search needs at least one word.");
  }, 220);
}

function openPalette() {
  const dialog = byId("palette");
  if (!dialog.open) dialog.showModal();
  byId("palette-input").select();
  searchPalette();
}

// --- Projects: workshop bench ------------------------------------------------------

const projectKinds = {context_hub: ["Context hub", "good"], member_repo: ["Member repo", ""], unlinked: ["Unlinked", "warn"]};
const scoreTone = (score) => score >= 75 ? "good" : score >= 50 ? "warn" : "bad";
const needsAttention = (project) => project.health_score < 50 || project.stage_0.broken_doc_links > 0 || project.hub_audit.missing_sections.length > 0;
const stageRows = (stage) => [["<100 ln", stage.under_100_lines], ["rules", stage.has_path_rules], ["gate", stage.has_gate_script],
  ["conformance", stage.has_conformance_tests], ["lockfile", stage.has_lockfile],
  [`${stage.broken_doc_links} broken ${stage.broken_doc_links === 1 ? "link" : "links"}`, stage.broken_doc_links === 0]];

function branchPills({branch, dirty, worktree_count: worktrees}) {
  return [pill(branch || "detached"), dirty ? pill("Dirty", "warn") : null, worktrees > 1 ? pill(plural(worktrees, "worktree")) : null];
}

function renderProjects(result) {
  ui.projects = result.status ? null : result;
  renderBench();
}

function renderBench() {
  const scope = ui.factories.find((factory) => factory.id === ui.factory);
  const paths = [...(scope?.repos?.map((repo) => repo.path) ?? []), scope?.context_hub].filter(Boolean);
  const all = (ui.projects?.projects ?? []).filter((project) => !scope || paths.some((path) =>
    project.path === path || project.path.endsWith(`/${path.replace(/^\.\//, "")}`) || project.name === path));
  const needle = byId("bench-search").value.trim().toLowerCase();
  const matches = (kind) => (project) => kind === "all" || (kind === "attention" ? needsAttention(project) : project.kind === kind);
  for (const control of byId("bench-filters").children) {
    control.setAttribute("aria-pressed", control.dataset.kind === ui.bench);
    control.lastChild.textContent = `${control.lastChild.textContent.split(" · ")[0]} · ${all.filter(matches(control.dataset.kind)).length}`;
  }
  const shown = all.filter(matches(ui.bench)).filter((project) => !needle || `${project.name} ${project.delivery.stack.join(" ")} ${project.delivery.branch ?? ""}`.toLowerCase().includes(needle))
    .sort((a, b) => Number(b.kind === "context_hub") - Number(a.kind === "context_hub") || a.name.localeCompare(b.name));
  byId("bench").replaceChildren(...(shown.length ? shown.map((project) => {
    const [label, tone] = projectKinds[project.kind] ?? [project.kind, ""];
    const card = button(undefined, () => projectInspector(project), `proj edge-${scoreTone(project.health_score)}`);
    const [leaf, group] = project.name.split("/").reverse();
    const name = element("span", undefined, "proj-name");
    name.append(group ? element("span", `${group}/`, "hint") : "", leaf);
    const top = element("span", undefined, "row-top");
    const {system, lifecycle} = project.catalog ?? {};
    top.append(name, tags(pill(label, tone), system && pill(system), lifecycle && pill(lifecycle)));
    card.append(top, gaugeRow("Health", `${project.health_score} / 100`, {ratio: project.health_score / 100, tone: scoreTone(project.health_score)}),
      tags(...project.delivery.stack.map((stack) => pill(stack)), ...branchPills(project.delivery)), checks(stageRows(project.stage_0)));
    return card;
  }) : [element("p", ui.projects ? "No project matches this filter." : "Workspace audit unavailable.", "empty")]));
  note("bench-status", ui.projects ? `${shown.length} of ${plural(all.length, "repo")} · ${plural(ui.projects.hubs, "context hub")}` : "Workspace audit unavailable.");
}

function projectInspector(project) {
  const {stage_0: stage, delivery, hub_audit: hub, catalog} = project;
  const [label, tone] = projectKinds[project.kind] ?? [project.kind, ""];
  const review = delivery.semantic_eval;
  const nested = project.name.includes("/");
  const nodes = [tags(pill(label, tone), pill(`Health ${project.health_score}`, scoreTone(project.health_score)), ...delivery.stack.map((stack) => pill(stack))),
    values([["Path", project.path], ["Instruction file", stage.instruction_file ? `${stage.instruction_file} · ${stage.instruction_lines} lines` : "None"]]),
    tags(...branchPills(delivery))];
  if (catalog) nodes.push(element("h3", "Catalog"), values([
    ["Kind", catalog.kind], ["System", catalog.system ?? "–"], ["Owner", catalog.owner ?? "–"],
    ["Lifecycle", catalog.lifecycle ?? "–"], ["Depends on", catalog.depends_on?.join(", ") || "None"]
  ]));
  if (project.kind === "context_hub") {
    nodes.push(element("h3", `Context hub checklist · ${hub.sections.length} sections`), checks(hub.sections.map(({section, present}) => [section, present]), "col"),
      hub.placeholder_count ? element("p", `${plural(hub.placeholder_count, "placeholder")} still to fill.`, "hint warn") : null);
  } else {
    nodes.push(element("h3", "Context hub pointer"), project.context_hub ? values([["Context hub:", project.context_hub]])
      : banner("warn", "No Context hub: pointer", "Add a line that starts with Context hub: to AGENTS.md or CLAUDE.md, naming the product family's hub."));
  }
  nodes.push(element("h3", "Stage 0 foundations"), checks([...stageRows(stage), ["no duplicate headings", !stage.duplicate_headings]], "col"),
    element("h3", `Proposals · ${project.proposals.length}`));
  for (const proposal of [...project.proposals].sort((a, b) => a.priority - b.priority)) {
    const card = element("article", undefined, "card");
    card.append(tags(pill(`P${proposal.priority}`), pill(words(proposal.kind)), pill(`skill · ${proposal.suggested_skill}`, "good")),
      element("h4", proposal.title), element("p", proposal.detail, "hint"));
    nodes.push(card);
  }
  if (!project.proposals.length) nodes.push(element("p", "No deterministic proposals.", "hint"));
  nodes.push(element("h3", "Semantic eval"));
  if (review) {
    nodes.push(tags(pill(review.status ?? "cached", runTone(review.status ?? "")), review.agent ? pill(review.agent) : null, pill(stamp(review.created_utc))),
      element("pre", typeof review.summary === "string" ? review.summary : JSON.stringify(review, null, 1), "log"));
  } else {
    nodes.push(element("p", "No cached semantic audit for this project.", "hint"));
  }
  const audit = button("Run Semantic Audit (Plan → Confirm)", () => planAction("project.evaluate", {project: project.name}), "primary");
  audit.disabled = nested;
  nodes.push(audit, nested ? element("p", "The audit action accepts top-level workspace projects only.", "hint") : null);
  // A worker dispatch needs an agent, this checkout and a prompt.
  const prompt = element("textarea");
  prompt.maxLength = 4000;
  prompt.name = "worker-prompt";
  prompt.placeholder = "Prompt for the headless worker";
  prompt.setAttribute("aria-label", "Worker prompt");
  const field = element("div", undefined, "field");
  field.append(prompt, tags(...["codex", "claude"].map((agent) => button(`Dispatch ${harnessNames[agent]} Worker (Plan → Confirm)`, () => {
    if (prompt.value.trim()) planAction("job.dispatch", {agent, cwd: project.path, prompt: prompt.value.trim()});
    else prompt.focus();
  }))));
  nodes.push(element("h3", "Dispatch worker"), field, element("h3", "Check from the CLI"), command("keel projects --json"));
  openDrawer("Project inspector", project.name, nodes);
}

// --- Guarded actions, jobs and receipts ----------------------------------------------

const actionLabels = {
  "fleet.sync": "Sync Fleet",
  "tracing.canary": "Send OTLP Canary", "component.check_pins": "Verify Component Pins", "backpass.dataset": "Plan Dataset Export",
  "inspect.clean_preview": "Preview Managed Cleanup", "inspect.clean": "Clean Managed Findings", "project.evaluate": "Run Semantic Audit",
  "job.dispatch": "Dispatch Worker"
};

// Step 1 plans the action and shows its exact command. Step 2 runs it only
// after an explicit confirm from the interactive loopback console.
async function planAction(id, params = {}) {
  const eyebrow = "Action plan · step 1 of 2";
  const title = actionLabels[id] ?? id;
  if (!ui.session?.interactive) {
    const [label, , why] = modeView();
    const locked = button("Confirm & Run", () => {}, "primary");
    locked.disabled = true;
    return openDrawer(eyebrow, title, [banner("warn", `${label} console`, why),
      element("p", "Plan and confirm are disabled here, so nothing was sent to the fleet.", "hint"), locked]);
  }
  let seq = openDrawer(eyebrow, title, [element("p", "Planning. Nothing runs yet…", "hint")]);
  let plan;
  try {
    plan = await post("/api/actions/plan", {action_id: id, params});
  } catch (error) {
    if (ui.seq !== seq) return undefined;
    return openDrawer(eyebrow, title, [banner("bad", "The plan was refused", error.status === 403
      ? "The session token was rejected. Reload the console from its loopback address."
      : "The server could not plan this action with the current fleet config and parameters.")]);
  }
  if (ui.seq !== seq) return undefined;
  const status = element("p", "Nothing runs until you confirm. A plan is single-use and expires.", "hint");
  status.setAttribute("role", "status");
  const confirm = button("Confirm & Run", async () => {
    confirm.disabled = true;
    status.textContent = "Running…";
    try {
      const receipt = await post("/api/actions/confirm", {plan_id: plan.plan_id});
      loadJobs();
      loadExtra("decisions", true);
      if (ui.seq !== seq) return;
      if (receipt.job_id) jobInspector(receipt.job_id);
      else receiptDrawer(receipt);
    } catch (error) {
      status.textContent = error.status === 409 ? "This plan was already used. Plan the action again."
        : "Confirm failed. The plan may have expired. Plan the action again.";
      status.className = "hint bad";
    }
  }, "primary");
  seq = openDrawer(eyebrow, plan.summary, [tags(pill(plan.action_id), pill("Awaiting confirm", "warn")),
    element("h3", "Command preview"), command(plan.command_preview), element("h3", "Blast radius"), element("p", plan.blast_radius),
    plan.affected_paths.length ? bullets(plan.affected_paths, "paths") : null,
    values([["Plan expires (UTC)", stamp(plan.expires_utc)], ["Plan", plan.plan_id]]),
    tags(confirm, button("Discard plan", closeDrawer)), status]);
  return seq;
}

function receiptDrawer(receipt) {
  openDrawer("Receipt · step 2 of 2", receipt.summary, [tags(pill(receipt.status, runTone(receipt.status)), pill(receipt.action_id)),
    values([["Receipt", receipt.receipt_id], ["Created (UTC)", stamp(receipt.created_utc)], ["Job", receipt.job_id]]),
    receipt.output_preview ? element("h3", "Output preview") : null, receipt.output_preview ? element("pre", receipt.output_preview, "log") : null,
    receipt.job_id ? button("Open job", () => jobInspector(receipt.job_id)) : null, button("All jobs and receipts", jobsDrawer)]);
}

const jobLive = (job) => job.status === "running" || job.status === "queued";

async function loadJobs() {
  window.clearTimeout(ui.jobsTimer);
  try {
    ui.jobs = (await fetchJson("/api/jobs")).jobs.map(({job}) => job);
  } catch {
    ui.jobs = null;
  }
  const running = (ui.jobs ?? []).filter(jobLive).length;
  const count = byId("jobs-count");
  count.textContent = ui.jobs ? `${running} running` : "–";
  count.className = `count ${running ? "warn" : ""}`;
  // The badge polls only while a job runs and the page is visible.
  if (running && !document.hidden) ui.jobsTimer = window.setTimeout(loadJobs, 5000);
}

async function jobsDrawer() {
  const eyebrow = "Jobs and receipts";
  const seq = openDrawer(eyebrow, "Loading…", []);
  await loadJobs();
  let receipts = [];
  try {
    receipts = (await fetchJson("/api/receipts")).receipts;
  } catch {
    // The receipt list stays empty.
  }
  if (ui.seq !== seq) return;
  const jobs = ui.jobs ?? [];
  const nodes = [element("h3", `Detached jobs · ${jobs.length}`)];
  for (const job of jobs) {
    const card = element("article", undefined, `card ${runTone(job.status)}`);
    card.append(tags(pill(job.status, runTone(job.status)), pill(words(job.kind)), pill(stamp(job.started_utc))),
      element("p", short(job.command_preview, 140), "hint mono"), button("Open job", () => jobInspector(job.job_id)));
    nodes.push(card);
  }
  if (!jobs.length) nodes.push(element("p", "No detached jobs recorded.", "hint"));
  nodes.push(element("h3", `Receipts · ${receipts.length}`));
  for (const receipt of receipts) {
    // A receipt for a detached job records "running" forever; show the job's own status.
    const status = jobs.find((job) => job.job_id === receipt.job_id)?.status ?? receipt.status;
    const card = element("article", undefined, `card ${runTone(status)}`);
    card.append(tags(pill(status, runTone(status)), pill(receipt.action_id), pill(stamp(receipt.created_utc))),
      element("h4", receipt.summary), button("Open receipt", () => receiptDrawer({...receipt, status})));
    nodes.push(card);
  }
  if (!receipts.length) nodes.push(element("p", "No action receipts recorded.", "hint"));
  nodes.push(element("h3", "Check from the CLI"), command("keel jobs list --json"));
  openDrawer(eyebrow, `${jobs.filter(jobLive).length} running · ${plural(jobs.length, "job")}`, nodes);
}

// The inspector tails one job. It polls only while the job runs, this drawer
// is open and the page is visible.
function jobInspector(id) {
  const state = pill("Loading…");
  const facts = element("div");
  const actions = element("div", undefined, "field");
  const log = element("pre", "", "log");
  const seq = openDrawer("Detached job", id, [tags(state), facts, actions, element("h3", "Log tail · last 8 KiB, redacted"), log,
    button("All jobs and receipts", jobsDrawer)]);
  let shown = "";
  const poll = async () => {
    if (ui.seq !== seq) return;
    if (document.hidden) {
      ui.resume = poll;
      return;
    }
    let job, text;
    try {
      [{job}, {log: text}] = await Promise.all([fetchJson(`/api/jobs/${id}`), fetchJson(`/api/jobs/${id}/logs`)]);
    } catch {
      state.textContent = "Job unavailable";
      return;
    }
    if (ui.seq !== seq) return;
    state.textContent = job.status;
    state.className = `pill ${runTone(job.status)}`;
    facts.replaceChildren(values([["Kind", words(job.kind)], ["Started (UTC)", stamp(job.started_utc)],
      ["Finished (UTC)", job.finished_utc ? stamp(job.finished_utc) : null], ["Exit code", job.exit_code], ["Working directory", job.cwd],
      ["Session", job.session_id], ["Command", job.command_preview]]));
    log.textContent = text || "No output yet.";
    log.scrollTop = log.scrollHeight;
    const key = `${job.status}|${job.resume_command}`;
    if (key !== shown) {
      shown = key;
      const nodes = [];
      if (jobLive(job)) {
        nodes.push(ui.session?.interactive ? button("Cancel Job", async () => {
          try {
            await post(`/api/jobs/${id}/cancel`);
          } catch {
            note("copy-status", "The cancel request was refused.");
          }
          window.clearTimeout(ui.pollTimer);
          poll();
        }) : element("p", "Cancel is disabled in this read-only console.", "hint"));
      }
      if (job.resume_command && (job.session_id || job.cwd)) nodes.push(element("h3", "Resume in Rex / Terminal"), command(job.resume_command));
      actions.replaceChildren(...nodes);
    }
    if (jobLive(job)) ui.pollTimer = window.setTimeout(poll, 2000);
    else loadJobs();
  };
  poll();
}

// --- Loading ---------------------------------------------------------------

function renderShell(shell) {
  ui.snapshot = {...ui.snapshot, ...shell};
  byId("version").textContent = `v${shell.meta.version}`;
  byId("rung").textContent = shell.meta.config_loaded ? `Rung ${shell.meta.rung}` : "No manifest";
  byId("rung").hidden = false;
  renderFloor();
  renderGovernor();
  renderStackPanel();
  renderSchedules();
  renderConduit();
}

function renderStatus({status, governor, tool_matrix}) {
  ui.probing = false;
  Object.assign(ui.snapshot, {status, governor, tool_matrix});
  renderFloor();
  renderGovernor();
  renderStackPanel();
  renderDots();
}

async function fetchJson(path, options) {
  const response = await fetch(path, options);
  if (!response.ok) throw Object.assign(new Error(`Request failed (${response.status})`), {status: response.status});
  return response.json();
}

const note = (id, text) => {
  byId(id).textContent = text;
};
function renderLiveSummary() {
  const target = byId("live-summary");
  const loops = ui.loops.filter(inFactory).filter((entry) => entry.phase?.kind !== "complete");
  const door = ui.frontDoor;
  const nodes = [pill(`${plural(loops.length, "active milestone")}`, loops.length ? "good" : ""),
    ...loops.slice(0, 3).map((entry) => pill(`${entry.milestone_id} · ${words(entry.phase?.kind ?? "active")}`))];
  if (door?.enabled) nodes.push(pill(`Front door · ${door.relay_process_live ? "relay live" : "relay unavailable"}`,
    door.relay_process_live ? "good" : "warn"));
  const factory = ui.factories.find((entry) => entry.id === ui.factory);
  if (factory?.ai_dlc?.mechanism) nodes.push(pill(factory.ai_dlc.mechanism));
  target.hidden = !ui.loops.length && !door?.enabled && !factory?.ai_dlc?.mechanism;
  target.replaceChildren(...nodes);
}
function renderFactories(result) {
  ui.factories = result.factories ?? [];
  const select = byId("factory-filter");
  select.hidden = !ui.factories.length;
  select.replaceChildren(element("option", "All Factories"), ...ui.factories.map((factory) => {
    const option = element("option", factory.label);
    option.value = factory.id;
    return option;
  }));
  select.firstChild.value = "";
  if (!ui.factories.some((factory) => factory.id === ui.factory)) ui.factory = "";
  select.value = ui.factory;
  renderBench();
  if (ui.traces) renderTraces(ui.traces);
  if (ui.decisions) renderDecisions(ui.decisions);
  renderLiveSummary();
  renderWorkers();
}

let workerActivity;

function stopWorkerActivity() {
  workerActivity?.stop();
  workerActivity = null;
}

function workerInspector(worker) {
  const [state, tone] = worker.state === "working" ? ["Working", "good"] : ["Idle", ""];
  const feed = element("div", undefined, "worker-feed");
  const status = element("p", "Loading redacted activity…", "hint");
  status.setAttribute("role", "status");
  const events = element("div");
  const action = banner("", "Current action", worker.current_action ?? worker.last_tool ?? "Idle");
  const path = `/api/workers/activity?host=${encodeURIComponent(worker.host)}&pid=${worker.pid}`;
  let live = true;
  let timer;
  let request;

  async function refreshActivity() {
    if (request || document.hidden) return;
    const controller = new AbortController();
    request = controller;
    refreshButton.disabled = true;
    try {
      const activity = await fetchJson(path, {signal: controller.signal, cache: "no-store"});
      if (controller.signal.aborted) return;
      action.lastChild.textContent = activity.current_action ?? worker.current_action ?? worker.last_tool ?? "Idle";
      const tones = {error: "bad", output: "good", status: "warn"};
      events.replaceChildren(...[...activity.events].reverse().map(({timestamp, kind, label, preview}) => {
        const row = element("div", undefined, "row");
        const time = element("time", stamp(timestamp), "hint");
        if (timestamp) {
          time.dateTime = timestamp;
          time.title = timestamp;
        }
        row.append(tags(pill(kind, tones[kind]), element("strong", label), time), element("p", preview));
        return row;
      }));
      status.textContent = activity.events.length ? "" : "No live transcript events captured yet — process telemetry only.";
    } catch {
      if (!controller.signal.aborted) status.textContent = "Live activity unavailable. Refresh to retry.";
    } finally {
      if (request === controller) {
        request = null;
        refreshButton.disabled = false;
      }
    }
  }

  function stop() {
    clearInterval(timer);
    timer = undefined;
    request?.abort();
    request = null;
    refreshButton.disabled = false;
  }

  function sync() {
    stop();
    if (!live || document.hidden) return;
    timer = setInterval(refreshActivity, 3000);
    refreshActivity();
  }

  const toggle = button("Live · 3s", () => {
    live = !live;
    toggle.textContent = live ? "Live · 3s" : "Paused";
    toggle.setAttribute("aria-pressed", live);
    sync();
  });
  toggle.setAttribute("aria-label", "Live activity polling");
  toggle.setAttribute("aria-pressed", "true");
  const refreshButton = button("Refresh", refreshActivity);
  const head = tags(element("h3", "Live activity"), tags(toggle, refreshButton));
  head.classList.add("worker-feed-head");
  feed.append(head, status, events);
  openDrawer("Live workers", worker.summary, [
    tags(pill(state, tone), pill(harnessNames[worker.harness] ?? worker.harness), pill(worker.host),
      pill(`PID ${worker.pid}`), pill(`CPU / RAM · ${worker.cpu_percent}% / ${worker.rss_mb} MB`), pill(`Age · ${worker.elapsed}`)),
    values([["Branch", worker.branch ?? "–"], ["Worktree", worker.worktree ?? "–"]]),
    action, feed, command(`keel workers --host ${shellWord(worker.host)}`)
  ]);
  workerActivity = {stop, sync};
  sync();
}

function renderWorkers() {
  const report = ui.workers;
  if (!report) return;
  const factory = ui.factories.find((entry) => entry.id === ui.factory);
  // The worker probe reports the worktree basename and branch.
  const names = factory ? [factory.id, ...factory.repos.map(({path}) => path.split("/").pop())].filter(Boolean) : [];
  const workers = (report.workers ?? []).filter((worker) =>
    (!ui.workerHost || worker.host === ui.workerHost)
    && (!ui.workingOnly || worker.state === "working")
    && (!factory || names.some((name) => worker.worktree?.includes(name) || worker.branch?.includes(name))));
  const unavailable = report.hosts_unavailable?.length ?? 0;
  note("workers-summary", report.workers
    ? `${plural(workers.length, "worker")} · ${workers.filter((worker) => worker.state === "working").length} working${unavailable ? ` · ${unavailable} hosts unavailable` : ""}`
    : "Worker scan unavailable.");
  for (const chip of byId("workers-hosts").children) chip.setAttribute("aria-pressed", chip.dataset.host === ui.workerHost);
  const rows = workers.map((worker) => {
    const line = element("tr");
    const state = element("td");
    state.append(worker.state === "working" ? pill("Working", "good") : pill("Idle"));
    const name = element("td");
    const inspect = button(`${worker.summary} · ${worker.pid}`, () => workerInspector(worker), "row worker-clip");
    inspect.title = inspect.textContent;
    name.append(inspect);
    const activity = element("td");
    const location = element("td");
    for (const [cell, text] of [[activity, worker.current_action || worker.last_tool || "Idle"],
      [location, [worker.branch, worker.worktree].filter(Boolean).join(" / ") || "–"]]) {
      const clip = element("span", text, "worker-clip");
      clip.title = text;
      cell.append(clip);
    }
    line.append(state, name, activity, element("td", harnessNames[worker.harness] ?? worker.harness),
      element("td", worker.host), location,
      element("td", `${worker.cpu_percent}% / ${worker.rss_mb} MB`, "mono"), element("td", worker.elapsed, "mono"));
    return line;
  });
  if (!rows.length && report.workers) {
    const line = element("tr");
    const cell = element("td", "No active workers matching current filter", "hint");
    cell.colSpan = 8;
    line.append(cell);
    rows.push(line);
  }
  byId("workers-body").replaceChildren(...rows);
}

function updateWorkers(result) {
  ui.workers = result;
  const hosts = [...new Set((result.workers ?? []).map((worker) => worker.host))].sort();
  if (!hosts.includes(ui.workerHost)) ui.workerHost = "";
  byId("workers-hosts").replaceChildren(...(hosts.length ? ["", ...hosts].map((host) => {
    const chip = button(host || "All hosts", () => {
      ui.workerHost = host;
      renderWorkers();
    });
    chip.dataset.host = host;
    return chip;
  }) : []));
  renderWorkers();
}

const ciStates = {green: ["Green", "good"], amber: ["Amber", "warn"], red: ["Red", "bad"]};

function renderCi(result) {
  ui.ci = result;
  const [label, tone] = ciStates[result?.status] ?? ["–", ""];
  const state = byId("ci-state");
  state.textContent = label;
  state.className = `count ${tone}`;
}

function ciInspector() {
  const ci = ui.ci;
  const check = command("keel ci status --config fleet.yaml");
  if (!ci) {
    openDrawer("CI", "Allowance & preemption", [element("p", "CI status unavailable.", "hint"), check]);
    return;
  }
  const [label, tone] = ciStates[ci.status] ?? ["Unavailable", ""];
  const allowance = ci.used_minutes != null ? `${ci.used_minutes} / ${ci.included_minutes}`
    : ci.probe_source === "workflow_runs" ? "Billing scope unavailable — using workflow runs" : "Billing scope unavailable";
  const nodes = [
    tags(pill(`CI ${label.toUpperCase()}`, tone),
      ci.preemption_active ? pill("Preemption active", "bad") : ci.skip_ci_recommended ? pill("Skip-CI recommended", "warn") : null,
      pill(`Probe source · ${words(ci.probe_source)}`)),
    values([["Used / Included minutes", allowance], ["Percent used", ci.percent_used == null ? "–" : `${ci.percent_used}%`],
      ["Recent failures", ci.probe_source === "config_only" || ci.probe_source === "unavailable" ? "–" : ci.recent_failures],
      ["Local verify host", ci.local_verify_host ?? "–"]]),
    element("p", ci.recommended_action), element("p", ci.note, "hint")
  ];
  if (ci.recent_runs.length) {
    nodes.push(element("h3", "Recent workflow runs"), ...ci.recent_runs.map((run) => {
      const row = listRow(run.name, undefined, `${run.repo} · ${run.branch}`);
      const tone = {success: "good", failure: "bad", timed_out: "bad", cancelled: "warn"}[run.conclusion] ?? "";
      row.firstChild.append(pill(words(run.conclusion || "pending"), tone));
      return row;
    }));
  }
  openDrawer("CI", "Allowance & preemption", [...nodes, check]);
}

const extras = {
  workers: {render: updateWorkers, failed: () => updateWorkers({})},
  ci: {render: renderCi, failed: () => renderCi(null)},
  control: {render(result) {
    const flags = [result.paused && "paused", result.block_new && "block-new", result.revoke_l3 && "L3 revoked"].filter(Boolean);
    const alert = byId("stop-alert");
    alert.hidden = !flags.length;
    alert.textContent = flags.length ? `Stop active: ${flags.join(" / ")}` : "";
  }, failed: () => {}},
  slo: {render(result) {
    const state = result.budget_state;
    const low = result.sample_sufficiency === "low";
    byId("slo-summary").replaceChildren(pill(`SLO: ${state}${low ? " · low sample" : ""}`,
      state === "exhausted" ? "bad" : state === "burning" || low ? "warn" : "good"),
    pill(`Tier-2 safety: ${result.tier_2?.violations ?? "–"} violations${low ? " · low evidence" : ""}`,
      result.tier_2?.violations ? "bad" : low ? "warn" : ""),
    pill(`Autonomy: ${result.recommended_autonomy ?? "–"}`));
  }, failed: () => byId("slo-summary").replaceChildren()},
  factories: {render: renderFactories, failed: () => renderFactories({factories: []})},
  loops: {render(result) { ui.loops = result.milestones ?? []; renderLiveSummary(); if (ui.decisions) renderDecisions(ui.decisions); },
    failed: () => { ui.loops = []; renderLiveSummary(); }},
  "front-door": {render(result) { ui.frontDoor = result; renderLiveSummary(); },
    failed: () => { ui.frontDoor = null; renderLiveSummary(); }},
  quota: {render: renderQuota, failed: () => note("quota-strip", "Provider quota unavailable.")},
  tracing: {render: renderTracing, failed: () => renderTracing({status: "unavailable"})},
  advise: {render: renderTriage, failed: () => note("triage-note", "Advisor unavailable.")},
  method: {render: renderMethod, failed: () => note("method-status", "Method metadata unavailable.")},
  accounts: {render: renderAccounts, failed: () => renderAccounts({status: "unavailable"})},
  coordinators: {render: renderMates, failed: () => renderMates({status: "unavailable"})},
  decisions: {render: renderDecisions, failed: () => renderDecisions({status: "unavailable"})},
  traces: {render: renderTraces, failed: () => renderTraces({status: "unavailable"})},
  projects: {render: renderProjects, failed: () => renderProjects({status: "unavailable"})},
  sessions: {
    render(result) {
      ui.sessions = result.status ? null : result;
      ui.sessionsNote = "Session scan unavailable.";
      renderMemory();
      renderSessionPanel();
    },
    // A console built before the session summary route answers 404.
    failed(error) {
      ui.sessions = null;
      ui.sessionsNote = error.status === 404 ? "This build does not serve the session vault summary yet." : "Session scan unavailable.";
      renderMemory();
      renderSessionPanel();
    }
  }
};

function loadExtra(name, force = false) {
  const extra = extras[name];
  if (extra.loading) return extra.loading;
  extra.loading = (async () => {
    try {
      let result = await fetchJson(`/api/${name}${force ? "?refresh=1" : ""}`);
      for (let attempt = 0; result.status === "pending" && attempt < 40; attempt += 1) {
        await new Promise((resolve) => window.setTimeout(resolve, 500));
        result = await fetchJson(`/api/${name}`);
      }
      if (result.status === "pending") throw new Error("Probe is still running");
      extra.render(result);
    } catch (error) {
      extra.failed(error);
    } finally {
      extra.loading = null;
    }
  })();
  return extra.loading;
}

const probes = {
  status: {message: "connection", label: "Fleet", loading: "Probing fleet…", failed: "Fleet status unavailable.", render: renderStatus},
  inspect: {
    message: "hygiene-status", label: "Hygiene", loading: "Scanning caches and worktrees…", failed: "Hygiene scan unavailable.",
    render({inspect}) {
      ui.snapshot.inspect = inspect;
      renderHygiene();
    }
  }
};

async function loadProbe(name, force) {
  const {message, label, loading, failed, render} = probes[name];
  const status = byId(message);
  status.textContent = loading;
  status.classList.remove("bad");
  try {
    const result = await fetchJson(`/api/${name}${force ? "?refresh=1" : ""}`);
    render(result);
    status.textContent = result.cached ? `${label} cached · ${result.probe_duration_ms} ms probe`
      : `${label} updated ${new Date().toLocaleTimeString()} · ${result.probe_duration_ms} ms`;
  } catch {
    status.textContent = ui.snapshot[name] ? `${failed} Showing last result.` : failed;
    status.classList.add("bad");
    if (name === "status" && !ui.snapshot.status) {
      ui.probing = false;
      note("tool-count", "Tool versions unavailable");
      renderFloor();
      renderGovernor();
    }
  }
}

async function refresh(force) {
  const control = byId("refresh");
  control.disabled = true;
  try {
    ui.probing = true;
    renderShell(await fetchJson("/api/shell"));
    loadSession();
    loadJobs();
    for (const name of Object.keys(extras)) loadExtra(name, force);
    await Promise.all([loadProbe("status", force), loadProbe("inspect", force)]);
  } catch {
    ui.probing = false;
    const status = byId("connection");
    status.textContent = ui.snapshot ? "Fleet configuration unavailable. Showing last result."
      : "Overview unavailable. Check the fleet config and retry.";
    status.classList.add("bad");
  } finally {
    control.disabled = false;
  }
}

// --- Workspace chrome --------------------------------------------------------

function showView(view) {
  if (view !== "workers" && workerActivity) closeDrawer();
  ui.view = view;
  for (const control of byId("views").children) control.setAttribute("aria-pressed", control.dataset.view === view);
  for (const section of document.querySelectorAll(".view")) section.hidden = section.id !== view;
  Floor.setActive(view === "floor");
  if (view === "workers") loadExtra("workers");
  Motion.kick();
}

function applyTheme(theme) {
  document.documentElement.dataset.theme = theme;
  byId("theme").setAttribute("aria-pressed", theme === "dark");
  Floor.theme();
}

function toggleProjection() {
  const iso = !Floor.iso;
  Floor.setMode(iso);
  byId("view-mode").setAttribute("aria-pressed", iso);
  note("stage-mode", iso ? "Isometric projection" : "3D perspective");
}

instruments.governor = governorDial(byId("governor-dial"));
Floor.init(byId("floor-gl"), byId("floor-ink"), {
  pick: pickFloor,
  focus(id) {
    byId("crumb-sep").hidden = !id;
    byId("crumb-host").hidden = !id;
    note("crumb-host", id ?? "");
  }
});
for (const [key, view] of [["conduit", "flows"], ["escapement", "matrix"], ["conveyor", "method"]]) {
  Motion.add({active: () => ui.view === view && Boolean(ui.motion[key]) && (key !== "conveyor" || ui.pane === "skills"),
    tick: (dt, t) => ui.motion[key].tick(dt, t)});
}
try {
  const saved = localStorage.getItem("keel-theme");
  applyTheme(saved === "dark" || (!saved && window.matchMedia("(prefers-color-scheme: dark)").matches) ? "dark" : "light");
} catch {
  applyTheme(window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light");
}
byId("factory-filter").addEventListener("change", (event) => {
  ui.factory = event.target.value;
  renderBench();
  if (ui.traces) renderTraces(ui.traces);
  if (ui.decisions) renderDecisions(ui.decisions);
  renderLiveSummary();
  renderWorkers();
});
byId("workers-active-only").addEventListener("click", (event) => {
  ui.workingOnly = !ui.workingOnly;
  event.currentTarget.setAttribute("aria-pressed", ui.workingOnly);
  renderWorkers();
});
byId("ci-pill").addEventListener("click", ciInspector);
byId("fleet-sync").addEventListener("click", () => planAction("fleet.sync"));
byId("theme").addEventListener("click", () => {
  const theme = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
  applyTheme(theme);
  try {
    localStorage.setItem("keel-theme", theme);
  } catch {
    // The current page keeps the selected theme.
  }
});
for (const control of byId("views").children) control.addEventListener("click", () => showView(control.dataset.view));
for (const chip of byId("layer-chips").children) {
  chip.addEventListener("click", () => {
    const on = chip.getAttribute("aria-pressed") !== "true";
    chip.setAttribute("aria-pressed", on);
    Floor.setLayer(chip.dataset.layer, on);
  });
}
for (const chip of byId("schedule-span").children) {
  chip.addEventListener("click", () => {
    ui.span = Number(chip.dataset.span);
    for (const other of byId("schedule-span").children) other.setAttribute("aria-pressed", other === chip);
    renderSchedules();
  });
}
for (const control of byId("triage").children) control.addEventListener("click", () => triage(control.dataset.priority));
byId("inst-governor").addEventListener("click", governorInspector);
byId("inst-tracing").addEventListener("click", () => showView("flows"));
byId("stack-toggle").addEventListener("click", (event) => toggleStack(event.currentTarget));
byId("method-search").addEventListener("input", () => ui.method && renderSkills());
byId("refresh").addEventListener("click", () => refresh(true));
byId("view-mode").addEventListener("click", toggleProjection);
byId("fit").addEventListener("click", () => Floor.focus(null));
byId("crumb-fleet").addEventListener("click", () => Floor.focus(null));
byId("drawer-close").addEventListener("click", closeDrawer);
byId("waiting").addEventListener("click", waitingDrawer);
byId("jobs").addEventListener("click", jobsDrawer);
byId("search").addEventListener("click", openPalette);
byId("sess-search").addEventListener("click", openPalette);
byId("mode").addEventListener("click", () => openDrawer("Console mode", modeView()[0], [element("p", modeView()[2]),
  ...(ui.session?.interactive ? [] : [element("h3", "Start an interactive console on the host"), command("keel ui --config fleet.yaml")])]));
byId("day0").addEventListener("click", () => openDrawer("Day 0 · rung 1", "Add a host", [
  element("p", "This floor has one host, so the console opens inside its engine bay. Declare more hosts in fleet.yaml to grow the fleet."),
  element("h3", "1 · Write a manifest for this host"), command("keel init --profile laptop"),
  element("h3", "2 · Preview a new host entry"), command("keel host add --help"),
  element("h3", "3 · Serve the fleet"), command("keel ui --config fleet.yaml")]));
for (const control of document.querySelectorAll("[data-action]")) control.addEventListener("click", () => planAction(control.dataset.action));
for (const control of byId("method-tabs").children) control.addEventListener("click", () => showPane(control.dataset.pane));
for (const control of byId("bench-filters").children) {
  control.addEventListener("click", () => {
    ui.bench = control.dataset.kind;
    renderBench();
  });
}
byId("bench-search").addEventListener("input", renderBench);
byId("palette-close").addEventListener("click", () => byId("palette").close());
byId("palette").addEventListener("click", (event) => {
  if (event.target === event.currentTarget) event.currentTarget.close();
});
byId("palette-input").addEventListener("input", searchPalette);
byId("palette-input").addEventListener("keydown", (event) => {
  const step = {ArrowDown: 1, ArrowUp: -1}[event.key];
  if (step) markPalette(palette.at + step);
  else if (event.key === "Enter") palette.rows[palette.at]?.click();
  else return;
  event.preventDefault();
});
for (const control of byId("palette-harness").children) {
  control.addEventListener("click", () => {
    palette.harness = control.dataset.harness;
    for (const other of byId("palette-harness").children) other.setAttribute("aria-pressed", other === control);
    searchPalette();
  });
}
document.addEventListener("visibilitychange", () => {
  workerActivity?.sync();
  if (document.hidden) return;
  const resume = ui.resume;
  ui.resume = null;
  resume?.();
  loadJobs();
});
document.addEventListener("keydown", (event) => {
  const typing = Boolean(event.target.closest("input, textarea, select"));
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k" || event.key === "/" && !typing) {
    event.preventDefault();
    openPalette();
    return;
  }
  // The search palette is modal, so workspace shortcuts wait until it closes.
  if (event.metaKey || event.ctrlKey || event.altKey || byId("palette").open) return;
  if (event.key === "Escape") {
    if (!closeDrawer() && ui.view === "floor") Floor.focus(null);
    return;
  }
  // Typing in a field and activating a focused control keep their own keys.
  if (typing) return;
  const view = {1: "floor", 2: "flows", 3: "matrix", 4: "method", 5: "projects", 6: "workers"}[event.key];
  if (view) showView(view);
  else if (event.key === "r" || event.key === "R") refresh(true);
  else if (event.key === " " && !event.target.closest("button, a, summary, [role=button]")) {
    event.preventDefault();
    toggleProjection();
  }
});
showView(ui.view);
refresh(false);
window.setInterval(() => { if (!document.hidden) loadExtra("control"); }, 15000);
