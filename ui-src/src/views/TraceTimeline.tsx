import { useEffect, useRef, useState } from "react";
import { AlertTriangle, RotateCcw } from "lucide-react";
import type { Api } from "../console/model";
import { plural } from "../format";

const kinds: Record<string, string> = {
  prompt: "Prompt",
  llm: "LLM",
  tool: "Tool",
  retry_loop: "Retry",
  error: "Error",
  answer: "Answer",
};
const finite = (n: unknown): n is number =>
  typeof n === "number" && Number.isFinite(n);
const durationOf = (n: unknown) => (finite(n) ? Math.max(0, n) : 0);
export function traceDuration(ms: number): string {
  if (ms > 0 && ms < 1000) return "<1 s";
  const seconds = Math.round(ms / 1000);
  return seconds >= 60
    ? `${Math.floor(seconds / 60)} m ${seconds % 60} s`
    : `${seconds} s`;
}

/** Start timestamps share one origin; absent starts follow the preceding step. */
export function timelineModel(
  steps: Api[],
  duration: number,
  traceStart?: number,
) {
  let origin = finite(traceStart) ? traceStart : Infinity;
  for (const step of steps)
    if (finite(step.start_ms)) origin = Math.min(origin, step.start_ms);
  let cursor = 0,
    end = 0;
  const rows = steps.map((step) => {
    const start = finite(step.start_ms)
      ? Math.max(0, step.start_ms - origin)
      : cursor;
    const duration = durationOf(step.duration_ms);
    cursor = start + duration;
    end = Math.max(end, cursor);
    return { step, start, duration };
  });
  return {
    rows,
    total: Math.max(durationOf(duration), end),
    estimated: steps.some((step) => !finite(step.start_ms)),
  };
}

export function TraceTimeline({
  steps,
  duration,
  slowest,
  traceStart,
}: {
  steps: Api[];
  duration: number;
  slowest?: string;
  traceStart?: number;
}) {
  const [selected, setSelected] = useState<number | null>(null);
  const closeButton = useRef<HTMLButtonElement | null>(null);
  useEffect(() => {
    if (selected != null) closeButton.current?.focus();
  }, [selected]);
  const buttons = useRef<(HTMLButtonElement | null)[]>([]);
  const { rows, total, estimated } = timelineModel(steps, duration, traceStart);
  const detail = selected == null ? null : rows[selected];
  const retries = steps.reduce(
    (sum, step) => sum + durationOf(step.retry_count),
    0,
  );
  const errors = steps.filter(
    (step) => step.kind === "error" || /error|fail/i.test(step.status ?? ""),
  ).length;
  const close = () => {
    if (selected != null) buttons.current[selected]?.focus();
    setSelected(null);
  };
  return (
    <>
      <p className="trace-summary">
        {traceDuration(total)} · {plural(steps.length, "step")} · {retries}{" "}
        retries · {plural(errors, "error")}
      </p>
      {estimated && (
        <span className="hint">
          Missing start times: offsets derived from step order.
        </span>
      )}
      <div className={`trace-timeline${detail ? " has-detail" : ""}`}>
        <div className="trace-waterfall">
          <div className="trace-axis" aria-label="Elapsed time">
            <span>Step</span>
            <div>
              {[0, 0.5, 1].map((f) => (
                <span key={f}>{traceDuration(total * f)}</span>
              ))}
            </div>
            <span>Time</span>
          </div>
          <ol className="trace-lanes" aria-label="Run timeline">
            {rows.map(({ step, start, duration }, i) => {
              const error =
                step.kind === "error" || /error|fail/i.test(step.status ?? "");
              const retry = step.kind === "retry_loop" || step.retry_count > 0;
              const kind = kinds[step.kind] ?? step.kind ?? "Step";
              return (
                <li key={step.step_id ?? i}>
                  <button
                    type="button"
                    ref={(el) => {
                      buttons.current[i] = el;
                    }}
                    className={`trace-lane k-${Object.hasOwn(kinds, step.kind) ? step.kind : "unknown"}`}
                    aria-label={`${kind}: ${step.label}, starts ${traceDuration(start)}, duration ${traceDuration(duration)}, ${step.status ?? "status unreported"}, ${step.retry_count ?? 0} retries`}
                    aria-pressed={selected === i}
                    onClick={() => setSelected(i)}
                  >
                    <span className="trace-step-name" title={step.label}>
                      <small>{kind}</small>
                      <span>{step.label}</span>
                      {error && <AlertTriangle aria-label="Error" size={14} />}
                      {retry && <RotateCcw aria-label="Retry" size={14} />}
                    </span>
                    <svg
                      className="trace-track"
                      viewBox="0 0 1000 32"
                      preserveAspectRatio="none"
                      aria-hidden="true"
                    >
                      {[0, 250, 500, 750, 1000].map((x) => (
                        <line key={x} x1={x} x2={x} y1="0" y2="32" />
                      ))}
                      <rect
                        x={total ? (start / total) * 1000 : 0}
                        y="9"
                        width={total ? (duration / total) * 1000 : 0}
                        height="14"
                        rx="3"
                      />
                      {duration === 0 && (
                        <line
                          className="trace-instant"
                          x1={total ? (start / total) * 1000 : 0}
                          x2={total ? (start / total) * 1000 : 0}
                          y1="8"
                          y2="24"
                        />
                      )}
                    </svg>
                    <span className="mono">{traceDuration(duration)}</span>
                  </button>
                </li>
              );
            })}
          </ol>
          {!steps.length && (
            <span className="hint">
              No prompt, model, tool, or answer spans.
            </span>
          )}
        </div>
        {detail && (
          <aside
            className="trace-step-detail"
            aria-label="Step detail"
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.stopPropagation();
                close();
              }
            }}
          >
            <button
              type="button"
              ref={closeButton}
              onClick={close}
              aria-label="Close step detail"
            >
              Close
            </button>
            <h3>{detail.step.label}</h3>
            <dl>
              <dt>Kind</dt>
              <dd>{kinds[detail.step.kind] ?? detail.step.kind}</dd>
              <dt>Status</dt>
              <dd>{detail.step.status ?? "Unreported"}</dd>
              <dt>Start</dt>
              <dd>{traceDuration(detail.start)}</dd>
              <dt>Duration</dt>
              <dd>{traceDuration(detail.duration)}</dd>
              <dt>Retries</dt>
              <dd>{detail.step.retry_count ?? 0}</dd>
            </dl>
            {detail.step.step_id === slowest && (
              <span className="hint">Slowest step</span>
            )}
            <p className="mono">
              {detail.step.preview || "No preview available."}
            </p>
          </aside>
        )}
      </div>
    </>
  );
}
