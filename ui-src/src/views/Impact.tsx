import { useState } from "react";
import { Pill, Tags, Values } from "../components/kit";
import { plural } from "../format";

type Trial = {
  component: string;
  kind: string;
  model: string;
  version: string;
  harness: string;
  effort: string;
  task: string;
  date: string;
  pairs: number;
  off_passes: number;
  on_passes: number;
  ms_delta: number;
  token_delta: number;
  status: string;
};
type Timing = { p50: number; p95: number; n: number };
type Evidence = {
  metrics_ms?: Record<string, Timing>;
  trials?: Trial[];
  rejected?: number;
  partial?: boolean;
  measured_utc?: string;
};
const labels = [
  ["first_message", "First reply"],
  ["first_token", "First token"],
  ["outside_command", "Outside command"],
  ["hook_overlap", "Hook overlap"],
  ["compaction", "Context compaction"],
] as const;
const duration = (ms: number) =>
  ms >= 1000 ? (ms / 1000).toFixed(2) + " s" : ms + " ms";
const signed = (n: number) => (n > 0 ? "+" : "") + Number(n.toFixed(2));

export function TrialList({ trials = [] }: { trials?: Trial[] }) {
  return (
    <>
      {trials.map((trial, i) => (
        <section key={i}>
          <h3>
            {trial.component} · {trial.version}
          </h3>
          <Tags>
            <Pill>{trial.kind}</Pill>
            <Pill
              tone={
                trial.status === "Fewer passes"
                  ? "bad"
                  : trial.status === "No measured gain"
                    ? "warn"
                    : ""
              }
            >
              {trial.status}
            </Pill>
          </Tags>
          <p className="hint">
            {trial.model} · {trial.effort} · {trial.harness} · {trial.task} ·{" "}
            {trial.date}
          </p>
          <Values
            rows={[
              [
                "Passes · off → on",
                trial.off_passes +
                  " → " +
                  trial.on_passes +
                  " of " +
                  trial.pairs,
              ],
              ["Time per run", signed(trial.ms_delta) + " ms"],
              ["Tokens per run", signed(trial.token_delta)],
            ]}
          />
        </section>
      ))}
      {!trials.length && (
        <p className="hint">
          No matched trials yet. Usage alone cannot establish benefit.
        </p>
      )}
    </>
  );
}

export function Impact({ impact }: { impact?: Evidence }) {
  const [model, setModel] = useState("");
  const all = impact?.trials ?? [];
  const models = Array.from(new Set(all.map((row) => row.model))).sort();
  const metrics = impact?.metrics_ms ?? {};
  return (
    <>
      <h3>Session latency</h3>
      {impact?.measured_utc && (
        <p className="hint">Snapshot · {impact.measured_utc}</p>
      )}
      {Object.keys(metrics).length ? (
        <>
          <p className="hint">
            Median · p95 · samples. Hook activity can overlap other work. These
            timings cannot identify a specific cause.
          </p>
          <Values
            rows={labels.map(([key, label]) => {
              const m = metrics[key];
              return [
                label,
                m
                  ? duration(m.p50) + " · " + duration(m.p95) + " · " + m.n
                  : "Unobserved",
              ];
            })}
          />
        </>
      ) : (
        <p className="hint">
          No timings available. Load a local snapshot in
          ~/.keel/session-latency.json.
        </p>
      )}
      {impact?.partial && (
        <p className="hint">
          Partial timing evidence. Check the source report.
        </p>
      )}
      <h3>Marginal benefit</h3>
      <p className="hint">
        Each pair repeats the same task with one component off and on. Positive
        deltas mean extra cost. Results apply only to the tested configuration.
      </p>
      {models.length > 1 && (
        <div className="chips" role="group" aria-label="Filter trials by model">
          {["", ...models].map((name) => (
            <button
              type="button"
              key={name}
              aria-pressed={model === name}
              onClick={() => setModel(name)}
            >
              {name || "All models"}
            </button>
          ))}
        </div>
      )}
      <TrialList trials={all.filter((row) => !model || row.model === model)} />
      {!!impact?.rejected && (
        <p className="hint">
          {plural(impact.rejected, "trial record")} excluded. Check the input
          and pair IDs.
        </p>
      )}
      <details>
        <summary>How to record a comparison</summary>
        <p>
          Use isolated runs with the same files, model, effort, permissions and
          acceptance checks. Change one optional component. Keep required guards
          in place.
        </p>
        <p>
          Save three or more verified pairs in ~/.keel/method-trials.json and
          refresh Method. Compare time and tokens alongside passes. A tie on one
          task cannot establish that a guard is safe to remove.
        </p>
      </details>
    </>
  );
}
