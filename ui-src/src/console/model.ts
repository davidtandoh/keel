// Pure view models for the console. Each function turns API evidence into the
// words and ratios a panel or mechanism draws. Nothing here touches the DOM.
import { GIB, MIB, gib, plural, short, storage } from "../format";
import { harnessName, roleNames } from "../vocab";
import {
  clamp,
  type ConduitModel,
  type FloorAlert,
  type FloorLink,
  type FloorModel,
  type HostIssue,
  type HostView,
  type Line,
  type ManifoldView,
  type ProviderView,
  type StackEntry,
} from "../stage/stageEngine";

// API payloads are read against the published contract; views sit behind an error boundary.
export type Api = any;

/** Everything the console has loaded. A missing source is null, never a guess. */
export interface Evidence {
  shell: Api | null;
  status: Api | null;
  governor: Api | null;
  toolMatrix: Api | null;
  inspect: Api | null;
  probing: boolean;
  quota: Api | null;
  tracing: Api | null;
  advise: Api | null;
  method: Api | null;
  methodEvidence: Api | null;
  housekeep: Api | null;
  accounts: Api | null;
  mates: Api | null;
  decisions: Api | null;
  traces: Api | null;
  projects: Api | null;
  sessions: Api | null;
  workers: Api | null;
  ci: Api | null;
  control: Api | null;
  slo: Api | null;
  factories: Api[];
  loops: Api[];
  frontDoor: Api | null;
  jobs: Api[] | null;
  session: Api | null;
  network: Api | null;
}

export const HARNESS_TOOLS = ["claude", "codex", "agy", "kiro-cli"];
export const L0_BUDGET_LINES = 200;
export const statusCommand = "keel status --config fleet.yaml";
export const adapterCommand = "keel adapter check --config fleet.yaml";
export const quotaStates: Record<string, Line> = {
  ok: ["OK", "good"],
  low: ["Low", "warn"],
  auth_required: ["Auth", "bad"],
  not_configured: ["Optional", ""],
  unavailable: ["n/a", ""],
};
export const priorities: Record<string, [string, string, string]> = {
  high: ["High", "bad", "H"],
  medium: ["Medium", "warn", "M"],
  low: ["Low", "", "L"],
};
export const authStates: Record<string, Line> = {
  signed_in: ["Signed in", "good"],
  keychain_locked: ["Keychain locked", "bad"],
  refresh_required: ["Token refresh", "warn"],
  sign_in_required: ["Sign-in required", "bad"],
  stale: ["Stale · Floor Untrusted", "warn"],
  missing_profile: ["Missing profile", "bad"],
  unavailable: ["Unavailable", ""],
};

export interface Gauge {
  key: string;
  name: string;
  value: string;
  ratio: number;
  tone: string;
  word: string;
  reference: string;
}

