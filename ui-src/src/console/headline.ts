// One truthful fleet headline. The rail footer, the Overview banner, the
// Floor banner and setup step 2 all read the same selector, so no surface can
// say "healthy" while another says something needs you.
import { isWorker, workerKey, workerLifecycle, workerState } from "../model";
import { harnessName } from "../vocab";
import {
  actionableDecisionGroups,
  decisionItems,
  isActionableDecision,
  noticeDecisionGroups,
  workerDecision,
} from "./inspectors";
import {
  HARNESS_TOOLS,
  declaredHosts,
  dispatchState,
  escalates,
  extraDecisionMcpProposals,
  hardware,
  hostIssues,
  inFactory,
  incompleteDecisionCoverage,
  providers,
  scopedWorkersFrom,
  type Api,
} from "./model";
import type { Console } from "./store";

export const QUOTA_WARN = 35;
export const QUOTA_BAD = 15;
export const NOT_REPORTED = "Not reported";
export const bars = [
  ["ram", "RAM"],
  ["swap", "Swap"],
  ["disk", "Disk"],
] as const;
export const gaugeStates: Record<string, string> = {
  good: "OK",
  warn: "Caution",
  bad: "Critical",
};

export type HeadlineState =
  | "stopped"
  | "restricted"
  | "checking"
  | "setup"
  | "needs-you"
  | "attention"
  | "quota"
  | "setup-incomplete"
  | "incomplete"
  | "clear";

export interface HeadlineInput {
  checking?: boolean;
  stopped?: boolean;
  restricted?: boolean;
  /** `false` means no fleet config is loaded yet. */
  config?: boolean;
  /** Actionable decisions waiting on the operator. */
  waiting: number;
  urgent?: number;
  /** Machines that are critical, under pressure or offline. */
  attention?: number;
  critical?: boolean;
  lowQuota?: string[];
  quotaOut?: boolean;
  /** Setup checks that ran but came back amber or red. */
  setupAttention?: number;
  /** Some evidence is missing, stale or unavailable. */
  incomplete?: boolean;
}

export interface Headline {
  state: HeadlineState;
  title: string;
  /** A compact form for narrow surfaces such as the rail footer. */
  short: string;
  tone: "" | "good" | "warn" | "bad";
  action?: string;
}

const needs = (n: number) => (n === 1 ? "needs" : "need");

/** The one label every "Needs you" entry point shows (P2-3). */
export const needsYouLabel = (count: number) => `Needs you · ${count}`;

/** The one headline, in priority order. Only complete, quiet evidence is clear. */
export function fleetHeadline(input: HeadlineInput): Headline {
  const {
    checking,
    config,
    waiting,
    urgent = 0,
    attention = 0,
    critical,
    lowQuota = [],
    quotaOut,
    setupAttention = 0,
    incomplete,
  } = input;
  if (input.stopped)
    return {
      state: "stopped",
      title: "Emergency stop active",
      short: "Stopped",
      tone: "bad",
      action: "Review stop",
    };
  if (input.restricted)
    return {
      state: "restricted",
      title: "Autonomous actions revoked",
      short: "Restricted",
      tone: "warn",
      action: "Review stop",
    };
  if (checking)
    return {
      state: "checking",
      title: "Checking your machines…",
      short: "Checking…",
      tone: "",
    };
  if (config === false)
    return {
      state: "setup",
      title: "Let's set up this machine",
      short: "Not set up",
      tone: "warn",
      action: "Setup",
    };
  if (waiting > 0)
    return {
      state: "needs-you",
      title: needsYouLabel(waiting),
      short: needsYouLabel(waiting),
      tone: urgent > 0 ? "bad" : "warn",
      action: "Review",
    };
  if (attention > 0)
    return {
      state: "attention",
      title:
        attention === 1
          ? "1 machine needs attention"
          : `${attention} machines need attention`,
      short: `${attention} ${attention === 1 ? "machine" : "machines"}`,
      tone: critical ? "bad" : "warn",
      action: "View machine",
    };
  if (lowQuota.length)
    return {
      state: "quota",
      title:
        lowQuota.length === 1
          ? `${lowQuota[0]} quota is low`
          : `${lowQuota.length} provider quotas are low`,
      short: "Quota low",
      tone: quotaOut ? "bad" : "warn",
      action: "Check quota",
    };
  if (setupAttention > 0)
    return {
      state: "setup-incomplete",
      title: "Setup incomplete",
      short: "Setup incomplete",
      tone: "warn",
      action: "View details",
    };
  if (incomplete)
    return {
      state: "incomplete",
      title: "Some checks are unavailable",
      short: "Incomplete",
      tone: "",
      action: "View details",
    };
  return {
    state: "clear",
    title: "All clear",
    short: "All clear",
    tone: "good",
  };
}

