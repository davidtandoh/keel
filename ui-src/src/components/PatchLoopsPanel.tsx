// Spec 52: read-only patch-loop signals and 7-day churn hotspots.
// Renders the shared `keel.patch-loops.report.v1` object without recomputing values.
import { useState } from "react";
import { patchLoopsPath, useResource } from "../api";
import { InfoTip, Pill } from "./kit";

type CoverageStatus = "observed" | "partial" | "missing" | "stale";

type SignalRow = {
  id: string;
  count: number | null;
  threshold?: number | null;
  points: number;
  evidence?: string[];
  reason?: string | null;
};

type TaskRow = {
  task_id: string;
  task_link?: string;
  class: "iterating" | "watch" | "suspected_thrash" | "unknown";
  points: number;
  module: string;
  signals?: SignalRow[];
  explanations?: string[];
  corroboration?: string[];
  intervention?: {
    eligible: string;
    taken: string;
    reason?: string | null;
  };
  coverage_reason?: string | null;
};

type Hypothesis = {
  kind: string;
  label: string;
  count: number;
  detail?: string | null;
};

type HotspotRow = {
  path: string;
  module: string;
  commits: number;
  changed_lines: number;
  architecture_candidate: boolean;
  looping_task_count: number;
  hypotheses?: Hypothesis[];
};

type PatchLoopReport = {
  schema?: string;
  as_of_ms?: number;
  coverage?: Record<string, CoverageStatus>;
  totals?: {
    iterating: number;
    watch: number;
    suspected_thrash: number;
    unknown: number;
  };
  tasks?: TaskRow[];
  hotspots?: HotspotRow[];
  hotspots_meta?: {
    window_days: number;
    skipped_bulk_commits: number;
    skipped_commits_over_limit?: boolean;
    coverage: CoverageStatus;
    coverage_reason?: string | null;
  };
};

const CLASS_META: Record<
  TaskRow["class"],
  [string, "good" | "warn" | "bad" | ""]
> = {
  iterating: ["Iterating", "good"],
  watch: ["Watch", "warn"],
  suspected_thrash: ["Suspected thrash", "bad"],
  unknown: ["Unknown", ""],
};

const COV_TONE: Record<CoverageStatus, "good" | "warn" | "bad" | ""> = {
  observed: "good",
  partial: "warn",
  stale: "warn",
  missing: "",
};

const SIGNAL_LABEL: Record<string, string> = {
  repeat_edit: "Repeat edit",
  repeat_failure: "Repeat failure",
  oscillation: "Oscillation",
  restart_same_module: "Restarts",
  burn: "Burn",
};

const list = <T,>(value: unknown): T[] =>
  Array.isArray(value) ? (value as T[]) : [];

