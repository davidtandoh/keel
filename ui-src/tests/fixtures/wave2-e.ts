// Machines, Projects and Network evidence for the wave 2 lane E checks.
import type { Page } from "@playwright/test";

type Json = Record<string, unknown>;
const GIB = 1024 ** 3;
const resources = {
  max_ram_used_percent: 85,
  red_ram_used_percent: 95,
  max_swap_mb: 1024,
  min_free_disk_gb: 20,
};
const tool = (local: string | null, remote: string | null, drift = false) => ({
  hosts: {
    studio: { present: local != null, version: local },
    builder: { present: remote != null, version: remote },
  },
  drift,
});

const stage = (passed: boolean, extra: Json = {}) => ({
  instruction_file: "AGENTS.md",
  instruction_lines: passed ? 64 : 182,
  under_100_lines: passed,
  duplicate_headings: false,
  has_docs: passed,
  has_build: passed,
  has_tests: passed,
  has_gitignore: passed,
  has_lockfile: true,
  broken_doc_links: 0,
  ...extra,
});
const project = (name: string, extra: Json = {}): Json => ({
  name,
  path: `/workspace/${name}`,
  kind: "member_repo",
  context_hub: "method-hub",
  health_score: 90,
  catalog: { kind: "component", system: "platform", lifecycle: "production" },
  delivery: {
    branch: "main",
    worktree_count: 1,
    dirty: false,
    stack: ["Rust"],
  },
  stage_0: stage(true),
  hub_audit: { sections: [], missing_sections: [], placeholder_count: 0 },
  proposals: [],
  ...extra,
});

export const PROJECTS = [
  project("method-hub", {
    kind: "context_hub",
    context_hub: null,
    health_score: 95,
    delivery: { branch: "main", worktree_count: 1, stack: ["Markdown"] },
  }),
  project("payments-api", {
    kind: "unlinked",
    context_hub: null,
    catalog: undefined,
    health_score: 40,
    delivery: {
      branch: "master",
      worktree_count: 3,
      dirty: true,
      stack: ["Python"],
    },
    stage_0: stage(false, { broken_doc_links: 2 }),
    proposals: [
      {
        priority: 1,
        kind: "stage_0",
        title: "Add repository basics",
        detail: "Add tests, a .gitignore",
      },
    ],
  }),
  project("web-client", {
    health_score: 70,
    catalog: undefined,
    delivery: {
      branch: "feature/checkout",
      worktree_count: 1,
      stack: ["TypeScript"],
    },
    stage_0: stage(true, { has_tests: false }),
  }),
  project("agent-runtime"),
  project("docs-site", {
    health_score: 80,
    stage_0: stage(true, { broken_doc_links: 4 }),
    delivery: { branch: "main", worktree_count: 1, stack: ["Astro"] },
  }),
];

const sample = (at: number, extra: Json = {}) => ({
  timestamp: at,
  gateway: true,
  gateway_mtu: true,
  ipv4: true,
  ipv6: false,
  dns: true,
  https4: true,
  https6: false,
  udp: true,
  stun_ipv4: true,
  stun_ipv6: null,
  tailnet_running: true,
  mapping_varies: false,
  direct: 2,
  relay: 0,
  active_peers: 2,
  rx_bps: 250000,
  tx_bps: 90000,
  tail_rx_bps: 42000,
  tail_tx_bps: 12000,
  load_1m: 1.4,
  route_kind: "ethernet",
  ...extra,
});
const UNSAMPLED =
  "network receipt unavailable (sampler not installed or host unreachable)";
export const unsampled = (id: string) => ({ id, error: UNSAMPLED });
export function sampled(id: string, extra: Json = {}) {
  const now = Math.floor(Date.now() / 1000);
  return {
    id,
    data: {
      version: 1,
      latest: sample(now - 20, extra),
      recent: Array.from({ length: 30 }, (_, i) =>
        sample(now - 20 - (29 - i) * 60, i === 29 ? extra : {}),
      ),
      counts_24h: Object.fromEntries(
        ["gateway", "gateway_mtu", "ipv4", "dns", "https4", "udp"].map(
          (key) => [key, { ok: 1438, failed: 2, unknown: 0 }],
        ),
      ),
      samples_24h: 1440,
    },
  };
}

const profile = (host: string, id: string, extra: Json = {}) => ({
  host,
  id,
  label: id,
  harness: id.split("-")[0],
  exists: true,
  auth_state: "signed_in",
  needs_attention: false,
  trace_aligned: true,
  pak_drifted: false,
  remaining_percent: 72,
  windows: [],
  ...extra,
});
const remediation = (host: string, id: string, action: string) => ({
  action_id: action,
  label: "Sign in via provider CLI",
  run_host: host,
  interactive: true,
  command_hint: "codex login",
  action_params: { host, profile_id: id, provider: id.split("-")[0] },
});

