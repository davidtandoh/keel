import { test, expect, type Page } from "@playwright/test";
import { pinFromRow, workerDetail } from "./fixtures/workers";
// Workspaces open with the number keys 1 to 9.
const WORKSPACES = [
  { id: "overview", label: "Overview" },
  { id: "floor", label: "Floor" },
  { id: "machines", label: "Machines" },
  { id: "network", label: "Network" },
  { id: "workers", label: "Workers" },
  { id: "flows", label: "Tracing" },
  { id: "method", label: "Method" },
  { id: "projects", label: "Projects" },
  { id: "decisions", label: "Decisions" },
];
const show = async (page: Page, name: string) => {
  // Studio writes the workspace fragment when its keyboard effects mount.
  await page.waitForURL((url) => url.hash.startsWith("#/"));
  const index = WORKSPACES.findIndex(
    (w) => w.id === name.toLowerCase() || w.label === name,
  );
  return page.keyboard.press(String(index + 1));
};
const workers = [
  {
    host: "node-1",
    pid: 41,
    harness: "codex",
    state: "working",
    branch: "feature/sample",
    worktree: "/workspace/sample",
    current_action: "Running checks",
    cpu_percent: 12,
    rss_mb: 128,
  },
  {
    host: "node-2",
    pid: 42,
    harness: "claude",
    state: "idle",
    branch: "feature/review",
    worktree: "/workspace/review",
    current_action: "Awaiting review",
    cpu_percent: 1,
    rss_mb: 80,
  },
];
const evidence: Record<string, unknown> = {
  shell: {
    meta: { version: "0.0.0", config_loaded: true, rung: 3 },
    hosts: ["node-1", "node-2"],
    schedules: [],
    topology: {
      tracing: {
        primary_host: "node-1",
        export_from: ["node-2"],
        engine: "mlflow",
      },
    },
    adapters: [
      {
        slot: "glass",
        layer: "delivery",
        choice: "herdr",
        status: "configured",
      },
      {
        slot: "knowledge",
        layer: "knowledge",
        choice: "git-markdown-fts",
        status: "configured",
      },
      {
        slot: "secrets",
        layer: "guardrails",
        choice: "review-gate",
        status: "contract-only",
      },
      {
        slot: "front_door",
        layer: "visibility",
        choice: "none",
        status: "disabled",
      },
    ],
    hosts_meta: {
      "node-1": {
        connection_kind: "local",
        roles: ["control_plane"],
        profile: "laptop",
        resources: {
          max_ram_used_percent: 85,
          red_ram_used_percent: 95,
          max_swap_mb: 1024,
          min_free_disk_gb: 20,
        },
        swap_red_bytes: 3221225472,
      },
      "node-2": {
        connection_kind: "ssh",
        profile: "linux-worker",
        resources: {
          max_ram_used_percent: 85,
          red_ram_used_percent: 95,
          max_swap_mb: 1024,
          min_free_disk_gb: 20,
        },
        swap_red_bytes: 3221225472,
      },
    },
  },
  status: {
    status: {
      hosts: ["node-1", "node-2"].map((id) => ({
        id,
        data: {
          os: "Linux",
          metrics: {
            ram_total_bytes: 32 * 1024 ** 3,
            ram_used_bytes: 12 * 1024 ** 3,
            swap_used_bytes: 0,
            free_disk_bytes: 240 * 1024 ** 3,
          },
        },
      })),
    },
    governor: { state: "GREEN", allow_background_spawns: true, reasons: [] },
    tool_matrix: {
      git: {
        hosts: {
          "node-1": { present: true, version: "2.49" },
          "node-2": { present: true, version: "2.49" },
        },
        drift: false,
      },
      rust: {
        hosts: {
          "node-1": { present: true, version: "1.100" },
          "node-2": { present: true, version: "1.99" },
        },
        drift: true,
      },
    },
  },
  quota: {
    status: "ready",
    providers: [
      {
        provider: "codex",
        status: "ready",
        windows: [
          { id: "short", label: "5 hours", remaining_percent: 72 },
          { id: "long", label: "7 days", remaining_percent: 44 },
        ],
      },
    ],
  },
  ci: {
    status: "ready",
    used_minutes: 120,
    included_minutes: 2000,
    recent_runs: [
      { name: "Static checks", repo: "sample", conclusion: "success" },
    ],
  },
  tracing: {
    healthy: true,
    warnings: [],
    harnesses: {
      claude: { aligned: true, setup_hint: "keel tracing status" },
      codex: { present: false, setup_hint: "keel tracing setup" },
      antigravity: {
        status: "auth_required",
        setup_hint: "keel tracing status",
      },
    },
    topology: { redactor_port: 5052 },
    collector: { ready: { http_status: 200 } },
    storage_diagnostics: { status: "healthy" },
  },
  workers: { workers },
  projects: {
    projects: [
      {
        name: "sample",
        path: "/workspace/sample",
        catalog: { system: "Platform", lifecycle: "active" },
        delivery: { branch: "main" },
        health_score: 95,
        stage_0: { broken_doc_links: 0 },
        hub_audit: { missing_sections: [] },
        kind: "service",
      },
    ],
  },
  method: {
    core: { lines: 42 },
    instructions: ["claude", "codex", "kiro", "antigravity"].map((h, i) => ({
      harness: h,
      sync_status: ["synced", "drifted", "local_only", "missing"][i],
    })),
    hooks: [
      {
        stage: "PreToolUse",
        role: "guard",
        name: "protect",
        wired_harnesses: ["claude"],
      },
      {
        stage: "PostToolUse",
        role: "advisor",
        name: "observe",
        wired_harnesses: ["codex"],
      },
    ],
    skills: ["active", "review_needed", "dormant", "unobserved"].map(
      (health_status, i) => ({
        name: ["verify", "review", "archive", "plan"][i],
        health_status,
        invocations_7d: 3,
        invocations_30d: 12,
        harnesses: ["claude", "codex"],
      }),
    ),
    playbooks: [{ name: "Testing", description: "Verify observable outcomes" }],
  },
  control: { paused: false, block_new: false, revoke_l3: false },
  decisions: { items: [], generated_utc: "2026-05-01T12:34:56Z" },
  "auth/session": { interactive: false, mode: "read_only" },
  jobs: { jobs: [] },
  advise: { recommendations: [] },
  "front-door": { enabled: false },
  accounts: {
    summary: { signed_in: 0, total_checks: 0, needs_attention: 0 },
    profiles: [],
    hosts: [],
  },
  coordinators: { hosts: [] },
  network: { hosts: [] },
  factories: { factories: [] },
  loops: {
    milestones: [
      {
        milestone_id: "sample",
        phase: { kind: "paused", previous_phase: { kind: "building" } },
      },
    ],
  },
};
test.beforeEach(async ({ page }) => {
  await page.route("**/api/**", (route) => {
    const path = new URL(route.request().url()).pathname.slice(5);
    if (path === "events")
      return route.fulfill({
        contentType: "text/event-stream",
        body: ": ready\n\n",
      });
    if (path === "workers/activity")
      return route.fulfill({
        json: {
          events: [
            {
              kind: "tool",
              label: "Run checks",
              preview: "All checks passed",
              timestamp: "12:00",
            },
          ],
        },
      });
    if (path in evidence) return route.fulfill({ json: evidence[path] });
    // An unserved source answers 404, as the real server does.
    return route.fulfill({ status: 404, json: { error: "not found" } });
  });
});
for (const theme of ["dark", "light"])
  test(`${theme} shell draws the rail and all nine workspaces`, async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.addInitScript(
      (theme) => localStorage.setItem("keel.theme", theme),
      theme,
    );
    await page.goto("/");
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    const rail = page.getByRole("complementary", { name: "Keel navigation" });
    await expect(rail.getByRole("link", { name: "Keel" })).toBeVisible();
    // The rail footer reads the shared fleet headline, never a bare GREEN.
    await expect(rail.locator("summary .rail-state")).toHaveText("All clear");
    await expect(rail.getByText("Fleet")).toBeVisible();
    for (const workspace of WORKSPACES) {
      await rail.getByRole("button", { name: workspace.label }).click();
      await expect(page.locator(`#${workspace.id}`)).toBeVisible();
      if (workspace.id === "decisions") {
        await expect(
          page.getByRole("heading", { name: "Nothing needs you" }),
        ).toBeVisible();
        await expect(
          page.getByText("Approvals and sign-ins will appear here."),
        ).toBeVisible();
      }
      expect(
        await page.evaluate(() => ({
          x: document.documentElement.scrollWidth - innerWidth,
          y: document.documentElement.scrollHeight - innerHeight,
        })),
      ).toEqual({ x: 0, y: 0 });
    }
    expect(errors).toEqual([]);
  });
