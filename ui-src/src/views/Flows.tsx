// Workspace 2: trace conduit, trace story, L2 sessions and the memory funnel.
import { useEffect, useMemo, useState } from "react";
import { getJson } from "../api";
import { mib, plural, stamp, took } from "../format";
import { harnessName, projectionLabels } from "../vocab";
import {
  conduitModel,
  inFactory,
  L0_BUDGET_LINES,
  tracingState,
  type Api,
} from "../console/model";
import { openSession, openTrace } from "../console/inspectors";
import { useConsole, type Console } from "../console/store";
import {
  Banner,
  BarGauge,
  Bullets,
  Command,
  Ext,
  GaugeRow,
  ListRow,
  Mount,
  Pill,
  SegBar,
  Tags,
  Values,
} from "../components/kit";
import { conduitDiagram, pyramidDiagram } from "../stage/stageEngine";

const traceWords: Record<string, [string, string]> = {
  auth_required: [
    "Trace sign-in required",
    "Initialize trace authentication on the host, then refresh.",
  ],
  unconfigured: [
    "No trace store declared",
    "Declare topology.tracing in fleet.yaml, then refresh.",
  ],
  unavailable: [
    "MLflow did not answer",
    "The trace service did not reply inside the probe deadline. Check the tracing pipeline, then refresh.",
  ],
};
const stepKinds: Record<string, string> = {
  prompt: "Prompt",
  llm: "LLM",
  tool: "Tool",
  retry_loop: "Retry loop",
  error: "Error",
  answer: "Answer",
};
const AUTH_HINT =
  "keel tracing auth init --config <fleet.yaml> --provision --apply";

function Story({ story, row }: { story: Api; row: Api }) {
  if (story.status !== "ok") {
    const [title, why] = traceWords[story.status] ?? traceWords.unavailable;
    return (
      <>
        <Banner tone="warn" title={title}>
          {why}
        </Banner>
        {story.status === "auth_required" && (
          <Command text={story.setup_hint || AUTH_HINT} />
        )}
      </>
    );
  }
  const steps: Api[] = story.steps ?? [];
  return (
    <>
      <Banner
        tone={story.arize_loop_warning ? "warn" : "good"}
        title={story.headline}
      />
      <Tags>
        <Pill>{row.summary_title}</Pill>
        <Pill>{took(row.duration_ms)}</Pill>
        <Pill>{row.project ?? "Project unreported"}</Pill>
        <Pill>{row.harness ?? "Harness unreported"}</Pill>
        <Pill>{row.model ?? "Model unreported"}</Pill>
        <Pill>{plural(steps.length, "step")}</Pill>
        <Pill tone="good">[REDACTED]</Pill>
        <Ext url={story.mlflow_link} />
      </Tags>
      {story.arize_loop_warning && (
        <Banner tone="bad" title="Arize retry-loop warning">
          {`${story.max_consecutive_retries} consecutive retries. The agent repeated a failing step instead of changing approach.`}
        </Banner>
      )}
      <ol className="steps">
        {steps.map((step) => {
          const slow = step.step_id === story.slowest_step_id;
          return (
            <li
              key={step.step_id}
              className={`step k-${step.kind} ${slow ? "is-slow" : ""}`}
            >
              <span className="step-kind">
                {stepKinds[step.kind] ?? step.kind}
              </span>
              <span className="step-label">{step.label}</span>
              <span className="mono">
                {took(step.duration_ms)} · {step.pct_of_total}%
              </span>
              <BarGauge
                ratio={step.pct_of_total / 100}
                tone={
                  step.kind === "error"
                    ? "bad"
                    : slow || step.kind === "retry_loop"
                      ? "warn"
                      : ""
                }
                label={`${step.label}: ${step.pct_of_total}% of the trace`}
              />
              {(slow || step.retry_count > 0 || step.status !== "ok") && (
                <Tags>
                  {slow && <Pill tone="warn">Slowest step</Pill>}
                  {step.retry_count > 0 && (
                    <Pill tone="warn">{step.retry_count} retries</Pill>
                  )}
                  {step.status !== "ok" && (
                    <Pill tone="bad">{step.status}</Pill>
                  )}
                </Tags>
              )}
              {step.preview && <p className="hint mono">{step.preview}</p>}
            </li>
          );
        })}
      </ol>
      {!steps.length && (
        <p className="hint">
          This trace has no prompt, model, tool or answer spans.
        </p>
      )}
    </>
  );
}