// Every bar fills towards its RED limit, and the tones use the governor
// thresholds. A full bar always means the limit is reached.
export function hardware(host: Api, meta: Api): Gauge[] {
  const {
    ram_used_bytes: ramUsed,
    ram_total_bytes: ramTotal,
    swap_used_bytes: swap,
    free_disk_bytes: disk,
  } = host.data.metrics;
  const limits = meta.resources;
  const floor = limits.min_free_disk_gb * GIB;
  const diskRed =
    limits.red_free_disk_gb == null ? floor / 2 : limits.red_free_disk_gb * GIB;
  const swapRed =
    meta.swap_red_bytes ?? (limits.red_swap_mb ?? limits.max_swap_mb * 3) * MIB;
  const ram = ramUsed == null || !ramTotal ? null : ramUsed / ramTotal;
  const gauge = (
    key: string,
    name: string,
    value: string,
    measured: number | null,
    ratio: number,
    red: boolean,
    yellow: boolean,
    labels: string[],
    reference: string,
  ): Gauge => {
    const [tone, word] =
      measured == null
        ? ["pending", "Unavailable"]
        : red
          ? ["bad", labels[0]]
          : yellow
            ? ["warn", labels[1]]
            : ["good", "OK"];
    return {
      key,
      name,
      value,
      ratio: measured == null ? 0 : clamp(ratio),
      tone,
      word,
      reference,
    };
  };
  return [
    gauge(
      "ram",
      "RAM",
      ram == null ? gib(null) : `${gib(ramUsed)} / ${gib(ramTotal)}`,
      ram,
      (ram ?? 0) / (limits.red_ram_used_percent / 100),
      (ram ?? 0) * 100 >= limits.red_ram_used_percent,
      (ram ?? 0) * 100 >= limits.max_ram_used_percent,
      ["RAM RED", "RAM high"],
      `${limits.red_ram_used_percent}% RED limit`,
    ),
    gauge(
      "swap",
      "Swap",
      gib(swap),
      swap ?? null,
      swap / swapRed,
      swap > swapRed,
      swap > limits.max_swap_mb * MIB,
      ["Swap RED", "Swap high"],
      `${Math.round(swapRed / MIB)} MiB RED limit`,
    ),
    gauge(
      "disk",
      "Disk free",
      gib(disk),
      disk ?? null,
      diskRed / disk,
      disk < diskRed,
      disk < floor,
      ["Disk RED", "Below floor"],
      `${limits.min_free_disk_gb} GiB floor`,
    ),
  ];
}

export const traceStore = (tracing: Api) =>
  `${tracing.engine === "otlp" ? "OTLP" : "MLflow"} · ${
    tracing.retention_max_gb == null
      ? "no cap declared"
      : `${tracing.retention_max_gb} GiB cap`
  }`;

export function declaredHosts(metadata: Api): string[] {
  return Object.keys(metadata ?? {}).sort(
    (a, b) =>
      Number(metadata[b].connection_kind === "local") -
      Number(metadata[a].connection_kind === "local"),
  );
}

// Sign-in, quota-floor and session-bloat callouts for one host, worst first.
export function hostIssues(e: Evidence, id: string): HostIssue[] {
  const issues: HostIssue[] = [];
  const mate = e.mates?.hosts.find((entry: Api) => entry.host === id);
  if (mate?.floor_bypassed) {
    issues.push({
      tone: "bad",
      label: "Quota Floor Bypassed",
      detail: `${mate.role} · floor ${mate.floor_min_percent}%`,
      command: e.mates.recommendations.find(
        (rec: Api) => rec.host === id && rec.kind === "floor_bypassed",
      )?.command_hint,
    });
  }
  for (const profile of e.accounts?.profiles ?? []) {
    const [label, tone] =
      authStates[profile.auth_state] ?? authStates.unavailable;
    if (profile.host === id && tone && tone !== "good")
      issues.push({
        tone,
        label,
        detail: profile.label,
        command: profile.recovery_command,
      });
  }
  const bloated = mate?.bloated_sessions ?? [];
  if (bloated.length) {
    issues.push({
      tone: bloated.some((s: Api) => s.bloat_level === "red") ? "bad" : "warn",
      label: plural(bloated.length, "bloated session"),
      detail: mate.role,
    });
  }
  return issues.sort(
    (a, b) => Number(b.tone === "bad") - Number(a.tone === "bad"),
  );
}