export interface ChecksStep {
  /** True only when every row passed and the shared headline is clear. */
  complete: boolean;
  note: string;
  /** Screen-reader status announced before the step title. */
  status: "Complete" | "Needs attention" | "Checking";
}

/**
 * Setup step 2 reads the same headline as every other surface, so it never
 * says "done" beside an amber row or while something else needs you.
 */
export function checksStep(
  checks: { tone: string }[],
  headline: Headline,
): ChecksStep {
  const flagged = checks.filter(
    (check) => check.tone === "warn" || check.tone === "bad",
  ).length;
  if (flagged)
    return {
      complete: false,
      note: `Checks ran · ${flagged} ${needs(flagged)} attention`,
      status: "Needs attention",
    };
  if (headline.state === "clear")
    return { complete: true, note: "The checks are done.", status: "Complete" };
  if (headline.state === "checking")
    return { complete: false, note: headline.title, status: "Checking" };
  return {
    complete: false,
    note: `Checks ran · ${headline.title}`,
    status: "Needs attention",
  };
}

/**
 * The Floor banner is the shared headline. Only when both agree that machines
 * need attention does it keep the Floor's more specific "N of M" wording.
 */
export function floorVerdict(
  machines: [text: string, tone: string],
  headline: Headline,
): [text: string, tone: string] {
  if (
    headline.state === "attention" &&
    (machines[1] === "warn" || machines[1] === "bad")
  )
    return machines;
  if (headline.state === "clear" && machines[1] === "good") return machines;
  return [headline.title, headline.tone];
}

// The shell API keys metadata by ID. A declared host list can also supply IDs
// with their metadata while status and network probes are still loading.
export function hostMetadata(shell: Api): Record<string, Api> {
  const hosts = shell?.hosts;
  if (!Array.isArray(hosts)) return hosts ?? shell?.hosts_meta ?? {};
  return Object.fromEntries(
    hosts.map((host: Api) => {
      const id = typeof host === "string" ? host : host.id;
      return [
        id,
        {
          ...shell.hosts_meta?.[id],
          ...(typeof host === "string" ? {} : host),
        },
      ];
    }),
  );
}

// Keep connectivity independent of capacity. The local governor owns
// admission, even when a single gauge (for example cold swap) disagrees.
export function machineReading(
  id: string,
  meta: Api,
  report: Api,
  governor: Api | null,
) {
  const online = Boolean(report?.data);
  const offline = !online && Boolean(report?.error);
  const gauges =
    report?.data?.metrics && meta.resources
      ? hardware(report, meta, governor)
      : [];
  const measured =
    gauges.length > 0 &&
    gauges.every((g) => g.tone !== "pending") &&
    (!report.diagnostic_status || report.diagnostic_status === "measured") &&
    !report.stale;
  const state = offline
    ? "RED"
    : (governor?.state ??
      (gauges.some((g) => escalates(g) && g.tone === "bad")
        ? "RED"
        : report?.data?.metrics?.active_memory_pressure === true ||
            gauges.some(escalates)
          ? "YELLOW"
          : measured
            ? "GREEN"
            : null));
  return { id, meta, report, gauges, online, offline, measured, state };
}
export type MachineReading = ReturnType<typeof machineReading>;

export interface ReadyCheck {
  label: string;
  tone: string;
  word: string;
}

