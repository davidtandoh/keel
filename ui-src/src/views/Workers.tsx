// Workspace 6: orchestration pipeline and the live workers table. The split
// worker dock is mounted by the app shell, so pinned panes persist across views.
import { useMemo, useState } from "react";
import { plural, shellWord, words } from "../format";
import { harnessName } from "../vocab";
import {
  LIFECYCLE_LABELS,
  LIFECYCLE_STATES,
  glassHandoff,
  isWorker,
  serverMode,
  workerKey,
  workerLifecycle,
  workerState,
  type LifecycleState,
  type Worker,
} from "../model";
import { loopStage } from "../visual-model";
import { inFactory, repoPath, type Api } from "../console/model";
import { useConsole, type Console } from "../console/store";
import { ChipGroup } from "../components/ChipGroup";
import {
  Banner,
  Command,
  CommandDisclosure,
  InfoTip,
  Pill,
  Tags,
  Values,
} from "../components/kit";
import { BrandMark } from "../components/BrandMark";
import { DomainIcon } from "../components/icons";
import { ActivityTimeline } from "../components/ActivityTimeline";
import { StartWorker } from "../components/StartWorker";
import { CliAttach } from "../components/WorkerDock";
import {
  HostMark,
  PeerHealthPills,
  hostHealth,
  hostOs,
} from "../components/PeerHealth";

// The reference flow. Live loop phases decide which stages are lit.
const STAGES: [string, string][] = [
  ["envelope", "Brief"],
  ["spec", "Plan"],
  ["build", "Build"],
  ["review", "Review"],
  ["ship", "Checks"],
  ["human", "Your merge"],
];
const phaseOf = (loop: Api): string =>
  words(loop.stage ?? loop.phase?.kind ?? loop.state ?? "active");

function openStage(c: Console, id: string, loops: Api[]) {
  const title = STAGES.find(([stage]) => stage === id)?.[1] ?? id;
  c.open("Milestone stage", title, () => (
    <>
      {loops.map((loop, index) => {
        const { blocked, completed } = loopStage(loop);
        return (
          <article
            key={index}
            className={`card ${blocked ? "warn" : completed ? "" : "good"}`}
          >
            <Tags>
              <Pill tone={blocked ? "warn" : completed ? "" : "good"}>
                {blocked ? "Waiting" : completed ? "Complete" : "Active"}
              </Pill>
              <Pill>{phaseOf(loop)}</Pill>
              {loop.factory && <Pill>{loop.factory}</Pill>}
            </Tags>
            <h4>{loop.milestone_id}</h4>
            <Values rows={[["Brief checksum", loop.task_envelope_sha]]} />
          </article>
        );
      })}
      {!loops.length && (
        <span className="hint">No milestones at this stage.</span>
      )}
      <CommandDisclosure commands="keel factory --help" />
    </>
  ));
}

export function inspectMilestone(c: Console, id: string) {
  c.show("workers");
  c.open("Task", id, (current) => {
    const loop = current.e.loops.find(
      (entry) =>
        entry.milestone_id === id &&
        inFactory(current.e, current.factory, entry),
    );
    if (!loop)
      return <span className="hint">No task evidence in this factory.</span>;
    const { stage } = loopStage(loop);
    return (
      <Values
        rows={[
          ["Phase", phaseOf(loop)],
          ["Stage", STAGES.find(([key]) => key === stage)?.[1] ?? stage],
          ["Iteration", loop.iteration],
          ["Branch", loop.branch],
          ["Factory", loop.factory],
        ]}
      />
    );
  });
}

// Finished milestones stay reachable without crowding out the running ones.
const COMPLETE_SHOWN = 6;

