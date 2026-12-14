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
import { getJson, useFleetEvents } from "./api";
import { plural, short, stamp, words } from "./format";
import {
  persist,
  pinWorker,
  readPins,
  stored,
  workerKey,
  type Row,
  type Worker,
} from "./model";
import { harnessName } from "./vocab";
import { Palette, type PaletteItem } from "./components/Palette";
import { SidebarRail, StopBanner, TopBar } from "./components/Strip";
import { SyncDrawer } from "./components/SyncDrawer";
import { WorkerDock } from "./components/WorkerDock";
import { Pill } from "./components/kit";
import { inFactory, type Api } from "./console/model";
import {
  decisionGroups,
  decisionTitle,
  jobLive,
  openHost,
  openPlan,
  openSession,
  openWaiting,
} from "./console/inspectors";
import {
  ConsoleProvider,
  useEvidence,
  VIEWS,
  type Console,
  type DrawerState,
  type Pane,
  type ViewId,
} from "./console/store";
import type { FloorStage } from "./stage/stageEngine";
import { FloorView } from "./views/Floor";
import { FlowsView } from "./views/Flows";
import { MatrixView } from "./views/Matrix";
import { MethodView } from "./views/Method";
import { NetworkView } from "./views/Network";
import { OverviewView } from "./views/Overview";
import { openProject, ProjectsView, scopedProjects } from "./views/Projects";
import { inspectMilestone, scopedWorkers, WorkersView } from "./views/Workers";

/** Evidence reload cadence while a guarded job is still running. */
const JOB_POLL_MS = 15000;
const isView = (value: string): value is ViewId =>
  VIEWS.some(([id]) => id === value);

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
  const loops = c.e.loops
    .filter((entry) => inFactory(c.e, c.factory, entry))
    .filter((entry) => entry.phase?.kind !== "complete");
  const door = c.e.frontDoor;
  const mechanism = c.e.factories.find((entry) => entry.id === c.factory)
    ?.ai_dlc?.mechanism;
  if (!c.e.loops.length && !door?.enabled && !mechanism) return null;
  return (
    <div className="live-summary" role="status">
      <span className="eyebrow">{plural(loops.length, "open milestone")}</span>
      {loops.slice(0, 3).map((entry) => (
        <button
          type="button"
          className="milestone-link"
          title="View worker pipeline"
          onClick={() => inspectMilestone(c, entry.milestone_id)}
          key={entry.milestone_id}
        >
          {entry.milestone_id} · {words(entry.phase?.kind ?? "active")}
          <span aria-hidden="true"> →</span>
        </button>
      ))}
      {door?.enabled && (
        <Pill tone={door.relay_process_live ? "good" : "warn"}>
          Front door ·{" "}
          {door.relay_process_live ? "relay live" : "relay unavailable"}
        </Pill>
      )}
      {mechanism && <Pill>{mechanism}</Pill>}
    </div>
  );
}