// The stage reads this view. It holds words and ratios, and no geometry.
export function hostView(e: Evidence, host: Api, meta: Api): HostView {
  const tracing = e.shell.topology.tracing;
  const governor = e.governor;
  const gauges = host.data ? hardware(host, meta) : [];
  const red0 = gauges.find(({ tone }) => tone === "bad");
  const [health, tone]: Line =
    !host.data && !host.error
      ? [e.probing ? "Probing…" : "Unknown", "pending"]
      : !host.data
        ? ["Offline", "bad"]
        : red0
          ? [red0.word, "bad"]
          : ["Online", "good"];
  const local = meta.connection_kind === "local";
  const state = local ? governor?.state : null;
  const red = state === "RED" || Boolean(red0);
  const alerts = gauges
    .filter((gauge) => ["warn", "bad"].includes(gauge.tone))
    .map((gauge) => gauge.word);
  if (state === "YELLOW" || (state === "RED" && !alerts.length))
    alerts.push(`Governor ${state}`);
  if (red) alerts.push("Dispatch paused");
  const profile: string = meta.profile ?? "No profile";
  const roles: string[] = (meta.roles ?? []).map(
    (role: string) => roleNames[role] ?? role,
  );
  const capabilities: string[] = meta.capabilities ?? [];
  const open: boolean | null =
    local && governor ? governor.allow_background_spawns : null;
  const slots: number = meta.resources.max_concurrent_workers;
  const redactor = tracing?.redactor_port ?? null;
  const {
    load_1m: load,
    cpu_cores: cores,
    active_workers: active = null,
  } = host.data?.metrics ?? {};
  const busy = load != null && cores ? load / cores : null;
  const engine =
    load == null
      ? null
      : {
          ratio: clamp(busy),
          tone:
            busy == null
              ? "muted"
              : busy >= 1
                ? "bad"
                : busy >= 0.7
                  ? "warn"
                  : "good",
          text: `Load ${load.toFixed(2)}${cores ? ` / ${plural(cores, "core")}` : ""}`,
        };
  const issues = hostIssues(e, host.id);
  const signIn = (e.accounts?.profiles ?? []).some(
    (entry: Api) => entry.host === host.id && entry.needs_attention,
  );
  const outline = red ? "bad" : alerts.length || issues.length ? "warn" : "";
  const gaugeText = gauges.map((gauge) => `${gauge.name} ${gauge.value}`);
  const live = [engine?.text, active == null ? null : `${active} active`]
    .filter(Boolean)
    .join(" · ");
  const plate: Line[] = [
    [`${profile} · ${health}`, tone],
    [roles.join(" · "), ""],
    [live, ""],
    [alerts.join(" · "), outline],
  ];
  return {
    id: host.id,
    title: short(host.id),
    profile,
    roles: meta.roles ?? [],
    capabilities,
    health,
    tone,
    red,
    outline,
    offline: !host.data && Boolean(host.error || !e.probing),
    plate: plate.filter(([text]) => text),
    tip: [
      host.id,
      `${profile} · ${health}`,
      ...gaugeText,
      live,
      ...roles,
      ...alerts,
      ...issues.map(({ label }) => label),
    ].filter(Boolean),
    load: engine,
    issues,
    badge:
      host.data && signIn
        ? ["Online · sign-in/config needed", "warn"]
        : !host.data && host.error
          ? ["Host unreachable", "bad"]
          : null,
    gauges: host.data
      ? Object.fromEntries(
          gauges.map((gauge) => [
            gauge.key,
            {
              ratio: gauge.ratio,
              tone: gauge.tone,
              text: `${gauge.name} ${gauge.value}`,
            },
          ]),
        )
      : null,
    workers: {
      max: slots,
      open,
      active,
      text: `${active == null ? "" : `${active} active · `}${plural(slots, "worker slot")} · ${
        open == null
          ? "admission not probed"
          : open
            ? "admission open"
            : "admission held"
      }`,
    },
    harnesses: HARNESS_TOOLS.map((name) => {
      const tool = e.toolMatrix?.[name]?.hosts[host.id];
      return {
        name,
        present: Boolean(tool?.present),
        label: tool?.present
          ? harnessName(name)
          : `${harnessName(name)} absent`,
      };
    }),
    trace:
      tracing?.primary_host === host.id
        ? "primary"
        : tracing?.export_from.includes(host.id)
          ? "export"
          : "none",
    redactor: redactor != null,
    words: {
      loopback: "Loopback 127.0.0.1",
      redactor:
        redactor != null
          ? `Redactor filter valve · 127.0.0.1:${redactor}`
          : "No redactor declared · raw OTLP",
      stamp: redactor != null ? "[REDACTED]" : "",
      valveTip:
        redactor != null
          ? [
              "Redactor filter valve",
              `127.0.0.1:${redactor}`,
              "Traces leave the loopback zone redacted",
            ]
          : ["No redactor declared", "Traces leave this host unfiltered"],
      collector: tracing ? `Collector · :${redactor ?? tracing.port}` : "",
      store: tracing ? `Trace store · ${traceStore(tracing)}` : "",
      control: "Omnigent · control plane",
      capabilities: capabilities.join(" · "),
    },
    summary: [
      host.id,
      profile,
      health,
      ...roles,
      ...gaugeText,
      live,
      ...alerts,
      ...issues.map(({ label }) => label),
    ]
      .filter(Boolean)
      .join(", "),
  };
}