function StagePipeline({ c }: { c: Console }) {
  const loops = c.e.loops.filter((loop) => inFactory(c.e, c.factory, loop));
  // The evidence list is also empty while loading or after a failed request.
  if (!loops.length)
    return c.e.overviewChecking || c.unavailable ? null : (
      <p className="pipeline-sheet pipeline-none">No milestones running</p>
    );
  const placed = loops.map((loop) => ({ loop, ...loopStage(loop) }));
  const active = placed.filter((entry) => !entry.completed);
  const completed = placed.filter((entry) => entry.completed);
  return (
    <article className="sheet pipeline-sheet" aria-labelledby="pipeline-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <h2 id="pipeline-title">Milestones</h2>
          <InfoTip
            label="Milestones"
            text="Each row is one milestone moving from Brief to Your merge. Select a stage or a milestone for details."
          />
        </span>
        <span className="hint" role="status">
          {active.length ? `${active.length} running` : "No milestones running"}
          {completed.length > 0 && ` · ${completed.length} complete`}
        </span>
      </header>
      <div className="scroll ms-scroll">
        <div className="ms-row ms-stages">
          <span />
          <div className="ms-track">
            {STAGES.map(([id, title]) => (
              <button
                key={id}
                type="button"
                onClick={() =>
                  openStage(
                    c,
                    id,
                    placed
                      .filter((entry) => entry.stage === id)
                      .map((entry) => entry.loop),
                  )
                }
              >
                {title}
              </button>
            ))}
          </div>
          <span />
        </div>
        <ul className="ms-list">
          {[...active, ...completed.slice(0, COMPLETE_SHOWN)].map(
            ({ loop, stage, blocked, completed: done }, index) => {
              const at = STAGES.findIndex(([id]) => id === stage);
              const tone = blocked ? "warn" : done ? "" : "good";
              const label = done
                ? "Complete"
                : at < 0
                  ? "Stage not reported"
                  : blocked
                    ? `Waiting at ${STAGES[at][1]}`
                    : STAGES[at][1];
              return (
                <li key={`${loop.milestone_id}:${index}`} className="ms-row">
                  <button
                    type="button"
                    className="ms-name"
                    onClick={() => inspectMilestone(c, loop.milestone_id)}
                  >
                    {loop.milestone_id}
                  </button>
                  <div className={`ms-track ${tone}`} aria-hidden="true">
                    {STAGES.map(([id], step) => (
                      <span
                        key={id}
                        className={
                          done || step < at
                            ? "is-done"
                            : step === at
                              ? "is-current"
                              : undefined
                        }
                      />
                    ))}
                  </div>
                  <span className={`ms-state ${tone}`} title={phaseOf(loop)}>
                    {label}
                  </span>
                </li>
              );
            },
          )}
        </ul>
      </div>
    </article>
  );
}

// Three quiet agent cards: what this page looks like once work is running.
const SAMPLE_CARDS = [
  { x: 4, y: 22, tone: "", bars: [52, 34] },
  { x: 236, y: 22, tone: "warn", bars: [44, 60] },
  { x: 120, y: 8, tone: "good", bars: [72, 48] },
];

function EmptyRoster() {
  return (
    <div className="roster-empty">
      <svg className="agent-cards" viewBox="0 0 360 104" aria-hidden="true">
        {SAMPLE_CARDS.map(({ x, y, tone, bars }) => (
          <g key={x} transform={`translate(${x} ${y})`} className={tone}>
            <rect className="agent-card" width="120" height="76" rx="10" />
            <circle className="agent-dot" cx="17" cy="18" r="4" />
            <rect
              className="agent-name"
              x="28"
              y="15"
              width="46"
              height="6"
              rx="3"
            />
            {bars.map((width, row) => (
              <rect
                key={row}
                className="agent-line"
                x="13"
                y={36 + row * 13}
                width={width}
                height="5"
                rx="2.5"
              />
            ))}
          </g>
        ))}
      </svg>
      <h3>No agents running</h3>
      <p>Start one and watch what it is doing, live, from this page.</p>
      <StartWorker />
    </div>
  );
}

const stateTones: Record<string, string> = {
  Working: "good",
  Starting: "",
  Waiting: "",
  "Needs you": "warn",
  Recovering: "warn",
  Stopping: "",
  Stopped: "",
  Unknown: "bad",
  Blocked: "bad",
  Idle: "",
};
const stateDescriptions: Record<string, string> = {
  Starting: "Worker spawned and initializing",
  Working: "Actively executing tools or generating output",
  Waiting: "Waiting on tool, model, or external I/O",
  "Needs you": "Waiting for captain decision or approval",
  Recovering: "Transitioning through takeover, handback, or restart",
  Stopping: "Draining or shutting down",
  Stopped: "Process exited or reaped",
  Unknown: "Probe incomplete or unrecognized lifecycle state",
};
const action = (worker: Worker) => {
  const current = worker.current_action || worker.last_tool;
  if (current) return current;
  const state = workerState(worker);
  if (state === "Idle") return "Idle";
  if (state === "Waiting") return "Waiting on tool or model I/O";
  if (state === "Needs you") return "Needs captain review";
  if (state === "Unknown") return "Probe incomplete";
  if (state === "Stopped" || state === "Stopping") return state;
  return "–";
};

function hasControl(c: Console, worker: Worker) {
  return (
    c.controlled?.[workerKey(worker)] ?? workerState(worker) === "Human Driving"
  );
}

