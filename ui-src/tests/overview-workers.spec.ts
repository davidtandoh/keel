import { test, expect, type Page } from "@playwright/test";

const host = {
  connection_kind: "local",
  profile: "laptop",
  resources: {
    max_ram_used_percent: 85,
    red_ram_used_percent: 95,
    max_swap_mb: 1024,
    min_free_disk_gb: 20,
  },
};
const GIB = 1024 ** 3;
const dispatchCommand =
  "codex headless worker in /workspace/sample (prompt redacted)";

/** One machine, no agents, in an interactive loopback console. */
async function serve(
  page: Page,
  configLoaded: boolean,
  posts: { path: string; body: unknown }[] = [],
) {
  const evidence: Record<string, unknown> = {
    shell: {
      meta: { version: "0.0.0", config_loaded: configLoaded, rung: 1 },
      hosts: ["node-1"],
      schedules: [],
      topology: {},
      adapters: [],
      hosts_meta: { "node-1": host },
    },
    status: {
      status: {
        hosts: [
          {
            id: "node-1",
            data: {
              metrics: {
                ram_total_bytes: 32 * GIB,
                ram_used_bytes: 31 * GIB,
                swap_used_bytes: 0,
                free_disk_bytes: 240 * GIB,
              },
            },
          },
        ],
      },
      governor: { state: "RED", reasons: ["RAM at limit"] },
      tool_matrix: {},
    },
    workers: { workers: [] },
    decisions: { items: [] },
    control: { paused: false, block_new: false },
    jobs: { jobs: [] },
    loops: { milestones: [] },
    factories: { factories: [] },
    quota: { providers: [] },
    projects: { projects: [{ name: "sample", path: "/workspace/sample" }] },
    "auth/session": { interactive: true, csrf_token: "fixture" },
    "setup/state": { config_exists: false },
  };
  await page.route("**/api/**", (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname.slice(5);
    if (request.method() === "POST") {
      posts.push({ path, body: request.postDataJSON() });
      return route.fulfill({
        json: {
          plan_id: "plan-1",
          action_id: "job.dispatch",
          summary: "Dispatch headless worker",
          command_preview: dispatchCommand,
          blast_radius: "Worker may edit the selected workspace directory",
          affected_paths: ["/workspace/sample"],
          requires_confirm: true,
        },
      });
    }
    if (path === "events")
      return route.fulfill({
        contentType: "text/event-stream",
        body: ": ready\n\n",
      });
    return path in evidence
      ? route.fulfill({ json: evidence[path] })
      : route.fulfill({ status: 404, json: { error: "not found" } });
  });
}

test("Day-0 opens the guarded fleet.init preview from one primary button", async ({
  page,
}) => {
  const posts: { path: string; body: unknown }[] = [];
  await serve(page, false, posts);
  await page.goto("/");
  const overview = page.locator("#overview");
  await expect(overview.locator(".primary")).toHaveText("Create fleet config");
  await overview.getByRole("button", { name: "Create fleet config" }).click();
  const drawer = page.locator("#drawer");
  await expect(drawer).toContainText("Review change");
  await expect(
    drawer.getByRole("button", { name: "Create fleet config" }),
  ).toBeVisible();
  expect(posts).toEqual([
    {
      path: "actions/plan",
      body: { action_id: "fleet.init", params: { profile: "laptop" } },
    },
  ]);
});

test("Run doctor re-probes and keeps its results beside the step", async ({
  page,
}) => {
  await serve(page, true);
  await page.goto("/");
  const probe = page.waitForRequest("**/api/status?refresh=1");
  await page.getByRole("button", { name: "Run doctor" }).click();
  await probe;
  await expect(page.getByText("Updated.")).toBeVisible();
  const results = page.getByLabel("Doctor results");
  await expect(results).toContainText("RAMCritical");
  await expect(results).toContainText("DiskOK");
});

test("Start a worker plans a dispatch and never confirms it alone", async ({
  page,
}) => {
  const posts: { path: string; body: unknown }[] = [];
  await serve(page, true, posts);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/#/workers");
  const workers = page.locator("#workers");
  await expect(workers.getByText("No milestones running")).toHaveCount(0);
  await expect(workers.locator("table")).toHaveCount(0);
  expect(await workers.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
    true,
  );
  await workers.getByRole("button", { name: "Start a worker" }).click();
  // P3-1: the project is picked from a list, never typed.
  const picker = page.getByRole("dialog", { name: "Start a worker" });
  await picker.getByRole("radio", { name: /sample/ }).check();
  await picker.getByLabel("Task").fill("Fix the tests");
  const drawer = page.locator("#drawer");
  const command = drawer.getByText(dispatchCommand, { exact: true });
  await picker.getByText("Start an interactive session instead").click();
  await expect(picker.locator("code")).toHaveText(
    "cd /workspace/sample && codex",
  );
  await expect(picker.locator("code")).toBeVisible();
  await picker.getByRole("button", { name: "Review plan" }).click();
  await expect(picker).toBeHidden();
  await expect(page.getByRole("button", { name: "Start Codex" })).toBeVisible();
  await expect(
    drawer.getByRole("heading", {
      name: "Ready to start: Codex on this machine in sample, in the existing folder",
    }),
  ).toBeVisible();
  await expect(
    drawer.getByRole("heading", { name: "What this can touch" }),
  ).toBeVisible();
  // The server keeps its redacted headless preview behind Details.
  const internals = [
    command,
    drawer.getByText("job.dispatch", { exact: true }),
    drawer.getByText("Awaiting confirm", { exact: true }),
  ];
  for (const item of internals) await expect(item).toBeHidden();
  await drawer.getByText("Details", { exact: true }).click();
  for (const item of internals) await expect(item).toBeVisible();
  expect(posts).toEqual([
    {
      path: "actions/plan",
      body: {
        action_id: "job.dispatch",
        params: {
          agent: "codex",
          cwd: "/workspace/sample",
          prompt: "Fix the tests",
        },
      },
    },
  ]);
});
