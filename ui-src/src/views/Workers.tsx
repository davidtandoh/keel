// Workspace 6: live workers table. Selecting
// a row opens the worker in the detail pane beside the list (full width
// below 1100 px). The app shell mounts the pinned-workers dock elsewhere.
import * as Dialog from "@radix-ui/react-dialog";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { plural, runTone, stamp, words } from "../format";
import { harnessName } from "../vocab";
import {
  glassHandoff,
  isWorker,
  persist,
  serverMode,
  stored,
  workerKey,
  workerState,
  workerStatus,
  workerSummary,
  type Worker,
} from "../model";
import {
  isEmergencyStopped,
  isLoopLeasedWorker,
  scopedWorkersFrom,
  type Api,
} from "../console/model";
import { useConsole, type Console } from "../console/store";
import { ChipGroup } from "../components/ChipGroup";
import { Command, Pill, StateGlyph } from "../components/kit";
import { BrandMark } from "../components/BrandMark";
import { WorkerShortcuts } from "./WorkerShortcuts";
import { isTyping } from "../keyboard";
import { WorkerDetail, narrow } from "./WorkerDetail";
import { DomainIcon } from "../components/icons";
import { StagePipeline } from "../components/StagePipeline";
import { openJob } from "../console/inspectors";
import { StartWorker, useLaunchPicker } from "../components/StartWorker";
import {
  HostConnectionCue,
  HostMark,
  connectionMode,
  hostOs,
  isHostOffline,
  machineTints,
} from "../components/PeerHealth";
import { groupClass } from "../lib/groupTint";
import { needsYouQueue } from "../console/headline";
import {
  IDLE_COLLAPSE_OVER,
  attentionLanes,
  decisionFor,
  elapsedSeconds,
  laneSummary,
  machinesByUrgency,
  type Lane,
  type LaneItem,
  type MachineGroupOrder,
} from "./attentionLanes";

// Three quiet agent cards: what this page looks like once work is running.
const SAMPLE_CARDS = [
  { x: 4, y: 22, tone: "", bars: [52, 34] },
  { x: 236, y: 22, tone: "warn", bars: [44, 60] },
  { x: 120, y: 8, tone: "good", bars: [72, 48] },
];

/** Finished detached jobs, newest first. Only real job records, never samples. */
export function recentRuns(jobs: Api[] | null | undefined, limit = 3): Api[] {
  return (Array.isArray(jobs) ? jobs : [])
    .filter((job) => job && typeof job.job_id === "string" && job.status)
    .sort((a, b) =>
      String(b.started_utc ?? "").localeCompare(String(a.started_utc ?? "")),
    )
    .slice(0, limit);
}