function AgentStatus({
  worker,
  controlled,
}: {
  worker: Worker;
  controlled: boolean;
}) {
  const state = workerState(worker);
  // A local handback can arrive before the process probe catches up.
  if (controlled)
    return (
      <Pill tone="warn" icon={<DomainIcon name="takeover" />}>
        You're in control
      </Pill>
    );
  return state === "Human Driving" ? (
    <Pill icon={<DomainIcon name="handback" />}>Handed back</Pill>
  ) : (
    <Pill tone={stateTones[state]} title={stateDescriptions[state]}>
      {state}
    </Pill>
  );
}

/** True when a row click landed on its own button or link. */
function fromControl(target: EventTarget, row: Element) {
  const hit =
    target instanceof Element ? target.closest("button, a, input") : null;
  return Boolean(hit && row.contains(hit));
}

function openWorker(c: Console, worker: Worker) {
  c.open("Live workers", worker.summary || harnessName(worker.harness), (c) => {
    const key = workerKey(worker);
    const isBusy = Boolean(c.busyWorkers?.[key]);
    const human = hasControl(c, worker);
    const mode = serverMode(c.e.session);
    const handoff = glassHandoff(worker);
    return (
      <>
        <Tags>
          <AgentStatus worker={worker} controlled={human} />
          <Pill tone={mode.tone}>{mode.label}</Pill>
          <Pill icon={<BrandMark id={worker.harness} size={14} />}>
            {harnessName(worker.harness)}
          </Pill>
          <Pill icon={<HostMark os={hostOs(c.e, worker.host)} />}>
            {worker.host}
          </Pill>
          <PeerHealthPills health={hostHealth(c.e, worker.host)} />
          <Pill>PID {worker.pid}</Pill>
          {worker.glass_kind && (
            <Pill icon={<BrandMark id={worker.glass_kind} size={14} />}>
              {worker.glass_kind}
            </Pill>
          )}
          <Pill icon={<DomainIcon name="cpu" />}>
            CPU / RAM · {worker.cpu_percent ?? "–"}% / {worker.rss_mb ?? "–"} MB
          </Pill>
          {worker.elapsed && <Pill>Age · {worker.elapsed}</Pill>}
        </Tags>
        <Values
          rows={[
            ["Project", worker.project ?? null],
            ["Branch", worker.branch ?? "–"],
            ["Worktree", worker.worktree ?? "–"],
            ["Glass session", worker.glass_session ?? null],
          ]}
        />
        <Banner title="Current action">{action(worker)}</Banner>
        <Tags>
          <button type="button" onClick={() => c.pin(worker)}>
            <DomainIcon name="watch" />
            Watch
          </button>
          {handoff && (
            <a
              className="ext glass-link"
              href={handoff.url}
              target="_blank"
              rel="noopener noreferrer"
            >
              {handoff.label}
            </a>
          )}
          {human ? (
            <button
              type="button"
              disabled={!c.handback || isBusy}
              onClick={() => c.handback?.(worker)}
            >
              <DomainIcon name="handback" />
              Hand back
            </button>
          ) : (
            <button
              type="button"
              disabled={mode.interactive === false || isBusy}
              title={mode.interactive === false ? mode.detail : undefined}
              onClick={() => c.takeover(worker)}
            >
              <DomainIcon name="takeover" />
              Take control
            </button>
          )}
        </Tags>
        <h3>Attach from your terminal</h3>
        <CliAttach
          worker={worker}
          reserved={human}
          milestone={c.leases?.[workerKey(worker)]?.milestone}
        />
        <Command text={`keel workers --host ${shellWord(worker.host)}`} />
      </>
    );
  });
}

/** Workers inside the selected factory. The probe reports the worktree basename and branch. */
export function scopedWorkers(c: Console): Worker[] {
  const report: unknown[] = Array.isArray(c.e.workers?.workers)
    ? c.e.workers.workers
    : [];
  const factory = c.e.factories.find((entry) => entry.id === c.factory);
  const names: string[] = factory
    ? [
        factory.id,
        ...(factory.repos ?? []).map((repo: Api) =>
          repoPath(repo).split("/").pop(),
        ),
      ].filter(Boolean)
    : [];
  const matchesName = (value: string | undefined, name: string) => {
    if (!value) return false;
    const segments = value.split(/[/:]/).filter(Boolean);
    return value === name || segments.includes(name);
  };
  return report
    .filter(isWorker)
    .filter(
      (worker) =>
        !factory ||
        names.some(
          (name) =>
            matchesName(worker.project, name) ||
            matchesName(worker.worktree, name) ||
            matchesName(worker.branch, name),
        ),
    );
}

