// The console's shared state: loaded evidence, the open workspace, the factory
// scope and the inspector drawer. Views and inspectors read it through useConsole.
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MutableRefObject,
  type ReactNode,
} from "react";
import { useResource } from "../api";
import {
  persist,
  stored,
  type CliLeaseRecord,
  type Row,
  type Worker,
} from "../model";
import type { WorkerPaneControls } from "../components/WorkerPane";
import type { FloorModel, FloorStage } from "../stage/stageEngine";
import type { LaunchSummary } from "./inspectors";
import {
  floorModel,
  type Api,
  type Evidence,
  type ResourceState,
} from "./model";

export type SetupHubTab = "tracing" | "schedules" | "method";

/**
 * Every workspace. The array order fixes the number-key shortcuts, so the
 * eight original workspaces keep keys 1-8, Decisions takes key 9 and
 * Security, appended last, has no number key.
 */
export const VIEWS = [
  ["overview", "Overview"],
  ["floor", "Floor"],
  ["machines", "Machines"],
  ["network", "Network"],
  ["workers", "Workers"],
  ["flows", "Tracing"],
  ["method", "Method"],
  ["projects", "Projects"],
  ["decisions", "Decisions"],
  ["security", "Security"],
] as const;
export type ViewId = (typeof VIEWS)[number][0];
export const isView = (value: string): value is ViewId =>
  VIEWS.some(([id]) => id === value);
/**
 * The Day-0 rail: what a single laptop with zero YAML needs first. Every
 * other workspace stays one "Show all views" click away.
 */
export const CORE_VIEWS: readonly ViewId[] = [
  "overview",
  "workers",
  "machines",
  "flows",
];
export const RAIL_SECTIONS: ReadonlyArray<{
  id: string;
  label: string;
  views: readonly ViewId[];
}> = [
  {
    id: "operate",
    label: "Operate",
    views: ["overview", "workers", "decisions", "floor"],
  },
  { id: "improve", label: "Improve", views: ["method", "flows"] },
  { id: "work", label: "Work", views: ["projects"] },
  {
    id: "system",
    label: "System",
    views: ["machines", "network", "security"],
  },
];

/**
 * The rail lists the core views, every view when expanded, and always the
 * open view, so a deep link or number key never lands on an unlisted page.
 * Views with work waiting on the operator (`attention`) are listed too, so a
 * collapsed rail never hides an actionable badge.
 */
export function visibleViews(
  expanded: boolean,
  current: ViewId,
  attention: readonly ViewId[] = [],
): ViewId[] {
  return VIEWS.map(([id]) => id).filter(
    (id) =>
      expanded ||
      id === current ||
      CORE_VIEWS.includes(id) ||
      attention.includes(id),
  );
}

/** `auto` follows fleet evidence; `all` and `core` are explicit choices. */
export type ViewPreference = "auto" | "all" | "core";
export const VIEW_PREFERENCE_KEY = "keel.views.all";
const readPreference = (): ViewPreference => {
  const saved = stored(VIEW_PREFERENCE_KEY, "");
  return saved === "all" || saved === "core" ? saved : "auto";
};

const rows = (value: unknown): unknown[] => (Array.isArray(value) ? value : []);
/**
 * Evidence that the operator has outgrown the Day-0 rail. Only loaded sources
 * count; a source that was never fetched is not evidence of anything.
 */
export function advancedSignals(e: Evidence): string[] {
  const hosts = Object.keys(e.shell?.hosts_meta ?? {}).length;
  const method = e.method;
  const signals = [
    hosts > 1 && `${hosts} hosts declared`,
    (rows(e.methodEvidence?.experiments).length > 0 ||
      rows(method?.impact?.trials).length > 0) &&
      "Experiment receipts recorded",
    e.factories.length > 0 && "Factories configured",
    rows(e.accounts?.profiles).length > 0 && "Accounts configured",
    (rows(method?.rules).length > 0 ||
      rows(method?.hooks).length > 0 ||
      rows(method?.skills).length > 0) &&
      "Method rules and skills reported",
  ];
  return signals.filter((signal): signal is string => Boolean(signal));
}

