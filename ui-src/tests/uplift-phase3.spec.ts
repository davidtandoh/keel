// Visual & UX uplift Phase 3 in a real browser: the two-pane worker launch
// picker, the read-only worktrees view, live updates in Add machine and the
// System theme mode. P3-4 (fleet grid) is skipped per D5. Every surface keeps
// the 12px type floor and never clips at 1000px or 1440px, in both themes.
import { expect, test, type Locator, type Page } from "@playwright/test";
import { phase2 } from "./fixtures/phase2";
import { evidence, serve } from "./fixtures/wave2-e";

type Json = Record<string, unknown>;

/** A dispatch schema with every optional field the picker can use. */
const CATALOG = [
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
        model: { enum: ["gpt-5-codex", "o4"] },
        effort: { enum: ["low", "medium", "high"] },
      },
    },
  },
  {
    action_id: "host.onboard",
    schema: { type: "object", properties: { live_updates: {} } },
  },
  { action_id: "host.live_updates_enable", schema: { type: "object" } },
  { action_id: "host.live_updates_remove", schema: { type: "object" } },
];

const worker = (
  pid: number,
  host: string,
  worktree: string,
  branch: string,
) => ({
  id: `${host}:${pid}`,
  pid,
  host,
  harness: pid % 2 ? "codex" : "claude",
  state: "running",
  lifecycle: "working",
  summary: `Task ${pid}`,
  worktree,
  branch,
  elapsed: "4m",
});

const phase3: Record<string, Json> = {
  ...phase2,
  "auth/session": {
    interactive: true,
    mode: "local_interactive",
    csrf_token: "test-token",
  },
  actions: CATALOG as unknown as Json,
  workers: {
    workers: [
      worker(201, "builder", "payments-api-retry", "feat/retry"),
      worker(202, "studio", "payments-api-docs", "docs/api"),
      worker(203, "studio", "web-client-theme", "feat/theme"),
    ],
  },
  inspect: {
    inspect: {
      hosts: [
        {
          id: "studio",
          finding_groups: {
            prunable_git_worktree: {
              count: 1,
              sample_paths: ["/home/u/.treehouse/payments-api-old"],
            },
            broken_git_worktree: {
              count: 1,
              sample_paths: ["/home/u/.treehouse/web-client-broken"],
            },
          },
        },
      ],
    },
  },
  ci: {
    status: "ready",
    recent_runs: [
      { repo: "payments-api", branch: "feat/retry", conclusion: "failure" },
    ],
  },
  "actions/plan": {
    plan_id: "plan-1",
    action_id: "job.dispatch",
    summary: "Dispatch headless worker",
    blast_radius: "Worker may edit the selected workspace directory",
    expires_utc: "2026-12-18T13:00:00Z",
  },
};

/** Visible text under 12px, and boxes that overflow their own width. */
const audit = (scope: Locator) =>
  scope.evaluate((root) => {
    const small: string[] = [];
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const parent = node.parentElement;
      if (!parent || !node.textContent?.trim()) continue;
      if (parent.closest("svg.brand-mark, .sr-only")) continue;
      const box = parent.getBoundingClientRect();
      if (!box.width || !box.height || !parent.checkVisibility?.()) continue;
      const size = parseFloat(getComputedStyle(parent).fontSize);
      if (size < 12)
        small.push(`${size}px "${node.textContent.trim().slice(0, 30)}"`);
    }
    const clipped = [
      root,
      ...root.querySelectorAll(
        ".lp-choice, .lp-summary, .wt-row, .onboard-live-choice, .modal",
      ),
    ]
      .filter((el) => (el as HTMLElement).scrollWidth > el.clientWidth + 1)
      .map((el) => `${el.tagName.toLowerCase()}.${el.className}`);
    return { small, clipped };
  });

const setTheme = (page: Page, theme: string) =>
  page.addInitScript(
    (value) => localStorage.setItem("keel.theme", value),
    theme,
  );

function recordPosts(page: Page) {
  const posts: { path: string; body: unknown }[] = [];
  page.on("request", (request) => {
    if (request.method() === "POST")
      posts.push({
        path: new URL(request.url()).pathname,
        body: request.postDataJSON(),
      });
  });
  return posts;
}

