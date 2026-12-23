// Phase 2 evidence: workers in every lifecycle shape across a local and an
// SSH machine, a decision queue with option rows, and Advisor findings.
import { evidence } from "./wave2-e";

type Json = Record<string, unknown>;

const worker = (
  pid: number,
  host: string,
  lifecycle: string,
  summary: string,
) => ({
  id: `${host}:${pid}`,
  pid,
  host,
  harness: pid % 2 ? "codex" : "claude",
  state: lifecycle === "working" ? "running" : "waiting",
  lifecycle,
  summary,
  elapsed: "12m",
});

export const WORKERS = [
  worker(101, "studio", "working", "Build the parser"),
  worker(102, "studio", "waiting", "Waiting on tool output"),
  worker(103, "builder", "needs_captain", "Asks about the migration"),
  worker(104, "builder", "recovering", "Restarting after handback"),
  worker(105, "builder", "stopped", "Finished lint run"),
];

export const DECISIONS = {
  generated_utc: "2026-12-18T12:00:00Z",
  items: [
    {
      id: "mcp_proposal:p1",
      source: "keel_mcp_proposal",
      severity: "warning",
      host: "builder",
      title: "Pin the retry budget on the builder pool",
      why: "Two retries keep failing on the builder.",
      // The decision feed's real shape: a top-level worker_id, no pid.
      worker_id: "builder:103",
      action_id: "mcp.proposal_decide",
      action_params: { proposal_id: "p1" },
    },
    {
      id: "host_pressure:builder",
      source: "keel_host_pressure",
      severity: "urgent",
      host: "builder",
      title: "builder: swap is high",
      why: "Swap use is above the limit; reclaim caches first.",
      command_hint: "keel housekeep --host builder --tier safe",
      action_id: "housekeep.safe_reclaim",
      action_params: { host: "builder" },
    },
  ],
};

export const phase2: Record<string, Json> = {
  ...evidence,
  workers: { workers: WORKERS },
  decisions: DECISIONS,
  advise: {
    recommendations: [],
    prioritized_recommendations: [{ priority: "high" }, { priority: "low" }],
  },
};