/**
 * The rail disclosure state. An explicit toggle always wins; without one the
 * full rail unlocks when fleet evidence shows more than a Day-0 setup.
 */
export function useViewDisclosure(e: Evidence) {
  const [preference, setPreference] = useState<ViewPreference>(readPreference);
  const signals = useMemo(() => advancedSignals(e), [e]);
  const expanded =
    preference === "all" || (preference === "auto" && signals.length > 0);
  const toggle = useCallback(() => {
    const next = expanded ? "core" : "all";
    persist(VIEW_PREFERENCE_KEY, next);
    setPreference(next);
  }, [expanded]);
  return { preference, signals, expanded, toggle };
}
export type Pane = "skills" | "memory" | "mates" | "benchmarks";

export interface DrawerState {
  eyebrow: string;
  title: string;
  /** Called on every render, so an open inspector follows fresh evidence. */
  render: (c: Console) => ReactNode;
  seq: number;
}

export interface Console {
  e: Evidence;
  floor: FloorModel | null;
  view: ViewId;
  show: (view: ViewId) => void;
  pane: Pane;
  showPane: (pane: Pane) => void;
  factory: string;
  setFactory: (id: string) => void;
  drawer: DrawerState | null;
  open: (
    eyebrow: string,
    title: string,
    render: (c: Console) => ReactNode,
  ) => void;
  /** Returns false when no drawer was open. */
  close: () => boolean;
  refresh: (force?: boolean) => void;
  refreshNetwork?: () => void;
  networkLoading?: boolean;
  networkError?: string;
  revision: number;
  connected: boolean;
  /**
   * Start a guarded action. Nothing runs before an explicit confirm. A worker
   * launch passes the picker's choices so the plan names them in plain words.
   */
  plan: (actionId: string, params?: Row, launch?: LaunchSummary) => void;
  pin: (worker: Worker) => void;
  /** Stop watching a pinned worker; a controlled worker stays pinned. */
  unpin?: (worker: Worker) => void;
  /** Worker keys pinned to the dock, so rows can say "Watching". */
  watching?: Record<string, boolean>;
  /** The pinned workers, in dock order. */
  pinned?: Worker[];
  /** The worker open in the Workers detail pane. */
  detail?: Worker | null;
  /** Open a worker in the Workers detail pane, or close it with null. */
  select?: (worker: Worker | null) => void;
  /** Control wiring shared by every worker pane, docked or in detail. */
  paneControls?: WorkerPaneControls;
  takeover: (worker: Worker) => void;
  handback?: (worker: Worker) => void;
  controlled?: Record<string, boolean>;
  leases?: Record<string, CliLeaseRecord>;
  busyWorkers?: Record<string, boolean>;
  pinNotice?: string;
  workerError?: {
    key: string;
    message: string;
    canClearLocal: boolean;
  } | null;
  dismissWorkerLease?: (key: string) => void;
  decisionsChecking?: boolean;
  /**
   * The decisions shown are the last successful response because the latest
   * refresh failed. They stay visible, but no action may be taken on them.
   */
  decisionsStale?: boolean;
  openPalette: () => void;
  openSetupHub?: (tab?: SetupHubTab) => void;
  /** Switch to Workers filtered to one machine (Floor → Workers). */
  showWorkersOn?: (host: string) => void;
  /** Switch to Tracing and select one trace in its story list. */
  openTrace?: (traceId: string) => void;
  /** Selected trace in Tracing. Increment `seq` to repeat a jump. */
  traceFocus?: { id: string; seq: number } | null;
  stage: MutableRefObject<FloorStage | null>;
  theme: "dark" | "light";
  sessionsNote: string;
  unavailable: number;
  /** True when the rail lists every workspace. */
  expanded?: boolean;
  /** The stored rail choice; `auto` follows `signals`. */
  viewPreference?: ViewPreference;
  /** Why the full rail is suggested, in plain words. */
  signals?: string[];
  toggleViews?: () => void;
}

