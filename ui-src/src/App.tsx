import { isTyping } from "./keyboard";
// The console shell: sidebar rail, whisper top bar, eight workspaces, the
// inspector drawer, the search palette and the operator dock.
import {
  Component,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  getJson,
  isCertainMissingLeaseError,
  postJson,
  useFleetEvents,
} from "./api";
import { plural, short, stamp, words } from "./format";
import {
  clearCliLease,
  isWorker,
  MAX_PINNED_WORKERS,
  persist,
  pinWorker,
  readCliLeases,
  readPins,
  sanitizeMilestoneKey,
  serverMode,
  stored,
  workerKey,
  workerState,
  writeCliLease,
  type CliLeaseRecord,
  type Row,
  type Worker,
} from "./model";
import { harnessName } from "./vocab";
import {
  Palette,
  workspaceItems,
  type PaletteItem,
} from "./components/Palette";
import { SetupHubModal } from "./components/SetupHubModal";
import { SidebarRail, StopBanner, TopBar } from "./components/Strip";
import {
  NotificationToasts,
  useNotificationsFeed,
} from "./components/Notifications";
import { SyncDrawer } from "./components/SyncDrawer";
import { WorkerDock } from "./components/WorkerDock";
import type { WorkerPaneControls } from "./components/WorkerPane";
import { Pill } from "./components/kit";
import { inFactory, isEmergencyStopped, type Api } from "./console/model";
import {
  actionableDecisionGroups,
  decisionTitle,
  jobLive,
  openHost,
  openPlan,
  type LaunchSummary,
  openSession,
  openWaiting,
} from "./console/inspectors";
import {
  ConsoleProvider,
  isView,
  useEvidence,
  useViewDisclosure,
  VIEW_PREFERENCE_KEY,
  VIEWS,
  type Console,
  type DrawerState,
  type Pane,
  type SetupHubTab,
  type ViewId,
} from "./console/store";
import type { FloorStage } from "./stage/stageEngine";
import {
  readThemeMode,
  resolveTheme,
  saveThemeMode,
  useSystemTheme,
  type ThemeMode,
} from "./lib/theme";
import { DecisionsView } from "./views/Decisions";
import { FloorView } from "./views/Floor";
import { FlowsView } from "./views/Flows";
import { MatrixView } from "./views/Matrix";
import { MethodView } from "./views/Method";
import { NetworkView } from "./views/Network";
import { SecurityView } from "./views/Security";
import { OverviewView } from "./views/Overview";
import { openProject, ProjectsView, scopedProjects } from "./views/Projects";
import { inspectMilestone } from "./components/StagePipeline";
import { scopedWorkers, WorkersView } from "./views/Workers";