for (const theme of ["dark", "light"])
  for (const width of [1440, 1000])
    test(`launch picker: two panes, honest choices, 12px floor (${theme}, ${width}px)`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 900 });
      await setTheme(page, theme);
      await serve(page, phase3);
      await page.goto("/#/workers");
      await page
        .locator("#workers")
        .getByRole("button", { name: "Start a worker" })
        .click();
      const picker = page.getByRole("dialog", { name: "Start a worker" });
      await expect(
        picker.getByRole("radio", { name: /New worktree/ }),
      ).toBeChecked();
      // Panes sit side by side at desktop widths.
      const [left, right] = await Promise.all(
        [".lp-left", ".lp-right"].map((selector) =>
          picker.locator(selector).boundingBox(),
        ),
      );
      expect(right!.x).toBeGreaterThan(left!.x + left!.width - 1);
      expect(await audit(picker)).toEqual({ small: [], clipped: [] });
      // Antigravity is installed but Keel can't start it, so it says why.
      await picker.getByRole("radio", { name: /builder/ }).check();
      await expect(
        picker.getByRole("radio", { name: "Antigravity" }),
      ).toBeDisabled();
      await expect(
        picker.getByText("Keel can't start Antigravity workers yet."),
      ).toBeVisible();
      await expect(picker.getByLabel("Model")).toBeVisible();
      await expect(
        picker.getByRole("region", { name: "What will run" }),
      ).toContainText("builder");
    });

test("launch picker: keyboard to a plan naming host, agent, project and isolation", async ({
  page,
}) => {
  const posts = recordPosts(page);
  await serve(page, phase3);
  await page.goto("/#/workers");
  await page
    .locator("#workers")
    .getByRole("button", { name: "Start a worker" })
    .click();
  const picker = page.getByRole("dialog", { name: "Start a worker" });
  const studio = picker.getByRole("radio", { name: /studio/ });
  await expect(studio).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(picker.getByRole("radio", { name: /builder/ })).toBeChecked();
  await picker.getByRole("radio", { name: /payments-api/ }).check();
  await picker.getByLabel("Task").fill("Add retries");
  await page.keyboard.press("Control+Enter");
  await expect(picker).toBeHidden();
  const drawer = page.locator("#drawer");
  await expect(
    drawer.getByRole("heading", {
      name: "Ready to start: Codex on builder in payments-api, in a new worktree",
    }),
  ).toBeVisible();
  await expect(
    drawer.getByRole("button", { name: "Start Codex" }),
  ).toBeVisible();
  expect(posts.find((post) => post.path === "/api/actions/plan")?.body).toEqual(
    {
      action_id: "job.dispatch",
      params: {
        agent: "codex",
        cwd: "/workspace/payments-api",
        prompt: "Add retries",
        host: "builder",
        isolation: "worktree",
      },
    },
  );
});

test("launch picker: today's backend keeps SSH hosts and worktrees honest", async ({
  page,
}) => {
  // No /api/actions catalog: an older server. Nothing optional is offered.
  const { actions: _catalog, ...older } = phase3;
  await serve(page, older);
  await page.goto("/#/workers");
  await page
    .locator("#workers")
    .getByRole("button", { name: "Start a worker" })
    .click();
  const picker = page.getByRole("dialog", { name: "Start a worker" });
  await expect(picker.getByRole("radio", { name: /builder/ })).toBeDisabled();
  await expect(
    picker.getByRole("radio", { name: /New worktree/ }),
  ).toBeDisabled();
  await expect(
    picker.getByRole("radio", { name: /Existing folder/ }),
  ).toBeChecked();
  await expect(picker.getByLabel("Model")).toHaveCount(0);
  await expect(
    picker.getByText(/uses its own model and reasoning settings/),
  ).toBeVisible();
});

for (const theme of ["dark", "light"])
  for (const width of [1440, 1000])
    test(`worktrees view: grouped rows, stale and broken by shape (${theme}, ${width}px)`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 900 });
      await setTheme(page, theme);
      await serve(page, phase3);
      await page.goto("/#/projects");
      await page.getByRole("tab", { name: /Worktrees/ }).click();
      const panel = page.getByRole("tabpanel", { name: /Worktrees/ });
      await expect(
        panel.getByRole("heading", { name: "Worktrees & changes" }),
      ).toBeVisible();
      // Every active worker's worktree shows with its host.
      for (const [name, host] of [
        ["payments-api-retry", "builder"],
        ["payments-api-docs", "studio"],
        ["web-client-theme", "studio"],
      ]) {
        const row = panel.locator(".wt-row", { hasText: name });
        await expect(row).toBeVisible();
        await expect(row.locator(".wt-host")).toContainText(host);
      }
      const stale = panel.getByRole("listitem", {
        name: "payments-api-old, Stale",
      });
      await expect(stale.locator("svg.state-glyph")).toHaveAttribute(
        "data-shape",
        "dashed-ring",
      );
      const broken = panel.getByRole("listitem", {
        name: "web-client-broken, Broken",
      });
      await expect(broken.locator("svg.state-glyph")).toHaveAttribute(
        "data-shape",
        "square-bad",
      );
      await expect(
        broken.getByRole("button", { name: "Preview cleanup" }),
      ).toBeVisible();
      await expect(
        panel.locator(".wt-row", { hasText: "payments-api-retry" }),
      ).toContainText("Checks failing");
      await expect(
        panel.getByRole("button", { name: /merge|push|rebase/i }),
      ).toHaveCount(0);
      expect(await audit(panel)).toEqual({ small: [], clipped: [] });
      expect(
        await page.evaluate(
          () => document.documentElement.scrollWidth - innerWidth,
        ),
      ).toBeLessThanOrEqual(0);
    });