const ConsoleContext = createContext<Console | null>(null);
export const ConsoleProvider = ConsoleContext.Provider;
/** The console when mounted inside the provider; the pop-out dock has none. */
export const useOptionalConsole = (): Console | null =>
  useContext(ConsoleContext);
export function useConsole(): Console {
  const value = useContext(ConsoleContext);
  if (!value) throw new Error("Console context is missing");
  return value;
}

type Loaded = ReturnType<typeof useResource>;
// A source that answered with a failure status carries no evidence.
const got = (resource: Loaded, failing = true): Api | null =>
  resource.error ||
  !Object.keys(resource.data).length ||
  (failing && typeof resource.data.status === "string")
    ? null
    : resource.data;

export function classifyResource(
  active: boolean,
  resource: Pick<Loaded, "loading" | "error" | "errorStatus" | "data">,
  value: Api | null,
  treat404AsUnconfigured = false,
): ResourceState {
  if (!active && !value && !resource.error) return { status: "idle" };
  if (resource.loading && !value) return { status: "loading" };
  if (resource.error) {
    const httpStatus = resource.errorStatus ?? null;
    if (
      treat404AsUnconfigured &&
      (httpStatus === 404 || resource.error.includes("404"))
    ) {
      return { status: "unconfigured", httpStatus: 404, error: resource.error };
    }
    return { status: "error", httpStatus, error: resource.error };
  }
  const dataStatus =
    typeof resource.data?.status === "string" ? resource.data.status : null;
  if (dataStatus === "unconfigured") return { status: "unconfigured" };
  if (dataStatus === "unavailable") {
    return {
      status: "error",
      error:
        typeof resource.data?.error === "string"
          ? resource.data.error
          : "Unavailable",
    };
  }
  if (!value) {
    return resource.loading
      ? { status: "loading" }
      : { status: "unconfigured" };
  }
  return { status: "ok" };
}

/** Every read-only source the console can draw, by evidence key. */
export const SOURCES = {
  shell: "/api/shell",
  status: "/api/status",
  doctor: "/api/doctor",
  inspect: "/api/inspect",
  quota: "/api/quota",
  tracing: "/api/tracing",
  advise: "/api/advise",
  method: "/api/method",
  methodEvidence: "/api/method-evidence",
  benchmarks: "/api/benchmarks",
  housekeep: "/api/housekeep",
  accounts: "/api/accounts",
  mates: "/api/coordinators",
  decisions: "/api/decisions",
  traces: "/api/traces",
  projects: "/api/projects",
  sessions: "/api/sessions",
  workers: "/api/workers",
  ci: "/api/ci",
  control: "/api/control",
  slo: "/api/slo",
  factories: "/api/factories",
  loops: "/api/loops",
  frontDoor: "/api/front-door",
  jobs: "/api/jobs",
  session: "/api/auth/session",
  network: "/api/network",
  retro: "/api/retro",
  security: "/api/security",
} as const;
export type Source = keyof typeof SOURCES;

/**
 * The always-on shell: fleet manifest and status (with the governor), the
 * roster, the decision queue, the stop switch, the console mode and running
 * jobs. The rail, the stop banner and the job poll read these on every view.
 */
