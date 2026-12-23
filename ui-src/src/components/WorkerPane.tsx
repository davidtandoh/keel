// One worker, top to bottom: identity, decision, control line, nudge
// receipt, activity and details. The bottom Worker Dock and the Workers
// detail pane both render this component, so a worker reads the same in each.
import {
  lazy,
  Suspense,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import * as Tabs from "@radix-ui/react-tabs";
import * as Dialog from "@radix-ui/react-dialog";
import { isCertainMissingLeaseError, postJson, useResource } from "../api";
import {
  attachPreview,
  clearCliLease,
  controllerLabel,
  glassHandoff,
  isWorker,
  label,
  parseDiff,
  readCliLease,
  rows,
  sanitizeMilestoneKey,
  serverMode,
  workerKey,
  workerState,
  workerStatus,
  workerSummary,
  writeCliLease,
  type CliLeaseRecord,
  type Row,
  type Worker,
} from "../model";
import { harnessName } from "../vocab";
import { BrandMark } from "./BrandMark";
import { DomainIcon, type DomainIconName } from "./icons";
import {
  Command,
  DeliveryReceipt,
  StateBadge,
  StateGlyph,
  Values,
} from "./kit";
import {
  HostConnectionCue,
  HostMark,
  connectionMode,
  deliveryMode,
  hostOs,
} from "./PeerHealth";
import { useOptionalConsole, type Console } from "../console/store";
import {
  DecisionCard,
  DecisionsStaleNotice,
  workerDecision,
} from "../console/inspectors";
import { needsYouQueue } from "../console/headline";
import { showWorktrees } from "../views/Projects";
import {
  isEmergencyStopped,
  isLoopLeasedWorker,
  isRemoteWorker,
  type Api,
} from "../console/model";
import { ActivityFeed, type ActivityFilter } from "./ActivityFeed";
import { canNudge, useNudgeSender, type NudgeSender } from "./nudge";
const TerminalSurface = lazy(() => import("./TerminalSurface"));

/** The detail pane's own views; the dock adds Split in its toolbar. */
export const DETAIL_VIEWS: [string, DomainIconName][] = [
  ["Activity", "trace"],
  ["Diffs", "diff"],
  ["Terminal", "terminal"],
];

/**
 * The CLI attach preview. Studio reserves a milestone control lease; typing
 * happens in the operator's own terminal, never in a browser shell.
 */
export function CliAttach({
  worker,
  receipt,
  reserved,
  milestone,
}: {
  worker: Worker;
  receipt?: Row;
  reserved?: boolean;
  milestone?: string;
}) {
  const preview = attachPreview(worker, receipt);
  const scope = milestone ? ` (${milestone})` : "";
  return (
    <div className="cli-attach" role="note" aria-label="CLI attach">
      {preview.command && (
        <p className="hint">
          {reserved
            ? `Continue in your own terminal${scope}. Hand back control when you're finished.`
            : "Run this in your own terminal after taking control."}
        </p>
      )}
      {preview.command && <Command text={preview.command} />}
      <p className="hint">{preview.note}</p>
    </div>
  );
}

/** A short note for the agent. The receipt renders on its own line. */
function NudgeBox({
  worker,
  nudge,
  onClose,
}: {
  worker: Worker;
  nudge: NudgeSender;
  onClose: () => void;
}) {
  const [message, setMessage] = useState("");
  const { delivery } = nudge;
  const { phase } = delivery;
  return (
    <form
      className="nudge-box"
      aria-label={`Nudge ${worker.harness} on ${worker.host}`}
      onSubmit={(event) => {
        event.preventDefault();
        const text = message.trim();
        if (text) nudge.submit(text);
      }}
    >
      <input
        type="text"
        autoFocus
        aria-label="Nudge message"
        placeholder="A short note for the agent…"
        maxLength={500}
        value={message}
        onChange={(event) => {
          setMessage(event.target.value);
          // Retry must never resend text other than what the operator sees.
          if (phase === "failed" || phase === "unknown") delivery.reset();
        }}
      />
      <button
        type="submit"
        className="primary"
        disabled={!message.trim() || phase === "sending" || phase === "slow"}
      >
        Send
      </button>
      <button type="button" onClick={onClose}>
        Close
      </button>
    </form>
  );
}

/** A stable identity for one decision and its option set. */
const decisionIdentity = (item: Row) =>
  [
    item.id ?? "",
    item.source ?? "",
    item.title ?? "",
    JSON.stringify(item.options ?? null),
    JSON.stringify(item.action_params ?? null),
  ].join("|");

/**
 * The worker's open decision from the same freshness-checked, factory-scoped
 * queue as every other entry point, so a stale decision never offers actions.
 * A decision retained after a failed refresh is still returned for display;
 * its card pauses every action while `c.decisionsStale` is set.
 */
export function openDecision(c: Console | null, worker: Worker): Api | null {
  if (!c) return null;
  return workerDecision(
    needsYouQueue(c).items,
    worker,
    c.leases?.[workerKey(worker)]?.milestone,
    c.e.loops,
  );
}

/** The worker's open decision, answered in place (P2-4). */
function DockDecision({
  c,
  worker,
  decision,
  detail,
  events,
}: {
  c: Console | null;
  worker: Worker;
  decision: Api | null;
  /** The detail pane has room for option details; the dock stays tight. */
  detail: boolean;
  events: Row[];
}) {
  if (!c) return null;
  if (!decision && workerState(worker) !== "Needs you") return null;
  return (
    <section className="dock-decision" aria-label="Decision for this worker">
      {decision ? (
        <>
          <DecisionsStaleNotice c={c} />
          <DecisionCard
            key={decisionIdentity(decision)}
            c={c}
            item={decision}
            compact={!detail}
            events={events}
          />
        </>
      ) : (
        <div className="dock-decision-empty">
          <StateBadge state="Needs you" />
          <span className="hint">
            {worker.current_action || "Waiting for your answer."}
          </span>
          <button type="button" onClick={() => c.show("decisions")}>
            Open Decisions
          </button>
        </div>
      )}
    </section>
  );
}

const reservedAt = (lease?: CliLeaseRecord | null) =>
  lease?.reservedAt ? new Date(lease.reservedAt).toLocaleString() : null;

/** The shared control wiring the app shell hands to every worker pane. */
export interface WorkerPaneControls {
  takeover?: { key: string; sequence: number };
  handback?: { key: string; sequence: number };
  onTakeoverConsumed?: (sequence: number) => void;
  onHandbackConsumed?: (sequence: number) => void;
  onNudgePending?: (key: string, pending: boolean) => void;
  onControlChange?: (key: string, active: boolean) => void;
  onWorkerControl?: (
    key: string,
    kind: "takeover" | "handback",
    payload: Record<string, string>,
  ) => Promise<Row | null>;
  busyWorkers?: Record<string, boolean>;
  leases?: Record<string, CliLeaseRecord>;
  handedBack?: Record<string, boolean>;
  handbackCompleted?: Record<string, number>;
  /** The `/api/auth/session` payload; it determines which controls are available. */
  session?: unknown;
}

export function WorkerPane({
  worker,
  controls,
  revision,
  layout,
  view: dockView = "Activity",
  actions,
  remove,
  onTakeControl,
}: {
  worker: Worker;
  controls: WorkerPaneControls;
  revision: number;
  /** The dock shows its toolbar's view; the detail pane has its own tabs. */
  layout: "dock" | "detail";
  view?: string;
  /** Extra header controls, such as the detail pane's close and switcher. */
  actions?: ReactNode;
  /** Unpin from the dock. */
  remove?: () => void;
  /** Replaces the local confirm, so the app can pin the worker first. */
  onTakeControl?: () => void;
}) {
  const {
    takeover,
    handback,
    onTakeoverConsumed,
    onHandbackConsumed,
    onControlChange,
    onWorkerControl,
    session,
  } = controls;
  const key = workerKey(worker);
  const mode = serverMode(session);
  const nudgeOn = canNudge(session, worker);
  const externalBusy = Boolean(controls.busyWorkers?.[key]);
  const externalLease = controls.leases
    ? (controls.leases[key] ?? null)
    : undefined;
  const externalHandedBack = Boolean(controls.handedBack?.[key]);
  const externalHandbackSeq = controls.handbackCompleted?.[key] ?? 0;
  const [activityRetry, setActivityRetry] = useState(0);
  const activity = useResource(
    `/api/workers/activity?host=${encodeURIComponent(worker.host)}&pid=${worker.pid}`,
    revision + activityRetry,
  );
  const serverTakeover = workerState(worker) === "Human Driving";
  const requiresExplicitMilestone = Boolean(
    worker.has_loop_lease || worker.harness === "keel-loop",
  );
  const defaultAdhocMilestone =
    sanitizeMilestoneKey(`worker-${worker.host}-${worker.pid}`) ?? "session";
  const initialLease =
    externalLease !== undefined ? externalLease : readCliLease(key);
  const [detailView, setDetailView] = useState("Activity");
  const view = layout === "detail" ? detailView : dockView;
  const [driving, setDriving] = useState(false);
  const returnFocus = useRef<HTMLElement | null>(null);
  const [confirm, setConfirm] = useState(false);
  const [confirmHandback, setConfirmHandback] = useState(false);
  const [activityFilter, setActivityFilter] = useState<ActivityFilter>("all");
  const [workOpen, setWorkOpen] = useState<{
    worker: string;
    runs: Record<string, boolean>;
  }>({ worker: key, runs: {} });
  const handledTakeoverSeq = useRef<number>(0);
  const handledHandbackSeq = useRef<number>(0);
  const [reason, setReason] = useState("");
  const [taskId, setTaskId] = useState(initialLease?.milestone);
  const milestone =
    taskId ?? (requiresExplicitMilestone ? "" : defaultAdhocMilestone);
  const [confirmedMilestone, setConfirmedMilestone] = useState(
    () => initialLease?.milestone ?? "",
  );
  const [cliTakeover, setCliTakeover] = useState(() => Boolean(initialLease));
  const [restoredLease, setRestoredLease] = useState(() =>
    Boolean(initialLease),
  );
  const [staleLeaseError, setStaleLeaseError] = useState(false);
  const [handedBackLocal, setHandedBackLocal] = useState(() =>
    Boolean(externalHandedBack && serverTakeover),
  );
  const [settling, setSettling] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const inFlightRef = useRef(false);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);
  const [receipt, setReceipt] = useState<Row | undefined>(() =>
    initialLease?.resumeCommand
      ? {
          resume_command: initialLease.resumeCommand,
          milestone: initialLease.milestone,
        }
      : undefined,
  );
  const onControlChangeRef = useRef(onControlChange);
  onControlChangeRef.current = onControlChange;
  const onTakeoverConsumedRef = useRef(onTakeoverConsumed);
  onTakeoverConsumedRef.current = onTakeoverConsumed;
  const onHandbackConsumedRef = useRef(onHandbackConsumed);
  onHandbackConsumedRef.current = onHandbackConsumed;
  const effectiveBusy = busy || externalBusy;

  useEffect(() => {
    if (!externalLease) return;
    setCliTakeover(true);
    setConfirmedMilestone(externalLease.milestone);
    setTaskId((prev) => prev || externalLease.milestone);
    setHandedBackLocal(false);
    setStaleLeaseError(false);
    if (externalLease.resumeCommand) {
      setReceipt(
        (prev) =>
          prev ?? {
            resume_command: externalLease.resumeCommand,
            milestone: externalLease.milestone,
          },
      );
    }
  }, [externalLease]);

  const prevExternalHandbackSeq = useRef(externalHandbackSeq);
  useEffect(() => {
    if (externalHandbackSeq <= prevExternalHandbackSeq.current) return;
    prevExternalHandbackSeq.current = externalHandbackSeq;
    setCliTakeover(false);
    setDriving(false);
    setRestoredLease(false);
    setConfirmedMilestone("");
    setReceipt(undefined);
    setStaleLeaseError(false);
    if (serverTakeover) setHandedBackLocal(true);
  }, [externalHandbackSeq, serverTakeover]);

  useEffect(() => {
    if (
      takeover &&
      takeover.key === key &&
      takeover.sequence > handledTakeoverSeq.current
    ) {
      handledTakeoverSeq.current = takeover.sequence;
      onTakeoverConsumedRef.current?.(takeover.sequence);
      setError("");
      setConfirm(true);
    }
  }, [takeover, key]);

  const prevServerTakeover = useRef(serverTakeover);
  useEffect(() => {
    if (!serverTakeover) setHandedBackLocal(false);
    if (prevServerTakeover.current && !serverTakeover) {
      clearCliLease(key);
      setCliTakeover(false);
      setRestoredLease(false);
      setConfirmedMilestone("");
      setStaleLeaseError(false);
    }
    prevServerTakeover.current = serverTakeover;
  }, [serverTakeover, key]);

  const activeTakeover =
    driving || cliTakeover || (serverTakeover && !handedBackLocal);
  const prevTakeover = useRef(activeTakeover);
  const serverTakeoverRef = useRef(serverTakeover);
  serverTakeoverRef.current = serverTakeover;
  const externalLeaseRef = useRef(externalLease);
  externalLeaseRef.current = externalLease;
  useEffect(() => {
    return () => {
      const hasLease =
        externalLeaseRef.current !== undefined
          ? Boolean(externalLeaseRef.current)
          : Boolean(readCliLease(key));
      if (!hasLease && !serverTakeoverRef.current) {
        onControlChangeRef.current?.(key, false);
      }
    };
  }, [key]);
  useEffect(() => {
    onControlChangeRef.current?.(key, activeTakeover);
    if (prevTakeover.current !== activeTakeover) {
      prevTakeover.current = activeTakeover;
      setSettling(true);
      const timer = window.setTimeout(() => setSettling(false), 160);
      return () => window.clearTimeout(timer);
    }
  }, [activeTakeover, key]);

  const c = useOptionalConsole();
  const stopped = isEmergencyStopped(c?.e);
  const loopLeased = isLoopLeasedWorker(worker, c?.e.loops);
  const remote = isRemoteWorker(c?.e, worker.host);
  const remoteLoopBlocked = loopLeased && remote;
  const workerExited = Boolean(
    c &&
    Array.isArray(c.e.workers?.workers) &&
    !c.e.workers?.stale &&
    !(c.e.workers.workers as unknown[])
      .filter(isWorker)
      .some((w) => workerKey(w) === key),
  );
  const validMilestone = sanitizeMilestoneKey(milestone);
  const milestoneInvalid =
    milestone.trim().length > 0 && validMilestone === null;
  const effectiveTakeoverMilestone = requiresExplicitMilestone
    ? validMilestone
    : milestone.trim().length > 0
      ? validMilestone
      : defaultAdhocMilestone;
  const canConfirmTakeover =
    !effectiveBusy &&
    mode.interactive !== false &&
    !workerExited &&
    !stopped &&
    !remoteLoopBlocked &&
    Boolean(effectiveTakeoverMilestone) &&
    !milestoneInvalid;

  function dismissLocalLease() {
    clearCliLease(key);
    setCliTakeover(false);
    setRestoredLease(false);
    setConfirmedMilestone("");
    setStaleLeaseError(false);
    setError("");
    onControlChangeRef.current?.(key, false);
  }

  async function action(kind: "takeover" | "handback") {
    if (inFlightRef.current || effectiveBusy) return;
    if (
      kind === "takeover" &&
      (!effectiveTakeoverMilestone || milestoneInvalid)
    ) {
      setError(
        "Enter a valid Task ID (2–64 characters starting with a letter or digit).",
      );
      return;
    }
    inFlightRef.current = true;
    setBusy(true);
    setError("");
    setStaleLeaseError(false);
    const hadDriving = driving;
    const hadCli = cliTakeover;
    // Handback locks local terminal typing immediately; server ownership confirms after round trip.
    if (kind === "handback") {
      setDriving(false);
    }
    try {
      const targetMilestone =
        kind === "takeover"
          ? effectiveTakeoverMilestone!
          : (sanitizeMilestoneKey(confirmedMilestone) ??
            validMilestone ??
            sanitizeMilestoneKey(worker.branch ?? "") ??
            defaultAdhocMilestone);
      const payload: Record<string, string> = {
        reason:
          reason.trim() || (kind === "handback" ? "Operator handback" : ""),
        milestone: targetMilestone,
        host: worker.host,
      };
      const nextReceipt = onWorkerControl
        ? await onWorkerControl(key, kind, payload)
        : await postJson(
            `/api/workers/${encodeURIComponent(key)}/${kind}`,
            payload,
          );
      if (nextReceipt === null) return;
      if (kind === "takeover") {
        const resolvedMilestone =
          sanitizeMilestoneKey(String(nextReceipt.milestone ?? "")) ??
          targetMilestone;
        const resumeCommand =
          typeof nextReceipt.resume_command === "string"
            ? nextReceipt.resume_command
            : typeof nextReceipt.attach_command === "string"
              ? nextReceipt.attach_command
              : undefined;
        if (nextReceipt.write_enabled === true) {
          if (!onWorkerControl) {
            writeCliLease(key, {
              milestone: resolvedMilestone,
              reservedAt: Date.now(),
              reason: payload.reason,
            });
          }
          if (mountedRef.current) {
            setHandedBackLocal(false);
            setReceipt(nextReceipt);
            setDriving(true);
            setCliTakeover(false);
            setConfirmedMilestone(resolvedMilestone);
            setTaskId(resolvedMilestone);
            setRestoredLease(false);
          }
        } else if (nextReceipt.mode === "takeover") {
          if (!onWorkerControl) {
            writeCliLease(key, {
              milestone: resolvedMilestone,
              reservedAt: Date.now(),
              resumeCommand,
              reason: payload.reason,
            });
          }
          if (mountedRef.current) {
            setHandedBackLocal(false);
            setReceipt(nextReceipt);
            setDriving(false);
            setCliTakeover(true);
            setConfirmedMilestone(resolvedMilestone);
            setTaskId(resolvedMilestone);
            setRestoredLease(false);
          }
        } else {
          throw new Error(
            "CLI control was not reserved. Watch Mode remains active.",
          );
        }
      } else {
        if (!onWorkerControl) clearCliLease(key);
        if (mountedRef.current) {
          setDriving(false);
          setCliTakeover(false);
          setRestoredLease(false);
          setConfirmedMilestone("");
          setHandedBackLocal(true);
        }
      }
      if (mountedRef.current) {
        setConfirm(false);
        setConfirmHandback(false);
      }
    } catch (err) {
      if (mountedRef.current) {
        if (kind === "handback") {
          setDriving(hadDriving);
          setCliTakeover(hadCli);
          if (hadCli && isCertainMissingLeaseError(err))
            setStaleLeaseError(true);
        }
        setError(err instanceof Error ? err.message : "Action failed");
      }
    } finally {
      inFlightRef.current = false;
      if (mountedRef.current) setBusy(false);
    }
  }
  useEffect(() => {
    if (
      handback &&
      handback.key === key &&
      handback.sequence > handledHandbackSeq.current
    ) {
      handledHandbackSeq.current = handback.sequence;
      onHandbackConsumedRef.current?.(handback.sequence);
      if (activeTakeover) {
        if (loopLeased) setConfirmHandback(true);
        else void action("handback");
      }
    }
  }, [activeTakeover, handback, key, loopLeased]);

  const statusNote =
    restoredLease || (serverTakeover && !driving)
      ? "Control restored"
      : "Continue in your own terminal";
  const showActivity = view === "Activity" || view === "Split";
  const allEvents =
    showActivity && !activity.error
      ? rows(activity.data.events).slice(-200)
      : [];
  const events = allEvents.filter((event) => {
    if (activityFilter === "all") return true;
    const kind = String(event.kind ?? "");
    if (activityFilter === "conversation") {
      return ["user", "output", "thought", "error"].includes(kind);
    }
    return kind === "tool" || kind === "status";
  });
  const handoff = glassHandoff(worker);
  const hostMode = c ? connectionMode(c.e, worker.host) : null;
  const [nudging, setNudging] = useState(false);
  const feed = activity.error ? [] : rows(activity.data.events);
  const nudge = useNudgeSender(workerKey(worker), deliveryMode(hostMode), feed);
  const pending = ["sending", "slow", "sent"].includes(nudge.delivery.phase);
  const { onNudgePending } = controls;
  useEffect(() => {
    if (!pending || !onNudgePending) return;
    onNudgePending(key, true);
    return () => onNudgePending(key, false);
  }, [key, pending, onNudgePending]);
  const decision = openDecision(c, worker);
  const status = workerStatus(worker, Boolean(decision), activeTakeover);
  const summary = workerSummary(worker);
  const where = worker.branch || worker.worktree;
  const Heading = layout === "detail" ? "h2" : "h3";
  const lease = externalLease ?? (activeTakeover ? readCliLease(key) : null);

  const taskField = (
    <>
      <label className="field">
        Task ID
        <input
          value={milestone}
          onChange={(e) => setTaskId(e.target.value)}
          placeholder={
            requiresExplicitMilestone
              ? "e.g. m1-feature"
              : defaultAdhocMilestone
          }
          maxLength={64}
        />
      </label>
      {milestoneInvalid && (
        <p className="hint bad">
          Use 2–64 characters for the task ID, starting with a letter or digit.
        </p>
      )}
    </>
  );
  const content = (
    <div className={`pane-content ${view === "Split" ? "paired" : ""}`}>
      {showActivity && (
        <section className="activity" aria-label="Activity">
          <div className="activity-head">
            {layout === "dock" && <h3>Activity</h3>}
            <div
              className="chips"
              role="group"
              aria-label="Filter worker activity"
            >
              {(
                [
                  ["all", "All"],
                  ["conversation", "Conversation"],
                  ["tools", "Tools"],
                ] as const
              ).map(([value, text]) => (
                <button
                  key={value}
                  type="button"
                  aria-pressed={activityFilter === value}
                  onClick={() => setActivityFilter(value)}
                >
                  {text}
                </button>
              ))}
            </div>
          </div>
          {activity.error ? (
            <div className="activity-error" role="alert">
              <p>
                {/\b503\b/.test(activity.error)
                  ? "Activity feed is busy with another check. Try again in a moment."
                  : activity.error}
              </p>
              <button
                type="button"
                onClick={() => setActivityRetry((n) => n + 1)}
              >
                Retry
              </button>
            </div>
          ) : (
            <ActivityFeed
              events={events}
              filter={activityFilter}
              open={workOpen.worker === key ? workOpen.runs : {}}
              onToggle={(run, expanded) =>
                setWorkOpen((previous) => ({
                  worker: key,
                  runs: {
                    ...(previous.worker === key ? previous.runs : {}),
                    [run]: expanded,
                  },
                }))
              }
            />
          )}
          {!activity.error && !activity.loading && !events.length && (
            <p>No transcript activity available yet.</p>
          )}
        </section>
      )}
      {view === "Diffs" && (
        <section>
          <h3>Changed files</h3>
          {typeof activity.data.diff === "string" ? (
            <pre className="diff">
              {parseDiff(activity.data.diff).map((line, i) => (
                <span className={`diff-${line.kind}`} key={i}>
                  {line.text}
                  {"\n"}
                </span>
              ))}
            </pre>
          ) : (
            <p>No diff evidence supplied by this worker.</p>
          )}
        </section>
      )}
      {(view === "Terminal" || view === "Split") && (
        <Suspense fallback={<p>Loading Terminal…</p>}>
          <TerminalSurface
            workerId={key}
            writeEnabled={driving}
            onDisconnect={() => setDriving(false)}
          />
        </Suspense>
      )}
    </div>
  );

  return (
    <article
      className={`worker-pane is-${layout}`}
      aria-label={`${summary} · ${worker.host}`}
    >
      <header className="pane-title pane-identity">
        <div className="pane-headline">
          <StateBadge state={status} />
          <Heading className="pane-summary" title={summary}>
            {summary}
          </Heading>
          <div className="tags">
            {actions}
            {remove && (
              <button
                type="button"
                disabled={activeTakeover || effectiveBusy}
                onClick={remove}
                aria-label={`Unpin ${summary} on ${worker.host} (PID ${worker.pid})`}
                title="Stop watching"
              >
                ×
              </button>
            )}
          </div>
        </div>
        <p className="pane-meta">
          <span className="pane-harness">
            <BrandMark
              id={worker.harness}
              size={14}
              tone="ink"
              className="inline-icon"
            />
            {harnessName(worker.harness)}
          </span>
          <span className="pane-host">
            <HostMark
              os={c ? hostOs(c.e, worker.host) : undefined}
              className="inline-icon"
            />
            {worker.host}
            <HostConnectionCue mode={hostMode} />
          </span>
          {(worker.project || where) && (
            <span className="pane-where">
              {[worker.project, where].filter(Boolean).join(" · ")}
            </span>
          )}
        </p>
      </header>
      {workerExited && (
        <div className="worker-banner is-warn" role="status">
          This worker is no longer in the active roster.
        </div>
      )}
      <DockDecision
        c={c}
        worker={worker}
        decision={decision}
        detail={layout === "detail"}
        events={feed}
      />
      <div
        className={`mode-line ctrl-bar ${activeTakeover ? "driving is-human" : "is-agent"} ${settling ? "is-settling" : ""}`}
      >
        <div className="ctrl-status">
          <span
            className={`ctrl-pill ${activeTakeover ? "is-human" : "is-agent"}`}
          >
            <DomainIcon
              name={activeTakeover ? "takeover" : "worker"}
              className="inline-icon"
            />
            {controllerLabel(activeTakeover)}
          </span>
          {activeTakeover && <span className="hint">{statusNote}</span>}
        </div>
        {nudgeOn &&
          mode.interactive === true &&
          !activeTakeover &&
          !workerExited && (
            <button
              type="button"
              aria-keyshortcuts="R"
              aria-expanded={nudging}
              title="Send the agent a short note"
              onClick={() => setNudging(!nudging)}
            >
              Nudge
            </button>
          )}
        {activeTakeover ? (
          <button
            type="button"
            disabled={effectiveBusy || mode.interactive === false}
            title={
              mode.interactive === false
                ? mode.detail
                : loopLeased
                  ? "Review before handing control back to the automated loop"
                  : "Hand control back to the agent"
            }
            onClick={() => {
              if (loopLeased) setConfirmHandback(true);
              else void action("handback");
            }}
          >
            <DomainIcon name="handback" />
            Hand back
          </button>
        ) : (
          <button
            type="button"
            aria-keyshortcuts="T"
            disabled={
              effectiveBusy ||
              mode.interactive === false ||
              workerExited ||
              stopped ||
              remoteLoopBlocked
            }
            title={
              remoteLoopBlocked
                ? "Takeover is blocked for remote loop-leased workers in v1 because remote lease propagation is not yet implemented."
                : stopped
                  ? "Emergency stop active on hub — run keel stop --clear"
                  : workerExited
                    ? "This worker is no longer in the active roster."
                    : mode.interactive === false
                      ? mode.detail
                      : "Continue in your own terminal"
            }
            onClick={() => {
              setError("");
              returnFocus.current = document.activeElement as HTMLElement;
              if (onTakeControl) onTakeControl();
              else setConfirm(true);
            }}
          >
            <DomainIcon name="takeover" />
            Take control
          </button>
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
      </div>
      {remoteLoopBlocked && !activeTakeover && (
        <p className="hint warn" role="note">
          Takeover is blocked for remote loop-leased workers in v1 because
          remote lease propagation is not yet implemented.
        </p>
      )}
      {nudgeOn &&
        nudging &&
        mode.interactive === true &&
        !activeTakeover &&
        !workerExited && (
          <NudgeBox
            worker={worker}
            nudge={nudge}
            onClose={() => setNudging(false)}
          />
        )}
      <div
        className={`receipt-line is-${nudge.delivery.phase}`}
        role="group"
        aria-label="Nudge receipt"
      >
        <DeliveryReceipt
          delivery={nudge.delivery}
          failedText={
            nudge.delivery.phase === "failed" ? nudge.sentText() : undefined
          }
        />
      </div>
      {!confirm && error && (
        <div className="ctrl-alert" role="alert">
          <p className="hint bad">{error}</p>
          {staleLeaseError && cliTakeover && (
            <button type="button" onClick={dismissLocalLease}>
              Clear saved control
            </button>
          )}
        </div>
      )}
      {layout === "detail" ? (
        <Tabs.Root
          className="pane-tabs"
          value={detailView}
          onValueChange={setDetailView}
        >
          <Tabs.List aria-label="Worker view">
            {DETAIL_VIEWS.map(([v, icon]) => (
              <Tabs.Trigger key={v} value={v}>
                <DomainIcon name={icon} />
                {v}
              </Tabs.Trigger>
            ))}
          </Tabs.List>
          <Tabs.Content value={detailView} forceMount>
            {content}
          </Tabs.Content>
        </Tabs.Root>
      ) : (
        content
      )}
      <details
        className="pane-details"
        key={activeTakeover ? "controlled" : "watching"}
      >
        <summary>Details</summary>
        <Values
          className="pane-facts"
          rows={[
            ["PID", worker.pid],
            [
              "CPU",
              typeof worker.cpu_percent === "number"
                ? `${worker.cpu_percent.toFixed(1)}%`
                : null,
            ],
            [
              "RAM",
              typeof worker.rss_mb === "number"
                ? `${Math.round(worker.rss_mb)} MB`
                : null,
            ],
            ["Age", worker.elapsed],
            ["Worktree", worker.worktree],
            ["Session", worker.glass_session],
            ["Session kind", worker.glass_kind],
            [
              "Control",
              activeTakeover
                ? controllerLabel(true)
                : mode.interactive
                  ? "Read-only"
                  : mode.label,
            ],
            ["Task", confirmedMilestone || null],
            ["Control started", reservedAt(lease)],
            ["Reason", lease?.reason],
          ]}
        />
        {c && (worker.worktree || worker.branch) && (
          <button
            type="button"
            className="link-button"
            onClick={() => showWorktrees(c)}
          >
            <DomainIcon name="worktree" />
            See all worktrees and changes
          </button>
        )}
        <details className="pane-attach">
          <summary>Continue in your terminal</summary>
          <CliAttach
            worker={worker}
            receipt={receipt}
            milestone={confirmedMilestone || undefined}
            reserved={activeTakeover}
          />
        </details>
      </details>
      <Dialog.Root
        open={confirm}
        onOpenChange={(open) => {
          setConfirm(open);
          if (!open) setError("");
        }}
      >
        <Dialog.Portal>
          <Dialog.Overlay className="overlay" />
          <Dialog.Content
            className="modal take-control"
            onCloseAutoFocus={(event) => {
              if (returnFocus.current?.isConnected) {
                event.preventDefault();
                returnFocus.current.focus();
              }
              returnFocus.current = null;
            }}
          >
            <Dialog.Title>Take control?</Dialog.Title>
            <Dialog.Description>
              Keel pauses automated work on this task. You continue in your own
              terminal.
            </Dialog.Description>
            {requiresExplicitMilestone && taskField}
            <details>
              <summary>Control details</summary>
              {!requiresExplicitMilestone && taskField}
              <p className="hint">
                Hand back control to resume automated work.
              </p>
            </details>
            {remoteLoopBlocked && (
              <p className="hint warn" role="alert">
                Takeover is blocked for remote loop-leased workers in v1 because
                remote lease propagation is not yet implemented.
              </p>
            )}
            {stopped && (
              <p className="hint bad" role="alert">
                Emergency stop is active on this hub. Run keel stop --clear to
                resume.
              </p>
            )}
            {remote && !loopLeased && !remoteLoopBlocked && (
              <p className="hint warn" role="note">
                Hub-local control record only — does not pause remote loops on{" "}
                {worker.host}.
              </p>
            )}
            {mode.interactive === false && (
              <p className="hint" role="alert">
                {mode.detail}
              </p>
            )}
            <label className="field">
              Why are you taking over?
              <input
                value={reason}
                onChange={(e) => setReason(e.target.value)}
                placeholder="Optional — defaults to Operator takeover"
                maxLength={500}
              />
            </label>
            {error && (
              <p className="hint bad" role="alert">
                {error}
              </p>
            )}
            {requiresExplicitMilestone && !validMilestone && (
              <p className="hint">Add a task ID to continue.</p>
            )}
            <div className="controls">
              <Dialog.Close>Cancel</Dialog.Close>
              <button
                className="primary"
                disabled={!canConfirmTakeover}
                onClick={() => void action("takeover")}
              >
                <DomainIcon name="takeover" />
                Take control
              </button>
            </div>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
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
                disabled={effectiveBusy || mode.interactive === false}
                onClick={() => {
                  setConfirmHandback(false);
                  void action("handback");
                }}
              >
                <DomainIcon name="handback" />
                Hand back
              </button>
            </div>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
    </article>
  );
}
