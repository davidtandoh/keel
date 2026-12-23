import { useId } from "react";
import { words } from "../format";
import { loopStage } from "../visual-model";
import { inFactory, type Api } from "../console/model";
import type { Console } from "../console/store";
import { CommandDisclosure, InfoTip, Pill, Tags, Values } from "./kit";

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

export function StagePipeline({
  c,
  collapsed = false,
  quietHealth = false,
}: {
  c: Console;
  collapsed?: boolean;
  quietHealth?: boolean;
}) {
  const loops = (c.e.loops ?? []).filter((loop) =>
    inFactory(c.e, c.factory, loop),
  );
  if (!loops.length) return null;
  const pipeline = <Milestones c={c} loops={loops} quietHealth={quietHealth} />;
  return collapsed ? (
    <details className="worker-milestones">
      <summary aria-label="Show milestones" title="Milestones">
        ⋯
      </summary>
      {pipeline}
    </details>
  ) : (
    pipeline
  );
}

function Milestones({
  c,
  loops,
  quietHealth,
}: {
  c: Console;
  loops: Api[];
  quietHealth: boolean;
}) {
  const titleId = useId();
  const placed = loops.map((loop) => ({ loop, ...loopStage(loop) }));
  const active = placed.filter((entry) => !entry.completed);
  const completed = placed.filter((entry) => entry.completed);
  return (
    <article className="sheet pipeline-sheet" aria-labelledby={titleId}>
      <header className="sheet-head">
        <span className="title-with-tip">
          <h2 id={titleId}>Milestones</h2>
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
              const tone = blocked ? "warn" : done || quietHealth ? "" : "good";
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
