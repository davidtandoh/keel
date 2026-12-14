// Workspace 6: orchestration pipeline and the live workers table. The split
// worker dock is mounted by the app shell, so pinned panes persist across views.
import { useMemo, useState } from "react";
import { plural, shellWord, words } from "../format";
import { harnessName } from "../vocab";
import { isWorker, workerKey, workerState, type Worker } from "../model";
import { loopStage } from "../visual-model";
import { inFactory, repoPath, type Api } from "../console/model";
import { useConsole, type Console } from "../console/store";
import { Banner, Command, Mount, Pill, Tags, Values } from "../components/kit";
import { Freshness } from "./Freshness";
import { pipelineDiagram } from "../stage/stageEngine";

// The reference flow. Live loop phases decide which stages are lit.
const STAGES: [string, string][] = [
  ["envelope", "Task Envelope"],
  ["spec", "Spec / Pattern"],
  ["build", "Build · parallel"],
  ["review", "Cross-model Review"],
  ["ship", "Ship Gate"],
  ["human", "Human Merge"],
];
const phaseOf = (loop: Api): string =>
  words(loop.stage ?? loop.phase?.kind ?? loop.state ?? "active");

function openStage(c: Console, id: string, loops: Api[]) {
  const title = STAGES.find(([stage]) => stage === id)?.[1] ?? id;
  c.open("StagePipeline", title, () => (
    <>
      <p className="hint">
        This diagram groups reported milestone phases. Selecting a stage shows
        the available evidence.
      </p>
      {loops.map((loop, index) => {
        const { blocked, completed } = loopStage(loop);
        return (
          <article
            key={index}
            className={`card ${blocked ? "bad" : completed ? "" : "good"}`}
          >
            <Tags>
              <Pill tone={blocked ? "bad" : completed ? "" : "good"}>
                {blocked ? "Blocked" : completed ? "Complete" : "Active"}
              </Pill>
              <Pill>{phaseOf(loop)}</Pill>
              {loop.factory && <Pill>{loop.factory}</Pill>}
            </Tags>
            <h4>{loop.milestone_id}</h4>
            <Values rows={[["Task envelope SHA", loop.task_envelope_sha]]} />
          </article>
        );
      })}
      {!loops.length && <p className="hint">No loop evidence at this stage.</p>}
      <h3>Check from the CLI</h3>
      <Command text="keel factory --help" />
    </>
  ));
}