function TraceStory({ c }: { c: Console }) {
  const result = c.e.traces ?? { status: "pending" };
  const rows: Api[] = (result.traces ?? []).filter((row: Api) =>
    inFactory(c.e, c.factory, row),
  );
  const [selected, setSelected] = useState<string | null>(null);
  const [story, setStory] = useState<Api | null>(null);
  const row = rows.find((entry) => entry.trace_id === selected);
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
  const [title, why] = traceWords[result.status] ?? [
    "Trace stories",
    loading
      ? "Checking traces…"
      : rows.length
        ? "Select a trace to read it as a story of steps."
        : c.factory
          ? "No factory-scoped traces were returned. Select All Factories for the fleet trace list."
          : "MLflow has no traces yet.",
  ];
  return (
    <article className="sheet story-sheet" aria-labelledby="story-title">
      <header className="sheet-head">
        <h2 id="story-title">Trace story</h2>
        <p className="hint mono" role="status">
          {loading
            ? "Checking traces…"
            : result.status === "ok"
              ? plural(rows.length, "trace")
              : (traceWords[result.status]?.[0] ?? "Traces unavailable")}
        </p>
        <Ext url={result.mlflow_ui_url} />
      </header>
      <div className="story">
        <div className="trace-list scroll" hidden={!rows.length}>
          {rows.map((entry) => (
            <ListRow
              key={entry.trace_id}
              title={entry.summary_title}
              tag={`${entry.duration_ms ?? "–"} ms`}
              pressed={entry.trace_id === selected}
              onClick={() => setSelected(entry.trace_id)}
              sub={[
                `Project: ${entry.project ?? "Unreported"}`,
                `Harness: ${entry.harness ?? "Unreported"}`,
                `Model: ${entry.model ?? "Unreported"}`,
                plural(entry.span_count ?? 0, "span"),
                plural(entry.tool_calls ?? 0, "tool call"),
                entry.state,
              ]
                .filter(Boolean)
                .join(" · ")}
            >
              {entry.arize_loop_warning && <Pill tone="warn">Retry loop</Pill>}
            </ListRow>
          ))}
        </div>
        <div className="trace-story scroll">
          {row ? (
            story ? (
              <Story story={story} row={row} />
            ) : (
              <p className="hint">Reading the trace…</p>
            )
          ) : (
            <>
              <Banner
                tone={result.status === "ok" || loading ? "" : "warn"}
                title={title}
              >
                {why}
              </Banner>
              {result.status === "auth_required" && (
                <Command text={result.setup_hint || AUTH_HINT} />
              )}
            </>
          )}
        </div>
      </div>
    </article>
  );
}

export function BloatRow({ session, host }: { session: Api; host?: string }) {
  return (
    <div className="slug" title={session.project_slug}>
      <Pill tone={session.bloat_level === "red" ? "bad" : "warn"}>
        {mib(session.size_bytes)}
      </Pill>
      {session.is_coordinator && <Pill>Coordinator</Pill>}
      <span>
        {host ? `${host} · ` : ""}
        {String(session.project_slug).replace(/^-(Users|home)-[^-]+-+/, "")}
      </span>
    </div>
  );
}

function instructionRows(method: Api | null) {
  if (!method) return [];
  const rows: { key: string; name: string; lines: number; row: Api }[] = (
    method.instructions ?? []
  )
    .filter((row: Api) => row.present)
    .map((row: Api) => ({
      key: `${row.harness}:${row.template}`,
      name: `${harnessName(row.harness)} · ${row.template}`,
      lines: row.lines,
      row,
    }));
  if (method.core)
    rows.unshift({
      key: "core",
      name: "Shared source · core.md",
      lines: method.core.lines,
      row: { ...method.core, path: "core.md" },
    });
  return rows;
}

function sessionCoverage(sessions: Api | null) {
  return ["claude", "codex", "antigravity"].map((name) => ({
    name,
    label: harnessName(name),
    count: (sessions?.by_harness?.[name]?.count ?? null) as number | null,
    newest: (sessions?.by_harness?.[name]?.newest_utc ?? null) as string | null,
  }));
}

