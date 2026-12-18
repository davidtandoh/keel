// A seeded fleet for the Floor: one healthy hub, one host low on disk, one
// healthy worker and one unreachable laptop. `solo` is the Day-0 machine.
import type { Page } from "@playwright/test";

const GIB = 1024 ** 3;
const resources = {
  max_ram_used_percent: 85,
  red_ram_used_percent: 95,
  max_swap_mb: 1024,
  min_free_disk_gb: 20,
  max_concurrent_workers: 4,
  worker_idle_timeout_s: 900,
};
const meta = (
  connection_kind: string,
  profile: string,
  roles: string[] = [],
) => ({
  connection_kind,
  profile,
  roles,
  capabilities: ["docker", "gpu"],
  resources,
});
const metrics = (freeDisk: number, load: number, active: number) => ({
  ram_total_bytes: 32 * GIB,
  ram_used_bytes: 12 * GIB,
  swap_used_bytes: 0,
  free_disk_bytes: freeDisk * GIB,
  load_1m: load,
  cpu_cores: 8,
  active_workers: active,
});
const present = (hosts: string[]) => ({
  hosts: Object.fromEntries(hosts.map((id) => [id, { present: true }])),
});

const HOSTS: Record<string, ReturnType<typeof meta>> = {
  station: meta("local", "station", ["control_plane", "trace_store"]),
  "builder-1": meta("ssh", "linux-worker"),
  "builder-2": meta("ssh", "linux-worker"),
  travel: meta("ssh", "laptop"),
};

export function floorEvidence(solo = false): Record<string, unknown> {
  const ids = solo ? ["station"] : Object.keys(HOSTS);
  const reports = [
    { id: "station", data: { os: "Linux", metrics: metrics(240, 2.1, 2) } },
    { id: "builder-1", data: { os: "Linux", metrics: metrics(14, 6.4, 3) } },
    { id: "builder-2", data: { os: "Linux", metrics: metrics(310, 0.6, 1) } },
    { id: "travel", error: "unreachable" },
  ];
  return {
    shell: {
      meta: { version: "0.0.0", config_loaded: true, rung: solo ? 1 : 3 },
      hosts: ids,
      schedules: [],
      adapters: [],
      topology: solo
        ? {}
        : {
            control_plane: {
              omnigent_host: "station",
              exposure: "tailscale-serve",
            },
            tracing: {
              primary_host: "station",
              export_from: ["builder-1", "builder-2"],
              engine: "mlflow",
              port: 5599,
              redactor_port: 5052,
            },
          },
      hosts_meta: Object.fromEntries(ids.map((id) => [id, HOSTS[id]])),
    },
    status: {
      status: { hosts: reports.filter(({ id }) => ids.includes(id)) },
      governor: { state: "GREEN", allow_background_spawns: true, reasons: [] },
      tool_matrix: {
        claude: present(["station", "builder-1"]),
        gh: present(["station"]),
      },
    },
    quota: {
      providers: [
        { provider: "claude", status: "ok", remaining_percent: 72 },
        { provider: "codex", status: "low", remaining_percent: 12 },
      ],
    },
    tracing: { healthy: true, warnings: [], harnesses: {} },
    workers: { workers: [] },
    control: { paused: false, block_new: false, revoke_l3: false },
    decisions: { items: [] },
    "auth/session": { interactive: false, mode: "read_only" },
    jobs: { jobs: [] },
    advise: { recommendations: [] },
    accounts: { summary: {}, profiles: [], hosts: [] },
    coordinators: { hosts: [], recommendations: [] },
    network: { hosts: [] },
    factories: { factories: [] },
    loops: { milestones: [] },
    "front-door": { enabled: false },
  };
}

/** Serve one evidence set and answer 404 for every other source. */
export async function serveFloor(page: Page, evidence = floorEvidence()) {
  await page.route("**/api/**", (route) => {
    const path = new URL(route.request().url()).pathname.slice(5);
    if (path === "events")
      return route.fulfill({
        contentType: "text/event-stream",
        body: ": ready\n\n",
      });
    if (path in evidence) return route.fulfill({ json: evidence[path] });
    return route.fulfill({ status: 404, json: { error: "not found" } });
  });
}