/** Timers on both platforms, for audits that must cover the schedule timeline. */
export const schedules: Json[] = [
  {
    id: "nightly-housekeep",
    kind: "housekeep",
    cron: "0 3 * * *",
    dry_run: true,
    platforms_by_host: { studio: "launchd" },
  },
  {
    id: "hourly-sync",
    kind: "fleet_sync",
    cron: "0 * * * *",
    dry_run: false,
    platforms_by_host: { builder: "systemd" },
  },
];

export const evidence: Record<string, Json> = {
  shell: {
    meta: { version: "0.1.1", config_loaded: true, rung: 3 },
    hosts: ["studio", "builder"],
    schedules: [],
    topology: { tracing: { primary_host: "studio", engine: "mlflow" } },
    adapters: [
      { slot: "glass", layer: "delivery", choice: "rex", status: "configured" },
      {
        slot: "knowledge",
        layer: "knowledge",
        choice: "git-markdown-fts",
        status: "configured",
      },
    ],
    hosts_meta: {
      studio: {
        connection_kind: "local",
        roles: ["control_plane"],
        resources,
      },
      builder: { connection_kind: "ssh", resources },
    },
  },
  status: {
    status: {
      hosts: ["studio", "builder"].map((id) => ({
        id,
        data: {
          os: "Linux",
          metrics: {
            ram_total_bytes: 32 * GIB,
            ram_used_bytes: 12 * GIB,
            swap_used_bytes: 0,
            free_disk_bytes: 240 * GIB,
          },
        },
      })),
    },
    governor: { state: "GREEN", allow_background_spawns: true, reasons: [] },
    tool_matrix: {
      agy: tool("1.2.0", "1.2.0"),
      claude: tool("2.3.1", "2.3.1"),
      codex: tool("0.60.0", "0.58.0", true),
      gh: tool("2.80.0", "2.80.0"),
      git: tool("2.51.0", null),
      rust: tool("1.100.0", "1.100.0"),
      uv: tool("0.9.1", "0.9.1"),
    },
  },
  accounts: {
    summary: { signed_in: 1, total_checks: 4, needs_attention: 2 },
    hosts: [
      { host: "studio", reachable: true },
      { host: "builder", reachable: true },
    ],
    profiles: [
      profile("studio", "claude-default"),
      profile("studio", "codex-default", {
        auth_state: "sign_in_required",
        needs_attention: true,
        remaining_percent: null,
        trace_aligned: false,
        recovery_command: "codex login",
        remediation: remediation(
          "studio",
          "codex-default",
          "account.guided_auth",
        ),
      }),
      profile("builder", "claude-default", {
        auth_state: "refresh_required",
        needs_attention: true,
        remaining_percent: 40,
        pak_drifted: true,
        recovery_command: "claude",
        remediation: remediation(
          "builder",
          "claude-default",
          "account.refresh_token",
        ),
      }),
      profile("builder", "codex-default", {
        auth_state: "unavailable",
        remaining_percent: null,
        trace_aligned: false,
        recovery_command: "keel accounts --json",
      }),
    ],
  },
  inspect: {
    inspect: {
      estimated_reclaimable_bytes: 3 * GIB,
      hosts: [
        {
          id: "studio",
          finding_groups: {
            dev_cache: {
              count: 4,
              estimated_reclaimable_bytes: 3 * GIB,
              sample_paths: ["/workspace/cache"],
            },
          },
        },
      ],
    },
  },
  tracing: { healthy: true, warnings: [], harnesses: {} },
  quota: { status: "ready", providers: [] },
  advise: { recommendations: [] },
  workers: { workers: [] },
  control: { paused: false, block_new: false, revoke_l3: false },
  decisions: { items: [], generated_utc: "2026-12-17T12:00:00Z" },
  "auth/session": { interactive: false, mode: "read_only" },
  jobs: { jobs: [] },
  factories: { factories: [] },
  loops: { milestones: [] },
  coordinators: { hosts: [] },
  ci: { status: "ready", recent_runs: [] },
  "front-door": { enabled: false },
  projects: { workspace_root: "/workspace", hubs: 1, projects: PROJECTS },
  network: { hosts: [unsampled("studio"), unsampled("builder")] },
};

/** Serve the fixture. An unserved source answers 404, as the real server does. */
export async function serve(page: Page, overrides: Record<string, Json> = {}) {
  const sources: Record<string, Json> = { ...evidence, ...overrides };
  await page.route("**/api/**", (route) => {
    const path = new URL(route.request().url()).pathname.slice(5);
    if (path === "events")
      return route.fulfill({
        contentType: "text/event-stream",
        body: ": ready\n\n",
      });
    return path in sources
      ? route.fulfill({ json: sources[path] })
      : route.fulfill({ status: 404, json: { error: "not found" } });
  });
}
