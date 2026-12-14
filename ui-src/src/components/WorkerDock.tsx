import { lazy, Suspense, useEffect, useRef, useState } from "react";
import * as Tabs from "@radix-ui/react-tabs";
import * as Dialog from "@radix-ui/react-dialog";
import { postJson, useResource } from "../api";
import {
  label,
  parseDiff,
  persist,
  rows,
  stored,
  workerKey,
  workerState,
  type Worker,
} from "../model";
const TerminalSurface = lazy(() => import("./TerminalSurface"));
const views = ["Activity + Term", "Activity", "Diffs", "Terminal"];
function WorkerPane({
  worker,
  view,
  onView,
  revision,
  remove,
  takeover,
  handback,
  onControlChange,
}: {
  worker: Worker;
  view: string;
  onView: (next: string) => void;
  revision: number;
  remove: () => void;
  takeover?: { key: string; sequence: number };
  handback?: { key: string; sequence: number };
  onControlChange?: (key: string, active: boolean) => void;
}) {
  const activity = useResource(
    `/api/workers/activity?host=${encodeURIComponent(worker.host)}&pid=${worker.pid}`,
    revision,
  );
  const serverTakeover = workerState(worker) === "Human Driving";
  const [driving, setDriving] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const handledTakeoverSeq = useRef<number>(0);
  const handledHandbackSeq = useRef<number>(0);
  useEffect(() => {
    if (
      takeover &&
      takeover.key === workerKey(worker) &&
      takeover.sequence > handledTakeoverSeq.current
    ) {
      handledTakeoverSeq.current = takeover.sequence;
      setConfirm(true);
    }
  }, [takeover, worker]);
  const [reason, setReason] = useState("");
  const [milestone, setMilestone] = useState("");
  const [cliTakeover, setCliTakeover] = useState(false);
  const [handedBackLocal, setHandedBackLocal] = useState(false);
  const [settling, setSettling] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (!serverTakeover) setHandedBackLocal(false);
  }, [serverTakeover]);
  const activeTakeover =
    driving || cliTakeover || (serverTakeover && !handedBackLocal);
  const prevTakeover = useRef(activeTakeover);
  useEffect(() => {
    const key = workerKey(worker);
    return () => onControlChange?.(key, false);
  }, [worker, onControlChange]);
  useEffect(() => {
    onControlChange?.(workerKey(worker), activeTakeover);
    if (prevTakeover.current !== activeTakeover) {
      prevTakeover.current = activeTakeover;
      setSettling(true);
      const timer = window.setTimeout(() => setSettling(false), 260);
      return () => window.clearTimeout(timer);
    }
  }, [activeTakeover, worker, onControlChange]);
  async function action(kind: "takeover" | "handback") {
    setBusy(true);
    setError("");
    const hadDriving = driving;
    const hadCli = cliTakeover;
    // Handback locks local terminal typing immediately; server ownership confirms after round trip.
    if (kind === "handback") {
      setDriving(false);
    }
    try {
      const payload: Record<string, string> = {
        reason:
          reason.trim() || (kind === "handback" ? "Operator handback" : ""),
      };
      const trimmedMilestone =
        milestone.trim() ||
        (kind === "handback" ? worker.branch || "session" : "");
      if (trimmedMilestone) payload.milestone = trimmedMilestone;
      const receipt = await postJson(
        `/api/workers/${encodeURIComponent(workerKey(worker))}/${kind}`,
        payload,
      );
      if (kind === "takeover") {
        setHandedBackLocal(false);
        if (receipt.write_enabled === true) {
          setDriving(true);
          setCliTakeover(false);
        } else if (receipt.mode === "takeover") {
          setDriving(false);
          setCliTakeover(true);
        } else {
          throw new Error(
            "Takeover was not granted. Watch Mode remains active.",
          );
        }
      } else {
        setDriving(false);
        setCliTakeover(false);
        setHandedBackLocal(true);
      }
      setConfirm(false);
    } catch (err) {
      if (kind === "handback") {
        setDriving(hadDriving);
        setCliTakeover(hadCli);
      }
      setError(err instanceof Error ? err.message : "Action failed");
    } finally {
      setBusy(false);
    }
  }
  useEffect(() => {
    if (
      activeTakeover &&
      handback &&
      handback.key === workerKey(worker) &&
      handback.sequence > handledHandbackSeq.current
    ) {
      handledHandbackSeq.current = handback.sequence;
      void action("handback");
    }
  }, [activeTakeover, handback, worker]);
  return (
    <article className="worker-pane">
      <div className="pane-title">
        <strong>
          {worker.harness} · {worker.host} / {worker.pid}
        </strong>
        <button
          disabled={activeTakeover}
          onClick={remove}
          aria-label={`Unpin ${worker.pid}`}
        >
          ×
        </button>
      </div>
      <div
        className={`mode-line ctrl-bar ${activeTakeover ? "driving is-human" : "is-agent"} ${settling ? "is-settling" : ""}`}
      >
        <div className="ctrl-status">
          <span
            className={`ctrl-pill ${activeTakeover ? "is-human" : "is-agent"}`}
          >
            {activeTakeover ? "Human takeover" : "Agent"}
          </span>
          <span className="hint">
            {driving
              ? "Human Driving"
              : activeTakeover
                ? "Takeover active · attach via CLI"
                : "Watch Mode · read only"}
          </span>
        </div>
        <div className="tags">
          <button
            type="button"
            aria-pressed={!activeTakeover}
            onClick={() => onView("Activity + Term")}
          >
            Watch
          </button>
          {activeTakeover ? (
            <button
              type="button"
              disabled={busy}
              onClick={() => void action("handback")}
            >
              Hand back
            </button>
          ) : (
            <button
              type="button"
              disabled={busy}
              onClick={() => setConfirm(true)}
            >
              Take over
            </button>
          )}
        </div>
      </div>
      {error && <p role="alert">{error}</p>}
      <div
        className={`pane-content ${view === "Activity + Term" ? "paired" : ""}`}
      >
        {(view === "Activity" || view === "Activity + Term") && (
          <section className="activity">
            <h3>Structured activity</h3>
            {activity.error ? (
              <p>{activity.error}</p>
            ) : (
              rows(activity.data.events)
                .slice(-200)
                .map((event, i) => (
                  <div className="event" key={i}>
                    <small>
                      {label(event.timestamp, "time unknown")} ·{" "}
                      {label(event.kind)}
                    </small>
                    <b>{label(event.label)}</b>
                    <pre>{label(event.preview, "")}</pre>
                  </div>
                ))
            )}
            {!rows(activity.data.events).length && (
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
        {(view === "Terminal" || view === "Activity + Term") && (
          <Suspense fallback={<p>Loading Terminal…</p>}>
            <TerminalSurface
              workerId={workerKey(worker)}
              writeEnabled={driving}
              onDisconnect={() => setDriving(false)}
            />
          </Suspense>
        )}
      </div>
      <Dialog.Root open={confirm} onOpenChange={setConfirm}>
        <Dialog.Portal>
          <Dialog.Overlay className="overlay" />
          <Dialog.Content className="modal">
            <Dialog.Title>Take over this worker?</Dialog.Title>
            <Dialog.Description>
              The session backend must pause automation and issue a takeover
              receipt before keyboard input is enabled.
            </Dialog.Description>
            <label>
              Milestone ID
              <input
                value={milestone}
                onChange={(e) => setMilestone(e.target.value)}
                placeholder="e.g. m1-feature"
                maxLength={64}
              />
            </label>
            <label>
              Operator reason
              <input
                value={reason}
                onChange={(e) => setReason(e.target.value)}
                maxLength={500}
              />
            </label>
            <div className="controls">
              <Dialog.Close>Cancel</Dialog.Close>
              <button
                disabled={busy || !reason.trim()}
                onClick={() => void action("takeover")}
              >
                Confirm Take Over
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
  onWorkers,
  revision,
  takeover,
  handback,
  onControlChange,
}: {
  workers: Worker[];
  onWorkers: (workers: Worker[]) => void;
  takeover?: { key: string; sequence: number };
  handback?: { key: string; sequence: number };
  onControlChange?: (key: string, active: boolean) => void;
  revision: number;
}) {
  const [minimized, setMinimized] = useState(false);
  const [focus, setFocus] = useState(false);
  const [view, setView] = useState(stored("keel.dock.view", "Activity"));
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
      aria-label="Operator Dock"
      style={{ height: minimized ? 44 : height }}
    >
      <div
        className="resize"
        role="separator"
        tabIndex={0}
        aria-label="Resize Operator Dock"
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
        <strong>Operator Dock</strong>
        <span className="chip">
          {workers.length === 1
            ? "1-Pane Focus"
            : `${workers.length}-Pane Split Watch`}
        </span>
        <Tabs.Root
          value={view}
          onValueChange={(v) => {
            setView(v);
            persist("keel.dock.view", v);
          }}
        >
          <Tabs.List aria-label="Worker view">
            {views.map((v) => (
              <Tabs.Trigger key={v} value={v}>
                {v}
              </Tabs.Trigger>
            ))}
          </Tabs.List>
        </Tabs.Root>
        <button onClick={() => setFocus(!focus)}>
          {focus ? "Restore" : "Expand"}
        </button>
        <button
          onClick={() =>
            window.open(
              `${location.pathname}?dock=1`,
              "keel-worker-dock",
              "popup,width=1200,height=700",
            )
          }
        >
          Pop out
        </button>
        <button onClick={() => setMinimized(!minimized)}>
          {minimized ? "Restore dock" : "Minimize"}
        </button>
      </div>
      <div className="dock-panes" hidden={minimized}>
        {workers.map((worker) => (
          <WorkerPane
            key={workerKey(worker)}
            takeover={takeover}
            handback={handback}
            onControlChange={onControlChange}
            worker={worker}
            view={view}
            onView={(next) => {
              setView(next);
              persist("keel.dock.view", next);
            }}
            revision={revision}
            remove={() =>
              onWorkers(
                workers.filter((w) => workerKey(w) !== workerKey(worker)),
              )
            }
          />
        ))}
      </div>
    </aside>
  );
}