function openInstruction(c: Console, name: string, row: Api) {
  const over = row.lines > L0_BUDGET_LINES;
  c.open("L0 hot instructions", name, () => (
    <>
      <Tags>
        <Pill tone={over ? "warn" : "good"}>
          {over
            ? `${row.lines - L0_BUDGET_LINES} lines over budget`
            : "Within budget"}
        </Pill>
        {row.sync_status && (
          <Pill tone={row.sync_status === "drifted" ? "warn" : ""}>
            {projectionLabels[row.sync_status] ?? row.sync_status}
          </Pill>
        )}
      </Tags>
      <Values
        rows={[
          ["Path", row.path],
          ["Lines", `${row.lines} of ${L0_BUDGET_LINES} budget`],
          ["Bytes", row.bytes?.toLocaleString()],
          [
            "Managed markers",
            row.has_managed_markers == null
              ? null
              : row.has_managed_markers
                ? "Found"
                : "Absent",
          ],
        ]}
      />
      {row.headings?.length > 0 && (
        <>
          <h3>Outline</h3>
          <Bullets items={row.headings} />
        </>
      )}
      <h3>Check from the CLI</h3>
      <Command text="keel backpass hygiene --config fleet.yaml" />
    </>
  ));
}

function openVault(c: Console, name: string) {
  c.open("L2 session vault", harnessName(name), (c) => {
    const coverage = sessionCoverage(c.e.sessions).find(
      (entry) => entry.name === name,
    );
    const recent: Api[] = (c.e.sessions?.recent ?? []).filter(
      (session: Api) => session.harness === name,
    );
    return (
      <>
        <Tags>
          <Pill tone="good">[REDACTED]</Pill>
          <Pill>
            {coverage?.count == null
              ? "Count unavailable"
              : plural(coverage.count, "session")}
          </Pill>
        </Tags>
        <Values rows={[["Newest session (UTC)", coverage?.newest]]} />
        {!c.e.sessions && <p className="hint">{c.sessionsNote}</p>}
        {recent.map((session) => (
          <article key={session.session_id} className="card">
            <h4>{session.session_id}</h4>
            <p className="hint">
              {plural(session.turn_count, "turn")} ·{" "}
              {session.updated_utc ?? "time unknown"}
            </p>
            <p className="hint">{session.preview}</p>
            <button
              type="button"
              onClick={() => openSession(c, session.session_id)}
            >
              Open redacted turns
            </button>
          </article>
        ))}
        <h3>Search from the CLI</h3>
        <Command text={`keel sessions list --harness ${name}`} />
      </>
    );
  });
}

function openTier(c: Console, tier: string) {
  if (tier === "l2") return openVault(c, "claude");
  const title =
    tier === "l0" ? "L0 hot instructions" : "L1 skills and backpass";
  c.open("Memory funnel", title, (c) => {
    const hygiene = c.e.advise?.backpass_hygiene;
    const method = c.e.advise?.method_and_skills;
    const check = (
      <>
        <h3>Check from the CLI</h3>
        <Command text="keel backpass hygiene --config fleet.yaml" />
      </>
    );
    if (tier === "l0")
      return (
        <>
          <p className="hint">
            Instruction files load into every session. Each one has a{" "}
            {L0_BUDGET_LINES}-line budget.
          </p>
          <Values
            rows={instructionRows(c.e.method).map(({ name, lines }) => [
              name,
              `${lines} lines`,
            ])}
          />
          {hygiene && (
            <Values
              rows={[
                ["Oversized files", hygiene.oversized_instructions],
                ["L0 candidates", hygiene.l0_candidates],
              ]}
            />
          )}
          {check}
        </>
      );
    const review: string[] = method?.review_needed_skills ?? [];
    return (
      <>
        <p className="hint">
          Skills load on demand. Backpass telemetry marks the ones that cause
          friction or go unused.
        </p>
        {method && (
          <Values
            rows={[
              ["Active", method.active_skill_count],
              ["Review needed", method.review_needed_skill_count],
              ["Dormant", method.dormant_skill_count],
              ["Unobserved", method.unobserved_skill_count],
            ]}
          />
        )}
        {hygiene && (
          <Values
            rows={[
              ["High-friction skills", hygiene.high_friction_skills],
              ["Dormant skills", hygiene.dormant_skills],
            ]}
          />
        )}
        {review.length > 0 && (
          <Tags>
            {review.map((name) => (
              <Pill key={name} tone="warn">
                {name}
              </Pill>
            ))}
          </Tags>
        )}
        <button type="button" onClick={() => c.show("method")}>
          Open the skill heatmap
        </button>
        {check}
      </>
    );
  });
}

