// One composed, synthetic, read-only fleet for the full Studio QA pass: every
// workspace has evidence, and each scenario overrides only what it is about.
import type { Page } from "@playwright/test";
import { serveFloor } from "./floor";
import { phase2 } from "./phase2";
import { healthyTracing, traceRows, traceStory } from "./tracing";
import { evidence as base, sampled, schedules, unsampled } from "./wave2-e";

type Json = Record<string, unknown>;
const GIB = 1024 ** 3;

/** A dispatch schema without host or isolation: the picker must explain it. */
export const DISPATCH_WITHOUT_HOST = {
  action_id: "job.dispatch",
  schema: {
    type: "object",
    properties: {
      agent: { enum: ["codex", "claude"] },
      cwd: { type: "string" },
      prompt: { type: "string" },
    },
  },
};

export const CATALOG = [
  {
    action_id: "job.dispatch",
    schema: {
      type: "object",
      properties: {
        agent: { enum: ["codex", "claude"] },
        cwd: { type: "string" },
        prompt: { type: "string" },
        host: { type: "string" },
        isolation: { enum: ["worktree", "folder"] },
      },
    },
  },
  {
    action_id: "host.onboard",
    schema: { type: "object", properties: { live_updates: {} } },
  },
  { action_id: "host.live_updates_enable", schema: { type: "object" } },
  { action_id: "host.live_updates_remove", schema: { type: "object" } },
  { action_id: "mcp.proposal_decide", schema: { type: "object" } },
  { action_id: "housekeep.safe_reclaim", schema: { type: "object" } },
  { action_id: "security.watchdog_enable", schema: { type: "object" } },
];

const shell = base.shell as Json;
const status = base.status as Json;

export const fullQa: Record<string, Json> = {
  ...phase2,
  shell: {
    ...shell,
    schedules,
    topology: { tracing: { primary_host: "studio", engine: "mlflow" } },
  },
  status: {
    ...status,
    status: {
      hosts: ["studio", "builder"].map((id) => ({
        id,
        data: {
          os: "Linux",
          metrics: {
            ram_total_bytes: 32 * GIB,
            ram_used_bytes: 12 * GIB,
            swap_used_bytes: id === "builder" ? 3 * GIB : 0,
            free_disk_bytes: 240 * GIB,
            active_memory_pressure: false,
          },
        },
      })),
    },
  },
  "auth/session": {
    interactive: true,
    mode: "local_interactive",
    csrf_token: "qa-token",
  },
  actions: CATALOG as unknown as Json,
  quota: {
    status: "ready",
    providers: [
      {
        provider: "codex",
        status: "ok",
        remaining_percent: 72,
        windows: [{ id: "short", label: "5 hours", remaining_percent: 72 }],
      },
    ],
  },
  tracing: healthyTracing,
  traces: { status: "ok", source_backend: "mlflow", traces: traceRows() },
  sessions: { total_sessions: 0, by_harness: {}, recent: [] },
  method: {
    core: { lines: 42 },
    instructions: ["claude", "codex"].map((harness, i) => ({
      harness,
      sync_status: ["synced", "drifted"][i],
    })),
    hooks: [],
    skills: [
      {
        name: "verify",
        health_status: "active",
        invocations_7d: 3,
        invocations_30d: 12,
        harnesses: ["claude", "codex"],
      },
    ],
    playbooks: [],
  },
  security: {
    status: "ok",
    posture: {
      grade: "clean",
      hostnames_leaked: 0,
      paths_leaked: 0,
      secrets_leaked: 0,
      open_findings: 0,
      scanned_utc: "2026-12-19T09:00:00Z",
    },
    watchdog: { installed: true, platform: "launchd", interval_seconds: 900 },
    sensors: [],
    findings: [],
  },
  network: {
    hosts: [sampled("studio"), sampled("builder", { direct: 0, relay: 2 })],
  },
};

/** One open alert, so the toolbar also carries the Alerts badge. */
export const ALERTS: Record<string, Json> = {
  shell: {
    ...(fullQa.shell as Json),
    meta: { ...(shell.meta as Json), notifications_studio_enabled: true },
  },
  notifications: {
    enabled: true,
    coverage: "complete",
    active_alerts_count: 1,
    events: [
      {
        id: "n1",
        kind: "host_pressure",
        severity: "warn",
        source_host: "builder",
        observed_utc: "2026-12-19T09:00:00Z",
        summary: "Swap is high",
      },
    ],
  },
};

export { sampled, unsampled };

/** Serve the fleet. An unserved source answers 404, as the real server does. */
export async function serveFleet(
  page: Page,
  overrides: Record<string, Json | null> = {},
) {
  const sources = Object.entries({ ...fullQa, ...overrides }).filter(
    ([, body]) => body !== null,
  );
  await serveFloor(page, Object.fromEntries(sources));
  // Registered last, so it answers trace stories before the catch-all.
  await page.route("**/api/traces/*", (route) =>
    route.fulfill({
      json: traceStory(new URL(route.request().url()).pathname.slice(12)),
    }),
  );
}
