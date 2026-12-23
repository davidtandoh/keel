// Folds a worker's activity feed into conversation cards and work runs.
// Consecutive tool, thought, status and error events between two
// conversation events become one run, summarised as
// "› {n} events · Worked for {duration}".
import type { Row } from "../model";

/** Events the operator reads as the conversation; everything else is work. */
const CONVERSATION = new Set(["user", "output"]);

export type ActivityItem =
  | { kind: "event"; key: string; event: Row }
  | {
      kind: "run";
      key: string;
      events: Row[];
      /** Null when any timestamp is missing, invalid or out of order. */
      durationMs: number | null;
      failed: boolean;
    };

const kindOf = (event: Row) => String(event.kind ?? "output");

function runDuration(events: Row[]): number | null {
  let previous = -Infinity;
  for (const event of events) {
    const at =
      typeof event.timestamp === "string" ? Date.parse(event.timestamp) : NaN;
    if (!Number.isFinite(at) || at < previous) return null;
    previous = at;
  }
  const first = Date.parse(String(events[0].timestamp));
  return previous - first;
}

/**
 * Group the feed. `keyOf` names an event stably so an open run stays open
 * while new events arrive; it defaults to the event's position.
 */
export function foldActivity(
  events: Row[],
  keyOf: (event: Row, index: number) => string = (_, index) => String(index),
): ActivityItem[] {
  const items: ActivityItem[] = [];
  let run: Row[] = [];
  let runKey = "";
  const flush = () => {
    if (!run.length) return;
    items.push({
      kind: "run",
      key: `run:${runKey}`,
      events: run,
      durationMs: runDuration(run),
      failed: run.some(
        (event) =>
          kindOf(event) === "error" ||
          ["error", "failed", "failure"].includes(
            String(event.status ?? "").toLowerCase(),
          ) ||
          event.is_error === true ||
          event.ok === false,
      ),
    });
    run = [];
  };
  events.forEach((event, index) => {
    if (CONVERSATION.has(kindOf(event))) {
      flush();
      items.push({ kind: "event", key: keyOf(event, index), event });
      return;
    }
    if (!run.length) runKey = keyOf(event, index);
    run.push(event);
  });
  flush();
  return items;
}

/** "45s", "2m 05s" or "1h 03m". */
export function workedFor(ms: number): string {
  const seconds = Math.max(0, Math.round(ms / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60)
    return `${minutes}m ${String(seconds % 60).padStart(2, "0")}s`;
  return `${Math.floor(minutes / 60)}h ${String(minutes % 60).padStart(2, "0")}m`;
}

/** The one-line summary of a folded run, without the error flag. */
export function runSummary(events: number, durationMs: number | null): string {
  const count = `${events} event${events === 1 ? "" : "s"}`;
  return durationMs === null
    ? count
    : `${count} · Worked for ${workedFor(durationMs)}`;
}