test("Day-0 single-host shell starts with four core views and discloses all on demand", async ({
  page,
}) => {
  await page.route("**/api/shell", (route) =>
    route.fulfill({
      json: {
        ...(evidence.shell as object),
        hosts: ["node-1"],
        hosts_meta: {
          "node-1": (evidence.shell as { hosts_meta: Record<string, unknown> })
            .hosts_meta["node-1"],
        },
      },
    }),
  );
  await page.goto("/");
  const rail = page.getByRole("complementary", { name: "Keel navigation" });
  await expect(rail.getByRole("button", { name: "Overview" })).toBeVisible();
  await expect(rail.getByRole("button", { name: "Workers" })).toBeVisible();
  await expect(rail.getByRole("button", { name: "Machines" })).toBeVisible();
  await expect(rail.getByRole("button", { name: "Tracing" })).toBeVisible();
  await expect(rail.getByRole("button", { name: "Decisions" })).toHaveCount(0);
  await expect(rail.getByRole("button", { name: "Method" })).toHaveCount(0);
  const overview = page.getByRole("region", { name: "Overview" });
  await expect(overview.getByRole("heading", { level: 1 })).toHaveText(
    "All clear",
  );
  await expect(overview.getByText("Nothing waiting")).toBeVisible();
  await expect(
    overview.getByRole("button", { name: /Open Floor|Network|Quota/ }),
  ).toHaveCount(0);
  const card = overview.locator(".ov-host");
  expect(
    await card.evaluate((el) => el.clientWidth / el.parentElement!.clientWidth),
  ).toBeGreaterThan(0.98);
  await page.emulateMedia({ reducedMotion: "reduce" });
  await expect(card).toHaveCSS("transition-duration", "0s");
  const toggle = rail.getByRole("button", { name: /Show all views/ });
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await toggle.click();
  await expect(
    rail.getByRole("button", { name: "Show fewer views" }),
  ).toHaveAttribute("aria-expanded", "true");
  await expect(rail.getByRole("button", { name: "Decisions" })).toBeVisible();
  await expect(rail.getByRole("button", { name: "Method" })).toBeVisible();
});
test("a failed source cannot leave a green verdict after refresh", async ({
  page,
}) => {
  await page.goto("/");
  const heading = page.locator("#overview h1");
  await expect(heading).toHaveText("All clear");
  await page.route("**/api/jobs**", (route) =>
    route.fulfill({ status: 503, json: { error: "unavailable" } }),
  );
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(heading).toHaveText("Some checks are unavailable");
  await expect(page.locator("#overview .primary")).toHaveText("View details");
  await page.getByRole("button", { name: "View details" }).click();
  await expect(page.locator("#drawer")).toContainText(
    "1 data source unavailable",
  );
  await page.unroute("**/api/jobs**");
  await page.getByRole("button", { name: "Refresh checks" }).click();
  await expect(heading).toHaveText("All clear");
});
test("single machine setup stays focused and fits a narrow screen", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.route("**/api/shell", (route) =>
    route.fulfill({
      json: {
        ...(evidence.shell as object),
        meta: { config_loaded: false },
        hosts: ["node-1"],
        topology: {},
        hosts_meta: {
          "node-1": (evidence.shell as { hosts_meta: Record<string, unknown> })
            .hosts_meta["node-1"],
        },
      },
    }),
  );
  await page.route("**/api/workers", (route) =>
    route.fulfill({ json: { workers: [] } }),
  );
  await page.goto("/");
  const overview = page.locator("#overview");
  await expect(overview.getByRole("heading", { level: 1 })).toHaveText(
    "Let's set up this machine",
  );
  await expect(overview.getByRole("listitem")).toHaveCount(3);
  const step = overview.locator('[aria-current="step"]');
  const title = await step.locator("strong").boundingBox();
  const hint = await step.locator("p.hint").boundingBox();
  expect(hint!.x).toBe(title!.x);
  expect(hint!.width).toBe(title!.width);
  await expect(overview.locator("code")).toHaveText("keel init --write");
  await expect(page.getByRole("alert")).toHaveCount(0);
  await overview.getByRole("button", { name: "Hide setup" }).click();
  await expect(
    overview.getByRole("region", { name: "Control summary" }),
  ).toBeVisible();
  await overview.getByRole("button", { name: "Setup", exact: true }).click();
  await overview.getByText("Show command").click();
  await expect(
    overview.getByRole("button", { name: "Copy keel init --write" }),
  ).toBeVisible();
  expect(
    await overview.evaluate((el) => el.scrollWidth <= el.clientWidth),
  ).toBe(true);
});
test("the console opens in Obsidian Dark by default", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
});
test("keyboard palette, split dock and persisted theme", async ({ page }) => {
  await page.goto("/");
  await show(page, "Workers");
  const rows = page.locator(".worker-row");
  await pinFromRow(page, rows.first());
  await pinFromRow(page, rows.nth(1));
  const dock = page.getByRole("complementary", { name: "Watching 2 agents" });
  await expect(dock).toBeVisible();
  await expect(dock.getByText("Agent driving", { exact: true })).toHaveCount(2);
  await page.getByRole("combobox", { name: "Theme" }).selectOption("light");
  await page.reload();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await expect(dock).toBeVisible();
  await page.keyboard.press("Control+k");
  await page
    .getByRole("combobox", { name: "Search commands" })
    .fill("projects");
  await page.keyboard.press("Enter");
  await expect(
    page.getByRole("heading", { name: "Projects", exact: true }),
  ).toBeVisible();
  await expect(dock.locator(".tray-chip")).toHaveCount(2);
  await show(page, "Workers");
  await page.getByRole("button", { name: "Minimize", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Restore dock" }),
  ).toBeVisible();
});

test("terminal renders under strict CSP with input locked", async ({
  page,
}) => {
  const violations: string[] = [];
  page.on("console", (message) => {
    if (
      message.type() === "error" &&
      message.text().includes("Content Security Policy")
    )
      violations.push(message.text());
  });
  await page.routeWebSocket("**/api/workers/*/terminal", (socket) => {
    socket.send(Buffer.from("Watch terminal ready\r\n"));
  });
  await page.goto("/");
  await show(page, "Workers");
  await page.locator(".worker-row").first().click();
  await page.getByRole("tab", { name: "Terminal", exact: true }).click();
  await expect(page.locator(".xterm-rows")).toContainText(
    "Watch terminal ready",
  );
  expect(
    violations,
    JSON.stringify(await page.locator("style").allTextContents()),
  ).toEqual([]);
});

test("CLI reservation requires milestone + confirmation on loop workers and release returns to Watch Mode", async ({
  page,
}) => {
  await page.route("**/api/workers", (route) =>
    route.fulfill({
      json: {
        workers: workers.map((w, idx) =>
          idx === 0 ? { ...w, has_loop_lease: true } : w,
        ),
      },
    }),
  );
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({
      json: {
        interactive: true,
        mode: "local_interactive",
        csrf_token: "fixture-token",
      },
    }),
  );
  await page.route("**/api/workers/*/takeover", (route) =>
    route.fulfill({
      json: {
        write_enabled: false,
        terminal_transport: "cli_only",
        mode: "takeover",
        milestone: "m1-feature",
        receipt: {},
      },
    }),
  );
  await page.route("**/api/workers/*/handback", (route) =>
    route.fulfill({
      json: {
        write_enabled: false,
        mode: "watch",
        milestone: "m1-feature",
        receipt: {},
      },
    }),
  );
  await page.goto("/");
  await show(page, "Workers");
  const roster = page.locator("#workers .worker-table");
  await expect(roster.getByRole("columnheader")).toHaveCount(0);
  await expect(
    roster.getByRole("button", { name: /^(Watch|Watching|Take control)$/ }),
  ).toHaveCount(0);
  await roster
    .getByRole("row", { name: /feature\/sample/ })
    .locator(".worker-summary")
    .click();
  await expect(page.locator("#drawer")).not.toHaveClass(/is-open/);
  const pane = workerDetail(page);
  await pane.getByRole("button", { name: "Take control" }).click();
  const dialog = page.getByRole("dialog", { name: "Take control?" });
  await expect(dialog).toBeVisible();
  await expect(
    dialog.getByRole("button", { name: "Take control" }),
  ).toBeDisabled();
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click();
  await page.getByRole("tab", { name: "Terminal", exact: true }).click();
  const keyboard = page.locator(".xterm-helper-textarea");
  await expect(keyboard).toHaveAttribute("readonly", "");
  await pane.getByRole("button", { name: "Take control" }).click();
  await expect(dialog.getByText("Add a task ID to continue.")).toBeVisible();
  await dialog.getByLabel("Task ID").fill("m1-feature");
  await dialog
    .getByLabel("Why are you taking over?")
    .fill("Inspect blocked command");
  await dialog.getByRole("button", { name: "Take control" }).click();
  await expect(pane.locator(".mode-line")).toContainText("You're in control");
  await expect(pane.locator(".mode-line button")).toHaveCount(1);
  await expect(
    pane.getByRole("button", { name: "Watch", exact: true }),
  ).toHaveCount(0);
  await expect(keyboard).toHaveAttribute("readonly", "");
  await expect(pane.locator(".mode-line")).toContainText(
    "Continue in your own terminal",
  );
  await expect(pane.locator(".mode-line")).not.toContainText(
    /lease|Server granted/i,
  );
  await expect(pane.getByRole("note", { name: "CLI attach" })).toBeHidden();
  await pane.getByText("Details", { exact: true }).click();
  await pane.getByText("Continue in your terminal", { exact: true }).click();
  await expect(pane.getByRole("note", { name: "CLI attach" })).toBeVisible();
  await pane.getByRole("button", { name: "Hand back" }).click();
  await expect(pane.locator(".mode-line")).toContainText("Agent driving");
});