/** Readiness as pass, warn or fail rows, from the last local probe. */
export function readyChecks(
  machine: MachineReading | undefined,
  toolMatrix: Api,
): ReadyCheck[] {
  if (!machine) return [];
  if (!machine.online)
    return [
      machine.offline
        ? { label: "Machine", tone: "bad", word: "Offline" }
        : { label: "Machine", tone: "", word: NOT_REPORTED },
    ];
  const probed = HARNESS_TOOLS.some(
    (tool) => toolMatrix?.[tool]?.hosts?.[machine.id],
  );
  const agents = HARNESS_TOOLS.filter(
    (tool) => toolMatrix?.[tool]?.hosts?.[machine.id]?.present,
  );
  return [
    { label: "Machine", tone: "good", word: "Online" },
    ...bars.map(([key, label]) => {
      const gauge = machine.gauges.find((g) => g.key === key);
      // A diagnostic gauge reports its own wording and never fails the row.
      if (
        gauge?.diagnostic &&
        gauge.tone !== "good" &&
        gauge.tone !== "pending"
      )
        return { label, tone: "", word: gauge.word };
      const word = gaugeStates[gauge?.tone ?? ""];
      return {
        label,
        tone: word ? (gauge?.tone ?? "") : "",
        word: word ?? NOT_REPORTED,
      };
    }),
    ...(probed
      ? [
          {
            label: "Agents",
            tone: agents.length ? "good" : "warn",
            word: agents.map(harnessName).join(", ") || "None installed",
          },
        ]
      : []),
  ];
}

const QUOTA_ORDER: Record<string, number> = {
  codex: 0,
  claude: 1,
  agy: 2,
  antigravity: 2,
  cursor: 3,
  kiro: 4,
  "kiro-cli": 4,
};

/**
 * The "Needs you" queue: actionable decisions plus pending MCP proposals in
 * the selected factory. The Overview banner, the rail badge, the Decisions
 * page and the Worker Dock all read this one selector, so they never
 * disagree. Advisor findings are advice, not part of this queue.
 */
export function needsYouQueue(c: Console) {
  const { e } = c;
  const known = Array.isArray(e.decisions?.items) && !e.decisions.stale;
  const groups = known ? actionableDecisionGroups(c) : [];
  const extra = known
    ? extraDecisionMcpProposals(e.decisions, decisionItems(c)).filter(
        (item) => !c.factory || inFactory(e, c.factory, item),
      ).length
    : 0;
  const decisionCount = groups.reduce((sum, g) => sum + g.count, 0) + extra;
  const urgent = groups.reduce(
    (sum, g) => sum + (g.severity === "urgent" ? g.count : 0),
    0,
  );
  /** The actionable decisions themselves; empty while evidence is stale. */
  const items = known ? decisionItems(c).filter(isActionableDecision) : [];
  // Host-qualified identity and the existing decision matcher are shared with
  // worker detail. Retained requests remain visible until observed resolution.
  const workers = scopedWorkersFrom(e, c.factory).filter(
    (w) =>
      workerLifecycle(w) === "needs_captain" || workerState(w) === "Needs you",
  );
  const unique = [...new Map(workers.map((w) => [workerKey(w), w])).values()];
  const workerOnly = unique.filter(
    (w) =>
      !workerDecision(
        items,
        w,
        c.leases?.[workerKey(w)]?.milestone,
        e.loops ?? [],
      ),
  );
  const count = decisionCount + workerOnly.length;
  const stale = Boolean(c.decisionsStale || e.decisions?.stale);
  return {
    known,
    stale,
    groups,
    items,
    count,
    decisionCount,
    workerOnly,
    workerOnlyCount: workerOnly.length,
    urgent,
    label: needsYouLabel(count),
  };
}

