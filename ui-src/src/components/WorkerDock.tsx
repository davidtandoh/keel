import { lazy, Suspense, useEffect, useRef, useState } from "react";
import * as Tabs from "@radix-ui/react-tabs";
import * as Dialog from "@radix-ui/react-dialog";
import { isCertainMissingLeaseError, postJson, useResource } from "../api";
import {
  attachPreview,
  clearCliLease,
  controllerLabel,
  glassHandoff,
  label,
  parseDiff,
  persist,
  readCliLease,
  rows,
  sanitizeMilestoneKey,
  serverMode,
  stored,
  workerKey,
  workerState,
  writeCliLease,
  type CliLeaseRecord,
  type Row,
  type ServerMode,
  type Worker,
} from "../model";
import { plural, short } from "../format";
import { BrandMark } from "./BrandMark";
import { DomainIcon, type DomainIconName } from "./icons";
import { Command } from "./kit";
const TerminalSurface = lazy(() => import("./TerminalSurface"));
const views: [string, DomainIconName][] = [
  ["Split", "split"],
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
      <p className="hint">
        {reserved
          ? `Continue in your own terminal${scope}. Hand back control when you're finished.`
          : "Run this in your own terminal after taking control."}
      </p>
      <Command text={preview.command} />
      <p className="hint">{preview.note}</p>
    </div>
  );
}

