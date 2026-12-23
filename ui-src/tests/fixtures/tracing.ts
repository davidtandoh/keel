// Evidence for the Tracing page. Each scenario replaces only what it is about.
import type { Page } from "@playwright/test";

type Json = Record<string, unknown>;
const MINUTE = 60_000;

const topology = {
  primary_host: "node-1",
  engine: "mlflow",
  port: 5000,
  redactor_port: 5052,
  experiment_id: "1",
  ingest_url: "https://traces.example.test",
  ui_url: "https://trace-ui.example.test",
  export_from: ["node-2"],
};

export const healthyTracing = {
  healthy: true,
  warnings: [],
  topology,
  harnesses: {
    claude: { present: true, aligned: true },
    codex: { present: true, aligned: true },
    antigravity: { present: false, aligned: false },
  },
  collector: {
    ready: { http_status: 200 },
    health: {
      http_status: 200,
      accepted_batches: 126,
      delivered_batches: 126,
      dropped_batches: 0,
    },
  },
  ui_host_check: { http_status: 200 },
  tailscale_serve: {
    available: true,
    ingest_advertised: true,
    ui_advertised: true,
  },
  storage_diagnostics: { status: "healthy", db_bytes: 3 * 1024 ** 3 },
};

export const degradedTracing = {
  ...healthyTracing,
  healthy: false,
  warnings: [
    "Claude settings.json is absent",
    "Codex OTLP settings differ from the manifest",
    "collector ready is unavailable",
    "collector health is unavailable",
    "Tailscale Serve services are not both advertised",
  ],
  harnesses: {
    claude: { present: false, aligned: false },
    codex: { present: true, aligned: false },
    antigravity: { present: false, aligned: false },
  },
  collector: { ready: { http_status: 404 }, health: { http_status: 404 } },
  tailscale_serve: {
    available: true,
    ingest_advertised: false,
    ui_advertised: false,
  },
  storage_diagnostics: { status: "remote_or_unmeasured", db_bytes: null },
};

/** Newest first, as the server sorts them. */
export const traceRows = () =>
  [
    {
      trace_id: "t-docs",
      summary_title: "Summarise the release notes for the August milestone",
      duration_ms: 85_900,
      state: "OK",
      harness: "claude",
      age: 12,
    },
    {
      trace_id: "t-loop",
      summary_title: "Fix flaky retry test in the sync worker",
      duration_ms: 312_000,
      state: "OK",
      harness: "codex",
      age: 47,
      arize_loop_warning: true,
      loop_fingerprint: { detected: true, kind: "consecutive_retry" },
    },
    {
      trace_id: "t-error",
      summary_title: "Migrate the billing schema",
      duration_ms: 42_300,
      state: "ERROR",
      harness: "claude",
      age: 190,
      failing_tools: { "cargo test": 2 },
    },
    {
      trace_id: "t-lint",
      summary_title: "Tidy lint warnings",
      duration_ms: 640,
      state: "OK",
      harness: "antigravity",
      age: 60 * 26,
    },
  ].map(({ age, ...row }) => ({
    ...row,
    timestamp_ms: Date.now() - age * MINUTE,
    project: "sample",
    model: "sample-model",
    span_count: 5,
    tool_calls: 3,
  }));

export const traceStory = (id: string) => {
  const row = traceRows().find((entry) => entry.trace_id === id);
  if (!row) return { status: "unavailable" };
  const looped = id === "t-loop";
  const failed = id === "t-error";
  return {
    ...row,
    status: "ok",
    headline: looped
      ? "Ran the same failing test four times before changing approach"
      : row.summary_title,
    max_consecutive_retries: looped ? 4 : 0,
    loop_fingerprint: looped
      ? {
          detected: true,
          kind: "consecutive_retry",
          cycle_tools: ["cargo test"],
          repeated_count: 4,
          detail: "cargo test ran 4 times in a row without a code change.",
        }
      : null,
    steps: [
      { kind: "prompt", label: "User prompt", share: 0 },
      { kind: "llm", label: "Plan the change", share: 0.2 },
      { kind: "tool", label: "Read files", share: 0.1 },
      {
        kind: looped ? "retry_loop" : failed ? "error" : "tool",
        label: "cargo test",
        share: 0.5,
        retry_count: looped ? 4 : 0,
        status: failed ? "error" : "ok",
      },
      { kind: "answer", label: "Final answer", share: 0.2 },
    ].map(({ share, ...step }, index) => ({
      step_id: String(index),
      status: "ok",
      retry_count: 0,
      duration_ms: share * row.duration_ms,
      ...step,
    })),
  };
};

export interface Scenario {
  tracing?: Json;
  traces?: Json;
  method?: Json;
  declared?: boolean;
  interactive?: boolean;
}

/** Serve the page from fixtures. Unlisted sources answer 404 like the server. */
export async function serveTracing(
  page: Page,
  {
    tracing = healthyTracing,
    traces,
    method = { instructions: [], skills: [] },
    declared = true,
    interactive = false,
  }: Scenario = {},
) {
  const sources: Record<string, Json> = {
    shell: {
      meta: { version: "0.0.0", config_loaded: true, rung: 3 },
      hosts: ["node-1", "node-2"],
      schedules: [],
      adapters: [],
      topology: declared ? { tracing: topology } : {},
      hosts_meta: {
        "node-1": { connection_kind: "local", profile: "laptop" },
        "node-2": { connection_kind: "ssh", profile: "linux-worker" },
      },
    },
    status: { status: { hosts: [] }, governor: { state: "GREEN" } },
    tracing,
    traces: traces ?? {
      status: "ok",
      source_backend: "mlflow",
      traces: traceRows(),
    },
    sessions: {
      total_sessions: 1,
      by_harness: { claude: { count: 1, newest_utc: "2026-05-01T12:00:00Z" } },
      recent: [
        {
          session_id: "sample",
          harness: "claude",
          turn_count: 2,
          preview: "Sample session",
          updated_utc: "2026-05-01T12:00:00Z",
        },
      ],
    },
    method,
    workers: { workers: [] },
    decisions: { items: [] },
    jobs: { jobs: [] },
    control: { paused: false, block_new: false, revoke_l3: false },
    "auth/session": interactive
      ? { interactive, mode: "local_interactive", csrf_token: "fixture-token" }
      : { interactive, mode: "read_only" },
    advise: { recommendations: [] },
  };
  await page.route("**/api/**", (route) => {
    const path = new URL(route.request().url()).pathname.slice(5);
    if (path === "events")
      return route.fulfill({
        contentType: "text/event-stream",
        body: ": ready\n\n",
      });
    if (path.startsWith("traces/"))
      return route.fulfill({ json: traceStory(path.slice(7)) });
    if (path in sources) return route.fulfill({ json: sources[path] });
    return route.fulfill({ status: 404, json: { error: "not found" } });
  });
}