/** Every fact the headline needs, derived once from the console store. */
export function fleetSnapshot(c: Console) {
  const { e } = c;
  const meta = hostMetadata(e.shell);
  const ids = declaredHosts(meta);
  const reports = new Map<string, Api>(
    (Array.isArray(e.status?.hosts) ? e.status.hosts : []).map((h: Api) => [
      h.id,
      h,
    ]),
  );
  const machines = ids.map((id) =>
    machineReading(
      id,
      meta[id],
      reports.get(id),
      meta[id].connection_kind === "local" || ids.length === 1
        ? e.governor
        : null,
    ),
  );
  const online = machines.filter((m) => m.online).length;
  const offline = machines.filter((m) => m.offline).length;
  const red = machines.filter((m) => m.state === "RED");
  const yellow = machines.filter((m) => m.state === "YELLOW");
  // A machine can still need attention while local admission remains open.
  const pressure = machines.filter(
    (m) =>
      m.state !== "RED" && m.state !== "YELLOW" && m.gauges.some(escalates),
  );
  // Sign-in, quota-floor and session-bloat callouts also need the operator.
  const flaggedHosts = new Set(
    machines
      .filter(
        (m) =>
          m.state === "RED" ||
          m.state === "YELLOW" ||
          pressure.includes(m) ||
          hostIssues(e, m.id).length > 0,
      )
      .map((m) => m.id),
  );
  const knownMachines =
    ids.length > 0 &&
    online + offline === ids.length &&
    !e.status?.stale &&
    machines.every((m) => !m.report?.stale);
  const knownCapacity =
    knownMachines &&
    ["GREEN", "YELLOW", "RED"].includes(e.governor?.state) &&
    !e.governor?.stale &&
    machines.every((m) => m.measured);
  const machinesChecking = Boolean(e.probing || e.machinesChecking);
  const checking = Boolean(
    e.overviewChecking ||
    machinesChecking ||
    e.workersChecking ||
    c.decisionsChecking,
  );
  const config: boolean | undefined = e.shell?.meta?.config_loaded;
  const roster: unknown[] | undefined = Array.isArray(e.workers?.workers)
    ? e.workers.workers
    : undefined;
  const rosterKnown =
    Boolean(roster) &&
    !(e.workers?.hosts_unavailable ?? []).length &&
    !e.workers?.stale &&
    (roster ?? []).every(isWorker);

  const {
    known: queueKnown,
    groups,
    count: waiting,
    urgent,
  } = needsYouQueue(c);
  const notices = queueKnown
    ? noticeDecisionGroups(c).reduce((sum, g) => sum + g.count, 0)
    : 0;
  const gaps = notices > 0 || incompleteDecisionCoverage(e.decisions);
  const dispatch = dispatchState(e.control);
  const incomplete = Boolean(
    config !== true ||
    !knownCapacity ||
    !rosterKnown ||
    !queueKnown ||
    c.decisionsStale ||
    e.decisions?.stale ||
    c.connected === false ||
    gaps ||
    c.unavailable > 0 ||
    dispatch.status !== "open" ||
    e.control?.revoke_l3,
  );
  const quota = providers(e).filter((p) => p.percent != null);
  quota.sort(
    (a, b) =>
      (QUOTA_ORDER[a.id] ?? 5) - (QUOTA_ORDER[b.id] ?? 5) ||
      a.label.localeCompare(b.label),
  );
  const quotaLow = quota.filter((p) => (p.percent ?? 0) <= QUOTA_WARN);
  const quotaOut = quota.some((p) => (p.percent ?? 0) <= QUOTA_BAD);
  const localMachine =
    machines.find((m) => m.meta.connection_kind === "local") ?? machines[0];
  const checks = readyChecks(localMachine, e.toolMatrix);
  const setupAttention =
    config === true
      ? checks.filter((x) => x.tone === "warn" || x.tone === "bad").length
      : 0;
  const headline = fleetHeadline({
    checking,
    stopped: dispatch.paused || e.governor?.stopped === true,
    restricted: e.control?.revoke_l3 === true,
    config,
    waiting,
    urgent,
    attention: flaggedHosts.size,
    critical: red.length > 0,
    lowQuota: quotaLow.map((p) => p.label),
    quotaOut,
    setupAttention,
    incomplete,
  });
  return {
    meta,
    ids,
    machines,
    online,
    offline,
    red,
    yellow,
    pressure,
    flaggedHosts,
    knownMachines,
    knownCapacity,
    machinesChecking,
    checking,
    config,
    roster,
    rosterKnown,
    queueKnown,
    groups,
    waiting,
    urgent,
    notices,
    gaps,
    dispatch,
    incomplete,
    quota,
    quotaLow,
    quotaOut,
    checks,
    headline,
  };
}

/** The shared selector every headline surface reads. */
export const fleetHeadlineFor = (c: Console): Headline =>
  fleetSnapshot(c).headline;