function WorkerPane({
  worker,
  view,
  revision,
  remove,
  takeover,
  handback,
  onTakeoverConsumed,
  onHandbackConsumed,
  onControlChange,
  onWorkerControl,
  externalLease,
  externalBusy,
  externalHandedBack,
  externalHandbackSeq = 0,
  mode,
}: {
  worker: Worker;
  view: string;
  revision: number;
  remove: () => void;
  takeover?: { key: string; sequence: number };
  handback?: { key: string; sequence: number };
  onTakeoverConsumed?: (sequence: number) => void;
  onHandbackConsumed?: (sequence: number) => void;
  onControlChange?: (key: string, active: boolean) => void;
  onWorkerControl?: (
    key: string,
    kind: "takeover" | "handback",
    payload: Record<string, string>,
  ) => Promise<Row | null>;
  externalLease?: CliLeaseRecord | null;
  externalBusy?: boolean;
  externalHandedBack?: boolean;
  externalHandbackSeq?: number;
  mode: ServerMode;
}) {
  const key = workerKey(worker);
  const activity = useResource(
    `/api/workers/activity?host=${encodeURIComponent(worker.host)}&pid=${worker.pid}`,
    revision,
  );
  const serverTakeover = workerState(worker) === "Human Driving";
  const requiresExplicitMilestone = Boolean(
    worker.has_loop_lease || worker.harness === "keel-loop",
  );
  const defaultAdhocMilestone =
    sanitizeMilestoneKey(`worker-${worker.host}-${worker.pid}`) ?? "session";
  const initialLease =
    externalLease !== undefined ? externalLease : readCliLease(key);
  const [driving, setDriving] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [activityFilter, setActivityFilter] = useState<
    "all" | "conversation" | "tools"
  >("all");
  const handledTakeoverSeq = useRef<number>(0);
  const handledHandbackSeq = useRef<number>(0);
  const [reason, setReason] = useState("");
  const [milestone, setMilestone] = useState(
    () => initialLease?.milestone ?? "",
  );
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
  const effectiveBusy = busy || Boolean(externalBusy);

  useEffect(() => {
    if (!externalLease) return;
    setCliTakeover(true);
    setConfirmedMilestone(externalLease.milestone);
    setMilestone((prev) => prev || externalLease.milestone);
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
            setMilestone(resolvedMilestone);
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
            setMilestone(resolvedMilestone);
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
      if (mountedRef.current) setConfirm(false);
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
      if (activeTakeover) void action("handback");
    }
  }, [activeTakeover, handback, key]);

  const statusNote = driving
    ? "Server granted browser input"
    : !activeTakeover
      ? mode.interactive
        ? "Read-only"
        : mode.label
      : serverTakeover
        ? confirmedMilestone
          ? `Server confirmed task ${confirmedMilestone}`
          : "Server confirmed control"
        : restoredLease && confirmedMilestone
          ? `Restored task ${confirmedMilestone} · agent reports ${workerState(worker)}`
          : confirmedMilestone
            ? `Task ${confirmedMilestone} · continue in your terminal`
            : "Continue in your terminal";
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

  return (
    <article className="worker-pane">
      <div className="pane-title">
        <strong>
          <BrandMark
            id={worker.harness}
            size={14}
            tone="ink"
            className="inline-icon"
          />
          {worker.harness} · {worker.host} / {worker.pid}
        </strong>
        <div className="tags">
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
          <button
            disabled={activeTakeover || effectiveBusy}
            onClick={remove}
            aria-label={`Unpin ${worker.pid}`}
          >
            ×
          </button>
        </div>
      </div>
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
          {activeTakeover && (
            <span
              className="pill good ctrl-lease"
              title={
                driving
                  ? "Your lease is active and the terminal accepts input"
                  : "Your lease is active; attach or open the terminal to type"
              }
            >
              Operator lease active
            </span>
          )}
          <span className="hint">{statusNote}</span>
        </div>
        {activeTakeover ? (
          <button
            type="button"
            disabled={effectiveBusy}
            title="Hand control back to the agent"
            onClick={() => void action("handback")}
          >
            <DomainIcon name="handback" />
            Hand back
          </button>
        ) : (
          <button
            type="button"
            disabled={effectiveBusy}
            title={
              mode.interactive === false
                ? mode.detail
                : "Continue in your own terminal"
            }
            onClick={() => {
              setError("");
              setConfirm(true);
            }}
          >
            <DomainIcon name="takeover" />
            Take control
          </button>
        )}
      </div>
      {!confirm && error && (
        <div className="ctrl-alert" role="alert">
          <p className="hint bad">{error}</p>
          {staleLeaseError && cliTakeover && (
            <button type="button" onClick={dismissLocalLease}>
              Clear local lease
            </button>
          )}
        </div>
      )}
      {activeTakeover && !driving && (
        <CliAttach
          worker={worker}
          receipt={receipt}
          milestone={confirmedMilestone || undefined}
          reserved
        />
      )}
      <div className={`pane-content ${view === "Split" ? "paired" : ""}`}>
        {showActivity && (
          <section className="activity">
            <div className="activity-head">
              <h3>Activity</h3>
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
              <p>{activity.error}</p>
            ) : (
              events.map((event, i) => {
                const kind = String(event.kind ?? "output");
                const ts = label(event.timestamp, "time unknown");
                const evLabel = label(event.label, kind);
                const preview = label(event.preview, "");
                if (kind === "thought") {
                  return (
                    <details className="event event-card event-thought" key={i}>
                      <summary>
                        <span className="pill event-badge">Thinking</span>
                        <small>{ts}</small>
                        <span className="hint">{short(preview, 72)}</span>
                      </summary>
                      <pre>{preview}</pre>
                    </details>
                  );
                }
                if (kind === "tool") {
                  return (
                    <div className="event event-card event-tool" key={i}>
                      <div className="event-meta">
                        <span className="pill event-badge">{evLabel}</span>
                        <small>{ts}</small>
                      </div>
                      <pre>{preview}</pre>
                    </div>
                  );
                }
                if (kind === "error" || kind === "status") {
                  return (
                    <div className={`event event-card event-${kind}`} key={i}>
                      <div className="event-meta">
                        <span
                          className={`pill event-badge ${kind === "error" ? "bad" : "warn"}`}
                        >
                          {evLabel}
                        </span>
                        <small>{ts}</small>
                      </div>
                      <pre>{preview}</pre>
                    </div>
                  );
                }
                const isUser = kind === "user";
                return (
                  <div
                    className={`event event-card ${isUser ? "event-user" : "event-output"}`}
                    key={i}
                  >
                    <div className="event-meta">
                      <span
                        className={`pill event-badge ${isUser ? "" : "good"}`}
                      >
                        {isUser ? "User" : "Assistant"}
                      </span>
                      <small>{ts}</small>
                    </div>
                    <pre>{preview}</pre>
                  </div>
                );
              })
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
      <Dialog.Root
        open={confirm}
        onOpenChange={(open) => {
          setConfirm(open);
          if (!open) setError("");
        }}
      >
        <Dialog.Portal>
          <Dialog.Overlay className="overlay" />
          <Dialog.Content className="modal">
            <Dialog.Title>Take control?</Dialog.Title>
            <Dialog.Description>
              Keel pauses automated work on this task. You continue in your own
              terminal.
            </Dialog.Description>
            <details>
              <summary>Control details</summary>
              <p className="hint">
                Keel records a milestone control lease for the task ID. The
                browser terminal stays read-only. Hand back control to resume
                automated work.
              </p>
              <CliAttach worker={worker} receipt={receipt} />
            </details>
            {mode.interactive === false && (
              <p className="hint" role="alert">
                {mode.detail}
              </p>
            )}
            <label className="field">
              Task ID
              <input
                value={milestone}
                onChange={(e) => setMilestone(e.target.value)}
                placeholder={
                  requiresExplicitMilestone
                    ? "e.g. m1-feature"
                    : defaultAdhocMilestone
                }
                maxLength={64}
              />
            </label>
            <p
              className="hint"
              title="Managed loop workers hold an active milestone lease and must name the task loop being paused."
            >
              {requiresExplicitMilestone
                ? "Managed loop worker: an explicit Task ID is required to pause the active loop lease."
                : `Optional for ad-hoc workers · defaults to ${defaultAdhocMilestone}.`}
            </p>
            {milestoneInvalid && (
              <p className="hint bad">
                Use 2–64 characters for the task ID, starting with a letter or
                digit.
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
    </article>
  );
}
export function WorkerDock({
  workers,
  demo,
  onWorkers,
  revision,
  wakeSeq = 0,
  takeover,
  handback,
  onTakeoverConsumed,
  onHandbackConsumed,
  onControlChange,
  onWorkerControl,
  busyWorkers,
  leases,
  handedBack,
  handbackCompleted,
  pinNotice,
  session,
}: {
  workers: Worker[];
  demo?: boolean;
  onWorkers: (workers: Worker[]) => void;
  wakeSeq?: number;
  takeover?: { key: string; sequence: number };
  handback?: { key: string; sequence: number };
  onTakeoverConsumed?: (sequence: number) => void;
  onHandbackConsumed?: (sequence: number) => void;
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
  pinNotice?: string;
  revision: number;
  /** The `/api/auth/session` payload; it decides the server mode pill. */
  session?: unknown;
}) {
  const mode = serverMode(session);
  const [minimized, setMinimized] = useState(false);
  const prevWakeSeq = useRef(wakeSeq);
  const prevWorkerCount = useRef(workers.length);
  useEffect(() => {
    if (
      wakeSeq > prevWakeSeq.current ||
      workers.length > prevWorkerCount.current
    ) {
      setMinimized(false);
    }
    prevWakeSeq.current = wakeSeq;
    prevWorkerCount.current = workers.length;
  }, [wakeSeq, workers.length]);
  const [focus, setFocus] = useState(false);
  const [view, setView] = useState(() => {
    const saved = stored("keel.dock.view", "Activity");
    return saved === "Activity + Term" ? "Split" : saved;
  });
  const title = `Watching ${plural(workers.length, "agent")}`;
  const [height, setHeight] = useState(
    Math.max(
      200,
      Math.min(600, Number(stored("keel.dock.height", "320")) || 320),
    ),
  );
  useEffect(() => persist("keel.dock.height", String(height)), [height]);
  if (!workers.length) return null;
  return (
    <aside
      className={`dock ${minimized ? "minimized" : ""} ${focus ? "focus" : ""}`}
      aria-label={title}
      style={{ height: minimized ? 44 : height }}
    >
      <div
        className="resize"
        role="separator"
        tabIndex={0}
        aria-label="Resize dock"
        aria-orientation="horizontal"
        aria-valuenow={height}
        aria-valuemin={200}
        aria-valuemax={600}
        onKeyDown={(e) => {
          if (e.key === "ArrowUp" || e.key === "ArrowDown") {
            e.preventDefault();
            setHeight((h) =>
              Math.max(
                200,
                Math.min(600, h + (e.key === "ArrowUp" ? 20 : -20)),
              ),
            );
          }
        }}
        onPointerDown={(e) => {
          e.currentTarget.setPointerCapture(e.pointerId);
        }}
        onPointerMove={(e) => {
          if (e.currentTarget.hasPointerCapture(e.pointerId))
            setHeight(
              Math.max(200, Math.min(600, window.innerHeight - e.clientY)),
            );
        }}
        onPointerUp={(e) => e.currentTarget.releasePointerCapture(e.pointerId)}
      />
      <div className="dock-toolbar">
        <strong>
          <DomainIcon name="watch" className="inline-icon" />
          Live Watch Dock · {title}
        </strong>
        <span className="hint dock-subtitle">
          live feed, diffs &amp; terminal across pages
        </span>
        {pinNotice && (
          <span className="hint warn" role="status">
            {pinNotice}
          </span>
        )}
        <Tabs.Root
          value={view}
          onValueChange={(v) => {
            setView(v);
            persist("keel.dock.view", v);
          }}
        >
          <Tabs.List aria-label="Worker view">
            {views.map(([v, icon]) => (
              <Tabs.Trigger key={v} value={v}>
                <DomainIcon name={icon} />
                {v}
              </Tabs.Trigger>
            ))}
          </Tabs.List>
        </Tabs.Root>
        <button onClick={() => setFocus(!focus)}>
          {focus ? "Restore" : "Expand"}
        </button>
        <button
          onClick={() => {
            // Demo pins have no local storage. Pass only synthetic process IDs.
            const ids = demo ? "/" + workers.map((w) => w.pid).join(",") : "";
            window.open(
              `${location.pathname}#dock${ids}`,
              "keel-worker-dock",
              "popup,width=1200,height=700",
            );
          }}
        >
          Pop out
        </button>
        <button onClick={() => setMinimized(!minimized)}>
          {minimized ? "Restore dock" : "Minimize"}
        </button>
      </div>
      <div className="dock-panes" hidden={minimized}>
        {workers.map((worker) => {
          const k = workerKey(worker);
          return (
            <WorkerPane
              key={k}
              takeover={takeover}
              handback={handback}
              onTakeoverConsumed={onTakeoverConsumed}
              onHandbackConsumed={onHandbackConsumed}
              onControlChange={onControlChange}
              onWorkerControl={onWorkerControl}
              externalBusy={Boolean(busyWorkers?.[k])}
              externalLease={leases ? (leases[k] ?? null) : undefined}
              externalHandedBack={Boolean(handedBack?.[k])}
              externalHandbackSeq={handbackCompleted?.[k] ?? 0}
              mode={mode}
              worker={worker}
              view={view}
              revision={revision}
              remove={() =>
                onWorkers(workers.filter((w) => workerKey(w) !== k))
              }
            />
          );
        })}
      </div>
    </aside>
  );
}