test("mechanisms respond to the keyboard and open inspectors", async ({
  page,
}) => {
  await page.goto("/");
  await show(page, "Machines");
  await expect(
    page.getByRole("group", { name: "Factory stack with five layers" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Collapse stack" }).click();
  await expect(
    page.getByRole("button", { name: "Explode stack" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Sync fleet", exact: true }).click();
  await expect(page.getByRole("dialog", { name: /Fleet sync/ })).toBeVisible();
  await page.keyboard.press("Escape");
  await show(page, "Method");
  await expect(
    page.getByRole("group", { name: /Hook conveyor/ }),
  ).toBeVisible();
  await expect(page.locator(".skill")).toHaveCount(4);
  await show(page, "Projects");
  await page.getByRole("button", { name: "sample", exact: true }).click();
  await expect(page.locator("#drawer")).toHaveClass(/is-open/);
  await page.keyboard.press("Escape");
  await expect(page.locator("#drawer")).not.toHaveClass(/is-open/);
});

test("low CPU activity remains Working and filters by host", async ({
  page,
}) => {
  await page.route("**/api/workers", (route) =>
    route.fulfill({
      json: {
        workers: [
          {
            ...workers[0],
            state: "idle",
            cpu_percent: 0.1,
            current_action: "Running checks",
          },
          {
            ...workers[1],
            cpu_percent: 0.1,
            current_action: "Producing output",
          },
        ],
      },
    }),
  );
  await page.goto("/");
  await show(page, "Workers");
  await page.getByRole("button", { name: /^Working · / }).click();
  await expect(page.locator("#workers tbody tr.worker-row")).toHaveCount(1);
  await expect(page.locator("#workers tbody")).toContainText("Working");
  await page.getByRole("combobox", { name: "Machine" }).selectOption("node-2");
  await expect(page.locator("#workers table")).toHaveCount(0);
  await expect(page.getByText("No workers match these filters")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Clear filters" }),
  ).toBeVisible();
  await page.getByRole("button", { name: /^All · / }).click();
  await expect(page.locator("#workers tbody tr.worker-row")).toHaveCount(1);
});
for (const demo of [false, true]) {
  test(`Pop out keeps the selected ${demo ? "demo" : "live"} worker on reload`, async ({
    page,
    context,
  }) => {
    const shell = evidence.shell as { meta: object };
    const snapshot = { ...shell, meta: { ...shell.meta, demo } };
    await page.route("**/api/shell", (route) =>
      route.fulfill({ json: snapshot }),
    );
    await context.route("**/api/**", (route) => {
      const key = new URL(route.request().url()).pathname.slice(5);
      return route.fulfill({
        json: key === "shell" ? snapshot : (evidence[key] ?? {}),
      });
    });
    await page.goto("/#/workers");
    await pinFromRow(page, page.getByRole("row", { name: /node-2/ }));
    const opened = page.waitForEvent("popup");
    await page.getByLabel("More dock actions").click();
    await page.getByRole("button", { name: "Pop out" }).click();
    const popup = await opened;
    const dock = popup.getByRole("complementary", { name: "Watching 1 agent" });
    await expect(popup).toHaveURL(/\/#dock(?:\/\d+)?$/);
    const pane = dock.getByRole("article", { name: /· node-2$/ });
    await expect(pane.locator(".pane-facts")).toContainText("PID42");
    await popup.waitForLoadState("networkidle");
    await popup.reload({ waitUntil: "networkidle" });
    await expect(pane.locator(".pane-facts")).toContainText("PID42");
    await expect(popup.getByRole("main")).toBeHidden();
    await popup.close();
  });
}
test("four pinned panes persist through tab navigation", async ({ page }) => {
  await page.route("**/api/workers", (route) =>
    route.fulfill({
      json: {
        workers: [
          ...workers,
          { ...workers[0], pid: 43 },
          { ...workers[1], pid: 44 },
        ],
      },
    }),
  );
  await page.goto("/");
  await show(page, "Workers");
  for (let i = 0; i < 4; i++)
    await pinFromRow(page, page.locator(".worker-row").nth(i));
  await expect(page.locator(".worker-pane")).toHaveCount(4);
  await show(page, "Method");
  await expect(page.locator(".worker-pane")).toHaveCount(4);
  await page.reload();
  await expect(page.locator(".worker-pane")).toHaveCount(4);
});
test("narrow screens keep diagrams inside local scrollers", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/");
  for (const workspace of WORKSPACES) {
    await show(page, workspace.id);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
  }
});

test("the native palette restores focus after Escape and backdrop dismissal", async ({
  page,
}) => {
  await page.goto("/");
  const trigger = page.locator("#search");
  const palette = page.locator("dialog.palette");
  for (const dismiss of ["escape", "backdrop"]) {
    await trigger.click();
    await expect(page.locator("dialog.palette:modal")).toBeVisible();
    await expect(
      page.getByRole("combobox", { name: "Search commands" }),
    ).toBeFocused();
    if (dismiss === "escape") await page.keyboard.press("Escape");
    else await page.mouse.click(2, 2);
    await expect(palette).toBeHidden();
    await expect(trigger).toBeFocused();
  }
});

test("off-screen project cards scroll into view and open the inspector", async ({
  page,
}) => {
  const sample = (evidence.projects as { projects: Record<string, unknown>[] })
    .projects[0];
  const projects = Array.from({ length: 120 }, (_, index) => {
    const name = `project-${String(index).padStart(3, "0")}`;
    return { ...sample, name, path: `/workspace/${name}` };
  });
  await page.route("**/api/projects", (route) =>
    route.fulfill({ json: { projects } }),
  );
  await page.setViewportSize({ width: 1024, height: 900 });
  await page.goto("/");
  await show(page, "Projects");
  const last = page.getByRole("button", { name: "project-119", exact: true });
  await expect(last).not.toBeInViewport();
  await last.focus();
  await expect(last).toBeInViewport();
  await last.press("Enter");
  await expect(page.locator("#drawer-title")).toHaveText("project-119");
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth - innerWidth,
    ),
  ).toBe(0);
});

test("configured control plane opens separately and a paused milestone leads to Workers", async ({
  page,
}) => {
  await page.route("**/api/shell", (route) =>
    route.fulfill({
      json: {
        ...(evidence.shell as object),
        topology: {
          control_plane: {
            host: "node-1",
            exposure: "tailscale-serve",
            url: "https://console.example.org",
            label: "Fleet console",
          },
        },
      },
    }),
  );
  await page.goto("/");
  const link = page.getByRole("link", { name: /Fleet console/ });
  await expect(link).toHaveAttribute("href", "https://console.example.org");
  await expect(link).toHaveAttribute("rel", /noreferrer/);
  await expect(link).toHaveAttribute("target", "_blank");
  await page.getByRole("button", { name: /sample.*paused/i }).click();
  await expect(page.locator("#workers")).toBeVisible();
  await expect(page.locator("#drawer")).toContainText("Build");
});
test("compact mobile shell keeps Overview visible and controls reachable", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/");
  await expect(page.locator("#overview")).toBeVisible();
  const navToggle = page.getByRole("button", { name: "Toggle navigation" });
  await expect(navToggle).toHaveAttribute("aria-expanded", "false");
  await navToggle.click();
  await expect(navToggle).toHaveAttribute("aria-expanded", "true");
  const rail = page.getByRole("complementary", { name: "Keel navigation" });
  await rail.getByText("Health", { exact: true }).click();
  await expect(rail.getByRole("button", { name: /Governor/ })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("combobox", { name: "Theme" })).toBeVisible();
});

test("Method separates zero observed uses from missing telemetry", async ({
  page,
}) => {
  await page.route("**/api/method", (route) =>
    route.fulfill({
      json: {
        ...(evidence.method as object),
        skills: [
          { name: "standby", health_status: "dormant", invocations_total: 0 },
          {
            name: "unknown",
            health_status: "unobserved",
            invocations_total: 0,
          },
          { name: "archive", health_status: "dormant", invocations_total: 2 },
        ],
      },
    }),
  );
  await page.goto("/");
  await show(page, "Method");
  const unused = page.locator(".shelf").filter({ hasText: "Unused" });
  await expect(unused.getByRole("button", { name: "standby" })).toBeVisible();
  await expect(unused.getByRole("button", { name: "unknown" })).toHaveCount(0);
  await expect(unused.getByRole("button", { name: "archive" })).toHaveCount(0);
  await unused.getByRole("button", { name: "standby" }).click();
  await page
    .getByRole("button", { name: "Does this skill help this model?" })
    .click();
  await expect(page.getByText(/Missing model or activation/)).toBeVisible();
});

test("Method shows measured benefit separately from session latency", async ({
  page,
}) => {
  await page.route("**/api/method", (route) =>
    route.fulfill({
      json: {
        ...(evidence.method as object),
        impact: {
          metrics_ms: { first_message: { n: 10, p50: 1620, p95: 5000 } },
          trials: [
            {
              component: "format",
              kind: "hook",
              model: "test-model",
              version: "v2",
              task: "build",
              harness: "local",
              effort: "high",
              date: "2026-01-01",
              pairs: 3,
              off_passes: 3,
              on_passes: 3,
              ms_delta: 400,
              token_delta: 0,
              status: "No measured gain",
            },
          ],
          rejected: 1,
        },
      },
    }),
  );
  await page.goto("/");
  await show(page, "Method");
  await page.getByRole("button", { name: /Method impact/ }).click();
  await expect(
    page.getByText("No measured gain", { exact: true }),
  ).toBeVisible();
  await expect(page.getByText(/1.62 s.*5.00 s/)).toBeVisible();
  await expect(page.getByText("+400 ms", { exact: true })).toBeVisible();
  await expect(page.getByText(/1 trial record excluded/)).toBeVisible();
  await expect(page.getByText(/3 → 3 of 3/)).toBeVisible();
});

test.describe("Fleet freshness", () => {
  test.use({ hasTouch: true });
  test("Machines opens fleet freshness on demand and returns to Machines", async ({
    page,
  }) => {
    const expected = "F".repeat(64);
    let failed = false;
    await page.route("**/api/fleet-freshness", (route) => {
      if (failed) return route.fulfill({ status: 503 });
      return route.fulfill({
        json: {
          status: "ready",
          snapshots: [
            {
              worker: "west",
              repository: "team/core",
              branch: "main",
              state: "stale",
              dirty: false,
              observed_utc: "2026-12-12T08:45:00Z",
              local_head: expected,
              remote_head: "b".repeat(64),
              expected,
              verified: true,
              reason: "Pinned revision",
              elapsed_ms: 125,
              blocking_ms: 45,
              operation: "read",
            },
          ],
        },
      });
    });
    await page.goto("/");
    await show(page, "Workers");
    await expect(
      page.getByRole("button", { name: "Fleet freshness" }),
    ).toHaveCount(0);
    await show(page, "Machines");
    await page.getByRole("button", { name: "Fleet freshness" }).click();
    await expect(page.getByText("team/core")).toBeVisible();
    await expect(page.getByText("p95 45 ms")).toBeVisible();
    await expect(page.getByText("Verified", { exact: true })).toBeVisible();
    await expect(page.getByText("Pinned revision")).toBeVisible();
    const revision = page
      .locator(".freshness-revision")
      .filter({ has: page.locator("summary", { hasText: "Expected" }) });
    const toggle = revision.locator("summary");
    await toggle.focus();
    await page.keyboard.press("Enter");
    await expect(revision.getByText(expected, { exact: true })).toBeVisible();
    await page.keyboard.press("Enter");
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.getByRole("button", { name: "Stale 1" })).toBeVisible();
    await toggle.tap();
    await expect(revision.getByText(expected, { exact: true })).toBeVisible();
    const checks = page.locator(".freshness-table");
    expect(
      await checks.evaluate((el) => el.scrollWidth <= el.clientWidth),
    ).toBe(true);
    await expect(checks.getByText("45 ms", { exact: true })).toBeInViewport();
    failed = true;
    await page.keyboard.press("r");
    await expect(
      page.getByText(/Could not load the local export/),
    ).toBeVisible();
    await page.getByRole("button", { name: "← Machines" }).click();
    await expect(page.getByRole("heading", { name: "Machines" })).toBeVisible();
    await page.getByRole("button", { name: "Fleet freshness" }).click();
    await expect(
      page.getByText(/Could not load the local export/),
    ).toBeVisible();
    await expect(page.getByText("team/core")).toHaveCount(0);
  });
});

test("Method separates approval, transfer problems and snapshot freshness", async ({
  page,
}) => {
  await page.route("**/api/method", (route) =>
    route.fulfill({
      json: {
        ...(evidence.method as object),
        proposals: {
          state: "stale",
          snapshot: {
            mode: "shared",
            partial: true,
            checked_at: 1784000000,
            items: [
              {
                id: "kbp-20260102-aaaaaaaa",
                decision: "approved",
                sync: "matched",
              },
              {
                id: "kbp-20260102-bbbbbbbb",
                decision: "pending",
                sync: "conflict",
              },
            ],
          },
        },
      },
    }),
  );
  await page.goto("/");
  await show(page, "Method");
  await page.getByRole("button", { name: /Method proposals · stale/ }).click();
  await expect(page.getByText("Conflicting copies")).toBeVisible();
  const inspector = page.getByRole("complementary", {
    name: "Method proposals",
  });
  await expect(inspector.getByText("In sync", { exact: true })).toBeVisible();
  await expect(page.getByText(/Partial scan/)).toBeVisible();
  await expect(page.getByText(/over a day old/)).toBeVisible();
  await expect(page.getByRole("button", { name: /^Approve\b/ })).toHaveCount(0);
});

test("Add Machine wizard discovers peers, pins unknown host key, and confirms host.onboard", async ({
  page,
}) => {
  let confirmed = false;
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({
      json: {
        interactive: true,
        mode: "local_interactive",
        csrf_token: "pw-csrf",
      },
    }),
  );
  await page.route("**/api/hosts/discover", (route) =>
    route.fulfill({
      json: {
        tailscale_available: true,
        ssh_config_checked: true,
        notes: [],
        candidates: [
          {
            id: "node-3",
            label: "node-3",
            source: "tailscale",
            host: "node-3.tailnet.ts.net",
            ip: "100.64.0.13",
            os: "linux",
            online: true,
            supported: true,
            in_fleet: confirmed,
            suggested_profile: "linux-worker",
            suggested_user: "tester",
            suggested_identity: "tester@node-3.tailnet.ts.net",
          },
        ],
      },
    }),
  );
  await page.route("**/api/hosts/probe", (route) =>
    route.fulfill({
      json: {
        probe: {
          status: "unknown_host_key",
          summary: "Host key not pinned",
          host_key: {
            host: "node-3.tailnet.ts.net",
            fingerprint: "SHA256:playwrightMockKeyFingerprint",
            key_line: "node-3.tailnet.ts.net ssh-ed25519 AAAA",
            verify_command: "ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub",
          },
          diagnostic: "",
        },
        id: "node-3",
        profile: "linux-worker",
        identity: "tester@node-3.tailnet.ts.net",
        host: "node-3.tailnet.ts.net",
        config_path: "/home/tester/.config/keel/fleet.yaml",
        yaml_preview: "schema_version: '2'\nrung: 3\n",
        already_in_fleet: false,
      },
    }),
  );
  await page.route("**/api/actions/plan", (route) =>
    route.fulfill({
      json: {
        plan_id: "plan-node-3",
        action_id: "host.onboard",
        summary: "Onboard host into fleet manifest",
        command_preview:
          "keel host add --id node-3 --profile linux-worker --apply",
        affected_paths: [
          "/home/tester/.config/keel/fleet.yaml",
          "/home/tester/.config/keel/known_hosts",
        ],
        expires_utc: "2026-12-15T19:00:00Z",
      },
    }),
  );
  await page.route("**/api/actions/confirm", (route) => {
    confirmed = true;
    return route.fulfill({
      json: {
        receipt_id: "rcpt-node-3",
        plan_id: "plan-node-3",
        action_id: "host.onboard",
        status: "succeeded",
        summary: "Onboard host into fleet manifest",
        output_preview: "Added node-3 to /home/tester/.config/keel/fleet.yaml",
        created_utc: "2026-12-15T18:00:00Z",
      },
    });
  });

  await page.goto("/");
  await page.getByRole("button", { name: "Add machine" }).first().click();
  const modal = page.getByRole("dialog", { name: "Add machine" });
  await expect(modal.getByText("node-3")).toBeVisible();
  await modal.getByRole("button", { name: "Test & preview" }).click();
  await expect(
    modal.getByText("SHA256:playwrightMockKeyFingerprint"),
  ).toBeVisible();
  await modal.getByRole("checkbox").check();
  await modal.getByRole("button", { name: "Review & add machine" }).click();
  await modal.getByRole("button", { name: "Confirm & add machine" }).click();
  await expect(modal.getByText(/Added node-3/)).toBeVisible();
  expect(confirmed).toBe(true);
});

test("Decisions 1-click remediation plans and confirms housekeep.safe_reclaim", async ({
  page,
}) => {
  let confirmed = false;
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({
      json: {
        interactive: true,
        mode: "local_interactive",
        csrf_token: "pw-csrf",
      },
    }),
  );
  await page.route("**/api/decisions", (route) =>
    route.fulfill({
      json: {
        generated_utc: "2026-12-15T12:00:00Z",
        account_evidence: "available",
        coordinator_evidence: "available",
        items: [
          {
            id: "host_swap:node-1",
            source: "keel_job",
            severity: "warning",
            host: "node-1",
            title: "node-1: 3.8 GiB cold swap",
            why: "Run `keel housekeep` on `node-1` to reclaim caches.",
            action_id: "housekeep.safe_reclaim",
            action_params: { host: "node-1" },
            command_hint: "keel housekeep --host node-1 --tier safe --apply",
          },
        ],
      },
    }),
  );
  await page.route("**/api/actions/plan", (route) =>
    route.fulfill({
      json: {
        plan_id: "plan-hk-node-1",
        action_id: "housekeep.safe_reclaim",
        summary: "Reclaim Tier 1 caches on node-1",
        command_preview: "keel housekeep --host node-1 --tier safe --apply",
        blast_radius: "Tier 1 regenerable caches only",
        affected_paths: ["~/.cache/uv"],
        expires_utc: "2026-12-15T20:00:00Z",
        requires_confirm: true,
        preview: { total_estimated_reclaimable_bytes: 1048576 },
      },
    }),
  );
  await page.route("**/api/actions/confirm", (route) => {
    confirmed = true;
    return route.fulfill({
      json: {
        receipt_id: "rcpt-hk-1",
        plan_id: "plan-hk-node-1",
        action_id: "housekeep.safe_reclaim",
        status: "succeeded",
        summary: "Reclaimed 1.0 MiB",
        output_preview: "Reclaimed ~/.cache/uv",
        created_utc: "2026-12-15T19:00:00Z",
      },
    });
  });

  await page.goto("/");
  await show(page, "Decisions");
  // The explanation is plain language; the raw command stays behind the
  // disclosure until the operator asks for it.
  await expect(
    page.getByText("Clean up reclaimable files on node-1 to reclaim caches."),
  ).toBeVisible();
  await expect(page.getByText("Run keel housekeep on node-1")).toHaveCount(0);
  const card = page.locator(".decision-card").first();
  await expect(
    card.getByText("keel housekeep --host node-1 --tier safe --apply"),
  ).toBeHidden();
  await page.getByRole("button", { name: "Delete reclaimable files" }).click();
  const drawer = page.locator("#drawer");
  await expect(drawer).toContainText("Reclaim Tier 1 caches on node-1");
  await drawer
    .getByRole("button", { name: "Delete reclaimable files" })
    .click();
  await expect(drawer).toContainText("Reclaimed 1.0 MiB");
  expect(confirmed).toBe(true);
});

