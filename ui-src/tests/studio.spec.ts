import { test, expect, type Page } from "@playwright/test";
// Workspaces open with the number keys 1 to 6.
const WORKSPACES = [
  "Floor",
  "Flows",
  "Matrix",
  "Method",
  "Projects",
  "Workers",
];
const show = (page: Page, name: string) =>
  page.keyboard.press(String(WORKSPACES.indexOf(name) + 1));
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
        choice: "kunchen-axi",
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
    governor: { state: "GREEN" },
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
  test(`${theme} shell draws the strip and six workspaces`, async ({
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
    const strip = page.getByRole("group", { name: "Live instruments" });
    await expect(strip.getByRole("link", { name: "Keel" })).toBeVisible();
    await expect(strip.getByText("GREEN")).toBeVisible();
    await expect(strip.getByText("Rung 3")).toBeVisible();
    const bar = page.getByRole("navigation", { name: "Workspaces" });
    for (const [index, name] of WORKSPACES.entries()) {
      await bar.getByRole("button", { name: `${index + 1} ${name}` }).click();
      await expect(page.locator(`#${name.toLowerCase()}`)).toBeVisible();
      expect(
        await page.evaluate(() => ({
          x: document.documentElement.scrollWidth - innerWidth,
          y: document.documentElement.scrollHeight - innerHeight,
        })),
      ).toEqual({ x: 0, y: 0 });
    }
    expect(errors).toEqual([]);
  });
test("the console opens in Obsidian Dark by default", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
});
test("keyboard palette, split dock and persisted theme", async ({ page }) => {
  await page.goto("/");
  await show(page, "Workers");
  await page.getByRole("button", { name: "Pin", exact: true }).nth(0).click();
  await page.getByRole("button", { name: "Pin", exact: true }).nth(1).click();
  await expect(page.getByText("2-Pane Split Watch")).toBeVisible();
  await expect(page.getByText("Watch Mode · read only")).toHaveCount(2);
  await page.getByRole("button", { name: "Toggle theme" }).click();
  await page.reload();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await expect(page.getByText("2-Pane Split Watch")).toBeVisible();
  await page.keyboard.press("Control+k");
  await page
    .getByRole("combobox", { name: "Search commands" })
    .fill("projects");
  await page.keyboard.press("Enter");
  await expect(
    page.getByRole("heading", { name: "Workshop bench", exact: true }),
  ).toBeVisible();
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
  await page.getByRole("button", { name: "Pin", exact: true }).first().click();
  await page.getByRole("tab", { name: "Terminal", exact: true }).click();
  await expect(page.locator(".xterm-rows")).toContainText(
    "Watch terminal ready",
  );
  expect(
    violations,
    JSON.stringify(await page.locator("style").allTextContents()),
  ).toEqual([]);
});

test("takeover needs confirmation and handback relocks input", async ({
  page,
}) => {
  const input: (string | Buffer)[] = [];
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({ json: { interactive: true, csrf_token: "fixture-token" } }),
  );
  await page.route("**/api/workers/*/takeover", (route) =>
    route.fulfill({ json: { write_enabled: true } }),
  );
  await page.route("**/api/workers/*/handback", (route) =>
    route.fulfill({ json: { write_enabled: false } }),
  );
  await page.routeWebSocket("**/api/workers/*/terminal", (socket) => {
    socket.send(JSON.stringify({ type: "mode_change", write_enabled: true }));
    socket.onMessage((message) => {
      if (typeof message !== "string") input.push(message);
    });
  });
  await page.goto("/");
  await show(page, "Workers");
  await page
    .getByRole("button", { name: "Take Over…", exact: true })
    .first()
    .click();
  await expect(page.getByRole("dialog")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Confirm Take Over" }),
  ).toBeDisabled();
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await page.getByRole("tab", { name: "Terminal", exact: true }).click();
  const keyboard = page.locator(".xterm-helper-textarea");
  await expect(keyboard).toHaveAttribute("readonly", "");
  await page.getByRole("button", { name: "Take Over", exact: true }).click();
  await page.getByLabel("Operator reason").fill("Inspect blocked command");
  await page.getByRole("button", { name: "Confirm Take Over" }).click();
  await expect(page.locator(".mode-line")).toContainText("Human Driving");
  await expect(keyboard).not.toHaveAttribute("readonly", "");
  await keyboard.press("x");
  await expect.poll(() => input.length).toBe(1);
  await page.getByRole("button", { name: "Hand Back to Agent" }).click();
  await expect(keyboard).toHaveAttribute("readonly", "");
});

test("mechanisms respond to the keyboard and open inspectors", async ({
  page,
}) => {
  await page.goto("/");
  await show(page, "Matrix");
  await expect(
    page.getByRole("group", { name: "Factory stack with five layers" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Collapse stack" }).click();
  await expect(
    page.getByRole("button", { name: "Explode stack" }),
  ).toBeVisible();
  await page
    .getByRole("button", { name: /Sync Fleet \(Plan → Confirm\)/ })
    .click();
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
  await page.getByRole("button", { name: "Working only", exact: true }).click();
  await expect(page.locator("#workers tbody tr")).toHaveCount(1);
  await expect(page.locator("#workers tbody")).toContainText("Working");
  await page.getByRole("button", { name: "node-2", exact: true }).click();
  await expect(page.locator("#workers tbody")).toContainText(
    "No active workers matching current filter",
  );
});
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
    await page.getByRole("button", { name: "Pin", exact: true }).nth(i).click();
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
  for (const name of WORKSPACES) {
    await show(page, name);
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
            omnigent_host: "node-1",
            exposure: "tailscale-serve",
            omnigent_url: "https://console.example.org",
          },
        },
      },
    }),
  );
  await page.goto("/");
  const link = page.getByRole("link", { name: /Omnigent/ });
  await expect(link).toHaveAttribute("href", "https://console.example.org");
  await expect(link).toHaveAttribute("rel", /noreferrer/);
  await expect(link).toHaveAttribute("target", "_blank");
  await page.getByRole("button", { name: /sample.*paused/i }).click();
  await expect(page.locator("#workers")).toBeVisible();
  await expect(page.locator("#drawer")).toContainText("Build · parallel");
});
test("compact instruments leave space for the floor and keep secondary controls reachable", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/");
  await expect(page.getByRole("link", { name: /Omnigent/ })).toHaveCount(0);
  await expect(page.locator("#floor")).toBeVisible();
  expect((await page.locator("#floor").boundingBox())!.y).toBeLessThan(270);
  await page.getByRole("button", { name: "Instruments" }).click();
  await expect(page.getByText("Provider quota", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Instruments" }).click();
  await page.getByRole("button", { name: "Tools", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Toggle theme" }),
  ).toBeVisible();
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
  await page.getByText("Does this skill help this model?").click();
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
  test("Workers opens fleet freshness on demand and returns to live workers", async ({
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
    await page.getByRole("button", { name: /Live workers/ }).click();
    await expect(
      page.getByRole("heading", { name: "Live workers" }),
    ).toBeVisible();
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
  await page.getByRole("button", { name: /PAK proposals · stale/ }).click();
  await expect(page.getByText("Conflicting copies")).toBeVisible();
  const inspector = page.getByRole("complementary", { name: "PAK proposals" });
  await expect(inspector.getByText("In sync", { exact: true })).toBeVisible();
  await expect(page.getByText(/Partial scan/)).toBeVisible();
  await expect(page.getByText(/over a day old/)).toBeVisible();
  await expect(page.getByRole("button", { name: /^Approve/ })).toHaveCount(0);
});
