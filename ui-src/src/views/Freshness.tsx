import { useState } from "react";
import { useResource } from "../api";
import { Command, Pill } from "../components/kit";

const states = [
  "stale",
  "unpublished",
  "failed",
  "diverged",
  "unknown",
  "synced",
] as const;
type State = (typeof states)[number];
const tones: Record<State, string> = {
  stale: "warn",
  unpublished: "warn",
  failed: "bad",
  diverged: "bad",
  unknown: "",
  synced: "good",
};
interface Observation {
  state: State;
  worker: string;
  repository: string;
  branch: string;
  local_head: string | null;
  remote_head: string | null;
  expected?: string | null;
  verified?: boolean | null;
  reason?: string | null;
  dirty: boolean;
  observed_utc: string;
  operation: string;
  elapsed_ms: number;
  blocking_ms: number;
}

function Revision({
  label,
  head,
}: {
  label: "Local" | "Remote" | "Expected";
  head?: string | null;
}) {
  if (!head)
    return (
      <div>
        {label} · {label === "Expected" ? "Not supplied" : "Unknown"}
      </div>
    );
  return (
    <details className="freshness-revision">
      <summary>
        <span>{label}</span> <code>{head.slice(0, 10)}</code>
      </summary>
      <code>{head}</code>
    </details>
  );
}

export function Freshness({
  revision,
  onClose,
}: {
  revision: number;
  onClose: () => void;
}) {
  const { data, error, loading } = useResource(
    "/api/fleet-freshness",
    revision,
  );
  const [filter, setFilter] = useState<State | "all">("all");
  const rows: Observation[] =
    !error && data.status === "ready" && Array.isArray(data.snapshots)
      ? data.snapshots
      : [];
  const shown = rows.filter((row) => filter === "all" || row.state === filter);
  const delays = shown.map((row) => row.blocking_ms).sort((a, b) => a - b);
  const percentile = (q: number) => delays[Math.ceil(q * delays.length) - 1];
  const empty = loading
    ? "Reading local export…"
    : error
      ? "Could not load the local export. Refresh Studio to retry."
      : data.status === "missing"
        ? "No local export. Enable checkout observations in the producer and refresh Studio."
        : data.status === "invalid"
          ? "Invalid export. Check the version 1 fields and observation count."
          : data.status === "ready"
            ? "No checks recorded."
            : "Export unavailable. Check file access and size.";
  return (
    <div className="sheet freshness">
      <header className="sheet-head">
        <button type="button" onClick={onClose}>
          ← Machines
        </button>
        <h2>Fleet freshness</h2>
        <span className="hint">All workers · Recorded checks only</span>
      </header>
      <div className="scroll">
        {!rows.length ? (
          <div className="empty" role="status">
            {empty}
            <p className="mono">~/.keel/fleet-freshness.json</p>
          </div>
        ) : (
          <>
            <div className="freshness-summary">
              <div
                className="chips"
                role="group"
                aria-label="Filter checks by state"
              >
                {(["all", ...states] as const).map((state) => (
                  <button
                    key={state}
                    type="button"
                    aria-pressed={state === filter}
                    onClick={() => setFilter(state)}
                  >
                    {state[0].toUpperCase() + state.slice(1)}{" "}
                    {state === "all"
                      ? rows.length
                      : rows.filter((row) => row.state === state).length}
                  </button>
                ))}
              </div>
              <div className="tags mono" role="status">
                {shown.length} {shown.length === 1 ? "check" : "checks"}{" "}
                {shown.length > 0 && (
                  <>
                    · Blocking time <strong>p50 {percentile(0.5)} ms</strong>
                    <strong>p95 {percentile(0.95)} ms</strong>
                  </>
                )}
              </div>
            </div>
            {!shown.length ? (
              <p className="empty">No {filter} checks in this export.</p>
            ) : (
              <div className="freshness-table">
                <table className="acct" aria-label="Recorded checkout checks">
                  <thead>
                    <tr>
                      <th>Sync state</th>
                      <th>Recorded handoff</th>
                      <th>Repository / Branch</th>
                      <th>Worker / Operation</th>
                      <th>Revisions</th>
                      <th>Elapsed</th>
                      <th>Blocking</th>
                      <th>Observed · UTC</th>
                    </tr>
                  </thead>
                  <tbody>
                    {shown.map((row, i) => (
                      <tr key={i}>
                        <td data-label="Sync state">
                          <div className="tags">
                            <Pill tone={tones[row.state]}>{row.state}</Pill>
                            <Pill tone={row.dirty ? "warn" : ""}>
                              {row.dirty ? "Dirty" : "Clean"}
                            </Pill>
                          </div>
                        </td>
                        <td data-label="Recorded handoff">
                          <strong>
                            {row.verified == null
                              ? "Not recorded"
                              : row.verified
                                ? "Verified"
                                : "Not verified"}
                          </strong>
                          {row.verified != null && <small>{row.reason}</small>}
                        </td>
                        <td data-label="Repository / Branch">
                          <strong>{row.repository}</strong>
                          <small>{row.branch}</small>
                        </td>
                        <td data-label="Worker / Operation">
                          {row.worker}
                          <small>{row.operation}</small>
                        </td>
                        <td data-label="Revisions">
                          <Revision label="Local" head={row.local_head} />
                          <Revision label="Remote" head={row.remote_head} />
                          <Revision label="Expected" head={row.expected} />
                        </td>
                        <td data-label="Elapsed">{row.elapsed_ms} ms</td>
                        <td data-label="Blocking">
                          <strong>{row.blocking_ms} ms</strong>
                          <meter
                            aria-label="Blocking share of elapsed time"
                            value={row.blocking_ms}
                            max={row.elapsed_ms || 1}
                          />
                        </td>
                        <td data-label="Observed · UTC">
                          <time
                            dateTime={row.observed_utc}
                            title={row.observed_utc}
                          >
                            {row.observed_utc.slice(11, 19)}
                            <small>{row.observed_utc.slice(0, 10)}</small>
                          </time>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
            <div className="freshness-summary">
              <span className="hint">
                Inspect the selected checkout locally before syncing.
              </span>
              <details>
                <summary>Show command</summary>
                <Command text="git status --short --branch" />
              </details>
            </div>
          </>
        )}
      </div>
    </div>
  );
}
