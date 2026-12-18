import { DomainIcon } from "../components/icons";
import { Pill, Values } from "../components/kit";
import { RunAction } from "../components/RunAction";

type Entry = {
  id: string;
  decision: "pending" | "approved" | "invalid" | "absent";
  sync: "local" | "matched" | "unshared" | "incoming" | "conflict" | "error";
};
type Observation = {
  state: "missing" | "invalid" | "current" | "stale";
  snapshot?: {
    checked_at: number;
    mode: "local" | "shared" | "unavailable";
    partial: boolean;
    items: Entry[];
  };
};
const states = {
  local: "Local only",
  matched: "In sync",
  unshared: "Not shared",
  incoming: "Ready to receive",
  conflict: "Conflicting copies",
  error: "Verification failed",
};
const decision = {
  pending: "Pending review",
  approved: "Approved here",
  invalid: "Invalid record",
  absent: "No local copy",
};

function needsAttention(item: Entry) {
  return item.sync !== "local" && item.sync !== "matched";
}
export function queueLabel(report?: Observation) {
  const data = report?.snapshot;
  if (!data) return report?.state === "invalid" ? "invalid" : "no snapshot";
  if (data.mode === "unavailable") return "unavailable";
  if (report.state === "stale") return "stale";
  if (data.partial) return "partial";
  const issues = data.items.filter(needsAttention).length;
  if (issues) return issues + " to check";
  return data.items.filter((i) => i.decision === "pending").length + " pending";
}

export function Proposals({ report }: { report?: Observation }) {
  const data = report?.snapshot;
  const incomplete =
    report?.state === "stale" || data?.partial || data?.mode === "unavailable";
  const rows = [...(data?.items ?? [])].sort(
    (a, b) => Number(needsAttention(b)) - Number(needsAttention(a)),
  );
  return (
    <>
      <p className="hint">
        Method kit checks the local inbox. Approval here applies only to this
        knowledge base.
      </p>
      {data ? (
        <>
          {incomplete && (
            <p role="status" aria-label="Proposal verification">
              {data.mode === "unavailable" &&
                "Verification unavailable. Check the inbox and exchange paths. "}
              {report.state === "stale" &&
                "Snapshot is over a day old. Refresh before acting. "}
              {data.partial && "Partial scan. "}
              {rows.length
                ? "Counts cover only the records shown."
                : "Totals unknown."}
            </p>
          )}
          <Values
            rows={[
              ["Last checked", new Date(data.checked_at * 1000).toISOString()],
              [
                "Exchange",
                data.mode === "shared"
                  ? "Configured"
                  : data.mode === "local"
                    ? "Local only"
                    : "Unavailable",
              ],
              [
                incomplete ? "Observed pending" : "Pending review",
                incomplete && !rows.length
                  ? "Unknown"
                  : rows.filter((item) => item.decision === "pending").length,
              ],
              [
                incomplete ? "Observed approvals" : "Approved here",
                incomplete && !rows.length
                  ? "Unknown"
                  : rows.filter((item) => item.decision === "approved").length,
              ],
            ]}
          />
          {!rows.length && !incomplete && (
            <p>No proposals at the last check.</p>
          )}
        </>
      ) : (
        <p role="status">
          {report?.state === "invalid"
            ? "The proposal snapshot failed validation."
            : "No proposal snapshot yet."}
        </p>
      )}
      <p className="hint">
        Studio shows the capture skill's last snapshot. Ask an agent to update
        it, then check again.
      </p>
      <RunAction
        label="Check for proposals"
        source="method"
        command="python3 ~/.agents/skills/kb-capture/scripts/kb_queue.py status --write"
      />
      {rows.map((item) => (
        <section key={item.id}>
          <h3>{item.id}</h3>
          <Pill
            icon={
              <DomainIcon
                name={item.decision === "approved" ? "check" : "preview"}
              />
            }
          >
            {decision[item.decision]}
          </Pill>{" "}
          <Pill
            tone={needsAttention(item) ? "warn" : ""}
            icon={<DomainIcon name={needsAttention(item) ? "alert" : "sync"} />}
          >
            {states[item.sync]}
          </Pill>
        </section>
      ))}
    </>
  );
}