function MemoryFunnel({ c }: { c: Console }) {
  const method = c.e.method;
  const hygiene = c.e.advise?.backpass_hygiene;
  const rows = instructionRows(method);
  const over = rows.filter(({ lines }) => lines > L0_BUDGET_LINES).length;
  const skills: Api[] = method?.skills ?? [];
  const tally = (state: string) =>
    skills.filter((skill) => skill.health_status === state).length;
  const coverage = sessionCoverage(c.e.sessions);
  const total: number | undefined = c.e.sessions?.total_sessions;
  const scale = L0_BUDGET_LINES * 2;
  const parts = [
    ["active", "Active", "good"],
    ["dormant", "Dormant", "quiet"],
    ["review_needed", "High-friction", "warn"],
    ["unobserved", "Unobserved", "cool"],
  ].map(([state, label, tone]) => ({
    tone,
    weight: tally(state),
    label: `${label} · ${tally(state)}`,
  }));
  const friction = skills.reduce((sum, s) => sum + s.friction_count, 0);
  const calls = skills.reduce((sum, s) => sum + s.invocations_total, 0);
  const most = Math.max(1, ...coverage.map(({ count }) => count ?? 0));
  const tiers = [
    {
      id: "l0",
      name: "L0",
      note: method ? String(rows.length) : "…",
      tone: over ? "warn" : "",
      label: `L0 hot instructions, ${plural(over, "file")} over budget`,
    },
    {
      id: "l1",
      name: "L1",
      note: method ? String(skills.length) : "…",
      label: `L1 skills, ${skills.length} installed`,
    },
    {
      id: "l2",
      name: "L2",
      note: total != null ? total.toLocaleString() : "–",
      label: "L2 verbatim session vault",
    },
  ];
  return (
    <article className="sheet memory-sheet" aria-labelledby="memory-title">
      <header className="sheet-head">
        <h2 id="memory-title">Memory and backpass funnel</h2>
        <p className="hint mono" role="status">
          {!method
            ? "Collecting evidence…"
            : `${plural(rows.length, "instruction file")} · ${plural(skills.length, "skill")} · ${total != null ? plural(total, "session") : "session vault not reported"}`}
        </p>
      </header>
      <div className="memory">
        <Mount
          build={() => pyramidDiagram(tiers, (id) => openTier(c, id))}
          deps={[JSON.stringify(tiers)]}
        />
        <section className="tier-col" aria-labelledby="l0-title">
          <h3 id="l0-title">
            <span className="tier-tag">L0</span> Hot instructions
          </h3>
          <div className="tier-body">
            {rows.map(({ key, name, lines, row }) => (
              <GaugeRow
                key={key}
                label={name}
                value={`${lines} / ${L0_BUDGET_LINES} ln`}
                gauge={{
                  ratio: lines / scale,
                  tone:
                    lines >= scale
                      ? "bad"
                      : lines > L0_BUDGET_LINES
                        ? "warn"
                        : "",
                  mark: 0.5,
                }}
                onClick={() => openInstruction(c, name, row)}
              />
            ))}
            {rows.length > 0 && hygiene && (
              <p className="hint mono">
                {plural(hygiene.oversized_instructions, "oversized file")} ·{" "}
                {plural(hygiene.l0_candidates, "L0 candidate")}
              </p>
            )}
            {!rows.length && (
              <p className="hint">
                {method
                  ? "No installed instruction files found."
                  : "Waiting for method metadata…"}
              </p>
            )}
          </div>
        </section>
        <section className="tier-col" aria-labelledby="l1-title">
          <h3 id="l1-title">
            <span className="tier-tag">L1</span> Skills and backpass
          </h3>
          <div className="tier-body">
            {skills.length ? (
              <>
                <SegBar
                  segments={parts}
                  label="Skills by health"
                  onPick={() => c.show("method")}
                />
                <div className="legend-row">
                  {parts.map(({ tone, label }) => (
                    <span key={label}>
                      <i className={`swatch ${tone}`} />
                      {label}
                    </span>
                  ))}
                </div>
                <GaugeRow
                  label="Tool-loop friction"
                  value={
                    calls
                      ? `${friction} per ${calls.toLocaleString()} calls`
                      : "No sampled invocations"
                  }
                  gauge={{
                    ratio: calls ? friction / calls : 0,
                    tone: friction ? "warn" : "",
                  }}
                  onClick={() => openTier(c, "l1")}
                />
                {hygiene && (
                  <p className="hint mono">
                    Backpass ·{" "}
                    {plural(
                      hygiene.high_friction_skills,
                      "high-friction skill",
                    )}{" "}
                    · {plural(hygiene.dormant_skills, "dormant skill")}
                  </p>
                )}
              </>
            ) : (
              <p className="hint">
                {method
                  ? "No installed skills found."
                  : "Waiting for method metadata…"}
              </p>
            )}
          </div>
        </section>
        <section className="tier-col" aria-labelledby="l2-title">
          <h3 id="l2-title">
            <span className="tier-tag">L2</span> Verbatim session vault
          </h3>
          <div className="tier-body">
            {coverage.map(({ name, label, count, newest }) => (
              <GaugeRow
                key={name}
                label={label}
                value={
                  count == null
                    ? "–"
                    : `${plural(count, "session")}${newest ? ` · ${newest.slice(0, 10)}` : ""}`
                }
                gauge={{
                  ratio: (count ?? 0) / most,
                  tone: count ? "good" : "",
                }}
                onClick={() => openVault(c, name)}
              />
            ))}
            <Tags>
              <Pill tone="good">[REDACTED]</Pill>
              <span className="hint">
                {c.e.sessions
                  ? "Bounded, redacted previews only"
                  : c.sessionsNote}
              </span>
            </Tags>
          </div>
        </section>
      </div>
    </article>
  );
}