test("Watch auto-expands minimized dock, renders rich activity cards, and supports glass handoff", async ({
  page,
}) => {
  await page.route("**/api/workers", (route) =>
    route.fulfill({
      json: {
        workers: [
          {
            ...workers[0],
            glass_kind: "rex",
            glass_url: "https://rex.example.org/session/41",
            has_loop_lease: false,
          },
        ],
      },
    }),
  );
  await page.route("**/api/workers/activity**", (route) =>
    route.fulfill({
      json: {
        events: [
          {
            kind: "user",
            timestamp: "12:00",
            label: "User",
            preview: "Check build failures",
          },
          {
            kind: "thought",
            timestamp: "12:01",
            label: "Thinking",
            preview: "Inspecting logs",
          },
          {
            kind: "output",
            timestamp: "12:02",
            label: "Assistant",
            preview: "All checks now pass.",
          },
          {
            kind: "tool",
            timestamp: "12:03",
            label: "Bash",
            preview: "cargo test",
          },
        ],
      },
    }),
  );

  await page.goto("/");
  await show(page, "Workers");
  await expect(page.getByRole("link", { name: "Open in Rex" })).toBeVisible();
  await pinFromRow(page, page.locator(".worker-row").first());

  const dock = page.getByRole("complementary", { name: "Watching 1 agent" });
  await expect(dock).toContainText("Watching 1 agent");
  await expect(dock).toContainText("Check build failures");
  await expect(dock).toContainText("All checks now pass.");

  await dock.getByRole("button", { name: "Minimize", exact: true }).click();
  await expect(
    dock.getByRole("button", { name: "Restore dock" }),
  ).toBeVisible();

  // Pinning an already pinned worker wakes the minimized dock.
  await page.keyboard.press("Control+k");
  await page
    .getByRole("combobox", { name: "Search commands" })
    .fill("node-1 · 41");
  await page.keyboard.press("Enter");
  await expect(dock.getByRole("button", { name: "Minimize" })).toBeVisible();

  await dock.getByRole("button", { name: "Conversation", exact: true }).click();
  await expect(dock).not.toContainText("cargo test");
  await expect(dock).toContainText("Check build failures");
});

