// The console's shared state: loaded evidence, the open workspace, the factory
// scope and the inspector drawer. Views and inspectors read it through useConsole.
import {
  createContext,
  useContext,
  useMemo,
  type MutableRefObject,
  type ReactNode,
} from "react";
import { useResource } from "../api";
import type { Row, Worker } from "../model";
import type { FloorModel, FloorStage } from "../stage/stageEngine";
import { floorModel, type Api, type Evidence } from "./model";

export const VIEWS = [
  ["overview", "Overview"],
  ["floor", "Floor 3D"],
  ["machines", "Machines"],
  ["network", "Network"],
  ["workers", "Workers"],
  ["flows", "Flows"],
  ["method", "Method"],
  ["projects", "Projects"],
] as const;
export type ViewId = (typeof VIEWS)[number][0];
export const RAIL_SECTIONS: ReadonlyArray<{
  id: string;
  label: string;
  views: readonly ViewId[];
}> = [
  { id: "operate", label: "Operate", views: ["overview", "floor", "workers"] },
  { id: "improve", label: "Improve", views: ["method", "flows"] },
  { id: "work", label: "Work", views: ["projects"] },
  { id: "system", label: "System", views: ["machines", "network"] },
];
export type Pane = "skills" | "mates";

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
  revision: number;
  connected: boolean;
  /** Start a guarded action. Nothing runs before an explicit confirm. */
  plan: (actionId: string, params?: Row) => void;
  pin: (worker: Worker) => void;
  takeover: (worker: Worker) => void;
  handback?: (worker: Worker) => void;
  controlled?: Record<string, boolean>;
  openPalette: () => void;
  stage: MutableRefObject<FloorStage | null>;
  theme: "dark" | "light";
  sessionsNote: string;
  unavailable: number;
}

const ConsoleContext = createContext<Console | null>(null);
export const ConsoleProvider = ConsoleContext.Provider;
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

/** Load every read-only source the console draws. */
export function useEvidence(revision: number, force: boolean) {
  const load = (path: string) => useResource(path, revision, force);
  const shell = load("/api/shell"),
    status = load("/api/status"),
    inspect = load("/api/inspect"),
    quota = load("/api/quota"),
    tracing = load("/api/tracing"),
    advise = load("/api/advise"),
    method = load("/api/method"),
    methodEvidence = load("/api/method-evidence"),
    housekeep = load("/api/housekeep"),
    accounts = load("/api/accounts"),
    mates = load("/api/coordinators"),
    decisions = load("/api/decisions"),
    traces = load("/api/traces"),
    projects = load("/api/projects"),
    sessions = load("/api/sessions"),
    workers = load("/api/workers"),
    ci = load("/api/ci"),
    control = load("/api/control"),
    slo = load("/api/slo"),
    factories = load("/api/factories"),
    loops = load("/api/loops"),
    frontDoor = load("/api/front-door"),
    jobs = load("/api/jobs"),
    session = load("/api/auth/session"),
    network = load("/api/network");
  const all = [
    shell,
    status,
    inspect,
    quota,
    tracing,
    advise,
    method,
    methodEvidence,
    housekeep,
    accounts,
    mates,
    decisions,
    traces,
    projects,
    sessions,
    workers,
    ci,
    control,
    slo,
    factories,
    loops,
    frontDoor,
    jobs,
    session,
    network,
  ];
  const stamp = all.map((r) => (r.loading ? 0 : 1)).join("");
  const e = useMemo<Evidence>(() => {
    const fleet = got(status, false);
    const rows = (value: unknown): Api[] => (Array.isArray(value) ? value : []);
    return {
      shell: got(shell, false),
      status: fleet?.status ?? null,
      governor: fleet?.governor ?? null,
      toolMatrix: fleet?.tool_matrix ?? null,
      inspect: got(inspect, false)?.inspect ?? null,
      probing: status.loading && !fleet,
      quota: got(quota, false),
      // Tracing and traces keep their status word: the panels explain it.
      tracing: tracing.error ? { status: "unavailable" } : got(tracing, false),
      advise: got(advise),
      method: got(method),
      methodEvidence: got(methodEvidence),
      housekeep: got(housekeep),
      accounts: got(accounts),
      mates: got(mates),
      decisions: got(decisions),
      traces: traces.error ? { status: "unavailable" } : got(traces, false),
      projects: got(projects),
      sessions: got(sessions),
      workers: got(workers, false),
      ci: got(ci, false),
      control: got(control, false),
      slo: got(slo, false),
      factories: rows(factories.data.factories),
      loops: rows(loops.data.milestones ?? loops.data.loops),
      frontDoor: got(frontDoor, false),
      jobs: jobs.error
        ? null
        : rows(jobs.data.jobs).map((entry) => entry.job ?? entry),
      session: got(session, false),
      network: got(network, false),
    };
    // Resource objects change identity only when a load settles.
  }, [stamp, ...all.map((r) => r.data)]);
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
    unavailable: all.filter((r) => r.error).length,
    sessionsMissing: sessions.error.includes("404"),
  };
}
