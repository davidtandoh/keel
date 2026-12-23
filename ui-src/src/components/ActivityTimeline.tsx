import { useMemo } from "react";
import { BrandMark } from "./BrandMark";
import { InfoTip, StateGlyph, stateGlyph } from "./kit";
import { workerKey, workerState, type Worker } from "../model";
import { harnessName } from "../vocab";

export type TimelineStatus = "working" | "waiting" | "idle";

const HARNESS_ORDER: Record<string, number> = {
  codex: 0,
  claude: 1,
  agy: 2,
  antigravity: 2,
  gemini: 2,
  cursor: 3,
  "cursor-cli": 3,
  kiro: 4,
  "kiro-cli": 4,
};

export function timelineStatus(worker: Worker): TimelineStatus {
  const resolved = workerState(worker);
  if (resolved === "Working") return "working";
  if (
    resolved === "Human Driving" ||
    resolved === "Blocked" ||
    resolved === "Needs you" ||
    resolved === "Waiting" ||
    resolved === "Recovering"
  ) {
    return "waiting";
  }
  if (
    resolved === "Starting" ||
    resolved === "Stopping" ||
    resolved === "Stopped" ||
    resolved === "Unknown"
  ) {
    return "idle";
  }
  const raw = `${worker.state} ${worker.current_action ?? ""}`.toLowerCase();
  if (
    /\b(wait|waiting|approval|confirm|paused|hold|input|blocked)\b/.test(raw)
  ) {
    return "waiting";
  }
  return "idle";
}

function barExtent(
  worker: Worker,
  status: TimelineStatus,
): { x: number; width: number } {
  const cpu =
    typeof worker.cpu_percent === "number"
      ? Math.max(0, Math.min(100, worker.cpu_percent))
      : null;
  if (status === "working") {
    const width =
      cpu != null
        ? Math.max(42, Math.min(112, Math.round(48 + cpu * 0.65)))
        : 88;
    return { x: 116 - width, width };
  }
  if (status === "waiting") {
    return { x: 34, width: 64 };
  }
  return { x: 8, width: 32 };
}

interface LaneGroup {
  key: string;
  harness: string;
  host: string;
  order: number;
  workers: Worker[];
}

export function ActivityTimeline({
  workers,
  onSelectWorker,
  title = "Worker activity",
}: {
  workers: Worker[];
  onSelectWorker?: (worker: Worker) => void;
  title?: string;
}) {
  const lanes = useMemo<LaneGroup[]>(() => {
    const grouped = new Map<string, LaneGroup>();
    for (const worker of workers) {
      const harness = harnessName(worker.harness);
      const rawKey = worker.harness.toLowerCase();
      const key = `${harness}::${worker.host}`;
      const existing = grouped.get(key);
      if (existing) {
        existing.workers.push(worker);
      } else {
        grouped.set(key, {
          key,
          harness,
          host: worker.host,
          order: HARNESS_ORDER[rawKey] ?? 9,
          workers: [worker],
        });
      }
    }
    return [...grouped.values()].sort(
      (a, b) =>
        a.order - b.order ||
        a.harness.localeCompare(b.harness) ||
        a.host.localeCompare(b.host),
    );
  }, [workers]);

  const counts = useMemo(() => {
    let working = 0;
    let waiting = 0;
    let idle = 0;
    for (const worker of workers) {
      const s = timelineStatus(worker);
      if (s === "working") working++;
      else if (s === "waiting") waiting++;
      else idle++;
    }
    return { working, waiting, idle };
  }, [workers]);

  return (
    <section className="tl-strip" aria-label={title}>
      <header className="tl-head">
        <div className="title-with-tip">
          <h2 className="ov-label">{title}</h2>
          <InfoTip
            label="Worker activity lanes"
            text="Groups detected agent sessions by harness and machine. Select a bar to pin it to Watch Dock."
          />
        </div>
        {workers.length > 0 && (
          <div className="tl-legend" aria-label="Activity summary">
            <span className="tl-leg-item">
              <StateGlyph state="Working" decorative animate={false} />
              {counts.working} working
            </span>
            {counts.waiting > 0 && (
              <span className="tl-leg-item">
                <StateGlyph state="Waiting" decorative animate={false} />
                {counts.waiting} waiting
              </span>
            )}
            <span className="tl-leg-item">
              <StateGlyph state="Idle" decorative animate={false} />
              {counts.idle} idle
            </span>
          </div>
        )}
      </header>
      {workers.length === 0 ? (
        <div className="tl-empty">No active or recent workers detected.</div>
      ) : (
        <div className="tl-lanes" role="list">
          {lanes.map((lane) => (
            <div key={lane.key} className="tl-lane" role="listitem">
              <div className="tl-lane-meta">
                <span className="tl-harness">
                  <BrandMark id={lane.harness} size={14} tone="ink" />
                  {lane.harness}
                </span>
                <span className="tl-host">{lane.host}</span>
              </div>
              <div className="tl-lane-bars">
                {lane.workers.map((worker) => {
                  const status = timelineStatus(worker);
                  // The bar's colour is the coarse timeline category; the
                  // word and glyph are the worker's own lifecycle state.
                  const state = workerState(worker);
                  const stateWord = stateGlyph(state).word;
                  const { x, width } = barExtent(worker, status);
                  const detail = [
                    worker.summary || worker.current_action || stateWord,
                    worker.branch,
                    worker.elapsed,
                  ]
                    .filter(Boolean)
                    .join(" · ");
                  const metaLabel = worker.elapsed || worker.branch;
                  return (
                    <button
                      key={workerKey(worker)}
                      type="button"
                      className={`tl-bar is-${status}`}
                      onClick={() => onSelectWorker?.(worker)}
                      aria-label={[
                        `Watch ${lane.harness} #${worker.pid}`,
                        lane.host,
                        stateWord,
                        metaLabel,
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                      title={`${lane.harness} on ${lane.host} · ${detail}`}
                    >
                      <svg
                        className="tl-svg"
                        viewBox="0 0 120 14"
                        preserveAspectRatio="none"
                        aria-hidden="true"
                      >
                        <rect
                          x="0"
                          y="3"
                          width="120"
                          height="8"
                          rx="4"
                          className="tl-track"
                        />
                        <rect
                          x={x}
                          y="3"
                          width={width}
                          height="8"
                          rx="4"
                          className={`tl-fill is-${status}`}
                        />
                      </svg>
                      <StateGlyph state={state} decorative />
                      <span className="tl-bar-state">{stateWord}</span>
                      {metaLabel && (
                        <span className="tl-bar-meta">{metaLabel}</span>
                      )}
                    </button>
                  );
                })}
              </div>
            </div>
          ))}
        </div>
      )}
    </section>
  );
}