export function FlowsView() {
  const c = useConsole();
  const model = useMemo(() => conduitModel(c.e), [c.e]);
  const [label, , note] = tracingState(c.e.tracing);
  const health = model.report?.collector.health;
  const recent: Api[] = c.e.sessions?.recent ?? [];
  const bloated: [Api, string][] = (c.e.mates?.hosts ?? [])
    .flatMap((mate: Api) =>
      mate.bloated_sessions.map((session: Api) => [session, mate.host]),
    )
    .sort(
      (a: [Api, string], b: [Api, string]) => b[0].size_bytes - a[0].size_bytes,
    );
  const { sources, hops, branches } = model;
  return (
    <section
      id="flows"
      className="view view-flows"
      aria-label="Flows"
      hidden={c.view !== "flows"}
    >
      <article className="sheet conduit-sheet" aria-labelledby="conduit-title">
        <header className="sheet-head">
          <h2 id="conduit-title">Trace conduit</h2>
          <p className="hint mono" role="status">
            {health?.accepted_batches != null
              ? `${label} · accepted ${health.accepted_batches} · delivered ${health.delivered_batches ?? "–"} · dropped ${health.dropped_batches ?? "–"}`
              : `${label} · ${note}`}
          </p>
        </header>
        <Mount
          build={() =>
            c.e.shell
              ? conduitDiagram({ sources, hops, branches }, (id) =>
                  openTrace(c, id),
                )
              : null
          }
          deps={[JSON.stringify([sources, hops, branches]), Boolean(c.e.shell)]}
        />
      </article>
      <TraceStory c={c} />
      <article className="sheet sess-sheet" aria-labelledby="sess-title">
        <header className="sheet-head">
          <h2 id="sess-title">Recent and bloated L2 sessions</h2>
          <button type="button" onClick={c.openPalette}>
            Search all sessions (⌘K)
          </button>
        </header>
        <div className="sess scroll">
          <div>
            <h3>Recent</h3>
            {recent.map((session) => (
              <ListRow
                key={session.session_id}
                title={`${harnessName(session.harness)} · ${plural(session.turn_count, "turn")}`}
                tag={stamp(session.updated_utc)}
                sub={session.preview || session.session_id}
                onClick={() => openSession(c, session.session_id)}
              />
            ))}
            {!c.e.sessions && <ListRow title={c.sessionsNote} />}
          </div>
          <div>
            <h3>Bloated · {bloated.length}</h3>
            {bloated.slice(0, 12).map(([session, host], index) => (
              <BloatRow key={index} session={session} host={host} />
            ))}
            {!bloated.length && (
              <ListRow
                title={
                  c.e.mates
                    ? "No session is over 1 MiB."
                    : "Waiting for the coordinator probe…"
                }
              />
            )}
          </div>
        </div>
      </article>
      <MemoryFunnel c={c} />
    </section>
  );
}