test("Setup Hub modal configures tracing and Method kit via Plan -> Confirm", async ({
  page,
}) => {
  let applied = false;
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({
      json: {
        interactive: true,
        mode: "local_interactive",
        csrf_token: "pw-csrf",
      },
    }),
  );
  await page.route("**/api/tracing", (route) =>
    route.fulfill({ json: { status: "unconfigured" } }),
  );
  await page.route("**/api/setup/state", (route) =>
    route.fulfill({
      json: {
        config_path: "/home/tester/.config/keel/fleet.yaml",
        config_exists: true,
        config_digest: "digest123",
        rung: 2,
        hosts: [{ id: "node-1", profile: "laptop", connection_kind: "local" }],
        tracing: {
          configured: false,
          export_from: [],
          availability: {
            collectors_on_path: ["otelcol"],
            harness_hints: [
              { agent: "antigravity", config_present: true, configured: false },
            ],
            default_loopback_endpoint: "http://127.0.0.1:4318",
          },
        },
        schedules: { count: 0, presets_configured: [], items: [] },
        method: {
          configured: false,
          skill_roots: [],
          detected_kits: [
            {
              path: "~/workspace/starter-kit",
              label: "starter-kit",
              has_core_md: true,
              has_skills_dir: true,
              skill_count: 8,
            },
          ],
        },
      },
    }),
  );
  await page.route("**/api/actions/plan", (route) =>
    route.fulfill({
      json: {
        plan_id: "plan-setup-tracing",
        action_id: "setup.tracing",
        summary: "Configure OTLP tracing on node-1",
        command_preview: "keel tracing setup --primary node-1 --apply",
        affected_paths: ["/home/tester/.config/keel/fleet.yaml"],
        expires_utc: "2026-12-15T20:00:00Z",
        requires_confirm: true,
        preview: {
          rendered_yaml: "topology:\n  tracing:\n    primary_host: node-1\n",
          agent_previews: [],
        },
      },
    }),
  );
  await page.route("**/api/actions/confirm", (route) => {
    applied = true;
    return route.fulfill({
      json: {
        receipt_id: "rcpt-setup-1",
        plan_id: "plan-setup-tracing",
        action_id: "setup.tracing",
        status: "succeeded",
        summary: "Tracing configured on node-1",
        output_preview: "Saved fleet.yaml",
        created_utc: "2026-12-15T19:00:00Z",
      },
    });
  });

  await page.goto("/");
  await show(page, "Tracing");
  await page
    .getByRole("button", { name: "Set up tracing", exact: true })
    .click();
  const modal = page.getByRole("dialog", { name: "Configure Keel Studio" });
  await expect(modal).toBeVisible();
  await modal.getByRole("button", { name: "Preview Tracing Plan" }).click();
  await expect(modal).toContainText("Configure OTLP tracing on node-1");
  await modal.getByRole("button", { name: "Confirm & Apply" }).click();
  await expect(modal).toContainText("Tracing configured on node-1");
  expect(applied).toBe(true);
});

