// The bottom Worker Dock: the pinned-workers tray on every page. Each pane is
// the shared WorkerPane, the same one the Workers detail pane renders.
import { useEffect, useRef, useState } from "react";
import * as Tabs from "@radix-ui/react-tabs";
import {
  persist,
  stored,
  workerKey,
  workerSummary,
  workerStatus,
  type Worker,
} from "../model";
import { useOptionalConsole } from "../console/store";
import { StateGlyph } from "./kit";
import { plural } from "../format";
import { DomainIcon, type DomainIconName } from "./icons";
import {
  DETAIL_VIEWS,
  openDecision,
  WorkerPane,
  type WorkerPaneControls,
} from "./WorkerPane";

const views: [string, DomainIconName][] = [["Split", "split"], ...DETAIL_VIEWS];

export function WorkerDock({
  workers,
  demo,
  onWorkers,
  revision,
  wakeSeq = 0,
  pinNotice,
  hidden = false,
  exclude,
  openWorker,
  pendingNudges,
  ...controls
}: WorkerPaneControls & {
  /**
   * Hidden while the Workers detail pane stands in for the dock. Its panes
   * stay mounted, so control requests for other pinned workers still land.
   */
  hidden?: boolean;
  openWorker?: (worker: Worker) => void;
  pendingNudges?: ReadonlySet<string>;
  /** The worker the detail pane shows; the dock leaves it out. */
  exclude?: string;
  workers: Worker[];
  demo?: boolean;
  onWorkers: (workers: Worker[]) => void;
  wakeSeq?: number;
  pinNotice?: string;
  revision: number;
}) {
  const c = useOptionalConsole();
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
  const shown = workers.filter((worker) => workerKey(worker) !== exclude);
  if (!workers.length || (!openWorker && !shown.length)) return null;
  const more = (
    <details className="dock-more">
      <summary aria-label="More dock actions" title="More dock actions">
        ⋯
      </summary>
      <button
        onClick={() => {
          // Demo pins have no local storage. Pass host-qualified keys so equal PIDs stay distinct.
          const ids = demo
            ? "/" +
              workers.map((w) => encodeURIComponent(workerKey(w))).join(",")
            : "";
          window.open(
            `${location.pathname}#dock${ids}`,
            "keel-worker-dock",
            "popup,width=1200,height=700",
          );
        }}
      >
        Pop out
      </button>
    </details>
  );
  return (
    <aside
      hidden={hidden}
      className={`dock ${minimized ? "minimized" : ""} ${openWorker ? "tray" : focus ? "focus" : ""}`}
      aria-label={title}
      style={{ height: openWorker || minimized ? 44 : height }}
    >
      {openWorker ? (
        <div className="dock-toolbar">
          <div className="tray-chips">
            {workers.map((worker) => {
              const key = workerKey(worker);
              const status = workerStatus(
                worker,
                Boolean(openDecision(c, worker)),
                Boolean(c?.controlled?.[key]),
              );
              return (
                <button
                  className="tray-chip"
                  key={key}
                  onClick={() => openWorker(worker)}
                >
                  <StateGlyph state={status} animate={false} decorative />
                  <span>{status}</span>
                  <span className="tray-summary">{workerSummary(worker)}</span>
                  <span className="tray-machine">{worker.host}</span>
                  {pendingNudges?.has(key) && (
                    <span
                      role="img"
                      aria-label="Nudge pending"
                      title="Nudge pending"
                    >
                      …
                    </span>
                  )}
                </button>
              );
            })}
          </div>
          {pinNotice && (
            <span role="status" className="hint warn">
              {pinNotice}
            </span>
          )}
          {more}
        </div>
      ) : (
        <>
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
            onPointerUp={(e) =>
              e.currentTarget.releasePointerCapture(e.pointerId)
            }
          />
          <div className="dock-toolbar">
            <strong>
              <DomainIcon name="watch" className="inline-icon" />
              {title}
            </strong>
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
            {more}
            <button onClick={() => setMinimized(!minimized)}>
              {minimized ? "Restore dock" : "Minimize"}
            </button>
          </div>
        </>
      )}
      <div className="dock-panes" hidden={!!openWorker || minimized}>
        {shown.map((worker) => {
          const k = workerKey(worker);
          return (
            <WorkerPane
              key={k}
              layout="dock"
              controls={controls}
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