export const CORE_SOURCES: readonly Source[] = [
  "shell",
  "status",
  "workers",
  "decisions",
  "control",
  "session",
  "jobs",
];
/** Rail health and attention signals that appear with the full rail. */
export const EXPANDED_SOURCES: readonly Source[] = [
  "quota",
  "network",
  "tracing",
  "advise",
  "ci",
  "loops",
  "factories",
  "frontDoor",
];
/** What each workspace reads beyond the core, fetched only while it is open. */
export const VIEW_SOURCES: Record<ViewId, readonly Source[]> = {
  overview: ["quota"],
  workers: ["loops", "factories"],
  decisions: ["accounts", "mates"],
  floor: ["quota", "tracing", "advise", "accounts", "mates"],
  machines: ["inspect", "advise", "accounts", "quota"],
  network: ["network"],
  flows: ["tracing", "traces"],
  method: [
    "method",
    "methodEvidence",
    "benchmarks",
    "housekeep",
    "mates",
    "slo",
    "retro",
    "advise",
    "sessions",
  ],
  // Worktrees & changes (P3-2) reads stale/broken worktrees and CI checks.
  projects: ["projects", "factories", "inspect", "ci"],
  security: ["security"],
};

export interface Demand {
  view: ViewId;
  /** The full rail is visible, so its health signals need evidence. */
  expanded: boolean;
  /** The search palette is open and lists recent sessions. */
  searching?: boolean;
}

/** The sources one console state needs. Everything else stays unfetched. */
export function activeSources({
  view,
  expanded,
  searching,
}: Demand): Set<Source> {
  return new Set<Source>([
    ...CORE_SOURCES,
    ...VIEW_SOURCES[view],
    ...(expanded ? EXPANDED_SOURCES : []),
    ...(searching ? (["sessions"] as const) : []),
  ]);
}

/**
 * Load the read-only sources the current console state needs. Inactive
 * sources fetch nothing and keep their last settled evidence for inspectors.
 */