export function mapLinks(e: Evidence, views: HostView[]): FloorLink[] {
  const { control_plane: plane, tracing } = e.shell.topology;
  const metadata = e.shell.hosts_meta;
  const links: FloorLink[] = [];
  const known = new Map(views.map((view) => [view.id, view]));
  if (plane?.exposure === "tailscale-serve") {
    for (const { id } of views) {
      if (id !== plane.omnigent_host) {
        links.push({
          from: id,
          to: plane.omnigent_host,
          type: "control",
          label: "Tailscale Serve",
          tip: [
            "Control plane",
            `${id} → ${plane.omnigent_host}`,
            "Tailscale Serve",
          ],
        });
      }
    }
  }
  // Execution trust runs one way, from this host towards the hosts it reaches over SSH.
  const local = views.find(
    ({ offline, id }) => metadata[id].connection_kind === "local" && !offline,
  );
  for (const { id, profile, red } of views) {
    if (
      local &&
      metadata[id].connection_kind === "ssh" &&
      profile !== "laptop"
    ) {
      const paused = local.red || red;
      links.push({
        from: local.id,
        to: id,
        type: "ssh",
        paused,
        label: paused ? "SSH exec · Dispatch paused" : "SSH exec",
        tip: [
          "SSH execution, one way",
          `${local.id} → ${id}`,
          paused ? "Dispatch paused" : "Dispatch open",
        ],
      });
    }
  }
  if (tracing) {
    for (const id of tracing.export_from) {
      if (id === tracing.primary_host) continue;
      const still = [id, tracing.primary_host].some(
        (end) => known.get(end)?.red || known.get(end)?.offline,
      );
      links.push({
        from: id,
        to: tracing.primary_host,
        type: "trace",
        still,
        label: "OTel traces",
        tip: [
          "OTLP trace stream",
          `${id} → ${tracing.primary_host}`,
          tracing.redactor_port != null
            ? "Redacted at the loopback valve"
            : "No redactor declared",
          still ? "Stream held" : "Stream flowing",
        ],
      });
    }
  }
  return links.filter(({ from, to }) => known.has(from) && known.has(to));
}

export const windowSummary = (windows: Api[] | undefined) =>
  (windows ?? []).map((w) => `${w.label} ${w.remaining_percent}%`).join(" · ");

export type Provider = ProviderView & { row: Api; optional: boolean };

export function providerView(row: Api): Provider {
  const name = harnessName(row.provider);
  const percent = Number.isFinite(row.remaining_percent)
    ? Math.round(clamp(row.remaining_percent / 100) * 100)
    : null;
  const cached = row.status === "stale";
  // An optional lane that is not set up is a quiet fact, not a fault.
  const optional = row.status === "not_configured";
  const [label, tone] = cached
    ? [
        percent == null ? "Cached" : `${percent}%`,
        percent != null && percent <= 20 ? "warn" : "",
      ]
    : (quotaStates[row.status] ?? quotaStates.unavailable);
  const windowsSummary = windowSummary(row.windows);
  // Without a percentage the level falls back to the reported status.
  const fallback: Record<string, number> = { ok: 1, low: 0.12 };
  const level = percent != null ? percent / 100 : (fallback[row.status] ?? 0);
  const readings: Record<string, string> = {
    ok: "Quota OK",
    low: "Quota low",
    auth_required: "Auth required",
    not_configured: "Optional · not configured",
  };
  const reading = cached
    ? percent == null
      ? "Cached"
      : `${percent}% · cached`
    : percent != null
      ? `${percent}% left`
      : (readings[row.status] ?? "Unavailable");
  return {
    id: row.provider,
    label: name,
    status: row.status,
    short: label,
    tone,
    percent,
    level,
    locked: row.status === "auth_required",
    reading,
    windowsSummary,
    plate: [[reading, tone]],
    tip: [name, reading, windowsSummary, row.detail, row.recovery_hint].filter(
      Boolean,
    ),
    row,
    optional,
  };
}