function Drawer({ c }: { c: Console }) {
  const close = useRef<HTMLButtonElement>(null);
  const seq = c.drawer?.seq;
  useEffect(() => {
    if (seq !== undefined) close.current?.focus({ preventScroll: true });
  }, [seq]);
  return (
    <aside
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
            {c.drawer.render(c)}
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
      ...VIEWS.map(([id, label], index) => ({
        id: `view-${id}`,
        label,
        detail: `Workspace · ${index + 1}`,
        run: () => c.show(id),
      })),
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
      ...decisionGroups(c).map((group, index) => ({
        id: `decision-${index}`,
        label: decisionTitle(group),
        detail: `Waiting on you · ${group.severity}`,
        run: () => openWaiting(latest.current),
      })),
      ...sessions.slice(0, 12).map((session) => ({
        id: `session-${session.session_id}`,
        label: `${harnessName(session.harness)} session · ${stamp(session.updated_utc ?? session.last_activity_utc ?? session.started_utc)}`,
        detail: `L2 session · ${session.session_id}`,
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
  const { e, floor, unavailable, sessionsMissing } = useEvidence(
    revision,
    forcedAt === revision,
  );
  const [view, setView] = useState<ViewId>(() => {
    const saved = stored("keel.view", "overview");
    // The Matrix workspace is now Machines.
    const migrated = saved === "matrix" ? "machines" : saved;
    return isView(migrated) ? migrated : "overview";
  });
  const [pane, setPane] = useState<Pane>("skills");
  const [factory, setFactory] = useState(() => stored("keel.factory", ""));
  const [drawer, setDrawer] = useState<DrawerState | null>(null);
  const [palette, setPalette] = useState(false);
  const [rail, setRail] = useState(false);
  const [sync, setSync] = useState(false);
  const [host, setHost] = useState("");
  const [theme, setTheme] = useState<"dark" | "light">(
    stored("keel.theme", "dark") === "light" ? "light" : "dark",
  );
  const [pins, setPins] = useState<Worker[]>(() =>
    readPins(stored("keel.pins", "[]")),
  );
  const [takeover, setTakeover] = useState<{ key: string; sequence: number }>();
  const [handbackReq, setHandbackReq] = useState<{
    key: string;
    sequence: number;
  }>();
  const [controlled, setControlled] = useState<Record<string, boolean>>({});
  const stage = useRef<FloorStage | null>(null);
  const seq = useRef(0);

  // A layout effect, so the floor engine reads the right palette on mount.
  useLayoutEffect(() => {
    document.documentElement.dataset.theme = theme;
    persist("keel.theme", theme);
  }, [theme]);
  useEffect(() => persist("keel.pins", JSON.stringify(pins)), [pins]);
  useEffect(() => persist("keel.view", view), [view]);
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
  const running = (e.jobs ?? []).some(jobLive);
  useEffect(() => {
    if (!running) return;
    const timer = window.setInterval(() => {
      if (!document.hidden) setTick((value) => value + 1);
    }, JOB_POLL_MS);
    return () => window.clearInterval(timer);
  }, [running]);

  const pin = useCallback(
    (worker: Worker) => setPins((current) => pinWorker(current, worker)),
    [],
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
      revision,
      connected: events.connected,
      plan: (actionId: string, params?: Row) =>
        actionId === "fleet.sync" && !params
          ? setSync(true)
          : openPlan(value, actionId, params),
      pin,
      takeover: (worker) => {
        pin(worker);
        setTakeover((previous) => ({
          key: workerKey(worker),
          sequence: (previous?.sequence ?? 0) + 1,
        }));
      },
      handback: (worker) => {
        pin(worker);
        setHandbackReq((previous) => ({
          key: workerKey(worker),
          sequence: (previous?.sequence ?? 0) + 1,
        }));
      },
      controlled,
      openPalette: () => setPalette(true),
      stage,
      theme,
      sessionsNote: sessionsMissing
        ? "This server does not serve L2 sessions yet."
        : e.sessions
          ? ""
          : "Reading redacted session metadata…",
      unavailable,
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
    revision,
    events.connected,
    pin,
    controlled,
    theme,
    sessionsMissing,
    unavailable,
  ]);

  const latest = useRef(c);
  latest.current = c;
  const paletteOpen = useRef(palette);
  paletteOpen.current = palette;
  useEffect(() => {
    const handler = (event: KeyboardEvent) => {
      const target = event.target instanceof Element ? event.target : null;
      const typing = Boolean(target?.closest("input, textarea, select"));
      const terminal = Boolean(target?.closest(".terminal, .xterm"));
      if (
        ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") ||
        (event.key === "/" && !typing && !terminal)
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
      if (next && /^[1-8]$/.test(event.key)) setView(next[0]);
      else if (event.key === "r" || event.key === "R") now.refresh(true);
    };
    document.addEventListener("keydown", handler);
    return () => document.removeEventListener("keydown", handler);
  }, []);

  const popout = new URLSearchParams(location.search).has("dock");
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
              onTheme={() =>
                setTheme((value) => (value === "dark" ? "light" : "dark"))
              }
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
                <WorkersView host={host} onHost={setHost} />
              </Guard>
              <Guard name="Flows">
                <FlowsView />
              </Guard>
              <Guard name="Method">
                <MethodView />
              </Guard>
              <Guard name="Projects">
                <ProjectsView />
              </Guard>
              <Drawer c={c} />
            </main>
            <WorkerDock
              takeover={takeover}
              handback={handbackReq}
              onControlChange={(key, active) =>
                setControlled((prev) =>
                  prev[key] === active ? prev : { ...prev, [key]: active },
                )
              }
              workers={pins}
              onWorkers={setPins}
              revision={revision}
            />
          </div>
        </div>
        <Guard name="Search">
          <SearchPalette c={c} open={palette} onOpenChange={setPalette} />
        </Guard>
        <SyncDrawer open={sync} onOpenChange={setSync} />
      </div>
    </ConsoleProvider>
  );
}