test("Pressure Recovery drawer shows swap holders and plans host.tune_resources", async ({
  page,
}) => {
  let tuned = false;
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({
      json: {
        interactive: true,
        mode: "local_interactive",
        csrf_token: "pw-csrf",
      },
    }),
  );
  await page.route("**/api/status", (route) =>
    route.fulfill({
      json: {
        status: {
          hosts: [
            {
              id: "node-1",
              data: {
                os: "Linux",
                metrics: {
                  ram_total_bytes: 32 * 1024 ** 3,
                  ram_used_bytes: 16 * 1024 ** 3,
                  swap_used_bytes: 4 * 1024 ** 3,
                  active_memory_pressure: false,
                  free_disk_bytes: 120 * 1024 ** 3,
                  swap_attribution: {
                    cause: "cold_swap",
                    top_processes: [
                      {
                        pid: 4444,
                        command: "node language-server",
                        bytes: 2 * 1024 ** 3,
                      },
                    ],
                  },
                },
              },
            },
            { id: "node-2", error: "ssh unreachable" },
          ],
        },
        governor: {
          state: "GREEN",
          allow_background_spawns: true,
          reasons: [],
        },
        tool_matrix: {},
      },
    }),
  );
  await page.route("**/api/housekeep**", (route) =>
    route.fulfill({
      json: {
        hosts: [
          {
            host_id: "node-1",
            status: "ok",
            report: {
              estimated_reclaimable_bytes: 1024 ** 3,
              pressure_cause: "cold_swap",
              candidates: [],
              build_outputs: [
                {
                  path: "/home/tester/workspace/app/target",
                  bytes: 512 * 1024 ** 2,
                  size_coverage: "complete",
                  status: "idle",
                  tier: "tier1",
                },
              ],
              worktree_buckets: {},
            },
          },
        ],
      },
    }),
  );
  await page.route("**/api/actions/plan", (route) =>
    route.fulfill({
      json: {
        plan_id: "plan-tune-1",
        action_id: "host.tune_resources",
        summary: "Set cold_swap_ceiling_mb=4608 for node-1",
        command_preview: "keel housekeep --tune node-1",
        blast_radius: "Updates fleet.yaml resource policy",
        affected_paths: ["/home/tester/.config/keel/fleet.yaml"],
        expires_utc: "2026-12-15T20:00:00Z",
        requires_confirm: true,
        preview: { rendered_yaml: "cold_swap_ceiling_mb: 4608\n" },
      },
    }),
  );
  await page.route("**/api/actions/confirm", (route) => {
    tuned = true;
    return route.fulfill({
      json: {
        receipt_id: "rcpt-tune-1",
        plan_id: "plan-tune-1",
        action_id: "host.tune_resources",
        status: "succeeded",
        summary: "Updated threshold for node-1",
        output_preview: "Updated fleet.yaml",
        created_utc: "2026-12-15T19:00:00Z",
      },
    });
  });

  await page.goto("/");
  await expect(
    page
      .getByRole("button", { name: /^node-1\b/ })
      .getByText("Swap high", { exact: true }),
  ).toBeVisible();
  await expect(page.getByText(/can.t take work/)).toHaveCount(0);
  await page.getByRole("button", { name: "Review swap", exact: true }).click();
  const drawer = page.locator("#drawer");
  await expect(drawer).toContainText("PID 4444 · node language-server");
  await drawer.getByText("Review 1 build output").click();
  await expect(
    drawer.getByText("/home/tester/workspace/app/target"),
  ).toBeVisible();
  await expect(drawer).toContainText("512.0 MiB · Idle");
  await drawer
    .getByRole("button", { name: "Save pressure thresholds" })
    .click();
  await expect(drawer).toContainText(
    "Set cold_swap_ceiling_mb=4608 for node-1",
  );
  await drawer
    .getByRole("button", { name: "Save pressure thresholds" })
    .click();
  await expect(drawer).toContainText("Updated threshold for node-1");
  expect(tuned).toBe(true);
});