export const providers = (e: Evidence): Provider[] =>
  (e.quota?.providers ?? []).map(providerView);

export function recommendationTargets(e: Evidence, rec: Api) {
  const hosts = e.advise?.fleet_health?.hosts ?? [];
  if (rec.category === "provider_auth")
    return [{ kind: "provider", id: String(rec.evidence).split(" ")[0] }];
  if (rec.category !== "fleet_health") return [];
  const remote = rec.title.includes("remote");
  return hosts
    .filter((host: Api) =>
      remote
        ? host.connection === "ssh" &&
          (host.reachability === "unavailable" || host.warnings.length)
        : host.connection === "local",
    )
    .map((host: Api) => ({ kind: "host", id: host.id as string }));
}

// Advisor findings that point at one node on the floor.
function floorAlerts(e: Evidence): FloorAlert[] {
  const alerts: FloorAlert[] = [];
  const seen = new Set<string>();
  for (const rec of e.advise?.prioritized_recommendations ?? []) {
    const [, tone, mark] = priorities[rec.priority] ?? priorities.low;
    for (const target of recommendationTargets(e, rec)) {
      const key = `${target.kind}:${target.id}`;
      if (seen.has(key)) continue;
      seen.add(key);
      alerts.push({ ...target, tone: tone || "muted", mark });
    }
  }
  return alerts;
}

export function floorModel(e: Evidence): FloorModel | null {
  if (!e.shell) return null;
  const { hosts_meta: metadata, topology } = e.shell;
  const reports = new Map<string, Api>(
    (e.status?.hosts ?? []).map((host: Api) => [host.id, host]),
  );
  const views = declaredHosts(metadata).map((id) =>
    hostView(e, reports.get(id) ?? { id }, metadata[id]),
  );
  const links = mapLinks(e, views);
  const serve = e.tracing?.tailscale_serve;
  const manifolds: ManifoldView[] = [];
  if (topology.tracing) {
    const advertised = serve ? serve.ingest_advertised : null;
    const tone = advertised == null ? "" : advertised ? "good" : "warn";
    const reading =
      advertised == null
        ? "Tailnet ingest VIP"
        : advertised
          ? "Ingest VIP advertised"
          : "Ingest VIP not advertised";
    manifolds.push({
      kind: "trace",
      title: "Trace manifold",
      tone,
      plate: [[reading, tone]],
      tip: [
        "Trace manifold",
        reading,
        `Collector on ${topology.tracing.primary_host}`,
      ],
    });
  }
  if (topology.control_plane?.exposure === "tailscale-serve") {
    manifolds.push({
      kind: "control",
      title: "Control manifold",
      tone: "",
      plate: [["Tailscale Serve", ""]],
      tip: [
        "Control manifold",
        `Omnigent on ${topology.control_plane.omnigent_host}`,
        "Tailscale Serve",
      ],
    });
  }
  const cylinders = providers(e);
  const gh = Object.values(e.toolMatrix?.gh?.hosts ?? {}).filter(
    (tool: Api) => tool?.present,
  ).length;
  const alerts = floorAlerts(e);
  return {
    hosts: views,
    links,
    manifolds,
    providers: cylinders,
    alerts,
    github: gh
      ? {
          label: "GitHub",
          plate: [[`gh on ${plural(gh, "host")}`, ""]],
          tip: ["GitHub", `gh CLI present on ${plural(gh, "host")}`],
        }
      : null,
    words: {
      tailnet: "Private tailnet overlay",
      external: "External API edge",
    },
    signature: JSON.stringify([
      views.map((view) => [
        view.id,
        view.profile,
        view.roles,
        view.capabilities.length,
        view.workers.max,
        view.trace,
        view.redactor,
        view.harnesses.map(({ present }) => present),
      ]),
      links.map(({ type, from, to }) => [type, from, to]),
      manifolds.map(({ kind }) => kind),
      cylinders.map(({ id, locked }) => [id, locked]),
      Boolean(gh),
      alerts,
    ]),
  };
}