export function inspectMilestone(c: Console, id: string) {
  c.show("workers");
  c.open("Milestone", id, (current) => {
    const loop = current.e.loops.find(
      (entry) =>
        entry.milestone_id === id &&
        inFactory(current.e, current.factory, entry),
    );
    if (!loop)
      return (
        <p>No current evidence for this milestone in the selected factory.</p>
      );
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

function StagePipeline({ c }: { c: Console }) {
  const loops = c.e.loops.filter((loop) => inFactory(c.e, c.factory, loop));
  const placed = loops.map((loop) => ({ loop, ...loopStage(loop) }));
  const active = placed.filter((entry) => !entry.completed);
  const completed = placed.filter((entry) => entry.completed);
  const stages = STAGES.map(([id, title]) => {
    const here = placed.filter((entry) => entry.stage === id);
    const running = here.filter((entry) => !entry.completed);
    const blocked = running.some((entry) => entry.blocked);
    const done = here.length - running.length;
    return {
      id,
      title,
      count: running.length,
      active: running.length > 0 && !blocked,
      tone: blocked ? "bad" : running.length ? "good" : "",
      sub: blocked
        ? "Blocked"
        : running.length
          ? `${running.length} active`
          : done
            ? `${done} complete`
            : "No active evidence",
    };
  });
  // Conduits are live up to the furthest stage an active loop has reached.
  const reached = Math.max(
    0,
    ...active.map((entry) => STAGES.findIndex(([id]) => id === entry.stage)),
  );
  const factories = c.e.factories.filter(
    (factory) => !c.factory || factory.id === c.factory,
  );
  return (
    <article className="sheet pipeline-sheet" aria-labelledby="pipeline-title">
      <header className="sheet-head">
        <h2 id="pipeline-title">Milestone pipeline</h2>
        <p className="hint mono" role="status">
          {plural(active.length, "active loop")} · {completed.length} complete
        </p>
      </header>
      <Mount
        build={() =>
          pipelineDiagram(stages, reached, (id) =>
            openStage(
              c,
              id,
              placed
                .filter((entry) => entry.stage === id)
                .map((entry) => entry.loop),
            ),
          )
        }
        deps={[
          c.factory,
          JSON.stringify(stages),
          reached,
          placed
            .map((entry) => `${entry.loop.milestone_id}:${entry.stage}`)
            .join(","),
        ]}
      />
      <div className="chips sheet-foot pipeline-foot">
        {factories.map((factory) => (
          <Pill key={factory.id}>
            {factory.label ?? factory.id} ·{" "}
            {factory.ai_dlc?.mechanism ?? "preset not reported"}
          </Pill>
        ))}
        {active.map(({ loop, blocked }, index) => (
          <Pill key={`a${index}`} tone={blocked ? "bad" : "good"}>
            {loop.milestone_id} · {phaseOf(loop)}
          </Pill>
        ))}
        {completed.slice(0, 6).map(({ loop }, index) => (
          <Pill key={`c${index}`}>{loop.milestone_id} · complete</Pill>
        ))}
        {!loops.length && <span className="hint">No loop evidence</span>}
      </div>
    </article>
  );
}

const stateTones: Record<string, string> = {
  Working: "good",
  Blocked: "bad",
  "Human Driving": "warn",
  Idle: "",
};
const action = (worker: Worker) =>
  worker.current_action || worker.last_tool || "Idle";

function openWorker(c: Console, worker: Worker) {
  c.open(
    "Live workers",
    worker.summary ?? `${worker.harness} · ${worker.pid}`,
    (c) => (
      <>
        <Tags>
          <Pill tone={stateTones[workerState(worker)]}>
            {workerState(worker)}
          </Pill>
          <Pill>{harnessName(worker.harness)}</Pill>
          <Pill>{worker.host}</Pill>
          <Pill>PID {worker.pid}</Pill>
          <Pill>
            CPU / RAM · {worker.cpu_percent ?? "–"}% / {worker.rss_mb ?? "–"} MB
          </Pill>
          {worker.elapsed && <Pill>Age · {worker.elapsed}</Pill>}
        </Tags>
        <Values
          rows={[
            ["Branch", worker.branch ?? "–"],
            ["Worktree", worker.worktree ?? "–"],
          ]}
        />
        <Banner title="Current action">{action(worker)}</Banner>
        <Tags>
          <button type="button" onClick={() => c.pin(worker)}>
            Watch
          </button>
          {c.controlled?.[workerKey(worker)] ||
          workerState(worker) === "Human Driving" ? (
            <button
              type="button"
              disabled={!c.handback}
              onClick={() => c.handback?.(worker)}
            >
              Hand back
            </button>
          ) : (
            <button type="button" onClick={() => c.takeover(worker)}>
              Take over
            </button>
          )}
        </Tags>
        <Command text={`keel workers --host ${shellWord(worker.host)}`} />
      </>
    ),
  );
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
  const [freshness, setFreshness] = useState(false);
  const [workingOnly, setWorkingOnly] = useState(false);
  const all = useMemo(() => scopedWorkers(c), [c]);
  const hosts = [...new Set(all.map((worker) => worker.host))].sort();
  const scope = hosts.includes(host) ? host : "";
  const shown = all.filter(
    (worker) =>
      (!scope || worker.host === scope) &&
      (!workingOnly || workerState(worker) === "Working"),
  );
  if (freshness && c.view === "workers")
    return (
      <section id="workers" className="view view-workers" aria-label="Workers">
        <Freshness revision={c.revision} onClose={() => setFreshness(false)} />
      </section>
    );
  const unavailable: number = c.e.workers?.hosts_unavailable?.length ?? 0;
  const working = shown.filter((w) => workerState(w) === "Working").length;
  return (
    <section
      id="workers"
      className="view view-workers"
      aria-label="Workers"
      hidden={c.view !== "workers"}
    >
      <StagePipeline c={c} />
      <div className="sheet">
        <header className="sheet-head">
          <h2>Live workers</h2>
          <button type="button" onClick={() => setFreshness(true)}>
            Fleet freshness
          </button>
          <span className="hint mono" role="status">
            {c.e.workers?.workers
              ? `${plural(shown.length, "worker")} · ${working} working${unavailable ? ` · ${unavailable} hosts unavailable` : ""}`
              : c.e.workers
                ? "Worker scan unavailable."
                : "Scanning hosts…"}
          </span>
          {hosts.length > 0 && (
            <div
              className="chips"
              role="group"
              aria-label="Filter workers by host"
            >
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
            </div>
          )}
          <button
            type="button"
            aria-pressed={workingOnly}
            onClick={() => setWorkingOnly(!workingOnly)}
          >
            Working only
          </button>
        </header>
        <div className="scroll">
          <table className="acct worker-table">
            <thead>
              <tr>
                <th>State</th>
                <th>Controller</th>
                <th>Worker</th>
                <th>Activity</th>
                <th>Harness</th>
                <th>Host</th>
                <th>Branch / Worktree</th>
                <th>CPU / RAM</th>
                <th>Age</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              {shown.map((worker) => {
                const state = workerState(worker);
                const key = workerKey(worker);
                const humanControlled =
                  Boolean(c.controlled?.[key]) || state === "Human Driving";
                const name = `${worker.summary ?? worker.harness} · ${worker.pid}`;
                const location =
                  [worker.branch, worker.worktree]
                    .filter(Boolean)
                    .join(" / ") || "–";
                return (
                  <tr key={key}>
                    <td>
                      <Pill tone={stateTones[state]}>{state}</Pill>
                    </td>
                    <td>
                      <span
                        className={`ctrl-pill ${humanControlled ? "is-human" : "is-agent"}`}
                      >
                        {humanControlled ? "Human takeover" : "Agent"}
                      </span>
                    </td>
                    <td>
                      <button
                        type="button"
                        className="row worker-clip"
                        title={name}
                        onClick={() => openWorker(c, worker)}
                      >
                        {name}
                      </button>
                    </td>
                    <td>
                      <span className="worker-clip" title={action(worker)}>
                        {action(worker)}
                      </span>
                    </td>
                    <td>{harnessName(worker.harness)}</td>
                    <td>
                      <Pill>{worker.host}</Pill>
                    </td>
                    <td>
                      <span className="worker-clip" title={location}>
                        {location}
                      </span>
                    </td>
                    <td className="mono">
                      {worker.cpu_percent ?? "–"}% / {worker.rss_mb ?? "–"} MB
                    </td>
                    <td className="mono">{worker.elapsed ?? "–"}</td>
                    <td>
                      <div className="tags">
                        <button
                          type="button"
                          onClick={() => c.pin(worker)}
                          title="Open live activity & terminal in read-only Watch Mode"
                        >
                          Watch
                        </button>
                        {humanControlled ? (
                          <button
                            type="button"
                            disabled={!c.handback}
                            onClick={() => c.handback?.(worker)}
                            title="Return control to the autonomous agent"
                          >
                            Hand back
                          </button>
                        ) : (
                          <button
                            type="button"
                            onClick={() => c.takeover(worker)}
                            title="Pause automation and take over this worker"
                          >
                            Take over
                          </button>
                        )}
                      </div>
                    </td>
                  </tr>
                );
              })}
              {!shown.length && c.e.workers?.workers && (
                <tr>
                  <td colSpan={10} className="hint">
                    {all.length
                      ? "No active workers matching current filter"
                      : "No live workers. Start a managed session to observe its activity here."}
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </div>
    </section>
  );
}