/** Evidence reload cadence while a guarded job is still running. */
const JOB_POLL_MS = 15000;
/** Routes and saved preferences share the same workspace names. */
function parseView(name: string): ViewId | null {
  if (name === "tracing") return "flows";
  if (name === "matrix") return "machines";
  return isView(name) ? name : null;
}
const hashView = () => parseView(location.hash.replace(/^#\/?/, ""));
const routeName = (view: ViewId) => (view === "flows" ? "tracing" : view);

/**
 * Moving between workspace routes adds a history entry, so browser Back and
 * Forward step through workspaces. A bare or legacy link is rewritten in place.
 */
function syncViewHash(view: ViewId) {
  const hash = `#/${routeName(view)}`;
  if (location.hash === hash) return;
  const current = location.hash.replace(/^#\/?/, "");
  const linked = parseView(current);
  if (linked && routeName(linked) === current)
    history.pushState(null, "", hash);
  else history.replaceState(history.state, "", hash);
}

/** One broken panel must not blank the whole console. */
class Guard extends Component<
  { name: string; children: ReactNode },
  { failed: boolean }
> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  render() {
    return this.state.failed ? (
      <p className="empty" role="alert">
        {this.props.name} could not draw this evidence. Refresh to retry.
      </p>
    ) : (
      this.props.children
    );
  }
}

function LiveSummary({ c }: { c: Console }) {
  const loops =
    c.view === "workers"
      ? []
      : c.e.loops
          .filter((entry) => inFactory(c.e, c.factory, entry))
          .filter((entry) => entry.phase?.kind !== "complete");
  const door = c.e.frontDoor;
  if (!loops.length && !door?.enabled) return null;
  return (
    <div className="live-summary" role="status">
      {loops.length > 0 && (
        <span className="eyebrow">{plural(loops.length, "active task")}</span>
      )}
      {loops.slice(0, 3).map((entry) => (
        <button
          type="button"
          className="milestone-link"
          title="View this task in Workers"
          onClick={() => inspectMilestone(c, entry.milestone_id)}
          key={entry.milestone_id}
        >
          {entry.milestone_id} · {words(entry.phase?.kind ?? "active")}
          <span aria-hidden="true"> →</span>
        </button>
      ))}
      {door?.enabled && (
        <Pill tone={door.relay_process_live ? "good" : "warn"}>
          Remote access · {door.relay_process_live ? "online" : "unavailable"}
        </Pill>
      )}
    </div>
  );
}

/** Calls the drawer callback during a child render so `Guard` catches its errors. */
function DrawerContent({
  c,
  render,
}: {
  c: Console;
  render: DrawerState["render"];
}) {
  return <>{render(c)}</>;
}

function Drawer({ c }: { c: Console }) {
  const panel = useRef<HTMLElement>(null);
  const close = useRef<HTMLButtonElement>(null);
  // The control that opened the drawer; a replacement drawer keeps it.
  const opener = useRef<HTMLElement | null>(null);
  const seq = c.drawer?.seq;
  useEffect(() => {
    if (seq !== undefined) {
      const active = document.activeElement;
      if (
        !opener.current &&
        active instanceof HTMLElement &&
        active !== document.body &&
        !panel.current?.contains(active)
      )
        opener.current = active;
      close.current?.focus({ preventScroll: true });
      return;
    }
    // Closing returns focus to the opener, unless focus already moved on.
    const back = opener.current;
    opener.current = null;
    const active = document.activeElement;
    const stranded =
      !active ||
      active === document.body ||
      Boolean(panel.current?.contains(active));
    if (back?.isConnected && stranded) back.focus({ preventScroll: true });
  }, [seq]);
  return (
    <aside
      ref={panel}
      id="drawer"
      className={`drawer ${c.drawer ? "is-open" : ""}`}
      aria-labelledby="drawer-title"
      {...(c.drawer ? {} : { inert: "" })}
    >
      <div className="drawer-head">
        <div>
          <p className="eyebrow">{c.drawer?.eyebrow}</p>
          <h2 id="drawer-title">{c.drawer?.title}</h2>
        </div>
        <button ref={close} type="button" title="Close (Esc)" onClick={c.close}>
          Close
        </button>
      </div>
      <div className="drawer-body scroll">
        {c.drawer && (
          <Guard key={c.drawer.seq} name="The inspector">
            <DrawerContent c={c} render={c.drawer.render} />
          </Guard>
        )}
      </div>
    </aside>
  );
}

/** The search palette lists every jump target the loaded evidence offers. */
function SearchPalette({
  c,
  open,
  onOpenChange,
}: {
  c: Console;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const latest = useRef(c);
  latest.current = c;
  const items = useMemo<PaletteItem[]>(() => {
    if (!open) return [];
    const { e, floor } = c;
    const sessions: Api[] = e.sessions?.recent ?? e.sessions?.sessions ?? [];
    return [
      ...workspaceItems(c.show),
      {
        id: "method-memory",
        label: "Memory and sessions",
        detail: "Method · instructions, skills and recorded sessions",
        run: () => c.showPane("memory"),
      },
      ...(floor?.hosts ?? []).map((entry) => ({
        id: `host-${entry.id}`,
        label: entry.title,
        detail: "Host · open the engine bay",
        run: () => {
          c.show("floor");
          c.stage.current?.focus(entry.id);
          openHost(latest.current, entry.id);
        },
      })),
      ...scopedWorkers(c).map((worker) => ({
        id: `worker-${workerKey(worker)}`,
        label: `${harnessName(worker.harness)} · ${worker.host} · ${worker.pid}`,
        detail: "Worker · pin to the operator dock",
        run: () => c.pin(worker),
      })),
      ...scopedProjects(c).map((project, index) => ({
        id: `project-${index}`,
        label: String(project.name),
        detail: `Project · ${project.project_type ?? project.kind ?? "repository"}`,
        run: () => {
          c.show("projects");
          openProject(latest.current, project);
        },
      })),
      ...actionableDecisionGroups(c).map((group, index) => ({
        id: `decision-${index}`,
        label: decisionTitle(group),
        detail: `Waiting on you · ${group.severity}`,
        run: () => openWaiting(latest.current),
      })),
      ...sessions.slice(0, 12).map((session) => ({
        id: `session-${session.session_id}`,
        label: `${harnessName(session.harness)} session · ${stamp(session.updated_utc ?? session.last_activity_utc ?? session.started_utc)}`,
        detail: `Session · ${session.session_id}`,
        run: () => openSession(latest.current, session.session_id),
      })),
      {
        id: "sync",
        label: "Plan fleet sync",
        detail: "Guarded action · Dry run → Confirm",
        run: () => c.plan("fleet.sync"),
      },
    ];
  }, [open, c]);
  const search = useCallback(async (query: string): Promise<PaletteItem[]> => {
    const result = await getJson(
      `/api/sessions/search?q=${encodeURIComponent(query)}&limit=12`,
    );
    const hits: Api[] = Array.isArray(result.hits) ? result.hits : [];
    return hits.map((hit, index) => ({
      id: `hit-${index}-${hit.session_id}-${hit.turn_index}`,
      label: `${harnessName(hit.harness)} · turn ${hit.turn_index} · ${hit.role}`,
      detail: `${stamp(hit.timestamp_utc)} · ${short(String(hit.snippet ?? "").replace(/\s+/g, " "), 150)}`,
      run: () => openSession(latest.current, hit.session_id, hit.turn_index),
    }));
  }, []);

  return (
    <Palette
      open={open}
      onOpenChange={onOpenChange}
      items={items}
      search={search}
    />
  );
}

export default function App() {
  const events = useFleetEvents();
  const [tick, setTick] = useState(0);
  const [forcedAt, setForcedAt] = useState(-1);
  const revision = events.revision + tick;
  const [view, setView] = useState<ViewId>(() => {
    return (
      hashView() ?? parseView(stored("keel.view", "overview")) ?? "overview"
    );
  });
  const [palette, setPalette] = useState(false);
  const [traceFocus, setTraceFocus] = useState<{
    id: string;
    seq: number;
  } | null>(null);
  // Disclosure reads evidence, and evidence demand reads disclosure. The
  // demand follows the settled disclosure one render later.
  const [wide, setWide] = useState(
    () => stored(VIEW_PREFERENCE_KEY, "") === "all",
  );
  const [netState, setNetState] = useState({ revision: 0, force: false });
  const netForceRef = useRef(false);
  netForceRef.current = netState.force;
  const {
    e,
    floor,
    unavailable,
    sessionsMissing,
    networkLoading,
    networkError,
    decisionsChecking,
    decisionsStale,
  } = useEvidence(
    revision,
    forcedAt === revision,
    { view, expanded: wide, searching: palette },
    netState.revision,
    netState.force,
  );
  const disclosure = useViewDisclosure(e);
  useEffect(() => setWide(disclosure.expanded), [disclosure.expanded]);
  const networkLoadingRef = useRef(networkLoading);
  networkLoadingRef.current = networkLoading;
  const prevAppRevision = useRef(revision);
  useEffect(() => {
    if (prevAppRevision.current === revision) return;
    prevAppRevision.current = revision;
    if (forcedAt === revision) {
      setNetState((s) => ({ revision: s.revision + 1, force: true }));
      return;
    }
    // Preserve an in-flight forced /api/network?refresh=1 across unrelated SSE ticks.
    if (networkLoadingRef.current && netForceRef.current) return;
    setNetState((s) => ({ revision: s.revision + 1, force: false }));
  }, [revision, forcedAt]);
  const prevView = useRef(view);
  useEffect(() => {
    if (prevView.current !== view) {
      prevView.current = view;
      if (view === "network" && wide && !networkLoadingRef.current) {
        setNetState((s) => ({ revision: s.revision + 1, force: false }));
      }
    }
  }, [view, wide]);
  const [pane, setPane] = useState<Pane>("skills");
  const [factory, setFactory] = useState(() => stored("keel.factory", ""));
  const [drawer, setDrawer] = useState<DrawerState | null>(null);
  const [rail, setRail] = useState(false);
  const [sync, setSync] = useState(false);
  const [setupHubOpen, setSetupHubOpen] = useState(false);
  const [setupHubTab, setSetupHubTab] = useState<SetupHubTab>("tracing");
  const [dockWakeSeq, setDockWakeSeq] = useState(0);
  const [host, setHost] = useState("");
  const [hostJump, setHostJump] = useState(0);
  // P3-3: System follows prefers-color-scheme (dark fallback); a saved Dark
  // or Light wins. theme-init.js set the same theme before first paint.
  const [themeMode, setThemeMode] = useState<ThemeMode>(readThemeMode);
  const systemTheme = useSystemTheme();
  const theme = resolveTheme(themeMode, systemTheme);
  // `--demo` advertises `meta.demo`; its pins live in memory only so demo
  // workers never leak into, or clobber, live Studio preferences.
  const demo = e.shell?.meta?.demo === true;
  const [livePins, setLivePins] = useState<Worker[]>(() =>
    readPins(stored("keel.pins", "[]")),
  );
  const popout = /^#dock(?:\/\d+(?:,\d+)*)?$/.test(location.hash);
  const [demoPins, setDemoPins] = useState<Worker[] | null>(null);
  const demoRef = useRef(demo);
  demoRef.current = demo;
  const setPins = useCallback(
    (next: Worker[]) => (demoRef.current ? setDemoPins : setLivePins)(next),
    [],
  );
  const [pinNotice, setPinNotice] = useState("");
  const [takeover, setTakeover] = useState<{ key: string; sequence: number }>();
  const [handbackReq, setHandbackReq] = useState<{
    key: string;
    sequence: number;
  }>();
  const takeoverSeq = useRef(0);
  const handbackSeq = useRef(0);
  const [leases, setLeases] = useState<Record<string, CliLeaseRecord>>(() =>
    readCliLeases(),
  );
  const leasesRef = useRef(leases);
  leasesRef.current = leases;
  const locallyReleasedRef = useRef<Set<string>>(new Set());
  const [workerError, setWorkerError] = useState<{
    key: string;
    message: string;
    canClearLocal: boolean;
  } | null>(null);
  const [dockControl, setDockControl] = useState<Record<string, boolean>>({});
  const [handedBack, setHandedBack] = useState<Record<string, boolean>>({});
  const [handbackCompleted, setHandbackCompleted] = useState<
    Record<string, number>
  >({});
  const [busyWorkers, setBusyWorkers] = useState<Record<string, boolean>>({});
  const busyWorkersRef = useRef<Record<string, boolean>>({});
  const liveWorkersByKey = useMemo(() => {
    const map = new Map<string, Worker>();
    const list = Array.isArray(e.workers?.workers) ? e.workers.workers : [];
    for (const entry of list) {
      if (isWorker(entry)) map.set(workerKey(entry), entry);
    }
    return map;
  }, [e.workers]);
  useEffect(() => {
    setHandedBack((prev) => {
      let changed = false;
      const next = { ...prev };
      for (const [key, flag] of Object.entries(prev)) {
        if (!flag) continue;
        const w = liveWorkersByKey.get(key);
        if (!w || workerState(w) !== "Human Driving") {
          delete next[key];
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [liveWorkersByKey]);
  const pins = useMemo(() => {
    if (!demo) return livePins;
    if (demoPins || !popout) return demoPins ?? [];
    const ids = location.hash
      .slice("#dock/".length)
      .split(",", MAX_PINNED_WORKERS);
    const roster = [...liveWorkersByKey.values()];
    return ids
      .map((raw) => {
        let decoded = raw;
        try {
          decoded = decodeURIComponent(raw);
        } catch {
          return undefined;
        }
        return (
          roster.find((w) => workerKey(w) === decoded) ??
          (!decoded.includes(":")
            ? roster.find((w) => String(w.pid) === decoded)
            : undefined)
        );
      })
      .filter(isWorker);
  }, [demo, demoPins, livePins, liveWorkersByKey, popout]);
  const resolvedPins = useMemo(
    () => pins.map((entry) => liveWorkersByKey.get(workerKey(entry)) ?? entry),
    [pins, liveWorkersByKey],
  );
  // The worker open in the Workers detail pane, kept current with the scan.
  const [detailPick, setDetailPick] = useState<Worker | null>(null);
  const detail = useMemo(
    () =>
      detailPick
        ? (liveWorkersByKey.get(workerKey(detailPick)) ?? detailPick)
        : null,
    [detailPick, liveWorkersByKey],
  );
  // On Workers the detail pane replaces the dock, so no worker shows twice.
  const detailOpen = !popout && view === "workers" && detail !== null;
  const watching = useMemo(() => {
    const next: Record<string, boolean> = {};
    for (const w of resolvedPins) next[workerKey(w)] = true;
    return next;
  }, [resolvedPins]);
  const controlled = useMemo(() => {
    const next: Record<string, boolean> = {};
    for (const [key, w] of liveWorkersByKey) {
      if (workerState(w) === "Human Driving") {
        next[key] = !handedBack[key];
      }
    }
    for (const key of Object.keys(leases)) next[key] = true;
    for (const [key, active] of Object.entries(dockControl)) {
      if (active) next[key] = true;
    }
    return next;
  }, [leases, dockControl, liveWorkersByKey, handedBack]);
  const stage = useRef<FloorStage | null>(null);
  const seq = useRef(0);
  const themeTimer = useRef<number | null>(null);

  const chooseTheme = useCallback((mode: ThemeMode) => {
    const root = document.documentElement;
    const reduce =
      typeof window.matchMedia === "function" &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (!reduce) {
      root.classList.add("is-theme-switching");
      if (themeTimer.current !== null) window.clearTimeout(themeTimer.current);
      themeTimer.current = window.setTimeout(() => {
        root.classList.remove("is-theme-switching");
        themeTimer.current = null;
      }, 220);
    }
    saveThemeMode(mode);
    setThemeMode(mode);
  }, []);

  useEffect(
    () => () => {
      if (themeTimer.current !== null) window.clearTimeout(themeTimer.current);
      document.documentElement.classList.remove("is-theme-switching");
    },
    [],
  );

  // A layout effect, so the floor engine reads the right palette on mount.
  useLayoutEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);
  useEffect(() => persist("keel.pins", JSON.stringify(livePins)), [livePins]);
  useEffect(() => {
    if (popout) return;
    persist("keel.view", routeName(view));
    syncViewHash(view);
  }, [view, popout]);
  useEffect(() => {
    const follow = () => {
      const linked = hashView();
      if (!linked) return;
      // A legacy link to the current workspace won't trigger the view effect.
      if (linked === view) syncViewHash(linked);
      else setView(linked);
    };
    window.addEventListener("hashchange", follow);
    return () => window.removeEventListener("hashchange", follow);
  }, [view]);
  const closeRail = useCallback(() => setRail(false), []);
  useEffect(() => persist("keel.factory", factory), [factory]);
  // A saved scope that no longer exists falls back to every factory.
  const scope = e.factories.some((entry) => entry.id === factory)
    ? factory
    : "";

  const refresh = useCallback(
    (force = false) => {
      setForcedAt(force ? revision + 1 : -1);
      setTick((value) => value + 1);
    },
    [revision],
  );
  const refreshNetwork = useCallback(() => {
    setNetState((s) => ({ revision: s.revision + 1, force: true }));
  }, []);
  const readCleanStoredLeases = useCallback((raw = readCliLeases()) => {
    for (const releasedKey of locallyReleasedRef.current) {
      if (releasedKey in raw) {
        clearCliLease(releasedKey);
        delete raw[releasedKey];
      }
    }
    return raw;
  }, []);
  const handleControlChange = useCallback(
    (key: string, active: boolean) => {
      setDockControl((prev) =>
        prev[key] === active ? prev : { ...prev, [key]: active },
      );
      if (!active) {
        setWorkerError((prev) => (prev?.key === key ? null : prev));
      }
      setLeases((prev) => {
        const rawStored = readCliLeases();
        if (!active && (key in prev || key in rawStored)) {
          locallyReleasedRef.current.add(key);
        }
        const storedLeases = readCleanStoredLeases(rawStored);
        const next = { ...storedLeases, ...prev };
        if (!active) delete next[key];
        return JSON.stringify(prev) === JSON.stringify(next) ? prev : next;
      });
    },
    [readCleanStoredLeases],
  );
  const runWorkerControl = useCallback(
    async (
      key: string,
      kind: "takeover" | "handback",
      payload: Record<string, string>,
    ): Promise<Row | null> => {
      if (busyWorkersRef.current[key]) return null;
      busyWorkersRef.current = { ...busyWorkersRef.current, [key]: true };
      setBusyWorkers(busyWorkersRef.current);
      setWorkerError((prev) => (prev?.key === key ? null : prev));
      try {
        const nextReceipt = await postJson(
          `/api/workers/${encodeURIComponent(key)}/${kind}`,
          payload,
        );
        if (kind === "takeover") {
          if (
            nextReceipt.write_enabled === true ||
            nextReceipt.mode === "takeover"
          ) {
            const resolvedMilestone =
              sanitizeMilestoneKey(String(nextReceipt.milestone ?? "")) ??
              sanitizeMilestoneKey(payload.milestone ?? "") ??
              "session";
            const resumeCommand =
              typeof nextReceipt.resume_command === "string"
                ? nextReceipt.resume_command
                : typeof nextReceipt.attach_command === "string"
                  ? nextReceipt.attach_command
                  : undefined;
            const leaseRecord: CliLeaseRecord = {
              milestone: resolvedMilestone,
              reservedAt: Date.now(),
              ...(nextReceipt.write_enabled === true ? {} : { resumeCommand }),
              ...(payload.reason.trim()
                ? { reason: payload.reason.trim().slice(0, 240) }
                : {}),
            };
            locallyReleasedRef.current.delete(key);
            writeCliLease(key, leaseRecord);
            setLeases((prev) => ({
              ...readCleanStoredLeases(),
              ...prev,
              [key]: leaseRecord,
            }));
            setHandedBack((prev) => {
              if (!prev[key]) return prev;
              const next = { ...prev };
              delete next[key];
              return next;
            });
            setPinNotice("");
            setWorkerError((prev) => (prev?.key === key ? null : prev));
            if (nextReceipt.write_enabled === true) {
              setDockControl((prev) =>
                prev[key] === true ? prev : { ...prev, [key]: true },
              );
            }
          }
        } else {
          locallyReleasedRef.current.add(key);
          clearCliLease(key);
          setLeases((prev) => {
            if (!(key in prev)) return prev;
            const next = { ...prev };
            delete next[key];
            return next;
          });
          setDockControl((prev) =>
            prev[key] === false || !(key in prev)
              ? prev
              : { ...prev, [key]: false },
          );
          setHandedBack((prev) =>
            prev[key] ? prev : { ...prev, [key]: true },
          );
          setHandbackCompleted((prev) => ({
            ...prev,
            [key]: (prev[key] ?? 0) + 1,
          }));
          setPinNotice("");
          setWorkerError((prev) => (prev?.key === key ? null : prev));
        }
        return nextReceipt;
      } finally {
        const nextBusy = { ...busyWorkersRef.current };
        delete nextBusy[key];
        busyWorkersRef.current = nextBusy;
        setBusyWorkers(nextBusy);
      }
    },
    [readCleanStoredLeases],
  );
  const dismissWorkerLease = useCallback((key: string) => {
    locallyReleasedRef.current.add(key);
    clearCliLease(key);
    setLeases((prev) => {
      if (!(key in prev)) return prev;
      const next = { ...prev };
      delete next[key];
      return next;
    });
    setDockControl((prev) =>
      prev[key] === false || !(key in prev) ? prev : { ...prev, [key]: false },
    );
    setHandbackCompleted((prev) => ({
      ...prev,
      [key]: (prev[key] ?? 0) + 1,
    }));
    setWorkerError((prev) => (prev?.key === key ? null : prev));
    setPinNotice("");
  }, []);
  const consumeTakeover = useCallback((sequence: number) => {
    setTakeover((prev) =>
      prev && prev.sequence === sequence ? undefined : prev,
    );
  }, []);
  const consumeHandback = useCallback((sequence: number) => {
    setHandbackReq((prev) =>
      prev && prev.sequence === sequence ? undefined : prev,
    );
  }, []);
  const running = (e.jobs ?? []).some(jobLive);
  useEffect(() => {
    if (!running) return;
    const timer = window.setInterval(() => {
      if (!document.hidden) setTick((value) => value + 1);
    }, JOB_POLL_MS);
    return () => window.clearInterval(timer);
  }, [running]);

  const controlledRef = useRef(controlled);
  controlledRef.current = controlled;
  const pinsRef = useRef(pins);
  pinsRef.current = pins;
  const tryPin = useCallback(
    (worker: Worker): boolean => {
      const live = liveWorkersByKey.get(workerKey(worker)) ?? worker;
      const key = workerKey(live);
      const current = pinsRef.current;
      if (current.some((w) => workerKey(w) === key)) {
        setPinNotice("");
        setDockWakeSeq((seq) => seq + 1);
        return true;
      }
      const next = pinWorker(
        current,
        live,
        (entry) =>
          Boolean(controlledRef.current[workerKey(entry)]) ||
          Boolean(busyWorkersRef.current[workerKey(entry)]),
      );
      if (next === current) {
        setPinNotice("You're controlling 4 agents. Hand one back first.");
        return false;
      }
      setPinNotice("");
      setPins(next);
      setDockWakeSeq((seq) => seq + 1);
      return true;
    },
    [liveWorkersByKey, setPins],
  );
  const pin = useCallback(
    (worker: Worker) => {
      tryPin(worker);
    },
    [tryPin],
  );
  const select = useCallback((worker: Worker | null) => {
    setDetailPick(worker);
    if (worker) setDrawer(null);
  }, []);
  const unpin = useCallback(
    (worker: Worker) => {
      const key = workerKey(worker);
      if (controlledRef.current[key] || busyWorkersRef.current[key]) {
        setPinNotice("Hand back control before you stop watching this agent.");
        setDockWakeSeq((seq) => seq + 1);
        return;
      }
      setPinNotice("");
      setPins(pinsRef.current.filter((entry) => workerKey(entry) !== key));
    },
    [setPins],
  );
  const updatePins = useCallback(
    (next: Worker[]) => {
      setPinNotice("");
      setPins(next);
    },
    [setPins],
  );
  const [pendingNudges, setPendingNudges] = useState<Set<string>>(
    () => new Set(),
  );
  const onNudgePending = useCallback((key: string, pending: boolean) => {
    setPendingNudges((prev) => {
      const next = new Set(prev);
      if (pending) next.add(key);
      else next.delete(key);
      return next;
    });
  }, []);
  const paneControls = useMemo<WorkerPaneControls>(
    () => ({
      takeover,
      handback: handbackReq,
      onTakeoverConsumed: consumeTakeover,
      onHandbackConsumed: consumeHandback,
      onControlChange: handleControlChange,
      onNudgePending,
      onWorkerControl: runWorkerControl,
      busyWorkers,
      leases,
      handedBack,
      handbackCompleted,
      session: e.session,
    }),
    [
      takeover,
      handbackReq,
      consumeTakeover,
      consumeHandback,
      handleControlChange,
      onNudgePending,
      runWorkerControl,
      busyWorkers,
      leases,
      handedBack,
      handbackCompleted,
      e.session,
    ],
  );
  const c = useMemo<Console>(() => {
    const value: Console = {
      e,
      floor,
      view,
      show: setView,
      pane,
      showPane: (next) => {
        setPane(next);
        setView("method");
      },
      factory: scope,
      setFactory,
      drawer,
      open: (eyebrow, title, render) =>
        setDrawer({ eyebrow, title, render, seq: ++seq.current }),
      close: () => {
        const open = drawer !== null;
        setDrawer(null);
        return open;
      },
      refresh,
      refreshNetwork,
      networkLoading,
      networkError,
      revision,
      connected: events.connected,
      plan: (actionId: string, params?: Row, launch?: LaunchSummary) =>
        actionId === "fleet.sync" && !params
          ? setSync(true)
          : openPlan(value, actionId, params, launch),
      pin,
      unpin,
      watching,
      pinned: resolvedPins,
      detail,
      select,
      paneControls,
      takeover: (worker) => {
        const key = workerKey(worker);
        if (busyWorkersRef.current[key]) return;
        if (
          serverMode(e.session).interactive === false ||
          isEmergencyStopped(e)
        )
          return;
        setWorkerError((prev) => (prev?.key === key ? null : prev));
        if (!tryPin(worker)) return;
        // While the detail pane stands in for the dock, it hosts the confirm.
        if (detailOpen) select(worker);
        takeoverSeq.current += 1;
        setTakeover({
          key,
          sequence: takeoverSeq.current,
        });
      },
      handback: (worker) => {
        const key = workerKey(worker);
        if (busyWorkersRef.current[key]) return;
        if (serverMode(e.session).interactive === false) return;
        setWorkerError((prev) => (prev?.key === key ? null : prev));
        // Ask the mounted pane, which may hold browser input, to hand back.
        const paneMounted =
          (detailOpen && workerKey(detail!) === key) ||
          pinsRef.current.some((entry) => workerKey(entry) === key);
        if (paneMounted) {
          handbackSeq.current += 1;
          setHandbackReq({
            key,
            sequence: handbackSeq.current,
          });
          return;
        }
        const milestone =
          sanitizeMilestoneKey(leasesRef.current[key]?.milestone ?? "") ??
          sanitizeMilestoneKey(worker.branch ?? "") ??
          "session";
        void runWorkerControl(key, "handback", {
          reason: "Operator handback",
          milestone,
          host: worker.host,
        }).catch((err: unknown) => {
          setWorkerError({
            key,
            message: err instanceof Error ? err.message : "Action failed",
            canClearLocal:
              Boolean(leasesRef.current[key]) &&
              isCertainMissingLeaseError(err),
          });
        });
      },
      controlled,
      leases,
      busyWorkers,
      pinNotice,
      workerError,
      dismissWorkerLease,
      decisionsChecking,
      decisionsStale,
      openPalette: () => setPalette(true),
      openSetupHub: (tab: SetupHubTab = "tracing") => {
        setSetupHubTab(tab);
        setSetupHubOpen(true);
      },
      showWorkersOn: (id: string) => {
        setHost(id);
        setHostJump((n) => n + 1);
        setDrawer(null);
        setView("workers");
      },
      openTrace: (traceId: string) => {
        setTraceFocus((prev) => ({ id: traceId, seq: (prev?.seq ?? 0) + 1 }));
        setDrawer(null);
        setView("flows");
      },
      traceFocus,
      stage,
      theme,
      sessionsNote: sessionsMissing
        ? "This server does not serve recorded sessions yet."
        : e.sessions
          ? ""
          : "Reading redacted session metadata…",
      unavailable,
      expanded: disclosure.expanded,
      viewPreference: disclosure.preference,
      signals: disclosure.signals,
      toggleViews: disclosure.toggle,
    };
    return value;
  }, [
    e,
    floor,
    view,
    pane,
    scope,
    drawer,
    refresh,
    refreshNetwork,
    networkLoading,
    networkError,
    decisionsChecking,
    decisionsStale,
    revision,
    events.connected,
    pin,
    unpin,
    tryPin,
    watching,
    resolvedPins,
    detail,
    detailOpen,
    select,
    paneControls,
    controlled,
    leases,
    busyWorkers,
    pinNotice,
    workerError,
    dismissWorkerLease,
    theme,
    sessionsMissing,
    unavailable,
    disclosure.expanded,
    disclosure.preference,
    disclosure.signals,
    disclosure.toggle,
    traceFocus,
  ]);

  const latest = useRef(c);
  latest.current = c;
  const paletteOpen = useRef(palette);
  paletteOpen.current = palette;
  useEffect(() => {
    const handler = (event: KeyboardEvent) => {
      const target = event.target instanceof Element ? event.target : null;
      if (event.defaultPrevented || event.isComposing) return;
      const typing = isTyping(target);
      const terminal = Boolean(target?.closest(".terminal, .xterm"));
      if (
        (!typing &&
          (event.metaKey || event.ctrlKey) &&
          event.key.toLowerCase() === "k") ||
        (event.key === "/" &&
          !typing &&
          !event.altKey &&
          !event.metaKey &&
          !event.ctrlKey &&
          latest.current.view !== "workers" &&
          !target?.closest("[role=dialog]"))
      ) {
        event.preventDefault();
        setPalette(true);
        return;
      }
      // Modal surfaces and the terminal keep their own keys.
      if (
        event.metaKey ||
        event.ctrlKey ||
        event.altKey ||
        paletteOpen.current ||
        terminal ||
        target?.closest("[role=dialog]")
      )
        return;
      const now = latest.current;
      if (event.key === "Escape") {
        if (!now.close() && now.view === "floor") stage.current?.focus(null);
        return;
      }
      if (typing) return;
      const next = VIEWS[Number(event.key) - 1];
      if (next && /^[1-9]$/.test(event.key)) setView(next[0]);
      else if (
        !target?.closest(".worker-detail") &&
        (event.key === "r" || event.key === "R")
      )
        now.refresh(true);
    };
    document.addEventListener("keydown", handler);
    return () => document.removeEventListener("keydown", handler);
  }, []);

  const notifications = useNotificationsFeed(
    c.e.shell?.meta?.notifications_studio_enabled === true,
    revision,
  );
  const notificationEvents = Array.isArray(notifications?.events)
    ? notifications.events
    : [];

  return (
    <ConsoleProvider value={c}>
      <div className={`console ${popout ? "popout" : ""}`}>
        <div className="app-shell">
          <SidebarRail open={rail} onClose={closeRail} />
          <div className="app-main">
            <StopBanner />
            <TopBar
              busy={e.probing}
              railOpen={rail}
              onToggleRail={() => setRail((value) => !value)}
              themeMode={themeMode}
              onThemeMode={chooseTheme}
              notifications={notifications}
            />
            <LiveSummary c={c} />
            <main className="workspace">
              <Guard name="Overview">
                <OverviewView />
              </Guard>
              <Guard name="Floor">
                <FloorView />
              </Guard>
              <Guard name="Machines">
                <MatrixView />
              </Guard>
              <Guard name="Network">
                <NetworkView />
              </Guard>
              <Guard name="Workers">
                <WorkersView host={host} onHost={setHost} jump={hostJump} />
              </Guard>
              <Guard name="Tracing">
                <FlowsView />
              </Guard>
              <Guard name="Method">
                <MethodView />
              </Guard>
              <Guard name="Projects">
                <ProjectsView />
              </Guard>
              <Guard name="Decisions">
                <DecisionsView />
              </Guard>
              <Guard name="Security">
                <SecurityView />
              </Guard>
              <Drawer c={c} />
            </main>
            <WorkerDock
              {...paneControls}
              hidden={detailOpen}
              exclude={detail && !popout ? workerKey(detail) : undefined}
              pendingNudges={pendingNudges}
              openWorker={
                !popout && view !== "workers"
                  ? (worker) => {
                      select(worker);
                      setView("workers");
                    }
                  : undefined
              }
              demo={demo}
              wakeSeq={dockWakeSeq}
              pinNotice={pinNotice}
              workers={resolvedPins}
              onWorkers={updatePins}
              revision={revision}
            />
          </div>
        </div>
        <Guard name="Search">
          <SearchPalette c={c} open={palette} onOpenChange={setPalette} />
        </Guard>
        <SyncDrawer open={sync} onOpenChange={setSync} />
        <SetupHubModal
          open={setupHubOpen}
          initialTab={setupHubTab}
          onOpenChange={setSetupHubOpen}
          interactive={e.session?.interactive === true}
          onApplied={() => refresh(true)}
        />
        <NotificationToasts
          events={notificationEvents}
          onNavigate={(target) => setView(target)}
        />
      </div>
    </ConsoleProvider>
  );
}