for (const theme of ["dark", "light"])
  test(`add machine: live updates on by default with a plain SSH opt-out (${theme})`, async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1000, height: 900 });
    await setTheme(page, theme);
    await serve(page, {
      ...phase3,
      "hosts/discover": { candidates: [], notes: [] },
    });
    await page.goto("/#/overview");
    await page.getByRole("button", { name: "Add machine" }).first().click();
    const modal = page.getByRole("dialog", { name: "Add machine" });
    await expect(
      modal.getByRole("radio", { name: /Enable live updates \(recommended\)/ }),
    ).toBeChecked();
    await expect(
      modal.getByText(
        "Keel sets up a small helper on this machine over SSH. You can remove it later.",
      ),
    ).toBeVisible();
    await expect(
      modal.getByRole("radio", { name: /Use plain SSH only/ }),
    ).not.toBeChecked();
    await modal.getByText("Details: what gets installed").click();
    await expect(modal.getByText(/No new ports are opened/)).toBeVisible();
    expect(await audit(modal)).toEqual({ small: [], clipped: [] });
  });

test("host details: plain SSH offers a quiet, guarded Enable live updates", async ({
  page,
}) => {
  const posts = recordPosts(page);
  await serve(page, {
    ...phase3,
    "actions/plan": {
      plan_id: "plan-2",
      action_id: "host.live_updates_enable",
      summary: "Install the live-updates helper on builder",
      blast_radius: "Adds a user-level helper on builder",
      expires_utc: "2026-12-18T13:00:00Z",
    },
  });
  await page.goto("/#/overview");
  await page.locator(".ov-host", { hasText: "builder" }).click();
  const drawer = page.locator("#drawer");
  await expect(drawer.locator(".live-updates")).toContainText("SSH polling.");
  await drawer.getByRole("button", { name: "Enable live updates" }).click();
  // Guarded: a plan to review, never an immediate install.
  await expect(
    drawer.getByRole("button", { name: "Enable live updates" }),
  ).toBeVisible();
  await expect(drawer.getByText("Awaiting confirm")).toBeHidden();
  expect(posts.map((post) => post.path)).toEqual(["/api/actions/plan"]);
  expect(posts[0].body).toEqual({
    action_id: "host.live_updates_enable",
    params: { host: "builder" },
  });
});

test.describe("System theme mode", () => {
  test.use({ colorScheme: "light" });

  test("follows the OS with no saved choice, live, and a saved choice wins", async ({
    page,
  }) => {
    await serve(page, evidence);
    await page.goto("/#/overview");
    const html = page.locator("html");
    await expect(html).toHaveAttribute("data-theme", "light");
    await expect(page.getByRole("combobox", { name: "Theme" })).toHaveValue(
      "system",
    );
    await page.emulateMedia({ colorScheme: "dark" });
    await expect(html).toHaveAttribute("data-theme", "dark");
    await page.emulateMedia({ colorScheme: "light" });
    await expect(html).toHaveAttribute("data-theme", "light");
    await page.getByRole("combobox", { name: "Theme" }).selectOption("dark");
    await expect(html).toHaveAttribute("data-theme", "dark");
    await page.reload();
    await expect(html).toHaveAttribute("data-theme", "dark");
    expect(await page.evaluate(() => localStorage.getItem("keel.theme"))).toBe(
      "dark",
    );
  });

  test("paints the right theme before the app runs (no flash)", async ({
    page,
  }) => {
    await serve(page, evidence);
    // Block the app bundle: only the pre-paint script can set the theme.
    await page.route("**/assets/index-*.js", (route) => route.abort());
    await page.goto("/");
    await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
    await page.addInitScript(() => localStorage.setItem("keel.theme", "dark"));
    await page.reload();
    await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
    const first = await page.evaluate(
      () => document.head.querySelector("script")?.getAttribute("src") ?? "",
    );
    expect(first).toMatch(/^\/assets\/theme-init-[0-9a-f]{8}\.js$/);
  });
});