test("Tracing keeps steps legible with every drawer", async ({ page }) => {
  await page.route("**/api/traces", (route) =>
    route.fulfill({
      json: {
        status: "ok",
        traces: [
          {
            trace_id: "sample",
            summary_title: "Sample trace",
            duration_ms: 9200,
          },
        ],
      },
    }),
  );
  await page.route("**/api/traces/sample", (route) =>
    route.fulfill({
      json: {
        status: "ok",
        headline: "Sample trace",
        steps: [
          "User prompt",
          "Review changes",
          "a_very_long_unbroken_tool_label_that_must_not_wrap",
        ].map((label, index) => ({
          step_id: String(index),
          kind: "tool",
          label,
          duration_ms: 4600,
          pct_of_total: 50,
          status: "ok",
        })),
      },
    }),
  );
  await page.route("**/api/sessions", (route) =>
    route.fulfill({
      json: {
        recent: [
          {
            session_id: "sample",
            harness: "codex",
            turn_count: 2,
            preview: "Sample session",
          },
        ],
      },
    }),
  );
  await page.route("**/api/decisions", (route) =>
    route.fulfill({
      json: {
        items: [
          {
            id: "review",
            source: "keel_job",
            severity: "warning",
            title: "Review sample",
            why: "Review needed",
            action_id: "housekeep.safe_reclaim",
          },
        ],
      },
    }),
  );
  await page.goto("/#/tracing");
  await page.getByRole("button", { name: /Sample trace/ }).click();
  const labels = page.locator(".trace-story .trace-step-name > span");
  await expect(labels.first()).toBeVisible();
  for (const width of [1920, 1440, 1301, 1300, 1101, 1100, 901, 900]) {
    await page.setViewportSize({ width, height: 900 });
    for (const drawer of ["collector", "session", "waiting"]) {
      if (drawer === "collector")
        await page.getByRole("button", { name: /^Trace collector\./ }).click();
      else if (drawer === "session") {
        await page.keyboard.press("/");
        await page.getByRole("option", { name: /Codex session/ }).click();
      } else {
        await page.keyboard.press("/");
        await page
          .getByRole("dialog")
          .getByText("Review sample", { exact: true })
          .click();
      }
      await expect(page.locator(".drawer.is-open")).toBeVisible();
      await expect
        .poll(
          async () => (await page.locator(".trace-story").boundingBox())!.width,
          { message: `${width}px with ${drawer}` },
        )
        .toBeGreaterThanOrEqual(288);
      for (const label of await labels.all()) {
        const box = await label.boundingBox();
        expect(box!.height).toBeLessThan(30);
        expect(box!.width).toBeGreaterThan(40);
      }
      await page.keyboard.press("Escape");
      await expect(page.locator(".drawer.is-open")).toHaveCount(0);
    }
  }
});
