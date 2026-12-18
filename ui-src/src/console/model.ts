// Pure view models for the console. Each function turns API evidence into the
// words and ratios a panel or mechanism draws. Nothing here touches the DOM.
import { GIB, MIB, gib, plural, short, words } from "../format";
import { harnessName, roleNames } from "../vocab";
import {
  clamp,
  type ConduitModel,
  type ConduitNode,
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
import { conduitIssues, type ConduitIssue } from "./conduit";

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
  overviewChecking?: boolean;
  machinesChecking?: boolean;
  workersChecking?: boolean;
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
  /** `/api/retro` ratchet ledger and skill attribution, when served. */
  retro?: Api | null;
  /** `/api/security` posture, findings, watchdog and sensors, when served. */
  security?: Api | null;
  /** `/api/doctor` local readiness checks, when requested. */
  doctor?: Api | null;
}

/** Explicit gaps trump an empty decision list, including on a scoped view. */
export function incompleteDecisionCoverage(report: Api) {
  return (
    [report?.account_evidence, report?.coordinator_evidence].some(
      (value) => value != null && value !== "available",
    ) ||
    (Array.isArray(report?.pressure_coverage) &&
      report.pressure_coverage.some((row: Api) => row.status !== "measured"))
  );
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

export type DispatchStatus = "open" | "paused" | "unknown";

export interface DispatchState {
  status: DispatchStatus;
  /** False while `/api/control` has not answered or is incomplete; unknown is never paused. */
  known: boolean;
  paused: boolean;
  label: string;
}

/**
 * The operator stop switch from `/api/control`. `paused` and `block_new` both
 * block new dispatch (`ControlState::blocks_new_dispatch`). `pause_dispatch`
 * is read tolerantly for servers that report it. Only explicit open flags
 * (`paused === false && block_new === false && pause_dispatch !== true`)
 * report `"Dispatch open"`; missing or empty control reports `"Dispatch unknown"`.
 */
export function dispatchState(control: Api | null | undefined): DispatchState {
  if (control == null || typeof control !== "object" || Array.isArray(control))
    return {
      status: "unknown",
      known: false,
      paused: false,
      label: "Dispatch unknown",
    };
  if (control.paused === true || control.pause_dispatch === true)
    return {
      status: "paused",
      known: true,
      paused: true,
      label: "Dispatch paused",
    };
  if (control.block_new === true)
    return {
      status: "paused",
      known: true,
      paused: true,
      label: "New dispatch blocked",
    };
  if (
    control.paused === false &&
    control.block_new === false &&
    control.pause_dispatch !== true
  )
    return {
      status: "open",
      known: true,
      paused: false,
      label: "Dispatch open",
    };
  return {
    status: "unknown",
    known: false,
    paused: false,
    label: "Dispatch unknown",
  };
}

/** The governor's spawn rule, matching `governor::evaluate`. */
export const GOVERNOR_SPAWN_RULE =
  "GREEN allows background spawns. YELLOW allows them only below the configured Yellow worker cap while RAM and disk stay healthy. RED always holds them.";

/** What the governor reports for background spawns, in plain words. */
export function spawnWords(governor: Api | null | undefined): string {
  if (!governor) return "";
  const allowed =
    typeof governor.allow_background_spawns === "boolean"
      ? governor.allow_background_spawns
      : governor.state === "GREEN";
  if (governor.state === "YELLOW")
    return allowed
      ? "Background spawns allowed under the Yellow worker cap"
      : "Background spawns held at YELLOW";
  return allowed ? "Background spawns allowed" : "Background spawns held";
}

// Every bar fills towards its RED limit, and the tones use the governor
// thresholds. A full bar always means the limit is reached.
export function hardware(host: Api, meta: Api, governor?: Api | null): Gauge[] {
  const {
    ram_used_bytes: ramUsed,
    ram_total_bytes: ramTotal,
    swap_used_bytes: swap,
    swap_total_bytes: swapTotal,
    free_disk_bytes: disk,
    active_memory_pressure: activePressure,
    swap_attribution: swapAttribution,
  } = host.data.metrics;
  const limits = meta.resources ?? {};
  const floor = limits.min_free_disk_gb * GIB;
  const diskRed =
    limits.red_free_disk_gb == null ? floor / 2 : limits.red_free_disk_gb * GIB;
  const ram = ramUsed == null || !ramTotal ? null : ramUsed / ramTotal;
  const ramHealthy =
    ram != null && ram * 100 < (limits.max_ram_used_percent ?? 100);
  const diskHealthy = disk != null && disk >= floor;
  const activePressureFlag =
    activePressure === true || swapAttribution?.cause === "active_pressure";
  const explicitNoPressure =
    !activePressureFlag &&
    activePressure === false &&
    ramHealthy &&
    diskHealthy;
  const baseSwapRed =
    meta.swap_red_bytes ??
    (limits.red_swap_mb != null
      ? limits.red_swap_mb * MIB
      : limits.swap_red_gib != null
        ? limits.swap_red_gib * GIB
        : limits.swap_red_gb != null
          ? limits.swap_red_gb * GIB
          : meta.swap_red_gb != null
            ? meta.swap_red_gb * GIB
            : (limits.max_swap_mb ?? 1024) * 3 * MIB);
  const configuredColdCeiling =
    meta.cold_swap_ceiling_bytes ??
    (limits.cold_swap_ceiling_mb != null
      ? limits.cold_swap_ceiling_mb * MIB
      : limits.cold_swap_ceiling_gib != null
        ? limits.cold_swap_ceiling_gib * GIB
        : limits.cold_swap_ceiling_gb != null
          ? limits.cold_swap_ceiling_gb * GIB
          : null);
  const swapPartitionRatio =
    swap != null && swapTotal && swap <= swapTotal ? swap / swapTotal : null;
  let swapRatio = swap == null ? 0 : swap / baseSwapRed;
  let swapIsRed =
    swap != null &&
    swap > baseSwapRed &&
    governor?.state !== "YELLOW" &&
    governor?.state !== "GREEN";
  let swapIsYellow = swap != null && swap > (limits.max_swap_mb ?? 1024) * MIB;
  let swapLabels = ["Swap RED", "Swap high"];
  let swapReference = `${Math.round(baseSwapRed / MIB)} MiB RED limit`;

  if (swapPartitionRatio != null && swapPartitionRatio >= 0.85) {
    swapRatio = swapPartitionRatio;
    swapIsRed = swapPartitionRatio >= 0.95;
    swapIsYellow = !swapIsRed;
    swapLabels = ["Swap RED", "Swap high"];
    swapReference = swapIsRed
      ? "95% swap partition limit"
      : "85% swap partition warn";
  } else if (activePressureFlag) {
    swapRatio =
      swap == null
        ? 0.6
        : Math.max(0.5, clamp(swap / Math.max(baseSwapRed, 1)));
    swapIsRed =
      (swap != null && swap > baseSwapRed) || governor?.state === "RED";
    swapIsYellow = !swapIsRed;
    swapLabels = ["Pressure RED", "Pressure"];
    swapReference = "Active OS memory pressure";
  } else if (explicitNoPressure) {
    if (configuredColdCeiling != null) {
      swapRatio = swap == null ? 0 : swap / configuredColdCeiling;
      swapIsRed =
        swap != null &&
        swap > configuredColdCeiling &&
        governor?.state !== "YELLOW" &&
        governor?.state !== "GREEN";
      swapIsYellow = false;
      swapReference = `${Math.round(configuredColdCeiling / MIB)} MiB cold-swap ceiling`;
    } else {
      swapRatio =
        swap == null
          ? 0
          : Math.min(0.45, clamp(swap / Math.max(ramTotal ?? 16 * GIB, 1)));
      swapIsRed = false;
      swapIsYellow = false;
      swapReference = "Cold swap telemetry (no active pressure)";
    }
  }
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
      ["RAM critical", "RAM high"],
      `${limits.red_ram_used_percent}% RED limit`,
    ),
    gauge(
      "swap",
      "Swap",
      gib(swap),
      swap ?? null,
      swapRatio,
      swapIsRed,
      swapIsYellow,
      swapLabels,
      swapReference,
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
  const local = meta.connection_kind === "local";
  const gauges = host.data
    ? hardware(host, meta, local ? governor : undefined)
    : [];
  const red0 = gauges.find(({ tone }) => tone === "bad");
  const [health, tone]: Line =
    !host.data && !host.error
      ? [e.probing ? "Probing…" : "Unknown", "pending"]
      : !host.data
        ? ["Offline", "bad"]
        : red0
          ? [red0.word, "bad"]
          : ["Online", "good"];
  const state = local ? governor?.state : null;
  const red = local && state ? state === "RED" : Boolean(red0);
  const alerts = gauges
    .filter((gauge) => ["warn", "bad"].includes(gauge.tone))
    .map((gauge) => gauge.word);
  if (state === "YELLOW" || (state === "RED" && !alerts.length))
    alerts.push(`Governor ${state}`);
  // Resource pressure holds admission; only the stop switch pauses dispatch.
  if (red) alerts.push("Admission held");
  const dispatch = dispatchState(e.control);
  if (local && dispatch.status === "paused") alerts.push(dispatch.label);
  const profile: string = meta.profile ?? "No profile";
  const roles: string[] = (meta.roles ?? []).map(
    (role: string) => roleNames[role] ?? role,
  );
  const capabilities: string[] = meta.capabilities ?? [];
  const open: boolean | null =
    local && governor
      ? typeof governor.allow_background_spawns === "boolean"
        ? governor.allow_background_spawns
        : governor.state === "GREEN"
      : null;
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
  const stop = dispatchState(e.control);
  for (const { id, profile, red } of views) {
    if (
      local &&
      metadata[id].connection_kind === "ssh" &&
      profile !== "laptop"
    ) {
      const held = local.red || red;
      const paused = held || stop.status === "paused";
      const reason = stop.status === "paused" ? stop.label : "Admission held";
      const dispatchNote = paused
        ? reason
        : stop.status === "open"
          ? "Dispatch open"
          : stop.label;
      links.push({
        from: local.id,
        to: id,
        type: "ssh",
        paused,
        label: paused ? `SSH exec · ${reason}` : "SSH exec",
        tip: ["SSH execution, one way", `${local.id} → ${id}`, dispatchNote],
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

/** Display names for known trace backends; unknown ids pass through. */
export const BACKEND_LABELS: Record<string, string> = {
  local: "Local",
  "keel-hub": "Keel Hub",
  langfuse: "Langfuse",
  phoenix: "Phoenix",
  mlflow: "MLflow",
  otlp: "OTLP",
};
export const backendLabel = (id: string) => BACKEND_LABELS[id] ?? id;

/**
 * Backends without a managed collector (Local, Keel Hub, Langfuse, Phoenix)
 * return `{topology, reader_status, healthy, warnings}` and no `collector`.
 */
export function readerOnlyBackend(report: Api | null): string | null {
  if (!report || report.status || report.collector) return null;
  if (report.reader_status == null) return null;
  return String(report.topology?.engine ?? "trace reader");
}

export function tracingState(tracing: Api | null): [string, string, string] {
  if (!tracing) return ["Checking…", "pending", "Trace pipeline"];
  if (tracing.status === "unconfigured")
    return ["Unconfigured", "pending", "No trace store declared"];
  if (tracing.status)
    return ["Unavailable", "bad", "Tracing status probe failed"];
  const reader = readerOnlyBackend(tracing);
  const warnings = Array.isArray(tracing.warnings) ? tracing.warnings : [];
  if (reader) {
    const mode = `Reader-only mode (${backendLabel(reader)})`;
    return tracing.healthy
      ? ["Healthy", "good", mode]
      : [
          "Degraded",
          "warn",
          `${mode} · reader ${words(String(tracing.reader_status))}`,
        ];
  }
  return tracing.healthy
    ? ["Healthy", "good", "Pipeline delivering"]
    : ["Degraded", "warn", plural(warnings.length, "warning")];
}

export function conduitModel(e: Evidence): ConduitModel & {
  report: Api | null;
  topology: Api | null;
  readerOnly: string | null;
  issues: Record<string, ConduitIssue[]>;
} {
  const declared = e.shell?.topology?.tracing;
  const report = e.tracing && !e.tracing.status ? e.tracing : null;
  const readerOnly = readerOnlyBackend(report);
  const readerOk = report?.reader_status === "ok";
  const topology = report?.topology ?? declared ?? null;
  const issues = conduitIssues(report);
  // A part with no reading is either unset or simply not checked yet.
  const unread: [string, string] = [
    topology ? "Not checked" : "Not set up",
    "",
  ];
  const unset: [string, string] = ["Not set up", ""];
  const rawHarnesses: Record<string, Api> = report?.harnesses ?? {};
  const orderedKeys = ["claude", "codex", "antigravity"];
  const allKeys = [
    ...orderedKeys,
    ...Object.keys(rawHarnesses).filter((k) => !orderedKeys.includes(k)),
  ];
  const part = (
    id: string,
    title: string,
    term: string,
    [sub, tone]: [string, string],
    live: boolean,
    caption?: string,
  ): ConduitNode => {
    const flagged = tone === "good" && issues[id]?.length;
    return {
      id,
      title,
      term,
      sub: flagged ? "Has warnings" : sub,
      tone: flagged ? "warn" : tone,
      live,
      caption,
      optional: sub === unset[0],
    };
  };
  const sources = allKeys.map((name) => {
    const state = rawHarnesses[name] ?? null;
    return part(
      `harness:${name}`,
      harnessName(name),
      "Agent that sends traces",
      !state
        ? unread
        : state.status === "auth_required"
          ? ["Signed out", "warn"]
          : state.aligned
            ? ["Connected", "good"]
            : state.present
              ? ["Out of sync", "warn"]
              : unset,
      Boolean(state?.aligned),
    );
  });
  const flowing = sources.some(({ live }) => live);
  const port = topology?.redactor_port;
  const serve = report?.tailscale_serve;
  const ready = report?.collector?.ready?.http_status === 200;
  // Backends without a collector still report through their trace reader.
  const direct =
    Boolean(readerOnly) ||
    (readerOk &&
      report?.healthy === true &&
      report?.collector?.ready?.http_status == null);
  const ingest = Boolean(serve?.ingest_advertised);
  const check = report?.ui_host_check?.http_status;
  const delivered = report?.collector?.health?.delivered_batches;
  const signIn: [string, string] = ["Signed out", "warn"];
  const remote = part(
    "manifold",
    "Remote access",
    "Tailnet manifold (Tailscale Serve ingest)",
    !serve
      ? unread
      : ingest
        ? ["Connected", "good"]
        : issues.manifold
          ? ["Not shared", "warn"]
          : unset,
    flowing && ingest,
    "Tailscale",
  );
  const through =
    flowing && ready && (ingest || Boolean(serve && remote.optional));
  const hops = [
    part(
      "valve",
      "Privacy filter",
      `Redactor filter valve${port != null ? ` · 127.0.0.1:${port}` : ""}`,
      port != null
        ? ["On", "good"]
        : !topology || direct
          ? unset
          : ["Off", "warn"],
      flowing,
      "Hides secrets",
    ),
    remote,
    part(
      "collector",
      direct ? "Trace reader" : "Trace collector",
      direct ? "Reader-only mode" : "OTLP collector",
      !report
        ? unread
        : direct
          ? readerOk
            ? ["Healthy", "good"]
            : report.reader_status === "auth_required"
              ? signIn
              : ["No response", "warn"]
          : ready
            ? ["Healthy", "good"]
            : ["No response", "bad"],
      direct ? readerOk : through,
      delivered != null
        ? `${Number(delivered).toLocaleString()} delivered`
        : "Receives runs",
    ),
  ];
  const storeStates: Record<string, [string, string]> = {
    healthy: ["Healthy", "good"],
    watch: ["Getting large", "warn"],
    oversized: ["Too large", "bad"],
  };
  const branches = [
    part(
      "store",
      "Trace store",
      `Trace store${topology?.port != null ? ` · port ${topology.port}` : ""}`,
      e.traces?.status === "auth_required"
        ? signIn
        : (storeStates[report?.storage_diagnostics?.status] ??
            // A store that just listed traces is answering.
            (topology && e.traces?.status === "ok"
              ? storeStates.healthy
              : unread)),
      direct ? readerOk : through,
      topology
        ? backendLabel(String(topology.engine ?? "mlflow"))
        : "Keeps runs",
    ),
    part(
      "ui",
      "Trace viewer",
      "Trace UI",
      check === 403
        ? ["Blocked", "warn"]
        : check != null && ![200, 401].includes(check)
          ? ["No response", "warn"]
          : issues.ui
            ? ["Not shared", "warn"]
            : check != null || serve?.ui_advertised
              ? ["Healthy", "good"]
              : report && !topology?.ui_url
                ? unset
                : unread,
      through && [200, 401].includes(check),
      "Web page",
    ),
  ];
  return { sources, hops, branches, report, topology, readerOnly, issues };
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
      live_status: topology.tracing ? "configured" : "disabled",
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
      live_status: governor ? "ready" : "configured",
      description:
        "Evaluate local worker admission from resource measurements.",
      safety_invariant: GOVERNOR_SPAWN_RULE,
      detail: governor
        ? `${governor.state} · ${spawnWords(governor)} · Worker idle timeout ${governor.recommended_worker_idle_timeout_s} s.`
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
      live_status: meta.config_loaded ? "ready" : "disabled",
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
      live_status: schedules.length ? "configured" : "disabled",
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
  context_hub: ["Context hub", ""],
  member_repo: ["Linked repo", ""],
  unlinked: ["No context hub", "warn"],
};
export const scoreTone = (score: number) =>
  score >= 75 ? "good" : score >= 50 ? "warn" : "bad";
/** The repo checks in plain words. Scores below 75 surface the first gap. */
export const stageRows = (stage: Api): [string, boolean][] => [
  ["Short instructions file", stage.under_100_lines],
  ["Path-scoped rules", stage.has_path_rules],
  ["One check script", stage.has_gate_script],
  ["Structure tests", stage.has_conformance_tests],
  ["Lockfile", stage.has_lockfile],
  [
    stage.broken_doc_links > 0
      ? plural(stage.broken_doc_links, "broken doc link")
      : "No broken doc links",
    !stage.broken_doc_links,
  ],
];
/** One status tone and the single most useful reason for a repository. */
export function projectHealth(project: Api): Line {
  const { stage_0: stage, hub_audit: hub, health_score: score } = project;
  const missing = hub?.missing_sections?.length ?? 0;
  const tone = scoreTone(score);
  const reason =
    project.kind === "unlinked"
      ? "Needs context hub"
      : missing
        ? `Context hub is missing ${plural(missing, "section")}`
        : stage.broken_doc_links > 0
          ? plural(stage.broken_doc_links, "broken doc link")
          : tone === "good"
            ? ""
            : stage.has_gate_script === false
              ? "Needs a check script"
              : stage.has_conformance_tests === false
                ? "Needs structure tests"
                : stage.has_lockfile === false
                  ? "Needs a lockfile"
                  : stage.under_100_lines === false
                    ? "Instructions file is missing or too long"
                    : "Needs project basics";
  return reason
    ? [reason, tone === "bad" ? "bad" : "warn"]
    : ["Healthy", "good"];
}
/** Pending MCP proposals surfaced via `/api/decisions` or `/api/method-evidence`. */
export function pendingMcpProposals(source: Api | null | undefined): Api[] {
  const list: Api[] = Array.isArray(source?.mcp_proposals)
    ? source.mcp_proposals
    : [];
  const seen = new Set<string>();
  return list.filter((item) => {
    const id = String(item?.proposal_id ?? "");
    if (!id || seen.has(id)) return false;
    seen.add(id);
    const status = String(item?.status ?? "pending_review");
    return status === "pending_review" || status === "pending";
  });
}

/** Pending MCP proposals on `/api/decisions` not already represented in `items`. */
export function extraDecisionMcpProposals(
  decisions: Api | null | undefined,
  items: Api[],
): Api[] {
  const covered = new Set<string>();
  for (const item of items) {
    const paramId = item?.action_params?.proposal_id;
    if (typeof paramId === "string" && paramId) covered.add(paramId);
    const rawId = typeof item?.id === "string" ? item.id : "";
    if (rawId.startsWith("mcp_proposal:")) {
      covered.add(rawId.slice("mcp_proposal:".length));
    }
  }
  return pendingMcpProposals(decisions).filter(
    (item) => !covered.has(String(item.proposal_id)),
  );
}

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