export function tracingState(tracing: Api | null): [string, string, string] {
  if (!tracing) return ["Checking…", "pending", "Trace pipeline"];
  if (tracing.status === "unconfigured")
    return ["Unconfigured", "pending", "No trace store declared"];
  if (tracing.status)
    return ["Unavailable", "bad", "Tracing status probe failed"];
  return tracing.healthy
    ? ["Healthy", "good", "Pipeline delivering"]
    : ["Degraded", "warn", plural(tracing.warnings.length, "warning")];
}

export function conduitModel(e: Evidence): ConduitModel & {
  report: Api | null;
  topology: Api | null;
} {
  const declared = e.shell?.topology.tracing;
  const report = e.tracing && !e.tracing.status ? e.tracing : null;
  const topology = report?.topology ?? declared ?? null;
  const harnesses: Record<string, Api> = report?.harnesses ?? {
    claude: null,
    codex: null,
  };
  const sources = Object.entries(harnesses).map(([name, state]) => {
    const [sub, tone] = !state
      ? ["Not probed", ""]
      : state.aligned
        ? ["Aligned", "good"]
        : state.present
          ? ["Misaligned", "warn"]
          : ["No config", "bad"];
    return {
      id: `harness:${name}`,
      title: harnessName(name),
      sub,
      tone,
      live: Boolean(state?.aligned),
    };
  });
  const flowing = sources.some(({ live }) => live);
  const port = topology?.redactor_port;
  const serve = report?.tailscale_serve;
  const ready = report?.collector.ready.http_status === 200;
  const health = report?.collector.health ?? {};
  const count = (value: number | null) => Number(value ?? 0).toLocaleString();
  const ingest = Boolean(serve?.ingest_advertised);
  const check = report?.ui_host_check?.http_status;
  const counters: Line[] =
    health.delivered_batches != null
      ? [
          [`accepted ${count(health.accepted_batches)}`, ""],
          [`delivered ${count(health.delivered_batches)}`, "good"],
          [
            `dropped ${count(health.dropped_batches)}`,
            health.dropped_batches ? "bad" : "",
          ],
        ]
      : [];
  const through = flowing && ingest && ready;
  const hops = [
    {
      id: "valve",
      glyph: "valve",
      title: "Redactor filter valve",
      sub: port != null ? `127.0.0.1:${port}` : "Not declared",
      tone: !topology ? "" : port != null ? "good" : "warn",
      live: flowing,
      redacts: port != null,
      stamp: port != null ? "[REDACTED]" : "",
    },
    {
      id: "manifold",
      glyph: "manifold",
      title: "Tailnet manifold",
      sub: !serve
        ? "Ingest VIP"
        : ingest
          ? "Ingest VIP advertised"
          : "Ingest VIP not advertised",
      tone: !serve ? "" : ingest ? "good" : "warn",
      live: flowing && ingest,
    },
    {
      id: "collector",
      glyph: "collector",
      title: "Collector",
      sub: !report ? "Not probed" : ready ? "Ready" : "Not ready",
      tone: !report ? "" : ready ? "good" : "bad",
      live: through,
      // Counters appear only when the collector reports them.
      badges: counters,
    },
  ];
  const store = report?.storage_diagnostics;
  const storeTones: Record<string, string> = {
    healthy: "good",
    watch: "warn",
    oversized: "bad",
  };
  const sized: Line[] =
    store?.db_bytes != null ? [[storage(store.db_bytes), ""]] : [];
  const checked: Line[] =
    check != null
      ? [[`Host check ${check}`, [200, 401].includes(check) ? "good" : "warn"]]
      : [];
  const branches = [
    {
      id: "store",
      glyph: "store",
      title: "Trace store",
      sub: topology
        ? `${topology.engine === "otlp" ? "OTLP" : "MLflow"} · :${topology.port}`
        : "Not declared",
      tone: store ? (storeTones[store.status] ?? "") : "",
      live: through,
      badges: sized,
    },
    {
      id: "ui",
      glyph: "screen",
      title: "Trace UI",
      sub: !serve
        ? "UI VIP"
        : serve.ui_advertised
          ? "UI VIP advertised"
          : "UI VIP not advertised",
      tone: !serve ? "" : serve.ui_advertised ? "good" : "warn",
      live: through && [200, 401].includes(check),
      badges: checked,
    },
  ];
  return { sources, hops, branches, report, topology };
}