export function WorkersView({
  host,
  onHost,
}: {
  host: string;
  onHost: (host: string) => void;
}) {
  const c = useConsole();
  const [workingOnly, setWorkingOnly] = useState(false);
  const [lifecycleFilter, setLifecycleFilter] = useState<LifecycleState | "">(
    "",
  );
  const all = useMemo(() => scopedWorkers(c), [c]);
  const hosts = [...new Set(all.map((worker) => worker.host))].sort();
  const scope = hosts.includes(host) ? host : "";
  const hostScoped = all.filter((worker) => !scope || worker.host === scope);
  const lifecycleCounts = useMemo(() => {
    const raw =
      !scope &&
      !c.factory &&
      c.e.workers?.lifecycle_counts &&
      typeof c.e.workers.lifecycle_counts === "object"
        ? (c.e.workers.lifecycle_counts as Record<string, unknown>)
        : null;
    const counts: Record<LifecycleState, number> = {
      starting: 0,
      working: 0,
      waiting: 0,
      needs_captain: 0,
      recovering: 0,
      stopping: 0,
      stopped: 0,
      unknown: 0,
    };
    if (raw && hostScoped.length > 0) {
      let hasAny = false;
      for (const lc of LIFECYCLE_STATES) {
        const val = raw[lc];
        if (typeof val === "number" && Number.isFinite(val) && val >= 0) {
          counts[lc] = val;
          hasAny = true;
        }
      }
      if (hasAny) return counts;
    }
    for (const worker of hostScoped) {
      counts[workerLifecycle(worker)] += 1;
    }
    return counts;
  }, [c.e.workers?.lifecycle_counts, c.factory, hostScoped, scope]);
  const activeLifecycleFilter =
    lifecycleFilter && lifecycleCounts[lifecycleFilter] > 0
      ? lifecycleFilter
      : "";
  const shown = hostScoped.filter(
    (worker) =>
      (!workingOnly || workerState(worker) === "Working") &&
      (!activeLifecycleFilter ||
        workerLifecycle(worker) === activeLifecycleFilter),
  );
  const scanned = Array.isArray(c.e.workers?.workers);
  const unavailable: number = c.e.workers?.hosts_unavailable?.length ?? 0;
  const working = shown.filter((w) => workerState(w) === "Working").length;
  const needsCaptain = shown.filter(
    (w) => workerState(w) === "Needs you",
  ).length;
  const unknownCount = shown.filter((w) => workerState(w) === "Unknown").length;
  const observedLifecycles = LIFECYCLE_STATES.filter(
    (lc) => lifecycleCounts[lc] > 0,
  );
  const hasExplicitLifecycle = all.some(
    (worker) => typeof worker.lifecycle === "string",
  );
  const mode = serverMode(c.e.session);
  return (
    <section
      id="workers"
      className="view view-workers"
      aria-label="Workers"
      hidden={c.view !== "workers"}
    >
      <StagePipeline c={c} />
      {shown.length > 0 && (
        <ActivityTimeline
          workers={shown}
          onSelectWorker={(worker) => c.pin(worker)}
        />
      )}
      <div className="sheet">
        <header className="sheet-head">
          <h2>Live workers</h2>
          <span className={`pill mode-pill ${mode.tone}`} title={mode.detail}>
            {mode.label}
          </span>
          <span className="hint mono" role="status">
            {scanned
              ? `${plural(shown.length, "worker")} · ${working} working${needsCaptain ? ` · ${needsCaptain} needs you` : ""}${unknownCount ? ` · ${unknownCount} unknown` : ""}${unavailable ? ` · ${plural(unavailable, "host")} unavailable` : ""}`
              : c.e.workersChecking
                ? "Scanning hosts…"
                : "Worker scan unavailable."}
          </span>
          {hosts.length > 0 && (
            <ChipGroup role="group" aria-label="Filter workers by host">
              {["", ...hosts].map((name) => (
                <button
                  key={name}
                  type="button"
                  aria-pressed={scope === name}
                  onClick={() => onHost(name)}
                >
                  {name || "All hosts"}
                </button>
              ))}
            </ChipGroup>
          )}
          {hasExplicitLifecycle && observedLifecycles.length > 0 && (
            <ChipGroup role="group" aria-label="Filter workers by lifecycle">
              <button
                type="button"
                aria-pressed={activeLifecycleFilter === ""}
                onClick={() => setLifecycleFilter("")}
              >
                All states
              </button>
              {observedLifecycles.map((lc) => (
                <button
                  key={lc}
                  type="button"
                  aria-pressed={activeLifecycleFilter === lc}
                  onClick={() =>
                    setLifecycleFilter(activeLifecycleFilter === lc ? "" : lc)
                  }
                >
                  {LIFECYCLE_LABELS[lc]} · {lifecycleCounts[lc]}
                </button>
              ))}
            </ChipGroup>
          )}
          {all.length > 0 && (
            <button
              type="button"
              aria-pressed={workingOnly}
              onClick={() => setWorkingOnly(!workingOnly)}
            >
              Working only
            </button>
          )}
        </header>
        {c.pinNotice && (
          <p className="hint warn" role="status">
            {c.pinNotice}
          </p>
        )}
        {c.workerError && (
          <div className="ctrl-alert" role="alert">
            <p className="hint bad">{c.workerError.message}</p>
            {c.workerError.canClearLocal && c.dismissWorkerLease && (
              <button
                type="button"
                onClick={() => c.dismissWorkerLease?.(c.workerError!.key)}
              >
                Clear local lease
              </button>
            )}
          </div>
        )}
        {shown.length ? (
          <div className="scroll">
            <table className="worker-table">
              <thead>
                <tr>
                  {["Status", "Agent", "Doing now", "Age", "Action"].map(
                    (name) => (
                      <th scope="col" key={name}>
                        {name}
                      </th>
                    ),
                  )}
                </tr>
              </thead>
              <tbody>
                {shown.map((worker) => {
                  const key = workerKey(worker);
                  const controlled = hasControl(c, worker);
                  const handoff = glassHandoff(worker);
                  const context = [
                    harnessName(worker.harness),
                    worker.host,
                    worker.branch || worker.worktree,
                  ]
                    .filter(Boolean)
                    .join(" · ");
                  const watching = Boolean(c.watching?.[key]);
                  return (
                    <tr
                      key={key}
                      className={`worker-row${watching ? " watching" : ""}`}
                      tabIndex={0}
                      title={
                        watching ? "Watching in the dock" : "Click to watch"
                      }
                      onClick={(event) => {
                        if (fromControl(event.target, event.currentTarget))
                          return;
                        c.pin(worker);
                      }}
                      onKeyDown={(event) => {
                        if (event.target !== event.currentTarget) return;
                        if (event.key !== "Enter" && event.key !== " ") return;
                        event.preventDefault();
                        c.pin(worker);
                      }}
                    >
                      <td>
                        <span className="worker-status">
                          <span
                            aria-hidden="true"
                            className={`status-dot ${
                              controlled
                                ? "warn"
                                : (stateTones[workerState(worker)] ?? "")
                            }`}
                          />
                          <AgentStatus
                            worker={worker}
                            controlled={controlled}
                          />
                        </span>
                      </td>
                      <td>
                        <button
                          type="button"
                          className="row worker-agent"
                          onClick={() => openWorker(c, worker)}
                        >
                          <span>
                            <BrandMark
                              id={worker.harness}
                              tone="ink"
                              className="inline-icon"
                            />
                            {worker.summary || harnessName(worker.harness)}
                          </span>
                          <span>{context}</span>
                        </button>
                        <PeerHealthPills
                          health={hostHealth(c.e, worker.host)}
                        />
                        {worker.project && (
                          <Tags>
                            <Pill>{worker.project}</Pill>
                          </Tags>
                        )}
                      </td>
                      <td>{action(worker)}</td>
                      <td className="mono">{worker.elapsed ?? "–"}</td>
                      <td>
                        <div className="tags">
                          <button
                            type="button"
                            className={watching ? "watching" : undefined}
                            aria-pressed={watching}
                            title={
                              watching
                                ? "Stop watching in the operator dock"
                                : "Watch in the operator dock"
                            }
                            onClick={() =>
                              watching && c.unpin
                                ? c.unpin(worker)
                                : c.pin(worker)
                            }
                          >
                            <DomainIcon name="watch" />
                            {watching ? "Watching" : "Watch"}
                          </button>
                          {handoff && (
                            <a
                              className="ext glass-link"
                              href={handoff.url}
                              target="_blank"
                              rel="noopener noreferrer"
                            >
                              {handoff.label}
                            </a>
                          )}
                          {controlled && (
                            <button
                              type="button"
                              disabled={
                                !c.handback || Boolean(c.busyWorkers?.[key])
                              }
                              onClick={() => c.handback?.(worker)}
                            >
                              <DomainIcon name="handback" />
                              Hand back
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        ) : (
          scanned &&
          (all.length ||
          c.e.workers.workers.length ||
          unavailable ||
          c.e.workers.stale ? (
            <p className="empty">
              {all.length || c.e.workers.workers.length
                ? "No active workers matching current filter"
                : "Worker scan incomplete."}
            </p>
          ) : (
            !c.e.workersChecking && <EmptyRoster />
          ))
        )}
      </div>
    </section>
  );
}