export function useEvidence(
  revision: number,
  force: boolean,
  demand: Demand,
  networkRevision = revision,
  networkForce = force,
) {
  const active = activeSources(demand);
  const [decisionsTick, setDecisionsTick] = useState(0);
  const lastRevalidatedSettledRef = useRef(0);
  const settledWorkersRef = useRef<Api | null>(null);
  const settledDecisionsRef = useRef<Api | null>(null);
  const prevAccountsKey = useRef("");
  const prevMatesKey = useRef("");
  const prevDecisionsKey = useRef("");
  const accountsKey = active.has("accounts")
    ? `${revision}:${force ? 1 : 0}`
    : "";
  const matesKey = active.has("mates") ? `${revision}:${force ? 1 : 0}` : "";
  const decisionsKey = active.has("decisions")
    ? `${revision}:${decisionsTick}:${force ? 1 : 0}`
    : "";
  const load = (key: Source, sourceRevision = revision, sourceForce = force) =>
    useResource(
      active.has(key) ? SOURCES[key] : null,
      sourceRevision,
      sourceForce,
    );
  const shell = load("shell"),
    status = load("status"),
    inspect = load("inspect"),
    quota = load("quota"),
    tracing = load("tracing"),
    advise = load("advise"),
    method = load("method"),
    methodEvidence = load("methodEvidence"),
    benchmarks = load("benchmarks"),
    housekeep = load("housekeep"),
    accounts = load("accounts"),
    mates = load("mates"),
    decisions = load("decisions", revision + decisionsTick, force),
    traces = load("traces"),
    projects = load("projects"),
    sessions = load("sessions"),
    workers = load("workers"),
    ci = load("ci"),
    control = load("control"),
    slo = load("slo"),
    factories = load("factories"),
    loops = load("loops"),
    frontDoor = load("frontDoor"),
    jobs = load("jobs"),
    session = load("session"),
    network = useResource(
      active.has("network") ||
        (demand.view === "overview" &&
          Object.keys(shell.data.hosts_meta ?? shell.data.hosts ?? {}).length >=
            2)
        ? SOURCES.network
        : null,
      networkRevision,
      networkForce,
    ),
    retro = load("retro"),
    security = load("security");
  const entries: [Source, Loaded][] = [
    ["shell", shell],
    ["status", status],
    ["inspect", inspect],
    ["quota", quota],
    ["tracing", tracing],
    ["advise", advise],
    ["method", method],
    ["methodEvidence", methodEvidence],
    ["benchmarks", benchmarks],
    ["housekeep", housekeep],
    ["accounts", accounts],
    ["mates", mates],
    ["decisions", decisions],
    ["traces", traces],
    ["projects", projects],
    ["sessions", sessions],
    ["workers", workers],
    ["ci", ci],
    ["control", control],
    ["slo", slo],
    ["factories", factories],
    ["loops", loops],
    ["frontDoor", frontDoor],
    ["jobs", jobs],
    ["session", session],
    ["network", network],
    ["retro", retro],
    ["security", security],
  ];
  const all = entries.map(([, resource]) => resource);
  const hasAccountsData =
    !accounts.error && Object.keys(accounts.data).length > 0;
  const hasMatesData = !mates.error && Object.keys(mates.data).length > 0;
  const accountsStarting =
    Boolean(accountsKey) && prevAccountsKey.current !== accountsKey;
  const matesStarting = Boolean(matesKey) && prevMatesKey.current !== matesKey;
  const decisionsStarting =
    Boolean(decisionsKey) && prevDecisionsKey.current !== decisionsKey;
  const accountsSettled =
    !accounts.error && hasAccountsData ? (accounts.settledSeq ?? 0) : 0;
  const matesSettled =
    !mates.error && hasMatesData ? (mates.settledSeq ?? 0) : 0;
  const latestSettledDep = Math.max(accountsSettled, matesSettled);
  const decisionsStarted = decisions.startedSeq ?? 0;
  const decisionsRevalidating =
    demand.view === "decisions" &&
    (hasAccountsData || hasMatesData) &&
    latestSettledDep > decisionsStarted;
  useEffect(() => {
    prevAccountsKey.current = accountsKey;
    prevMatesKey.current = matesKey;
    prevDecisionsKey.current = decisionsKey;

    if (
      !decisionsRevalidating ||
      accountsStarting ||
      matesStarting ||
      decisionsStarting ||
      accounts.loading ||
      mates.loading ||
      decisions.loading
    ) {
      return;
    }
    if (latestSettledDep <= lastRevalidatedSettledRef.current) return;
    lastRevalidatedSettledRef.current = latestSettledDep;
    setDecisionsTick((n) => n + 1);
  }, [
    decisionsRevalidating,
    latestSettledDep,
    accountsKey,
    matesKey,
    decisionsKey,
    accountsStarting,
    matesStarting,
    decisionsStarting,
    accounts.loading,
    mates.loading,
    decisions.loading,
  ]);
  const decisionsChecking =
    decisions.loading ||
    decisionsStarting ||
    (demand.view === "decisions" &&
      (accounts.loading ||
        mates.loading ||
        accountsStarting ||
        matesStarting ||
        decisionsRevalidating));
  const overviewChecking = entries.some(
    ([key, resource]) => active.has(key) && resource.loading,
  );
  const rawWorkers = got(workers, false);
  const acceptWorkers = Boolean(
    rawWorkers &&
    Array.isArray(rawWorkers.workers) &&
    rawWorkers.status !== "pending" &&
    rawWorkers.status !== "unavailable",
  );
  if (acceptWorkers) {
    settledWorkersRef.current = rawWorkers;
  } else if (
    (workers.error || rawWorkers?.status === "unavailable") &&
    settledWorkersRef.current &&
    !settledWorkersRef.current.stale
  ) {
    settledWorkersRef.current = { ...settledWorkersRef.current, stale: true };
  }
  // A busy cache returns pending without changing the last observation.
  const settledWorkers = settledWorkersRef.current;
  const rawDecisions =
    Array.isArray(decisions.data.items) &&
    decisions.data.status !== "pending" &&
    decisions.data.status !== "unavailable"
      ? got(decisions)
      : null;
  const acceptDecisions = Boolean(rawDecisions);
  if (acceptDecisions) {
    settledDecisionsRef.current = rawDecisions;
  }
  // The retained response keeps counts steady, but it is unconfirmed until a
  // refresh succeeds, so every consumer must treat it as display-only.
  const decisionsStale =
    !acceptDecisions && settledDecisionsRef.current !== null;
  const stamp = all.map((r) => (r.loading ? 0 : 1)).join("");
  const e = useMemo<Evidence>(() => {
    const fleet = got(status, false);
    const rows = (value: unknown): Api[] => (Array.isArray(value) ? value : []);
    const methodVal = got(method);
    const methodEvidenceVal = got(methodEvidence);
    const benchmarksVal = got(benchmarks, false);
    const housekeepVal = got(housekeep);
    const matesVal = got(mates);
    const sessionsVal = got(sessions);
    const sloVal = got(slo, false);
    const retroVal = got(retro, false);
    return {
      shell: got(shell, false),
      status: fleet?.status ?? null,
      governor: fleet?.governor ?? null,
      toolMatrix: fleet?.tool_matrix ?? null,
      inspect: got(inspect, false)?.inspect ?? null,
      probing: status.loading && !fleet,
      overviewChecking,
      machinesChecking: shell.loading || status.loading,
      workersChecking: workers.loading,
      quota: got(quota, false),
      // Tracing and traces keep their status word: the panels explain it.
      tracing: tracing.error ? { status: "unavailable" } : got(tracing, false),
      advise: got(advise),
      method: methodVal,
      methodEvidence: methodEvidenceVal,
      benchmarks: benchmarksVal,
      housekeep: housekeepVal,
      accounts: got(accounts),
      mates: matesVal,
      decisions: acceptDecisions ? rawDecisions : settledDecisionsRef.current,
      traces: traces.error ? { status: "unavailable" } : got(traces, false),
      projects: got(projects),
      sessions: sessionsVal,
      workers: settledWorkers,
      ci: got(ci, false),
      control: got(control, false),
      slo: sloVal,
      factories: rows(factories.data.factories),
      loops: rows(loops.data.milestones ?? loops.data.loops),
      frontDoor: got(frontDoor, false),
      jobs: jobs.error
        ? null
        : rows(jobs.data.jobs).map((entry) => entry.job ?? entry),
      session: got(session, false),
      network: got(network, false),
      // Optional Retro ledger: a 404 or older backend leaves it null.
      retro: retroVal,
      // Optional Spec 35 posture: an older server's 404 leaves it null.
      security: got(security, false),
      resourceState: {
        slo: classifyResource(active.has("slo"), slo, sloVal),
        retro: classifyResource(active.has("retro"), retro, retroVal, true),
        method: classifyResource(active.has("method"), method, methodVal),
        mates: classifyResource(active.has("mates"), mates, matesVal),
        methodEvidence: classifyResource(
          active.has("methodEvidence"),
          methodEvidence,
          methodEvidenceVal,
        ),
        housekeep: classifyResource(
          active.has("housekeep"),
          housekeep,
          housekeepVal,
        ),
        sessions: classifyResource(
          active.has("sessions"),
          sessions,
          sessionsVal,
          true,
        ),
      },
    };
    // Resource objects change identity only when a load settles.
  }, [
    stamp,
    overviewChecking,
    settledWorkers,
    ...all.map((r) => r.data),
    ...all.map((r) => r.error),
    ...all.map((r) => r.errorStatus),
  ]);
  const floor = useMemo(() => {
    try {
      return floorModel(e);
    } catch {
      return null;
    }
  }, [e]);
  return {
    e,
    floor,
    unavailable: entries.filter(
      ([key, resource]) =>
        active.has(key) &&
        Boolean(resource.error) &&
        // Optional endpoints: an older server's 404 is not an outage.
        !(
          (key === "security" || key === "retro") &&
          (resource.errorStatus === 404 || resource.error.includes("404"))
        ),
    ).length,
    sessionsMissing: active.has("sessions") && sessions.error.includes("404"),
    networkLoading: active.has("network") && network.loading,
    networkError: active.has("network") ? network.error : "",
    decisionsChecking,
    decisionsStale,
  };
}
