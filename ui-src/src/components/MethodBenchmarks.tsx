// Personal Model Benchmarks pane (Spec 55): Before, During, and After states.
import { useState } from "react";
import { actionGateState } from "../console/actions";
import type { Api } from "../console/model";
import { Banner, Command, InfoTip, Pill, Values } from "./kit";
import { DomainIcon, type DomainIconName } from "./icons";

function BenchmarkTaskTable({
  tasks,
  baseline,
  challenger,
}: {
  tasks: Api[];
  baseline: string;
  challenger: string;
}) {
  return (
    <div className="bench-table-wrap">
      <table className="bench-table">
        <thead>
          <tr>
            <th>Task</th>
            <th>{baseline}</th>
            <th>{challenger}</th>
          </tr>
        </thead>
        <tbody>
          {tasks.map((task, idx) => (
            <tr key={task.id ?? idx}>
              <td>
                <div className="bench-task-title">
                  <strong>{task.title ?? task.id}</strong>
                  <span className="hint">{task.repo ?? "local-repo"}</span>
                </div>
              </td>
              <td>
                <StatusCell status={String(task.baseline ?? "waiting")} />
              </td>
              <td>
                <StatusCell status={String(task.challenger ?? "waiting")} />
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

type CellStatus =
  "waiting" | "working" | "passed" | "failed" | "cost_limit" | "timed_out";

const STATUS_META: Record<
  CellStatus,
  { label: string; icon: DomainIconName; tone: string }
> = {
  waiting: { label: "Waiting", icon: "watchdog", tone: "" },
  working: { label: "Working", icon: "sync", tone: "" },
  passed: { label: "Passed", icon: "check", tone: "good" },
  failed: { label: "Failed", icon: "alert", tone: "bad" },
  cost_limit: { label: "Cost limit", icon: "lock", tone: "warn" },
  timed_out: { label: "Timed out", icon: "watchdog", tone: "warn" },
};

function formatSeconds(sec: unknown): string {
  if (typeof sec !== "number" || !Number.isFinite(sec)) return "unknown";
  const rounded = Math.round(sec);
  if (rounded < 60) return `${rounded}s`;
  const m = Math.floor(rounded / 60);
  const s = rounded % 60;
  return `${m}m ${String(s).padStart(2, "0")}s`;
}

function formatTokens(tokens: unknown): string {
  if (typeof tokens !== "number" || !Number.isFinite(tokens)) return "unknown";
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(2)}M`;
  if (tokens >= 1_000) return `${Math.round(tokens / 1_000)}k`;
  return String(Math.round(tokens));
}

function formatUsd(usd: unknown): string {
  if (typeof usd !== "number" || !Number.isFinite(usd)) return "unknown";
  return `$${usd.toFixed(2)}`;
}

function StatusCell({ status }: { status: string }) {
  const key = (status in STATUS_META ? status : "waiting") as CellStatus;
  const meta = STATUS_META[key];
  return (
    <span className={`bench-status ${meta.tone}`}>
      <DomainIcon name={meta.icon} size={14} />
      <span>{meta.label}</span>
    </span>
  );
}

function verdictTone(verdict: string | undefined, reason: string | undefined) {
  if (verdict === "upgrade") return "good";
  if (verdict === "hold") return "warn";
  if (reason === "promising" || reason === "same_results_less_effort")
    return "good";
  return "";
}

export function MethodBenchmarks({
  data,
  interactive = true,
  actionCatalog,
  multiHost = false,
  onPlan,
  onRefresh,
  onCancel,
}: {
  data: Api | null | undefined;
  interactive?: boolean;
  actionCatalog: Set<string> | null;
  multiHost?: boolean;
  onPlan?: (actionId: string, params?: Record<string, unknown>) => void;
  onRefresh?: () => void;
  onCancel?: (jobId: string) => void;
}) {
  const [challenger, setChallenger] = useState(() =>
    typeof data?.challenger === "string" ? data.challenger : "",
  );
  const [selectedHistoryId, setSelectedHistoryId] = useState<string | null>(
    null,
  );
  const [swappedOffset, setSwappedOffset] = useState(0);

  const isDemo = data?.provenance === "demo_simulated";
  const viewState: "before" | "running" | "after" =
    data?.state === "running"
      ? "running"
      : data?.state === "after" &&
          (data?.latest || (data?.history?.length ?? 0) > 0)
        ? "after"
        : "before";

  const prepareGate = actionGateState(
    interactive,
    actionCatalog,
    "benchmark.prepare",
  );
  const runGate = actionGateState(interactive, actionCatalog, "benchmark.run");

  const history: Api[] = Array.isArray(data?.history) ? data.history : [];
  const latest: Api | null =
    (selectedHistoryId
      ? history.find((item) => item.id === selectedHistoryId)
      : null) ??
    (data?.latest && typeof data.latest === "object" ? data.latest : null) ??
    history[0] ??
    null;

  const quick = data?.limits?.quick ?? {};
  const baselineLabel =
    typeof data?.baseline === "string" && data.baseline
      ? data.baseline
      : "model-current";
  const effectiveChallenger =
    challenger.trim() ||
    (typeof data?.challenger === "string" ? data.challenger : "model-next");

  const checkedTasks: Api[] = Array.isArray(data?.checked_tasks)
    ? data.checked_tasks
    : [];
  const runningTasks: Api[] = Array.isArray(data?.running_tasks)
    ? data.running_tasks
    : checkedTasks;

  const displayTasks: Api[] = (
    viewState === "running"
      ? runningTasks
      : viewState === "after" && Array.isArray(latest?.tasks)
        ? latest.tasks
        : checkedTasks
  ).slice(0, 3);

  const activeJobId =
    typeof data?.active_job?.job_id === "string"
      ? data.active_job.job_id
      : null;

  const limitsSummary = `${quick.max_tasks ?? 3} tasks · 1 pair each · up to ${formatSeconds(
    quick.deadline_seconds ?? 450,
  )} · up to ${formatUsd(
    typeof quick.run_ceiling_microdollars === "number"
      ? quick.run_ceiling_microdollars / 1_000_000
      : 7.5,
  )} list price`;

  const comparison = latest?.arms ?? {};
  const baseArm = comparison.baseline ?? {};
  const chalArm = comparison.challenger ?? {};

  return (
    <article
      className="sheet bench-sheet"
      aria-labelledby="bench-title"
      data-bench-state={viewState}
    >
      <header className="sheet-head">
        <span className="title-with-tip">
          <DomainIcon name="experiment" size={16} />
          <h2 id="bench-title">Benchmarks</h2>
          <InfoTip
            label="Personal model benchmarks"
            text="Try a new model on three real tasks from your own work with your current setup. Quick checks never upgrade or modify your configuration."
          />
        </span>
        <div className="bench-head-pills">
          {isDemo && (
            <Pill quiet tone="warn">
              Demo · Simulated data
            </Pill>
          )}
          {multiHost && (
            <Pill quiet title="Runs locally against repositories on this host">
              Local host
            </Pill>
          )}
          {data?.rules_version && (
            <Pill quiet>{String(data.rules_version)}</Pill>
          )}
        </div>
      </header>

      <div className="bench-body">
        {!data ? (
          <p className="empty" role="status">
            Loading benchmark status…
          </p>
        ) : (
          <>
            <p className="bench-lead">
              Try a new model on three real tasks from your own work, with your
              own setup, in about five minutes.
            </p>

            <div className="bench-live" aria-live="polite">
              {viewState === "running"
                ? `Running benchmark · ${formatSeconds(data?.active_job?.elapsed_seconds ?? 0)} elapsed`
                : viewState === "after" && latest
                  ? `${latest.headline ?? "Benchmark complete"}: ${latest.challenger ?? effectiveChallenger} vs ${latest.baseline ?? baselineLabel}`
                  : `${checkedTasks.length} ready tasks`}
            </div>

            {viewState === "before" && (
              <div className="bench-before">
                <div className="bench-inputs">
                  <label className="bench-field">
                    <span className="eyebrow">Challenger</span>
                    <input
                      type="text"
                      value={challenger}
                      placeholder="model-next"
                      aria-label="Challenger model"
                      onChange={(e) => setChallenger(e.target.value)}
                    />
                  </label>
                  <div className="bench-field">
                    <span className="eyebrow">Baseline</span>
                    <div className="bench-readonly">
                      <span>{baselineLabel}</span>
                      {data?.baseline_share && (
                        <span className="hint">
                          {String(data.baseline_share)}
                        </span>
                      )}
                    </div>
                  </div>
                </div>

                {displayTasks.length > 0 ? (
                  <ul
                    className="bench-task-list"
                    aria-label="Selected benchmark tasks"
                  >
                    {displayTasks.map((task, idx) => (
                      <li key={task.id ?? idx} className="bench-task-row">
                        <span className="bench-task-title">
                          <strong>{task.title ?? task.id}</strong>
                          <span className="hint">
                            {task.repo ?? "local-repo"} ·{" "}
                            {task.source === "repo_history"
                              ? "From repository history"
                              : "From session"}
                          </span>
                        </span>
                        <button
                          type="button"
                          className="bench-swap"
                          onClick={() => setSwappedOffset((n) => n + 1)}
                          aria-label={`Swap task ${task.title ?? idx + 1}`}
                        >
                          Swap
                        </button>
                      </li>
                    ))}
                  </ul>
                ) : (
                  <Banner tone="info" title="No checked tasks yet">
                    Check your local history first. Task checking makes zero
                    model calls and stops after 120 seconds.
                  </Banner>
                )}

                <p className="hint bench-limits">{limitsSummary}</p>

                <div className="bench-actions">
                  {checkedTasks.length >= 3 && data?.plan_sha256 ? (
                    <button
                      type="button"
                      className="primary"
                      disabled={!runGate.allowed && !onPlan}
                      title={runGate.reason}
                      onClick={() =>
                        onPlan?.("benchmark.run", {
                          suite_id: data.suite_id ?? "demo-quick",
                          plan_sha256: data.plan_sha256,
                          deadline_seconds: quick.deadline_seconds ?? 450,
                        })
                      }
                    >
                      Run benchmark
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="primary"
                      disabled={!prepareGate.allowed && !onPlan}
                      title={prepareGate.reason}
                      onClick={() =>
                        onPlan?.("benchmark.prepare", {
                          model: effectiveChallenger,
                          against: baselineLabel,
                          thorough: false,
                        })
                      }
                    >
                      Check my tasks
                    </button>
                  )}
                  {swappedOffset > 0 && (
                    <span className="hint">
                      Task swap queued for next check.
                    </span>
                  )}
                </div>
              </div>
            )}

            {viewState === "running" && (
              <div className="bench-running">
                <BenchmarkTaskTable
                  tasks={displayTasks}
                  baseline={baselineLabel}
                  challenger={effectiveChallenger}
                />
                <div className="bench-actions">
                  <span className="hint">
                    Elapsed{" "}
                    {formatSeconds(data?.active_job?.elapsed_seconds ?? 0)}
                  </span>
                  {onRefresh && (
                    <button type="button" onClick={onRefresh}>
                      Refresh progress
                    </button>
                  )}
                  {activeJobId && onCancel && (
                    <button type="button" onClick={() => onCancel(activeJobId)}>
                      Cancel
                    </button>
                  )}
                </div>
              </div>
            )}

            {viewState === "after" && latest && (
              <div className="bench-after">
                <div className="bench-verdict-head">
                  <div>
                    <h3 className="bench-headline">
                      {String(latest.headline ?? "Benchmark complete")}
                    </h3>
                    <p className="bench-verdict-copy">
                      {String(latest.challenger ?? effectiveChallenger)} passed{" "}
                      {String(chalArm.passed ?? 0)} of{" "}
                      {String(chalArm.planned ?? 3)}.{" "}
                      {String(latest.baseline ?? baselineLabel)} passed{" "}
                      {String(baseArm.passed ?? 0)} of{" "}
                      {String(baseArm.planned ?? 3)}.
                    </p>
                  </div>
                  <div className="bench-head-pills">
                    <Pill tone={verdictTone(latest.verdict, latest.reason)}>
                      {String(latest.verdict ?? "inconclusive")}
                    </Pill>
                    {typeof latest.cost_cap_stops === "number" &&
                      latest.cost_cap_stops > 0 && (
                        <Pill tone="warn">
                          {latest.cost_cap_stops} cost limit
                        </Pill>
                      )}
                  </div>
                </div>

                {history.length > 1 && (
                  <div
                    className="bench-history-tabs"
                    role="group"
                    aria-label="Saved demo runs"
                  >
                    {history.map((item) => (
                      <button
                        key={item.id}
                        type="button"
                        aria-pressed={latest.id === item.id}
                        onClick={() => setSelectedHistoryId(String(item.id))}
                      >
                        {String(item.headline ?? item.id)}
                      </button>
                    ))}
                  </div>
                )}

                <div className="bench-table-wrap">
                  <table className="bench-table bench-summary-table">
                    <thead>
                      <tr>
                        <th>Model</th>
                        <th>Passed</th>
                        <th>Time</th>
                        <th>Retries</th>
                        <th>Tokens</th>
                      </tr>
                    </thead>
                    <tbody>
                      <tr>
                        <td>
                          {String(
                            baseArm.label ?? latest.baseline ?? baselineLabel,
                          )}
                        </td>
                        <td className="num">
                          {String(baseArm.passed ?? 0)} /{" "}
                          {String(baseArm.planned ?? 3)}
                        </td>
                        <td className="num">
                          {formatSeconds(baseArm.median_seconds)}
                        </td>
                        <td className="num">
                          {baseArm.retries == null
                            ? "unknown"
                            : String(baseArm.retries)}
                        </td>
                        <td className="num">{formatTokens(baseArm.tokens)}</td>
                      </tr>
                      <tr>
                        <td>
                          {String(
                            chalArm.label ??
                              latest.challenger ??
                              effectiveChallenger,
                          )}
                        </td>
                        <td className="num">
                          {String(chalArm.passed ?? 0)} /{" "}
                          {String(chalArm.planned ?? 3)}
                        </td>
                        <td className="num">
                          {formatSeconds(chalArm.median_seconds)}
                        </td>
                        <td className="num">
                          {chalArm.retries == null
                            ? "unknown"
                            : String(chalArm.retries)}
                        </td>
                        <td className="num">{formatTokens(chalArm.tokens)}</td>
                      </tr>
                    </tbody>
                  </table>
                </div>

                <BenchmarkTaskTable
                  tasks={displayTasks}
                  baseline={String(latest.baseline ?? baselineLabel)}
                  challenger={String(latest.challenger ?? effectiveChallenger)}
                />

                <div className="bench-actions">
                  <button
                    type="button"
                    className="primary"
                    disabled={!prepareGate.allowed && !onPlan}
                    title={prepareGate.reason}
                    onClick={() =>
                      onPlan?.("benchmark.prepare", {
                        model: String(latest.challenger ?? effectiveChallenger),
                        against: String(latest.baseline ?? baselineLabel),
                        thorough: true,
                      })
                    }
                  >
                    Run thorough check
                  </button>
                  <span className="hint">
                    Quick check: {String(latest.valid_pairs ?? 0)} valid pairs ·{" "}
                    {String(latest.informative_tasks ?? 0)} informative tasks ·{" "}
                    {formatUsd(latest.total_usd_list_price)} /{" "}
                    {formatUsd(latest.ceiling_usd)} list price
                  </span>
                </div>

                <details className="bench-details">
                  <summary>Details</summary>
                  <Values
                    rows={[
                      [
                        "Rules version",
                        String(latest.rules_version ?? "spec55-v1"),
                      ],
                      [
                        "Plan digest",
                        latest.plan_sha256 ? String(latest.plan_sha256) : "—",
                      ],
                      [
                        "Cost limit mode",
                        String(latest.cost_limit_mode ?? "unknown"),
                      ],
                      [
                        "Refused commands",
                        latest.refused_commands == null
                          ? "unknown"
                          : String(latest.refused_commands),
                      ],
                      [
                        "Timeouts / Cost limits",
                        `${String(latest.timeouts ?? 0)} / ${String(latest.cost_cap_stops ?? 0)}`,
                      ],
                    ]}
                  />
                  <p className="hint">
                    These are practical thresholds, not statistical significance
                    tests. Quick checks never return upgrade. Local repositories
                    remain readable on disk, and your own harness hooks still
                    run.
                  </p>
                  {latest.cli_command && (
                    <Command text={String(latest.cli_command)} />
                  )}
                </details>
              </div>
            )}
          </>
        )}
      </div>
    </article>
  );
}