/** Patch-loop and churn-hotspot panel rendered directly from `/api/patch-loops`. */
export function PatchLoopsPanel({ active = true }: { active?: boolean }) {
  const [revision, setRevision] = useState(0);
  const state = useResource(active ? patchLoopsPath : null, revision);
  const report = (state.data ?? {}) as PatchLoopReport;

  const totals = report.totals ?? {
    iterating: 0,
    watch: 0,
    suspected_thrash: 0,
    unknown: 0,
  };
  const coverage = report.coverage ?? {};
  const tasks = list<TaskRow>(report.tasks);
  const hotspots = list<HotspotRow>(report.hotspots);
  const meta = report.hotspots_meta;

  return (
    <article className="sheet pl-panel" aria-labelledby="patch-loops-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <h2 id="patch-loops-title">Patch loops &amp; churn hotspots</h2>
          <InfoTip
            label="About patch loops"
            text="Deterministic Spec 52 signals separating healthy iteration from thrash, paired with 7-day non-merge Git churn hotspots."
          />
        </span>
        <div
          className="pl-totals"
          role="status"
          aria-label="Task classifications"
        >
          <Pill tone="bad">Thrash: {totals.suspected_thrash}</Pill>
          <Pill tone="warn">Watch: {totals.watch}</Pill>
          <Pill tone="good">Iterating: {totals.iterating}</Pill>
          <Pill>Unknown: {totals.unknown}</Pill>
        </div>
        <button
          type="button"
          className="pl-refresh"
          onClick={() => setRevision((n) => n + 1)}
          disabled={state.loading}
        >
          Refresh
        </button>
      </header>
      <div className="pl-body">
        {state.error && (
          <p className="pl-alert" role="alert">
            Could not load /api/patch-loops: {state.error}
          </p>
        )}
        <div className="pl-coverage" aria-label="Source coverage">
          {Object.entries(coverage).map(([key, status]) => (
            <Pill key={key} tone={COV_TONE[status] ?? ""}>
              {key}: {status}
            </Pill>
          ))}
        </div>

        <section aria-labelledby="pl-hotspots-heading">
          <h3 id="pl-hotspots-heading">
            Churn hotspots ({meta?.window_days ?? 7}-day window)
          </h3>
          {meta && meta.skipped_bulk_commits > 0 && (
            <p className="hint">
              Set aside {meta.skipped_bulk_commits} bulk commit
              {meta.skipped_bulk_commits === 1 ? "" : "s"} touching more than
              100 files.
            </p>
          )}
          {meta?.coverage && meta.coverage !== "observed" && (
            <p className="hint">
              Hotspot scan is {meta.coverage}
              {meta.coverage_reason ? ` (${meta.coverage_reason})` : ""}.
            </p>
          )}
          {hotspots.length === 0 ? (
            <p className="hint">
              No churn hotspots meet the minimum commit threshold in this
              window.
            </p>
          ) : (
            <div className="pl-table-wrap">
              <table className="pl-table">
                <thead>
                  <tr>
                    <th scope="col">Path</th>
                    <th scope="col">Module</th>
                    <th scope="col">Commits</th>
                    <th scope="col">Lines</th>
                    <th scope="col">Looping tasks</th>
                    <th scope="col">Likely causes (hypothesis)</th>
                  </tr>
                </thead>
                <tbody>
                  {hotspots.map((spot) => (
                    <tr key={spot.path}>
                      <td className="pl-mono">{spot.path}</td>
                      <td>{spot.module}</td>
                      <td>{spot.commits}</td>
                      <td>{spot.changed_lines}</td>
                      <td>
                        {spot.architecture_candidate ? (
                          <Pill tone="warn">
                            Candidate · {spot.looping_task_count}
                          </Pill>
                        ) : (
                          spot.looping_task_count
                        )}
                      </td>
                      <td>
                        {list<Hypothesis>(spot.hypotheses).length === 0 ? (
                          <span className="hint">—</span>
                        ) : (
                          <ul className="pl-hyps">
                            {list<Hypothesis>(spot.hypotheses).map((h) => (
                              <li key={h.kind}>
                                <strong>{h.kind}</strong> ({h.label}, {h.count})
                                {h.detail ? `: ${h.detail}` : ""}
                              </li>
                            ))}
                          </ul>
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>

        <section aria-labelledby="pl-tasks-heading">
          <h3 id="pl-tasks-heading">Task signals</h3>
          {tasks.length === 0 ? (
            <p className="hint">
              No task segments observed yet. Missing edit or check ledgers never
              report tasks as healthy.
            </p>
          ) : (
            <div className="pl-table-wrap">
              <table className="pl-table">
                <thead>
                  <tr>
                    <th scope="col">Task</th>
                    <th scope="col">Class</th>
                    <th scope="col">Points</th>
                    <th scope="col">Module</th>
                    <th scope="col">Signals</th>
                    <th scope="col">Ladder</th>
                  </tr>
                </thead>
                <tbody>
                  {tasks.map((task) => {
                    const [label, tone] =
                      CLASS_META[task.class] ?? CLASS_META.unknown;
                    return (
                      <tr key={task.task_id}>
                        <td className="pl-mono">{task.task_id}</td>
                        <td>
                          <Pill tone={tone}>{label}</Pill>
                        </td>
                        <td>{task.points}</td>
                        <td>{task.module}</td>
                        <td>
                          <ul className="pl-signals">
                            {list<SignalRow>(task.signals)
                              .filter(
                                (sig) => sig.points > 0 || sig.count === null,
                              )
                              .map((sig) => (
                                <li key={sig.id}>
                                  {SIGNAL_LABEL[sig.id] ?? sig.id}:{" "}
                                  {sig.count === null
                                    ? `null (${sig.reason ?? "missing"})`
                                    : `${sig.count}/${sig.threshold ?? "—"}`}
                                  {sig.points > 0 ? ` (+${sig.points})` : ""}
                                </li>
                              ))}
                          </ul>
                        </td>
                        <td>
                          {task.intervention?.eligible ?? "observe"} /{" "}
                          {task.intervention?.taken ?? "none"}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
        </section>
      </div>
    </article>
  );
}