export type StackComponent = StackEntry & Api;

export function stackEntries(e: Evidence): StackComponent[] {
  if (!e.shell) return [];
  const { adapters, topology, schedules, hosts_meta: metadata, meta } = e.shell;
  const governor = e.governor;
  const hostCount = Object.keys(metadata).length;
  return [
    ...adapters,
    {
      slot: "tracing",
      layer: "visibility",
      choice: "OpenTelemetry",
      status: topology.tracing ? "configured" : "disabled",
      description:
        "Collect traces from the declared exporters at the primary trace store.",
      safety_invariant:
        "The console reads the declared routes and retention cap without changing the collector.",
      detail: topology.tracing
        ? `Trace store on ${topology.tracing.primary_host}.`
        : "No trace store declared.",
      command: "keel tracing status --config fleet.yaml",
    },
    {
      slot: "governor",
      layer: "guardrails",
      choice: "keel",
      status: "configured",
      description:
        "Evaluate local worker admission from resource measurements.",
      safety_invariant:
        "Background spawns are allowed only when the local governor is GREEN.",
      detail: governor
        ? `${governor.state} · Background spawns ${governor.allow_background_spawns ? "allowed" : "paused"} · Worker idle timeout ${governor.recommended_worker_idle_timeout_s} s.`
        : e.probing
          ? "Waiting for local resource measurements…"
          : "Local governor unavailable.",
      reasons: governor?.reasons,
      command: "keel governor status --config fleet.yaml",
    },
    {
      slot: "fleet",
      layer: "runtime",
      choice: meta.config_loaded ? `Rung ${meta.rung}` : null,
      status: meta.config_loaded ? "configured" : "disabled",
      description:
        "Run workers on the declared hosts within each host's resource limits.",
      safety_invariant:
        "The console probes hosts read-only and never starts or stops workers.",
      detail: `${plural(hostCount, "declared host")}.`,
      command: statusCommand,
    },
    {
      slot: "schedules",
      layer: "runtime",
      choice: "launchd / systemd",
      status: schedules.length ? "configured" : "disabled",
      description:
        "Describe native timers for maintenance and resource checks.",
      safety_invariant:
        "The console computes due times without installing or starting timers.",
      detail: `${plural(schedules.length, "declared schedule")}.`,
      command: "keel schedule next --config fleet.yaml",
    },
  ];
}

/** The fleet tool matrix plus each host's extra tools. */
export function toolMatrix(e: Evidence): Record<string, Api> {
  const tools: Record<string, Api> = {};
  for (const [name, tool] of Object.entries<Api>(e.toolMatrix ?? {}))
    tools[name] = { ...tool, hosts: { ...tool.hosts } };
  for (const host of e.status?.hosts ?? []) {
    for (const [name, tool] of Object.entries(host.data?.extra_tools ?? {})) {
      const entry = (tools[name] ??= { hosts: {}, drift: false });
      entry.hosts[host.id] = tool;
      entry.drift =
        new Set(
          Object.values(entry.hosts)
            .filter((item: Api) => item?.present)
            .map((item: Api) => item.version),
        ).size > 1;
    }
  }
  return tools;
}

