// Tracing: the trace pipeline as a status strip, then the run list and timeline.
// Sessions and memory live on Method, in MethodMemory.tsx.
import { useEffect, useMemo, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { traceDuration, TraceTimeline } from "./TraceTimeline";
import { getJson } from "../api";
import { plural, took, words } from "../format";
import { harnessName } from "../vocab";
import {
  backendLabel,
  conduitModel,
  inFactory,
  type Api,
} from "../console/model";
import { openTrace } from "../console/inspectors";
import { useConsole, type Console } from "../console/store";
import { BrandMark, hasBrandMark } from "../components/BrandMark";
import { DomainIcon } from "../components/icons";
import { Banner, Command, Ext, InfoTip, Mount, Pill } from "../components/kit";
import { RunAction } from "../components/RunAction";
import { SecretsHidden, StatusIcon } from "../components/TraceStatus";
import { conduitDiagram } from "../stage/stageEngine";

const traceWords: Record<string, [string, string]> = {
  auth_required: [
    "Sign in to see your traces",
    "The trace store is running, but it didn't accept Keel's sign-in.",
  ],
  unconfigured: [
    "See what each agent run did, step by step",
    "Tracing records every prompt, tool call and retry, so you can spot where a run got stuck.",
  ],
  unavailable: [
    "Traces didn't load",
    "The trace store didn't answer in time. Check the trace pipeline for a part that needs attention.",
  ],
};
const AUTH_HINT =
  "keel tracing auth init --config <fleet.yaml> --provision --apply";
const STATUS_HINT = "keel tracing status --config <fleet.yaml>";

export { BACKEND_LABELS, backendLabel } from "../console/model";

/** The trace backend a payload came from; legacy servers imply MLflow. */
export function traceBackend(...sources: (Api | null | undefined)[]): string {
  for (const source of sources) {
    const id =
      source?.source_backend ??
      source?.analytics?.source_backend ??
      source?.topology?.engine ??
      source?.engine;
    if (typeof id === "string" && id) return id;
  }
  return "mlflow";
}

/**
 * Recovery guidance for `auth_required`. `keel tracing auth init` provisions
 * MLflow credentials only, so other backends get backend-specific text.
 */
export function authGuidance(
  backend: string,
  setupHint?: unknown,
): { note: string; command: string } {
  if (backend === "mlflow")
    return {
      note: "Set up the trace sign-in once on the trace host, then check again.",
      command:
        typeof setupHint === "string" && setupHint ? setupHint : AUTH_HINT,
    };
  const label = backendLabel(backend);
  const notes: Record<string, string> = {
    langfuse:
      "Langfuse rejected the reader. Check the Langfuse public and secret API keys Keel's reader uses, then refresh.",
    phoenix:
      "Phoenix rejected the reader. Check the Phoenix API key or disable auth on the loopback-only instance, then refresh.",
    otlp: "The OTLP service rejected the reader. Check the credentials or headers your collector requires, then refresh.",
  };
  return {
    note:
      notes[backend] ??
      `${label} rejected the reader. Check its credentials on the primary host, then refresh.`,
    command: STATUS_HINT,
  };
}

function AuthHelp({ backend, hint }: { backend: string; hint?: unknown }) {
  const { note, command } = authGuidance(backend, hint);
  return (
    <>
      <p className="hint">{note}</p>
      <details>
        <summary>Advanced</summary>
        <Command text={command} />
      </details>
    </>
  );
}

export interface TraceKpis {
  source: string | null;
  total: number;
  loops: number;
  loopPct: number | null;
  p50: number | null;
  p95: number | null;
  topTool: { tool: string; count: number } | null;
}

const num = (value: unknown): number | null =>
  typeof value === "number" && Number.isFinite(value) ? value : null;

/** Nearest-rank percentile over the sampled durations. */
function percentile(sorted: number[], p: number): number | null {
  if (!sorted.length) return null;
  const rank = Math.ceil((p / 100) * sorted.length);
  return sorted[Math.min(sorted.length - 1, Math.max(0, rank - 1))];
}

/** Most-failed tool across the rows' `failing_tools` maps. */
function topFailingTool(rows: Api[]): { tool: string; count: number } | null {
  const totals = new Map<string, number>();
  for (const row of rows) {
    const failures = row?.failing_tools;
    if (!failures || typeof failures !== "object") continue;
    for (const [tool, value] of Object.entries<unknown>(failures)) {
      const n = num(value);
      if (n) totals.set(tool, (totals.get(tool) ?? 0) + n);
    }
  }
  let best: { tool: string; count: number } | null = null;
  for (const [tool, count] of totals)
    if (
      !best ||
      count > best.count ||
      (count === best.count && tool < best.tool)
    )
      best = { tool, count };
  return best;
}

/**
 * Prefer the server's `analytics` block; an older backend that omits it
 * still gets counts, loop rate and p50/p95 from the listed trace rows.
 * `scoped` (a factory filter is active) ignores the fleet-wide analytics
 * and recomputes every figure from the filtered rows.
 */
export function traceKpis(result: Api, rows: Api[], scoped = false): TraceKpis {
  const fleet: Api = result?.analytics ?? {};
  const a: Api = scoped ? {} : fleet;
  const durations = rows
    .map((row) => num(row.duration_ms))
    .filter((ms): ms is number => ms != null)
    .sort((x, y) => x - y);
  const total = num(a.total_traces) ?? rows.length;
  const loops =
    num(a.loop_count) ??
    rows.filter(
      (row) => row.arize_loop_warning || row.loop_fingerprint?.detected,
    ).length;
  const rate = num(a.loop_rate);
  const loopPct = total
    ? (loops / total) * 100
    : rate != null
      ? rate * 100
      : null;
  const top = Array.isArray(a.top_failing_tools)
    ? a.top_failing_tools[0]
    : null;
  const topTool =
    top == null
      ? topFailingTool(rows)
      : Array.isArray(top)
        ? { tool: String(top[0]), count: Number(top[1] ?? 0) }
        : {
            tool: String(top.tool ?? top.name ?? "tool"),
            count: Number(top.count ?? top.failures ?? 0),
          };
  const source =
    fleet.source_backend ?? result?.source_backend ?? result?.backend ?? null;
  return {
    source: source ? String(source) : null,
    total,
    loops,
    loopPct,
    p50: num(a.p50_duration_ms) ?? percentile(durations, 50),
    p95: num(a.p95_duration_ms) ?? percentile(durations, 95),
    topTool,
  };
}

/** Minutes once a run is long enough to need them. */
const span = (ms: number | null) =>
  ms != null && ms >= 60_000 ? traceDuration(ms) : took(ms);

function TraceAnalytics({ kpis }: { kpis: TraceKpis }) {
  const loopTone = kpis.loops > 0 ? "warn" : "";
  return (
    <dl className="trace-kpis" aria-label="Trace analytics">
      <div>
        <dt>Source</dt>
        <dd>
          <Pill icon={kpis.source && <BrandMark id={kpis.source} size={14} />}>
            {kpis.source ? backendLabel(kpis.source) : "—"}
          </Pill>
        </dd>
      </div>
      <div>
        <dt>Traces</dt>
        <dd>{kpis.total.toLocaleString()}</dd>
      </div>
      <div className={loopTone}>
        <dt>
          <DomainIcon name="loop" />
          Loop rate
          <InfoTip
            label="Loop rate"
            text="Share of traces with a consecutive retry run or an alternating A ↔ B cycle."
          />
        </dt>
        <dd>
          {kpis.loopPct == null ? "—" : `${Math.round(kpis.loopPct)}%`}
          <span className="kpi-sub"> · {kpis.loops}</span>
        </dd>
      </div>
      <div>
        <dt>p50 / p95</dt>
        <dd>
          {span(kpis.p50)} / {span(kpis.p95)}
        </dd>
      </div>
      <div className={`kpi-tool ${kpis.topTool ? "bad" : ""}`}>
        <dt>Top failing tool</dt>
        <dd>
          {kpis.topTool ? (
            <>
              <span className="kpi-tool-name" title={kpis.topTool.tool}>
                {kpis.topTool.tool}
              </span>
              <span className="kpi-count">· {kpis.topTool.count}</span>
            </>
          ) : (
            "—"
          )}
        </dd>
      </div>
    </dl>
  );
}

/**
 * Honest pin reason: loops and retries first, `trace_failed` only on an
 * explicit error, otherwise a voluntary operator pin.
 */
export function pinReason(story: Api, row: Api): string {
  const steps: Api[] = Array.isArray(story?.steps) ? story.steps : [];
  if (story?.loop_fingerprint?.detected || story?.arize_loop_warning)
    return "trace_loop";
  const retries = Math.max(
    num(story?.max_consecutive_retries) ?? 0,
    num(row?.retry_count) ?? 0,
    ...steps.map((step) => num(step.retry_count) ?? 0),
  );
  if (retries >= 2) return "trace_retried";
  const failed =
    String(row?.state ?? story?.state ?? "").toUpperCase() === "ERROR" ||
    steps.some(
      (step) =>
        step.kind === "error" ||
        String(step.status ?? "").toLowerCase() === "error",
    );
  return failed ? "trace_failed" : "operator_pinned";
}

/** Bounded single-line label accepted by `retro.pin_trace` (max 128). */
const label = (value: unknown): string | null =>
  typeof value === "string" && value.trim() && value.length <= 128
    ? value
    : null;

/**
 * `retro.pin_trace` parameters. Its schema rejects unknown fields, so loop
 * tools and the source backend stay on the trace and are not sent.
 */
export function pinParams(story: Api, row: Api): Api {
  const params: Api = {
    trace_id: row.trace_id,
    reason: pinReason(story, row),
  };
  const harness = label(row.harness ?? story?.harness);
  const project = label(row.project ?? story?.project);
  const skill = label(story?.skill ?? row.skill);
  if (harness) params.harness = harness;
  if (project) params.project = project;
  if (skill) params.skill = skill;
  return params;
}

/** One-line loop title: alternating cycles vs consecutive retries. */
export function loopTitle(fp: Api): string {
  const tools: string[] = Array.isArray(fp.cycle_tools) ? fp.cycle_tools : [];
  const times = fp.repeated_count != null ? ` (${fp.repeated_count}×)` : "";
  if (fp.kind === "alternating_cycle")
    return `Alternating loop: ${tools.join(" ↔ ") || "steps"}${times}`;
  if (fp.kind === "consecutive_retry")
    return `Consecutive retry: ${tools[0] ?? "step"}${times}`;
  return `Loop: ${words(String(fp.kind ?? "detected"))}${times}`;
}

const hasLoop = (row: Api) =>
  Boolean(row?.arize_loop_warning || row?.loop_fingerprint?.detected);
const loopEvidence = (story: Api) => (hasLoop(story) ? story : {});

/** One status per run. A failure outranks the loop that led to it. */
export function traceStatus(row: Api): { tone: string; word: string } {
  const state = String(row?.state ?? "");
  if (/error|fail/i.test(state)) return { tone: "bad", word: "Failed" };
  if (hasLoop(row)) return { tone: "warn", word: "Retry loop" };
  if (/^(ok|success|succeeded|completed?)$/i.test(state))
    return { tone: "good", word: "Succeeded" };
  return { tone: "", word: "Status not reported" };
}

/** The newest run that needs a look, otherwise the newest run. */
export function defaultTrace(rows: Api[]): string | null {
  const newest = [...rows].sort(
    (a, b) => (num(b.timestamp_ms) ?? 0) - (num(a.timestamp_ms) ?? 0),
  );
  const flagged = newest.find((row) =>
    ["bad", "warn"].includes(traceStatus(row).tone),
  );
  return (flagged ?? newest[0])?.trace_id ?? null;
}

export function ago(ms: number, now = Date.now()): string {
  const minutes = Math.floor(Math.max(0, now - ms) / 60_000);
  if (minutes < 1) return "just now";
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} h ago`;
  return plural(Math.floor(hours / 24), "day") + " ago";
}

function TraceRow({
  row,
  pressed,
  onClick,
}: {
  row: Api;
  pressed: boolean;
  onClick: () => void;
}) {
  const { tone, word } = traceStatus(row);
  const duration = num(row.duration_ms);
  const started = num(row.timestamp_ms);
  const harness = row.harness ? harnessName(row.harness) : null;
  return (
    <button
      type="button"
      className="row trace-row"
      aria-pressed={pressed}
      onClick={onClick}
    >
      <StatusIcon tone={tone} label={word} />
      <span className="trace-row-title">
        {row.summary_title ?? row.trace_id}
      </span>
      <span className="trace-row-facts">
        {hasLoop(row) && <DomainIcon name="loop" className="warn" />}
        <span>{duration == null ? "–" : traceDuration(duration)}</span>
        {started != null && (
          <time
            dateTime={new Date(started).toISOString()}
            title={new Date(started).toLocaleString()}
          >
            {ago(started)}
          </time>
        )}
      </span>
      {harness && (
        <span
          className="harness-icon"
          role="img"
          aria-label={harness}
          title={harness}
        >
          <BrandMark id={row.harness} size={14} tone="ink" />
        </span>
      )}
    </button>
  );
}

/** The pipeline in four shapes: agent, filter, store, timeline. */
const PipelineSketch = () => (
  <svg className="pipeline-sketch" viewBox="0 0 264 56" aria-hidden="true">
    <path className="sketch-link" d="M48 28H76M124 28H152M188 28H216" />
    <rect x="4" y="10" width="44" height="36" rx="8" />
    <path d="M16 23L22 28L16 33M27 33H36" />
    <path d="M100 8L121 15V28C121 38 112 45 100 49C88 45 79 38 79 28V15Z" />
    <path className="sketch-accent" d="M92 28L98 34L109 22" />
    <path d="M154 16V40A16 6 0 0 0 186 40V16" />
    <ellipse cx="170" cy="16" rx="16" ry="6" />
    <path d="M154 28A16 6 0 0 0 186 28" />
    <rect x="218" y="10" width="44" height="36" rx="8" />
    <path className="sketch-accent" d="M226 20H238M234 28H250M244 36H254" />
  </svg>
);

/** Why there is no trace to read, and the one thing to do about it. */
function TraceNotice({
  status,
  backend,
  hint,
  onSetup,
  onAuthInit,
  onRetry,
}: {
  status: string;
  backend: string;
  hint?: unknown;
  onSetup?: () => void;
  onAuthInit?: () => void;
  onRetry: () => void;
}) {
  const [title, why] = traceWords[status] ?? traceWords.unavailable;
  const setup = status === "unconfigured";
  return (
    <div className="trace-empty">
      {setup && <PipelineSketch />}
      <h3>{title}</h3>
      <p>{why}</p>
      {setup
        ? onSetup && (
            <button type="button" className="primary" onClick={onSetup}>
              <DomainIcon name="trace" />
              Set up tracing
            </button>
          )
        : status !== "auth_required" && (
            <button type="button" onClick={onRetry}>
              <DomainIcon name="sync" />
              Check again
            </button>
          )}
      {status === "auth_required" && (
        <>
          <AuthHelp backend={backend} hint={hint} />
          <div className="trace-actions">
            {backend === "mlflow" && onAuthInit && (
              <button type="button" className="primary" onClick={onAuthInit}>
                <DomainIcon name="lock" />
                Set up trace sign-in
              </button>
            )}
            <button type="button" onClick={onRetry}>
              <DomainIcon name="sync" />
              Check again
            </button>
          </div>
        </>
      )}
    </div>
  );
}

function Story({
  story,
  row,
  backend,
  onPin,
  onRetry,
}: {
  story: Api;
  row: Api;
  backend: string;
  onRetry: () => void;
  onPin?: (params: Api) => void;
}) {
  if (story.status !== "ok")
    return (
      <TraceNotice
        status={story.status}
        backend={traceBackend(story, { source_backend: backend })}
        hint={story.setup_hint}
        onRetry={onRetry}
      />
    );
  const steps: Api[] = story.steps ?? [];
  const fp: Api | null = story.loop_fingerprint?.detected
    ? story.loop_fingerprint
    : null;
  const pin = () => onPin?.(pinParams(story, row));
  const { tone, word } = traceStatus({ ...row, ...loopEvidence(story) });
  const title = row.summary_title ?? row.trace_id;
  const meta: [string, string | null | undefined, ReactNode?][] = [
    [
      "Agent",
      row.harness ? harnessName(row.harness) : null,
      <BrandMark id={row.harness ?? ""} size={14} className="inline-icon" />,
    ],
    [
      "Project",
      row.project,
      <DomainIcon name="repo" className="inline-icon" />,
    ],
    ["Model", row.model],
  ];
  return (
    <div className="trace-detail" key={row.trace_id}>
      <header className="trace-detail-head">
        <StatusIcon tone={tone} label={word} />
        <h3>{title}</h3>
        <Ext url={story.mlflow_link} />
        {onPin && (
          <button type="button" onClick={pin}>
            <DomainIcon name="pin" />
            Pin to Eval
          </button>
        )}
      </header>
      {story.headline && story.headline !== title && <p>{story.headline}</p>}
      <p className="trace-meta">
        {meta
          .filter(([, value]) => value)
          .map(([name, value, icon]) => (
            <span key={name} title={name}>
              {icon}
              {value}
            </span>
          ))}
        <SecretsHidden />
      </p>
      {fp && (
        <Banner tone="warn" icon="loop" title={loopTitle(fp)}>
          {fp.detail ??
            "The agent cycled between the same steps instead of changing approach."}
        </Banner>
      )}
      {!fp && story.arize_loop_warning && (
        <Banner tone="warn" icon="loop" title="Retry loop">
          {`${story.max_consecutive_retries} retries in a row. The agent repeated a failing step instead of changing approach.`}
        </Banner>
      )}
      <TraceTimeline
        key={row.trace_id}
        steps={steps}
        duration={row.duration_ms ?? story.duration_ms ?? 0}
        traceStart={story.timestamp_ms ?? row.timestamp_ms}
        slowest={story.slowest_step_id}
      />
    </div>
  );
}

function TraceStory({ c }: { c: Console }) {
  const result = c.e.traces ?? { status: "pending" };
  const rows: Api[] = (result.traces ?? []).filter((row: Api) =>
    inFactory(c.e, c.factory, row),
  );
  const [selected, setSelected] = useState<string | null>(null);
  const [story, setStory] = useState<Api | null>(null);
  const focus = c.traceFocus;
  useEffect(() => {
    if (focus?.id) setSelected(focus.id);
  }, [focus?.id, focus?.seq]);
  // Open on the run most worth reading, and keep the reader's choice while it
  // is still listed. A jump keeps its trace even when the page omits it.
  const listed = rows.map(({ trace_id }) => trace_id).join("\n");
  useEffect(() => {
    setSelected((current) =>
      current && (current === focus?.id || listed.split("\n").includes(current))
        ? current
        : defaultTrace(rows),
    );
  }, [listed, focus?.id]);
  // A jump from Method may name a trace outside the listed page.
  const row =
    rows.find((entry) => entry.trace_id === selected) ??
    (selected && focus?.id === selected
      ? { trace_id: selected, summary_title: selected }
      : undefined);
  const kpis = traceKpis(result, rows, Boolean(c.factory));
  const backend = traceBackend(
    result,
    c.e.tracing,
    c.e.shell?.topology?.tracing,
  );
  useEffect(() => {
    if (!selected) return;
    const controller = new AbortController();
    setStory(null);
    getJson(`/api/traces/${encodeURIComponent(selected)}`, {
      signal: controller.signal,
    })
      .then(setStory)
      .catch(
        () => !controller.signal.aborted && setStory({ status: "unavailable" }),
      );
    return () => controller.abort();
  }, [selected]);
  const loading = !c.e.traces;
  const retry = () => c.refresh(true);
  return (
    <article className="sheet story-sheet" aria-labelledby="story-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <h2 id="story-title">Run timeline</h2>
          <InfoTip
            label="Run timeline"
            text="Select a run to see its prompts, model calls, tools and retries in order. Previously called the trace story."
          />
        </span>
        <span className="hint" role="status">
          {loading
            ? "Checking traces…"
            : result.status === "ok"
              ? plural(rows.length, "trace")
              : ({
                  unconfigured: "Not set up",
                  auth_required: "Sign-in needed",
                }[String(result.status)] ?? "Unavailable")}
        </span>
        {result.canary && (
          <span role="status" className="hint">
            Canary {result.canary.state}
            {result.canary.unconfirmed && " · delivery unconfirmed"}
            {result.canary.reason &&
              ` (${result.canary.reason.replaceAll("_", " ")})`}
          </span>
        )}
        <Ext url={result.mlflow_ui_url} />
      </header>
      {result.status === "ok" && kpis.total > 0 && (
        <TraceAnalytics kpis={kpis} />
      )}
      <div className="story">
        <div className="trace-list scroll" hidden={!rows.length}>
          {rows.map((entry) => (
            <TraceRow
              key={entry.trace_id}
              row={entry}
              pressed={entry.trace_id === selected}
              onClick={() => setSelected(entry.trace_id)}
            />
          ))}
        </div>
        <div className="trace-story scroll">
          {row ? (
            story ? (
              <Story
                story={story}
                row={row}
                backend={backend}
                onPin={(params) => c.plan("retro.pin_trace", params)}
                onRetry={retry}
              />
            ) : (
              <span className="hint">Reading trace…</span>
            )
          ) : loading ? (
            <span className="hint">Checking traces…</span>
          ) : result.status !== "ok" ? (
            <TraceNotice
              status={result.status}
              backend={backend}
              hint={result.setup_hint}
              onSetup={c.openSetupHub && (() => c.openSetupHub?.("tracing"))}
              onAuthInit={
                c.e.session?.interactive === true
                  ? () =>
                      c.plan("tracing.auth_init", {
                        username: "keel-reader",
                        provision: true,
                      })
                  : undefined
              }
              onRetry={retry}
            />
          ) : c.factory ? (
            <div className="trace-empty">
              <h3>No runs from this factory yet</h3>
              <p>Runs from your other factories are still there.</p>
              <button type="button" onClick={() => c.setFactory("")}>
                Show all factories
              </button>
            </div>
          ) : (
            <div className="trace-empty">
              <PipelineSketch />
              <h3>No runs recorded yet</h3>
              {c.e.shell?.topology?.tracing ? (
                <>
                  <p>
                    Your next agent run will appear here. Send a test trace to
                    check that the pipeline works.
                  </p>
                  <RunAction
                    label="Send test trace"
                    action="tracing.canary"
                    command="keel tracing canary --config fleet.yaml"
                  />
                </>
              ) : (
                <p>Your next agent run will appear here.</p>
              )}
            </div>
          )}
        </div>
      </div>
    </article>
  );
}

/** One plain verdict for the whole pipeline. */
function conduitHealth(
  tracing: Api | null,
  { sources, hops, branches, report }: ReturnType<typeof conduitModel>,
): { tone: string; text: string } {
  if (!tracing) return { tone: "", text: "Checking…" };
  if (tracing.status === "unconfigured")
    return { tone: "", text: "Not set up" };
  if (!report) return { tone: "bad", text: "Couldn't check the pipeline" };
  const parts = [...sources, ...hops, ...branches].filter(
    ({ tone }) => tone === "warn" || tone === "bad",
  );
  if (parts.length)
    return {
      tone: parts.some(({ tone }) => tone === "bad") ? "bad" : "warn",
      text: `${plural(parts.length, "part")} need${parts.length === 1 ? "s" : ""} attention`,
    };
  return report.healthy === false
    ? { tone: "warn", text: "Needs attention" }
    : { tone: "good", text: "Working" };
}

interface DiagramMark {
  id: string;
  node: Element;
  x: number;
  y: number;
}

/**
 * Where brand marks go on the pipeline cards. The diagram engine draws plain
 * DOM, so React renders each mark into the card it belongs to. Agents and the
 * store use the free corner beside the title; remote access uses the corner
 * beside its "Tailscale" caption. Compact tray chips have no room for one.
 */
function diagramMarks(
  root: Element,
  { sources, hops, branches }: ReturnType<typeof conduitModel>,
  backend: string,
): DiagramMark[] {
  const cards = [...root.querySelectorAll(".hop")].filter((card) =>
    card.querySelector(".node-status"),
  );
  return [...sources, ...hops, ...branches].flatMap((entry) => {
    const brand = entry.id.startsWith("harness:")
      ? entry.id.slice("harness:".length)
      : ({ store: backend, manifold: "tailscale" }[entry.id] ?? "");
    const node = cards.find(
      (card) =>
        card.getAttribute("aria-label") === `${entry.title}. ${entry.sub}`,
    );
    // The title already names an unknown part, so a monogram adds nothing.
    return node && hasBrandMark(brand)
      ? [{ id: brand, node, x: 92, y: entry.id === "manifold" ? 44 : 7 }]
      : [];
  });
}

export function FlowsView() {
  const c = useConsole();
  const model = useMemo(() => conduitModel(c.e), [c.e]);
  const health = conduitHealth(c.e.tracing, model);
  const { sources, hops, branches } = model;
  const [marks, setMarks] = useState<DiagramMark[]>([]);
  const store = model.topology ? String(model.topology.engine ?? "mlflow") : "";
  return (
    <section
      id="flows"
      className="view view-flows"
      aria-label="Tracing"
      hidden={c.view !== "flows"}
    >
      <article className="sheet conduit-sheet" aria-labelledby="conduit-title">
        <header className="sheet-head">
          <span className="title-with-tip">
            <h2 id="conduit-title">Trace pipeline</h2>
            <InfoTip
              label="Trace pipeline"
              text="Follow a trace from your agents to the trace viewer. Select a part for details. Previously called the trace conduit."
            />
          </span>
          {/* The story panel already offers setup when it has no traces. */}
          {(c.e.tracing?.status === "unconfigured" ||
            (c.e.shell && !c.e.shell.topology?.tracing)) &&
            c.e.traces?.status !== "unconfigured" &&
            c.openSetupHub && (
              <button
                type="button"
                className="primary"
                onClick={() => c.openSetupHub?.("tracing")}
              >
                <DomainIcon name="trace" />
                Set up tracing
              </button>
            )}
          <span className="conduit-health" role="status">
            <StatusIcon tone={health.tone} />
            {health.text}
          </span>
        </header>
        <Mount
          className="dia-frame conduit-frame"
          build={() => {
            if (!c.e.shell) return null;
            const diagram = conduitDiagram({ sources, hops, branches }, (id) =>
              openTrace(c, id),
            );
            setMarks(diagramMarks(diagram.root, model, store));
            return diagram;
          }}
          deps={[
            JSON.stringify([sources, hops, branches, store]),
            Boolean(c.e.shell),
          ]}
        />
        {marks.map(({ id, node, x, y }) =>
          createPortal(
            <g transform={`translate(${x} ${y})`}>
              <BrandMark id={id} size={14} tone="ink" />
            </g>,
            node,
            id,
          ),
        )}
      </article>
      <TraceStory c={c} />
    </section>
  );
}