function EmptyRoster({ c, onStart }: { c: Console; onStart: () => void }) {
  const runs = recentRuns(c.e.jobs);
  const stopped = isEmergencyStopped(c.e);
  return (
    <div className="roster-empty">
      <svg className="agent-cards" viewBox="0 0 360 104" aria-hidden="true">
        {SAMPLE_CARDS.map(({ x, y, tone, bars }) => (
          <g key={x} transform={`translate(${x} ${y})`} className={tone}>
            <rect className="agent-card" width="120" height="76" rx="10" />
            <circle className="agent-dot" cx="17" cy="18" r="4" />
            <rect
              className="agent-name"
              x="28"
              y="15"
              width="46"
              height="6"
              rx="3"
            />
            {bars.map((width, row) => (
              <rect
                key={row}
                className="agent-line"
                x="13"
                y={36 + row * 13}
                width={width}
                height="5"
                rx="2.5"
              />
            ))}
          </g>
        ))}
      </svg>
      <h3>No agents running</h3>
      {stopped ? (
        <p>
          New dispatch is held on this hub
          {c.e.control?.reason ? `: ${c.e.control.reason}` : "."} Run{" "}
          <code>keel stop --clear</code> to resume.
        </p>
      ) : (
        <>
          <p>Start one and watch what it is doing, live, from this page.</p>
          <StartWorker onStart={onStart} />
        </>
      )}
      {runs.length > 0 && (
        <section className="recent-runs" aria-label="Recent runs">
          <h4>Recent runs</h4>
          <ul>
            {runs.map((job) => (
              <li key={job.job_id}>
                <button type="button" onClick={() => openJob(c, job.job_id)}>
                  <Pill tone={runTone(String(job.status))}>
                    {words(String(job.status))}
                  </Pill>
                  <span>{words(String(job.kind ?? "job"))}</span>
                  <span className="hint">{stamp(job.started_utc)}</span>
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}

// Green is reserved for healthy or succeeded: a working agent is not "good".
const stateTones: Record<string, string> = {
  Working: "",
  Starting: "",
  Waiting: "",
  "Needs you": "warn",
  Recovering: "warn",
  Stopping: "",
  Stopped: "",
  Unknown: "bad",
  Blocked: "bad",
  Failed: "bad",
  "You're in control": "warn",
  Idle: "",
};
const stateDescriptions: Record<string, string> = {
  Starting: "Worker spawned and initializing",
  Working: "Actively executing tools or generating output",
  Waiting: "Waiting on tool, model, or external I/O",
  "Needs you": "Waiting for your decision or approval",
  Recovering: "Transitioning through takeover, handback, or restart",
  Stopping: "Draining or shutting down",
  Stopped: "Process exited or reaped",
  Unknown: "Probe incomplete or unrecognized lifecycle state",
};
// Probes sometimes report a state description instead of an activity.
const stateEchoes = new Set([
  ...Object.keys(stateTones).map((label) => label.toLowerCase()),
  "running",
  "human driving",
  "handed back",
  "needs captain review",
  "waiting for your answer",
  "waiting for user",
  "waiting for captain decision",
  "waiting for tool i/o",
  "waiting on tool or model i/o",
  "probe incomplete",
  "-",
  "–",
  "—",
]);

function workerContext(worker: Worker, question: string) {
  const action = worker.current_action || worker.last_tool;
  const text = typeof action === "string" ? action.trim() : "";
  if (
    !text ||
    text === worker.summary ||
    text === question ||
    stateEchoes.has(text.toLowerCase())
  )
    return null;
  return text;
}

/** True when a row click landed on its own button or link. */
function fromControl(target: EventTarget, row: Element) {
  const hit =
    target instanceof Element ? target.closest("button, a, input") : null;
  return Boolean(hit && row.contains(hit));
}

/** Workers inside the selected factory using the shared `inFactory` predicate. */
export function scopedWorkers(c: Console): Worker[] {
  return scopedWorkersFrom(c.e, c.factory);
}

const RFC3339_UTC = /^\d{4}-\d{2}-\d{2}T(\d{2}:\d{2}):\d{2}(?:\.\d+)?Z$/;

function observedLabel(workers: Api | null | undefined): {
  raw?: string;
  text: string;
} | null {
  const raw =
    typeof workers?.observed_utc === "string"
      ? workers.observed_utc.trim()
      : "";
  const match = RFC3339_UTC.exec(raw);
  if (match) return { raw, text: `workers ${match[1]} UTC` };
  if (workers?.cached === true) return { text: "cached" };
  return null;
}

/** Where the "Group by machine" choice is remembered, per browser. */
export const GROUP_KEY = "keel.workers.group";

/** Rows leave over this long; the same value lives in workers.css. */
const COLLAPSE_MS = 180;
const prefersReduced = () =>
  typeof window.matchMedia === "function" &&
  Boolean(window.matchMedia("(prefers-reduced-motion: reduce)")?.matches);

function MachineGroup({
  c,
  group,
  tint,
  onSelect,
}: {
  c: Console;
  group: MachineGroupOrder;
  tint: string;
  onSelect: (worker: Worker) => void;
}) {
  const { host, items, unscanned, needsYou } = group;
  // open → closing (rows fade out) → closed; reduced motion skips "closing".
  const [state, setState] = useState<"open" | "closing" | "closed">("open");
  useEffect(() => {
    if (state !== "closing") return;
    const timer = window.setTimeout(() => setState("closed"), COLLAPSE_MS);
    return () => window.clearTimeout(timer);
  }, [state]);
  const expanded = state === "open";
  const offline = isHostOffline(c.e, host);
  const stale = Boolean(c.e.workers?.stale);
  const id = `machine-group-${host.replace(/[^\w-]/g, "_")}`;
  return (
    <tbody
      id={id}
      className={`machine-group ${tint} is-${state}`}
      aria-labelledby={`${id}-head`}
    >
      <tr className="machine-group-head">
        <th scope="rowgroup" id={`${id}-head`} className="group-tinted">
          <button
            type="button"
            className="machine-group-toggle"
            aria-expanded={expanded}
            onClick={() =>
              setState(
                expanded ? (prefersReduced() ? "closed" : "closing") : "open",
              )
            }
          >
            <span className="machine-chevron" aria-hidden="true">
              ›
            </span>
            <span className="group-swatch" aria-hidden="true" />
            <HostMark os={hostOs(c.e, host)} className="inline-icon" />
            <span className="machine-group-name">{host}</span>
          </button>
          <HostConnectionCue
            mode={connectionMode(c.e, host)}
            offline={offline}
          />
          {unscanned && (
            <span className="machine-group-scan">
              <StateGlyph state="Scan incomplete" decorative />
              {offline
                ? "Offline"
                : stale
                  ? "Stale"
                  : "Unknown · scan incomplete"}
              <ScanDetails c={c} host={host} />
            </span>
          )}
          {items.length > 0 && (
            <span className="machine-group-count">
              {plural(items.length, "worker")}
            </span>
          )}
          <span
            className={`machine-group-needs${needsYou ? " warn" : " is-zero"}`}
          >
            <StateGlyph state="Needs you" decorative />
            Needs you · {needsYou}
          </span>
        </th>
      </tr>
      {state !== "closed" &&
        items.map((item) => (
          <WorkerRow
            key={item.key}
            c={c}
            item={item}
            tint={tint}
            groupId={id}
            onSelect={onSelect}
          />
        ))}
    </tbody>
  );
}

// The probe reports process age. Measure the span of observations in the
// same state without a timer. A younger process can have reused the PID.
function WorkerTime({ elapsed }: { elapsed?: string }) {
  const age = elapsedSeconds(elapsed);
  const [sample, setSample] = useState({ first: age, last: age });
  const first = age < sample.last || !Number.isFinite(age) ? age : sample.first;
  if (age !== sample.last) setSample({ first, last: age });
  const seconds = age - first;
  if (!Number.isFinite(seconds) || seconds <= 0)
    return (
      <span className="worker-age" title="Worker age · state start unknown">
        · age {elapsed || "–"}
      </span>
    );
  const span = seconds < 60 ? `${seconds}s` : `${Math.floor(seconds / 60)}m`;
  return (
    <span
      className="worker-age"
      title={`Time observed in this state · worker age ${elapsed}`}
    >
      · seen {span}
    </span>
  );
}

function WorkerRow({
  c,
  item,
  tint,
  groupId,
  onSelect,
}: {
  c: Console;
  item: Extract<LaneItem, { kind: "worker" }>;
  tint: string;
  groupId: string;
  onSelect: (worker: Worker) => void;
}) {
  const { worker, decision } = item;
  const key = workerKey(worker);
  const [confirmHandback, setConfirmHandback] = useState(false);
  const readOnly = serverMode(c.e.session).interactive === false;
  const loopLeased = isLoopLeasedWorker(worker, c.e.loops);
  const controlled =
    c.controlled?.[key] ?? workerState(worker) === "Human Driving";
  const status = workerStatus(worker, Boolean(decision), controlled);
  const summary = workerSummary(worker);
  const namesState = summary === status || summary.startsWith(status + " ");
  const question =
    typeof decision?.title === "string" ? decision.title.trim() : "";
  const context = workerContext(worker, question);
  const handoff = glassHandoff(worker);
  const watching = Boolean(c.watching?.[key]);
  const selected = Boolean(c.detail && workerKey(c.detail) === key);
  const branch = worker.branch || worker.worktree;
  const offline = isHostOffline(c.e, worker.host);
  return (
    <tr
      className={`worker-row${watching ? " watching" : ""}${selected ? " is-selected" : ""}`}
      data-group={groupId}
      data-worker-key={key}
      aria-selected={selected}
      tabIndex={0}
      onClick={(event) => {
        if (!fromControl(event.target, event.currentTarget)) onSelect(worker);
      }}
      onKeyDown={(event) => {
        if (event.target !== event.currentTarget) return;
        if (event.key !== " " || event.altKey || event.metaKey || event.ctrlKey)
          return;
        event.preventDefault();
        onSelect(worker);
      }}
    >
      <td role="gridcell" className={`group-tinted ${tint}`}>
        <div className="worker-heading">
          <span className="worker-status">
            <StateGlyph key={status} state={status} decorative />
            {(!namesState || status === "Needs you") && (
              <span
                className={stateTones[status]}
                title={stateDescriptions[status]}
              >
                {status}
              </span>
            )}
          </span>
          <strong className="worker-summary" title={summary}>
            {summary}
          </strong>
          {context && (
            <span className="worker-context" title={context}>
              {context}
            </span>
          )}
          {handoff && (
            <a
              className="ext glass-link"
              href={handoff.url}
              target="_blank"
              rel="noopener noreferrer"
            >
              {handoff.label}
            </a>
          )}
          {controlled && (
            <button
              type="button"
              aria-label={`Hand back ${summary} on ${worker.host}`}
              disabled={
                readOnly || !c.handback || Boolean(c.busyWorkers?.[key])
              }
              onClick={() => {
                if (loopLeased) setConfirmHandback(true);
                else c.handback?.(worker);
              }}
            >
              <DomainIcon name="handback" />
              Hand back
            </button>
          )}
        </div>
        <div className="worker-meta">
          <span className="worker-identity">
            <BrandMark id={worker.harness} tone="ink" size={14} />
            {harnessName(worker.harness)}
            {worker.project && (
              <span>
                {" "}
                · <span>{worker.project}</span>
              </span>
            )}
            {branch && <span> · {branch}</span>}
          </span>
          <span className="worker-host">
            <span className="group-swatch" aria-hidden="true" />
            <span className="worker-host-name" title={worker.host}>
              {worker.host}
            </span>
            <HostConnectionCue
              mode={connectionMode(c.e, worker.host)}
              offline={offline}
            />
            <WorkerTime key={status} elapsed={worker.elapsed} />
          </span>
        </div>
        {status === "Needs you" && (
          <div className="worker-question">
            ↳ {question || "Waiting for your answer · no question recorded"}
          </div>
        )}
        <Dialog.Root open={confirmHandback} onOpenChange={setConfirmHandback}>
          <Dialog.Portal>
            <Dialog.Overlay className="overlay" />
            <Dialog.Content className="modal handback-confirm">
              <Dialog.Title>Hand back control?</Dialog.Title>
              <Dialog.Description>
                This worker holds a loop lease. Handing back resumes automated
                loop control for {summary} on {worker.host}.
              </Dialog.Description>
              <div className="controls">
                <Dialog.Close>Cancel</Dialog.Close>
                <button
                  type="button"
                  disabled={readOnly || Boolean(c.busyWorkers?.[key])}
                  onClick={() => {
                    setConfirmHandback(false);
                    c.handback?.(worker);
                  }}
                >
                  <DomainIcon name="handback" />
                  Hand back
                </button>
              </div>
            </Dialog.Content>
          </Dialog.Portal>
        </Dialog.Root>
      </td>
    </tr>
  );
}

const probeReasons = new Map([
  ["missing_python3", "Python 3 missing"],
  ["unreachable", "unreachable"],
  ["timeout", "timed out"],
  ["decode_error", "invalid probe response"],
]);

function observationTime(seconds: unknown) {
  if (typeof seconds !== "number") return "";
  const date = new Date(seconds * 1000);
  return Number.isFinite(date.getTime()) ? date.toISOString() : "";
}

function ScanDetails({ c, host }: { c: Console; host: string }) {
  const reason = probeReasons.get(c.e.workers?.host_failures?.[host]);
  const seen = observationTime(c.e.workers?.last_seen?.[host]);
  return (
    <>
      {reason && <span> · {reason}</span>}
      {seen && <span> · last seen {seen}</span>}
    </>
  );
}

/** An incomplete scan has no worker identity or age. */
function ScanRow({
  c,
  host,
  tint,
}: {
  c: Console;
  host: string;
  tint: string;
}) {
  const offline = isHostOffline(c.e, host);
  const reason = offline
    ? "offline"
    : c.e.workers?.stale
      ? "stale"
      : "scan incomplete";
  return (
    <tr className="scan-row">
      <td role="gridcell" className={`group-tinted ${tint}`}>
        <span className="worker-host">
          <StateGlyph state="Scan incomplete" decorative />
          <span className="group-swatch" aria-hidden="true" />
          <span className="worker-host-name">{host}</span>
          <span>· {reason}</span>
          <ScanDetails c={c} host={host} />
          <HostConnectionCue
            mode={connectionMode(c.e, host)}
            offline={offline}
          />
        </span>
      </td>
    </tr>
  );
}

/**
 * One attention lane. Rows never animate in or out, so a worker that moves
 * lanes on a refresh simply appears in its new place. Idle & done starts
 * collapsed when it holds more than a few rows.
 */
function LaneGroup({
  c,
  lane,
  tints,
  onSelect,
}: {
  c: Console;
  lane: Lane;
  tints: Map<string, number>;
  onSelect: (worker: Worker) => void;
}) {
  const [open, setOpen] = useState<boolean | null>(null);
  const collapsible = lane.id === "idle";
  const expanded =
    !collapsible || (open ?? lane.items.length <= IDLE_COLLAPSE_OVER);
  const id = `lane-${lane.id}`;
  const title = (
    <>
      <span className="lane-name">{lane.title}</span>
      <span className="lane-count">· {lane.items.length}</span>
    </>
  );
  return (
    <tbody id={id} className="attention-lane" aria-labelledby={`${id}-head`}>
      <tr className="lane-head">
        <th scope="rowgroup" id={`${id}-head`}>
          {collapsible ? (
            <button
              type="button"
              className="machine-group-toggle"
              aria-expanded={expanded}
              onClick={() => setOpen(!expanded)}
            >
              <span className="machine-chevron" aria-hidden="true">
                ›
              </span>
              {title}
            </button>
          ) : (
            title
          )}
        </th>
      </tr>
      {expanded &&
        lane.items.map((item: LaneItem) =>
          item.kind === "machine" ? (
            <ScanRow
              c={c}
              key={item.key}
              host={item.host}
              tint={groupClass(tints, item.host)}
            />
          ) : (
            <WorkerRow
              key={item.key}
              c={c}
              item={item}
              tint={groupClass(tints, item.worker.host)}
              groupId={id}
              onSelect={onSelect}
            />
          ),
        )}
    </tbody>
  );
}

export function WorkersView({
  host,
  onHost,
  jump = 0,
}: {
  host: string;
  onHost: (host: string) => void;
  /** Increments on every Floor → Workers jump to one machine. */
  jump?: number;
}) {
  const c = useConsole();
  const [filter, setFilter] = useState<"all" | "needs-you" | "working">("all");
  const [harness, setHarness] = useState("");
  // A jump to one machine asks for all of its workers, so filters that could
  // hide them reset.
  const [seenJump, setSeenJump] = useState(jump);
  if (seenJump !== jump) {
    setSeenJump(jump);
    setFilter("all");
    setHarness("");
  }
  const all = useMemo(() => scopedWorkers(c), [c]);
  // An explicit machine stays selected even with no workers in scope, so the
  // page never silently shows another machine's workers.
  const scope = host;
  // One picker for both launch buttons, mounted here so a roster refresh that
  // swaps the buttons never discards an open draft.
  const launch = useLaunchPicker(c, scope);
  const hostScoped = all.filter((worker) => !scope || worker.host === scope);
  const scoped = hostScoped.filter(
    (worker) => !harness || worker.harness === harness,
  );
  const scanned = Array.isArray(c.e.workers?.workers);
  const reportedUnavailable: unknown = c.e.workers?.hosts_unavailable;
  const unavailableHosts = useMemo(
    () =>
      Array.isArray(reportedUnavailable)
        ? reportedUnavailable.filter(
            (name): name is string => typeof name === "string",
          )
        : [],
    [reportedUnavailable],
  );
  const declaredHostIds = useMemo(() => {
    const meta = Object.keys(c.e.shell?.hosts_meta ?? {});
    const apiDeclared = Array.isArray(c.e.workers?.declared_hosts)
      ? c.e.workers.declared_hosts.filter(
          (name: unknown): name is string => typeof name === "string",
        )
      : [];
    const statusIds = Array.isArray(c.e.status?.hosts)
      ? c.e.status.hosts
          .map((entry: Api) => entry?.id)
          .filter((name: unknown): name is string => typeof name === "string")
      : [];
    return [...new Set([...meta, ...apiDeclared, ...statusIds])].filter(
      Boolean,
    );
  }, [c.e.shell?.hosts_meta, c.e.workers?.declared_hosts, c.e.status?.hosts]);
  const offlineHosts = useMemo(
    () => declaredHostIds.filter((id) => isHostOffline(c.e, id)),
    [declaredHostIds, c.e],
  );
  const incompleteHosts = useMemo(
    () => [...new Set([...unavailableHosts, ...offlineHosts])].sort(),
    [unavailableHosts, offlineHosts],
  );
  const scopedIncompleteHosts = useMemo(
    () => incompleteHosts.filter((name) => !scope || name === scope),
    [incompleteHosts, scope],
  );
  const unavailable = incompleteHosts.length;
  const observation = observationTime(c.e.workers?.as_of);
  const hosts = [
    ...new Set([
      ...declaredHostIds,
      ...all.map((worker) => worker.host),
      ...incompleteHosts,
      host,
    ]),
  ]
    .filter(Boolean)
    .sort();
  const harnesses = [
    ...new Set([...all.map((worker) => worker.harness), harness]),
  ]
    .filter(Boolean)
    .sort();
  // The same queue the Overview banner, rail badge and Decisions page read.
  const queue = needsYouQueue(c);
  const laneEvidence = {
    decisions: queue.items,
    unavailable: scopedIncompleteHosts,
    loops: c.e.loops,
    milestoneOf: (worker: Worker) => c.leases?.[workerKey(worker)]?.milestone,
  };
  const scopedLanes = attentionLanes(scoped, laneEvidence);
  const lanes = scopedLanes.filter(
    (lane) => filter === "all" || lane.id === filter,
  );
  const shown = lanes.flatMap((lane) =>
    lane.items.flatMap((item) => (item.kind === "worker" ? [item.worker] : [])),
  );
  const needs = new Set(
    scopedLanes
      .find((lane) => lane.id === "needs-you")
      ?.items.map((item) => item.key),
  );
  const working =
    scopedLanes.find((lane) => lane.id === "working")?.items.length ?? 0;
  const rowCount = lanes.reduce((sum, lane) => sum + lane.items.length, 0);
  // Compute matched decisions over the full factory-scoped roster (not the filtered lane).
  const matchedInFactory = new Set(
    all.flatMap((worker) => {
      const hit = decisionFor(worker, laneEvidence);
      return hit ? [hit] : [];
    }),
  ).size;
  const elsewhere = Math.max(0, queue.decisionCount - matchedInFactory);
  const observed = observedLabel(c.e.workers);
  const stopped = isEmergencyStopped(c.e);
  const revokedOnly = !stopped && c.e.control?.revoke_l3 === true;
  const staleRoster = Boolean(c.e.workers?.stale);
  const disconnected = c.connected === false;
  const runs = recentRuns(c.e.jobs);
  const clearFilters = () => {
    setFilter("all");
    setHarness("");
    if (scope) onHost("");
  };
  const [grouped, setGroupedState] = useState(
    () => stored(GROUP_KEY, "") === "machine",
  );
  const setGrouped = (next: boolean) => {
    setGroupedState(next);
    persist(GROUP_KEY, next ? "machine" : "flat");
  };
  const tints = useMemo(
    () =>
      machineTints(c.e, [
        ...declaredHostIds,
        ...all.map((worker) => worker.host),
        ...incompleteHosts,
      ]),
    [c.e, declaredHostIds, all, incompleteHosts],
  );
  const groups = machinesByUrgency(lanes);
  const root = useRef<HTMLElement>(null);
  const origin = useRef<string | null>(null);
  const select = (worker: Worker) => {
    origin.current = workerKey(worker);
    c.select?.(worker);
  };
  // Keep a pinned pane mounted across pages while it waits for a receipt.
  const detail =
    c.detail && (c.view === "workers" || c.watching?.[workerKey(c.detail)])
      ? c.detail
      : null;
  // Rendered order includes machine grouping and excludes collapsed rows.
  const rows = () =>
    [
      ...(root.current?.querySelectorAll<HTMLElement>(".worker-row") ?? []),
    ].filter((row) => !row.closest(".is-closing"));
  const activeFilter = () =>
    root.current?.querySelector<HTMLElement>(
      ".worker-filters [aria-pressed=true]",
    );
  // Move focus after React updates the split view, including when Enter
  // opens a worker that was already selected by list navigation.
  const [focus, setFocus] = useState<"detail" | "list" | null>(null);
  useLayoutEffect(() => {
    if (!focus) return;
    if (focus === "detail") {
      const pane = root.current?.querySelector<HTMLElement>(".worker-detail");
      (
        pane?.querySelector<HTMLElement>(
          ".decision-card, .dock-decision-empty button",
        ) ?? pane
      )?.focus();
    } else {
      (
        rows().find((row) => row.dataset.workerKey === origin.current) ??
        activeFilter()
      )?.focus();
    }
    setFocus(null);
  }, [focus]);
  const closeDetail = (selected = false) => {
    if (detail && (selected || !origin.current))
      origin.current = workerKey(detail);
    c.select?.(null);
    setFocus("list");
  };
  const groupUntil = useRef(0);
  useEffect(() => {
    if (c.view !== "workers" || c.drawer) return;
    function navigate(event: KeyboardEvent) {
      const pending = performance.now() < groupUntil.current;
      groupUntil.current = 0;
      const target = event.target;
      if (
        event.defaultPrevented ||
        event.isComposing ||
        event.altKey ||
        event.ctrlKey ||
        event.metaKey ||
        isTyping(target) ||
        !(target instanceof Element) ||
        (target !== document.body &&
          !target.closest("#workers .worker-list, #workers .worker-filters")) ||
        (detail && narrow())
      )
        return;
      const key = event.key;
      if (key === "g" && !event.repeat) {
        groupUntil.current = performance.now() + 1000;
      } else if (pending && (key === "a" || key === "m")) {
        setGrouped(key === "m");
        activeFilter()?.focus();
      } else if (key === "/") {
        activeFilter()?.focus();
      } else {
        const enter = key === "Enter";
        if (
          enter &&
          (event.repeat ||
            (target !== document.body && !target.matches(".worker-row")))
        )
          return;
        if (
          !["j", "k", "ArrowDown", "ArrowUp", "n", "N", "Enter"].includes(key)
        )
          return;
        const visible = rows();
        const current =
          target.closest(".worker-row") ??
          visible.find((row) => row.matches("[aria-selected=true]"));
        const index = visible.findIndex((row) => row === current);
        const step = ["k", "ArrowUp", "N"].includes(key) ? -1 : 1;
        let next = index < 0 ? (step === 1 ? 0 : visible.length - 1) : index;
        if (key === "n" || key === "N") {
          const start = index < 0 ? (step === 1 ? -1 : 0) : index;
          next = -1;
          for (let i = 1; i <= visible.length; i++) {
            const candidate =
              (start + step * i + visible.length) % visible.length;
            if (needs.has(visible[candidate].dataset.workerKey!)) {
              next = candidate;
              break;
            }
          }
        } else if (!enter && index >= 0) next += step;
        const row = visible[next];
        const worker =
          row && shown.find((w) => workerKey(w) === row.dataset.workerKey);
        event.preventDefault();
        if (!worker) return;
        row.focus();
        if (enter || !narrow()) select(worker);
        if (enter) setFocus("detail");
      }
      event.preventDefault();
    }
    document.addEventListener("keydown", navigate);
    return () => document.removeEventListener("keydown", navigate);
  });
  return (
    <section
      ref={root}
      id="workers"
      className={`view view-workers${detail ? " has-detail" : ""}`}
      aria-label="Workers"
      hidden={c.view !== "workers"}
    >
      <div className="worker-filters">
        <ChipGroup role="group" aria-label="Filter workers">
          {(
            [
              ["needs-you", "Needs you", needs.size],
              ["all", "All", scoped.length],
              ["working", "Working", working],
            ] as const
          ).map(([id, label, count]) => (
            <button
              key={id}
              type="button"
              className={
                id === "needs-you" && count > 0 ? "is-warn" : undefined
              }
              aria-pressed={filter === id}
              onClick={() => setFilter(id)}
            >
              {label} · {count}
            </button>
          ))}
        </ChipGroup>
        <label>
          Group:{" "}
          <select
            aria-label="Group"
            value={grouped ? "machine" : "attention"}
            onChange={(event) => setGrouped(event.target.value === "machine")}
          >
            <option value="attention">Attention</option>
            <option value="machine">Machine</option>
          </select>
        </label>
        <label>
          Machine:{" "}
          <select
            aria-label="Machine"
            value={host}
            onChange={(event) => onHost(event.target.value)}
          >
            <option value="">All machines</option>
            {hosts.map((name) => (
              <option key={name} value={name}>
                {name}
              </option>
            ))}
          </select>
        </label>
        <label>
          Harness:{" "}
          <select
            aria-label="Harness"
            value={harness}
            onChange={(event) => setHarness(event.target.value)}
          >
            <option value="">All harnesses</option>
            {harnesses.map((name) => (
              <option key={name} value={name}>
                {harnessName(name)}
              </option>
            ))}
          </select>
        </label>
        <WorkerShortcuts />
      </div>
      <div className="sheet worker-list">
        <header className="sheet-head">
          <h2>{c.e.workers?.stale ? "Previous workers" : "Live workers"}</h2>
          {!detail && <StagePipeline c={c} collapsed />}
          <span className="hint" role="status">
            {c.e.workers?.stale && (
              <strong>
                Stale roster{observation && ` as of ${observation}`}.{" "}
              </strong>
            )}
            {(unavailable > 0 || c.e.workers?.partial) && (
              <strong>Partial scan. </strong>
            )}
            {scanned
              ? laneSummary(scopedLanes)
              : c.e.workersChecking
                ? "Scanning hosts…"
                : "Worker scan unavailable."}
          </span>
          {scanned &&
            observed &&
            (observed.raw ? (
              <time
                className="hint worker-observed"
                dateTime={observed.raw}
                title={observed.raw}
              >
                {observed.text}
              </time>
            ) : (
              <span className="hint worker-observed">{observed.text}</span>
            ))}
          {scanned && elsewhere > 0 && (
            <button
              type="button"
              className="link-button"
              onClick={() => c.show("decisions")}
            >
              {elsewhere} more in Decisions
            </button>
          )}
          {scanned && all.length > 0 && (
            <StartWorker compact onStart={launch.start} />
          )}
        </header>
        {stopped && (
          <div className="worker-banner is-bad" role="alert">
            <span>
              New dispatch held on hub
              {c.e.control?.reason ? `: ${c.e.control.reason}` : "."} Run{" "}
              <code>keel stop --clear</code> to resume.
            </span>
          </div>
        )}
        {revokedOnly && (
          <div className="worker-banner is-warn" role="status">
            <span>
              Autonomous actions revoked — explicit confirmation required.
            </span>
          </div>
        )}
        {staleRoster && (
          <div className="worker-banner is-warn" role="status">
            <span>Stale readings — latest worker scan failed.</span>
            <button type="button" onClick={() => c.refresh?.(true)}>
              Refresh
            </button>
          </div>
        )}
        {disconnected && (
          <div className="worker-banner is-warn" role="status">
            <span>Snapshot (disconnected) — live updates paused.</span>
            <button type="button" onClick={() => c.refresh?.(true)}>
              Refresh
            </button>
          </div>
        )}
        {scopedIncompleteHosts.length > 0 && (
          <div className="worker-banner is-warn" role="status">
            <span>
              Partial coverage — could not scan{" "}
              {scopedIncompleteHosts.join(", ")}.
            </span>
            <button type="button" onClick={() => c.refresh?.(true)}>
              Refresh
            </button>
          </div>
        )}
        {c.pinNotice && (
          <p className="hint warn" role="status">
            {c.pinNotice}
          </p>
        )}
        {c.workerError && (
          <div className="ctrl-alert" role="alert">
            <p className="hint bad">{c.workerError.message}</p>
            {c.workerError.canClearLocal && c.dismissWorkerLease && (
              <button
                type="button"
                onClick={() => c.dismissWorkerLease?.(c.workerError!.key)}
              >
                Clear saved control
              </button>
            )}
          </div>
        )}
        {!scanned ? (
          c.e.workersChecking ? (
            <div className="roster-status" role="status">
              <p>Scanning hosts…</p>
            </div>
          ) : (
            <div className="roster-error" role="alert">
              <h3>Worker scan unavailable</h3>
              <p>Could not read the live worker roster.</p>
              <button type="button" onClick={() => c.refresh?.(true)}>
                Retry
              </button>
              <Command text="keel workers --json" />
            </div>
          )
        ) : rowCount ? (
          <>
            <div className="scroll">
              <table
                className={`worker-table${grouped ? " is-grouped" : ""}`}
                role="grid"
                aria-label="Live workers"
              >
                {grouped
                  ? groups.map((group) => (
                      <MachineGroup
                        key={group.host}
                        c={c}
                        group={group}
                        tint={groupClass(tints, group.host)}
                        onSelect={select}
                      />
                    ))
                  : lanes
                      .filter((lane) => lane.items.length > 0)
                      .map((lane) => (
                        <LaneGroup
                          key={lane.id}
                          c={c}
                          lane={lane}
                          tints={tints}
                          onSelect={select}
                        />
                      ))}
              </table>
            </div>
            {runs.length > 0 && (
              <details className="worker-recent-runs">
                <summary>Recent runs ({runs.length})</summary>
                <ul>
                  {runs.map((job) => (
                    <li key={job.job_id}>
                      <button
                        type="button"
                        onClick={() => openJob(c, job.job_id)}
                      >
                        <Pill tone={runTone(String(job.status))}>
                          {words(String(job.status))}
                        </Pill>
                        <span>{words(String(job.kind ?? "job"))}</span>
                        <span className="hint">{stamp(job.started_utc)}</span>
                      </button>
                    </li>
                  ))}
                </ul>
              </details>
            )}
          </>
        ) : scope && incompleteHosts.includes(scope) ? (
          <div className="empty empty-host-unavailable" role="status">
            <p>
              {scope} could not be scanned (
              {isHostOffline(c.e, scope) ? "offline" : "unreachable"}).
            </p>
            <div className="empty-actions">
              <button type="button" onClick={() => c.refresh?.(true)}>
                Refresh
              </button>
              <button type="button" onClick={() => onHost("")}>
                Show all machines
              </button>
            </div>
          </div>
        ) : all.length ||
          c.e.workers.workers.length ||
          unavailable ||
          staleRoster ? (
          <p className="empty">
            {scope && !hostScoped.length ? (
              <>
                No workers on {scope} right now.
                <button type="button" onClick={() => onHost("")}>
                  Show all machines
                </button>
              </>
            ) : all.length || c.e.workers.workers.length ? (
              <>
                No workers match these filters
                <button type="button" onClick={clearFilters}>
                  Clear filters
                </button>
              </>
            ) : (
              <>
                Worker scan incomplete.
                <button type="button" onClick={() => c.refresh?.(true)}>
                  Refresh
                </button>
              </>
            )}
          </p>
        ) : c.e.shell?.meta?.config_loaded === false ? (
          <div className="roster-empty roster-day0">
            <h3>No fleet configuration yet</h3>
            <p>
              Create a fleet configuration before starting a worker from Studio,
              or run <code>codex</code> / <code>claude</code> directly in your
              terminal.
            </p>
            <button type="button" onClick={() => c.plan("fleet.init")}>
              Create fleet config
            </button>
          </div>
        ) : (
          !c.e.workersChecking && <EmptyRoster c={c} onStart={launch.start} />
        )}
      </div>
      {detail && (
        <WorkerDetail
          key={workerKey(detail)}
          worker={detail}
          onClose={closeDetail}
        />
      )}
      {launch.picker}
    </section>
  );
}