// The reference version is the one most hosts share. A tie has no reference.
export function driftCells(tool: Api, hosts: string[]): string[] {
  const versions = hosts
    .map((host) => tool.hosts[host])
    .filter((entry) => entry?.present)
    .map((entry) => entry.version ?? "");
  const counts = new Map<string, number>();
  for (const version of versions)
    counts.set(version, (counts.get(version) ?? 0) + 1);
  const top = Math.max(0, ...counts.values());
  const leaders = [...counts].filter(([, count]) => count === top);
  const reference = leaders.length === 1 ? leaders[0][0] : null;
  return hosts.map((host) => {
    const entry = tool.hosts[host];
    if (!entry) return "offline";
    if (!entry.present) return versions.length ? "missing" : "absent";
    return tool.drift && (entry.version ?? "") !== reference
      ? "drift"
      : "present";
  });
}

export const toolLabel = (tool: Api) =>
  !tool ? "Offline" : (tool.version ?? (tool.present ? "Present" : "Missing"));

// Repeats of one ask on one host collapse into a single counted entry.
export function grouped<T>(items: T[], key: (item: T) => string) {
  const groups = new Map<string, T & { count: number }>();
  for (const item of items) {
    const id = key(item);
    const seen = groups.get(id);
    if (seen) seen.count += 1;
    else groups.set(id, { ...item, count: 1 });
  }
  return [...groups.values()];
}

/** True when an item belongs to the selected factory, or when no factory is selected. */
export function inFactory(e: Evidence, factoryId: string, item: Api): boolean {
  if (!factoryId) return true;
  if (item.factory) return item.factory === factoryId;
  if (item.source === "keel_loop") {
    const loop = e.loops.find(
      (entry) => entry.milestone_id === String(item.id).slice(5),
    );
    return loop?.factory === factoryId;
  }
  if (!item.project) return false;
  const factory = e.factories.find((entry) => entry.id === factoryId);
  return (
    item.project === factory?.id ||
    factory?.repos?.some(
      (repo: Api) =>
        repoPath(repo) === item.project ||
        repoPath(repo).endsWith(`/${item.project}`),
    ) ||
    false
  );
}
export const repoPath = (repo: Api): string =>
  typeof repo === "string" ? repo : String(repo?.path ?? "");

export const projectKinds: Record<string, Line> = {
  context_hub: ["Context hub", "good"],
  member_repo: ["Member repo", ""],
  unlinked: ["Unlinked", "warn"],
};
export const scoreTone = (score: number) =>
  score >= 75 ? "good" : score >= 50 ? "warn" : "bad";
export const needsAttention = (project: Api) =>
  project.health_score < 50 ||
  project.stage_0.broken_doc_links > 0 ||
  project.hub_audit.missing_sections.length > 0;
export const stageRows = (stage: Api): [string, boolean][] => [
  ["<100 ln", stage.under_100_lines],
  ["rules", stage.has_path_rules],
  ["gate", stage.has_gate_script],
  ["conformance", stage.has_conformance_tests],
  ["lockfile", stage.has_lockfile],
  [`${stage.broken_doc_links} broken`, stage.broken_doc_links === 0],
];
/** Catalog coverage needs explicit evidence; a repository name never implies an override. */
export function catalogCoverage(project: Api): Line {
  const source = String(
    project.catalog_source ??
      project.catalog?.source ??
      project.catalog_tier ??
      "",
  ).toLowerCase();
  if (["estate_override", "estate-override", "estate"].includes(source))
    return ["Estate Override", ""];
  return project.catalog && Object.keys(project.catalog).length
    ? ["catalog-info.yaml", "good"]
    : ["Unlinked", "warn"];
}
