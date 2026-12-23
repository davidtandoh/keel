// Workers detail pane (W3) in a real browser: the detail sits beside a
// full-height list at 1100 px and wider, replaces it below that, hides the
// bottom dock on Workers only, and stays flat, still and legible.
import { expect, test, type Page } from "@playwright/test";
import { contrast } from "./fixtures/contrast";
import { DECISIONS, WORKERS, phase2 } from "./fixtures/phase2";
import { serve } from "./fixtures/wave2-e";
import { workerDetail } from "./fixtures/workers";

const at = (seconds: number) =>
  new Date(Date.UTC(2026, 11, 20, 9, 0, seconds)).toISOString();

/** Enough workers to fill a desktop list, plus the Phase 2 lifecycle mix. */
const MANY = [
  ...WORKERS,
  ...Array.from({ length: 12 }, (_, index) => ({
    id: `studio:${200 + index}`,
    pid: 200 + index,
    host: "studio",
    harness: "codex",
    state: "running",
    lifecycle: "working",
    summary: `Background task ${index + 1}`,
    elapsed: "3m",
  })),
];

const fleet = {
  ...phase2,
  workers: { workers: MANY },
  "auth/session": {
    interactive: true,
    mode: "local_interactive",
    csrf_token: "test-token",
    capabilities: { nudge: true },
  },
  "workers/activity": {
    events: [
      { kind: "user", preview: "Run the migration", timestamp: at(0) },
      {
        kind: "tool",
        label: "Bash",
        preview: "make migrate",
        timestamp: at(2),
      },
      { kind: "error", label: "Error", preview: "exit 1", timestamp: at(64) },
      { kind: "output", preview: "Which schema?", timestamp: at(70) },
    ],
  },
};

const ASKING = /Asks about the migration/;
const PINNED = WORKERS[0];

const pinFirst = (page: Page) =>
  page.addInitScript(
    (pins) => localStorage.setItem("keel.pins", pins),
    JSON.stringify([PINNED]),
  );

const dock = (page: Page) =>
  page.getByRole("complementary", { name: /^Watching \d+ agents?$/ });

test("at 1440×900 the detail sits beside a full-height list and hides the dock", async ({
  page,
}) => {
  await pinFirst(page);
  await serve(page, fleet);
  await page.goto("/#/workers");
  await expect(dock(page)).toBeVisible();
  const row = page.getByRole("row", { name: ASKING });
  await row.locator(".worker-summary").click();
  const detail = workerDetail(page);
  await expect(detail).toBeVisible();
  await expect(row).toHaveAttribute("aria-selected", "true");
  await expect(dock(page)).toBeHidden();

  // Beside, not below: the list and detail share the full height.
  const list = (await page.locator(".worker-list").boundingBox())!;
  const pane = (await detail.boundingBox())!;
  expect(pane.x).toBeGreaterThanOrEqual(list.x + list.width - 1);
  expect(Math.abs(pane.y - list.y)).toBeLessThan(2);
  expect(list.height).toBeGreaterThan(600);
  await expect(detail.getByRole("button", { name: "Workers" })).toBeHidden();

  // At least ten list rows stay fully in view.
  const scroller = (await page.locator(".worker-list .scroll").boundingBox())!;
  const bottom = Math.min(scroller.y + scroller.height, 900);
  const visible = await page.locator(".worker-row").evaluateAll(
    (rows, limit) =>
      rows.filter((el) => {
        const box = el.getBoundingClientRect();
        return box.height > 0 && box.top >= 0 && box.bottom <= limit + 0.5;
      }).length,
    bottom,
  );
  expect(visible).toBeGreaterThanOrEqual(10);

  // The pane reads top to bottom: identity, decision, control, receipt,
  // activity, details.
  const header = detail.locator(".pane-identity");
  await expect(
    header.getByRole("heading", { name: "Asks about the migration" }),
  ).toBeVisible();
  await expect(header).toContainText("Needs you");
  await expect(header).toContainText("builder");
  await expect(header).not.toContainText("103");
  await expect(
    detail
      .getByRole("region", { name: "Decision for this worker" })
      .getByRole("article", { name: DECISIONS.items[0].title }),
  ).toBeVisible();
  await expect(detail.locator(".ctrl-pill")).toHaveText("Agent driving");
  await expect(detail.getByRole("tab")).toHaveText([
    "Activity",
    "Diffs",
    "Terminal",
  ]);
  await expect(detail.locator(".event-run > summary")).toHaveText(
    "›2 events · Worked for 1m 02s·error",
  );
  await expect(detail.locator("details.pane-details")).not.toHaveAttribute(
    "open",
  );
  await expect(detail.locator(".pane-facts")).toBeHidden();
  await detail.locator("details.pane-details > summary").click();
  await expect(detail.locator(".pane-facts")).toContainText("PID103");
  await detail.locator("details.pane-attach > summary").click();
  await expect(
    detail.getByRole("note", { name: "CLI attach" }).getByRole("button"),
  ).toBeVisible();

  // The pinned worker is a switcher chip, never a second pane.
  const pinned = detail.getByRole("group", { name: "Pinned · 1" });
  await pinned.getByRole("button", { name: PINNED.summary }).click();
  await expect(
    detail.getByRole("heading", { name: PINNED.summary }),
  ).toBeVisible();
  await expect(page.locator(".worker-pane:visible")).toHaveCount(1);

  // Closing brings the dock back.
  await detail.getByRole("button", { name: "Close worker detail" }).click();
  await expect(dock(page)).toBeVisible();
});

test("below 1100 px the detail is full width and ‹ Workers returns focus to its row", async ({
  page,
}) => {
  await page.setViewportSize({ width: 900, height: 800 });
  await serve(page, fleet);
  await page.goto("/#/workers");
  const row = page.getByRole("row", { name: ASKING });
  await row.focus();
  await page.keyboard.press("Enter");
  const detail = workerDetail(page);
  await expect(detail).toBeVisible();
  await expect(page.locator(".worker-list")).toBeHidden();
  const back = detail.getByRole("button", { name: "Workers" });
  await expect(back).toBeVisible();
  await expect(back).toHaveText("‹ Workers");
  await expect(detail.locator(".decision-card")).toBeFocused();
  await expect(
    detail.getByRole("button", { name: "Close worker detail" }),
  ).toBeHidden();
  const pane = (await detail.boundingBox())!;
  const workspace = (await page.locator("#workers").boundingBox())!;
  expect(pane.width).toBeGreaterThan(workspace.width - 40);
  await page.keyboard.press("Escape");
  await expect(row).toBeFocused();
  await row.click();
  await expect(back).toBeFocused();
  await back.click();
  await expect(detail).toHaveCount(0);
  await expect(row).toBeVisible();
  await expect(row).toBeFocused();
});

test("other pages keep pinned workers in the bottom dock", async ({ page }) => {
  await pinFirst(page);
  await serve(page, fleet);
  await page.goto("/#/workers");
  await page
    .getByRole("row", { name: ASKING })
    .locator(".worker-summary")
    .click();
  await expect(dock(page)).toBeHidden();
  await page.goto("/#/overview");
  await expect(dock(page)).toBeVisible();
  const chip = dock(page).getByRole("button", {
    name: new RegExp(PINNED.summary),
  });
  await expect(chip).toContainText(PINNED.host);
  await expect(chip.locator(".state-glyph")).toBeVisible();
  await expect(dock(page).getByRole("article")).toHaveCount(0);
  await expect(
    dock(page).getByRole("button", { name: "Pop out" }),
  ).toBeHidden();
  await chip.click();
  await expect(
    workerDetail(page).getByRole("heading", { name: PINNED.summary }),
  ).toBeVisible();
  await workerDetail(page)
    .getByRole("button", { name: "Take control" })
    .click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByLabel("Task ID")).toBeHidden();
  await expect(dialog.locator("code")).toHaveCount(0);
  await dialog.getByText("Control details").click();
  await expect(dialog.getByLabel("Task ID")).toHaveValue(/worker-.+/);
});

for (const theme of ["dark", "light"])
  test(`the detail pane is flat, still and legible (${theme})`, async ({
    page,
  }) => {
    await page.emulateMedia({ reducedMotion: "no-preference" });
    await page.addInitScript(
      (value) => localStorage.setItem("keel.theme", value),
      theme,
    );
    await pinFirst(page);
    await serve(page, fleet);
    await page.goto("/#/overview");
    await expect(page.locator(".tray-chip")).toBeVisible();
    await page.keyboard.press("Tab");
    await page.locator(".tray-chip").focus();
    await expect(page.locator(".tray-chip")).toHaveCSS(
      "outline-style",
      "solid",
    );
    expect(await contrast(page, ".tray-chip", true)).toBeGreaterThanOrEqual(3);
    for (const selector of [".tray-chip", ".tray-summary", ".tray-machine"])
      expect(await contrast(page, selector), selector).toBeGreaterThanOrEqual(
        4.5,
      );
    expect(
      await contrast(page, ".tray-chip .state-glyph"),
    ).toBeGreaterThanOrEqual(3);
    expect(
      await page
        .locator(".tray-chip")
        .evaluate((el) => getComputedStyle(el).boxShadow),
    ).toBe("none");
    await page.goto("/#/workers");
    const row = page.getByRole("row", { name: ASKING });
    await row.locator(".worker-summary").click();
    const detail = workerDetail(page);
    await expect(detail.locator(".event-run")).toBeVisible();

    // Text at 4.5:1, glyphs and the machine mark at 3:1.
    for (const selector of [
      ".worker-detail .pane-summary",
      ".worker-detail .pane-meta",
      ".worker-detail .pane-host",
      ".worker-detail .pinned-label",
      ".worker-detail .pinned-chip",
      ".worker-detail .ctrl-pill",
      ".worker-detail .run-summary",
      ".worker-detail .run-error",
      ".worker-detail .pane-details > summary",
      ".worker-detail .detail-close",
      ".worker-row.is-selected .worker-host-name",
    ])
      expect(await contrast(page, selector), selector).toBeGreaterThanOrEqual(
        4.5,
      );
    for (const selector of [
      ".worker-detail .pane-identity .state-glyph",
      ".worker-detail .run-error .state-glyph",
      ".worker-detail .pane-host .host-mark, .worker-detail .pane-host svg",
    ])
      expect(await contrast(page, selector), selector).toBeGreaterThanOrEqual(
        3,
      );

    // Flat: no drop shadows on the pane, its cards or the selected row.
    const shadows = await page
      .locator(
        ".worker-detail, .worker-detail .worker-pane, .worker-detail .event-run, .worker-detail .event, .worker-detail .pane-details, .worker-row.is-selected > td",
      )
      .evaluateAll((nodes) =>
        nodes.map((node) => getComputedStyle(node).boxShadow),
      );
    expect(shadows.every((value) => value === "none")).toBe(true);

    // No hover lift on rows.
    const other = page.getByRole("row", { name: /Background task 1\b/ });
    await other.hover();
    expect(await other.evaluate((el) => getComputedStyle(el).transform)).toBe(
      "none",
    );

    // Still: nothing loops in the detail of a worker that is not working.
    const looping = await page.evaluate(() =>
      document
        .getAnimations()
        .filter((animation) => {
          const target = (animation.effect as KeyframeEffect | null)?.target;
          return (
            target instanceof Element &&
            target.closest(".worker-detail") &&
            animation.effect?.getTiming().iterations === Infinity
          );
        })
        .map((animation) => String(animation.effect?.getTiming().iterations)),
    );
    expect(looping).toEqual([]);
    await expect(detail.locator(".keel-spinner")).toHaveCount(0);
  });

test("the working arc freezes under reduced motion", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await serve(page, fleet);
  await page.goto("/#/workers");
  await page
    .getByRole("row", { name: /Build the parser/ })
    .locator(".worker-summary")
    .click();
  await expect(
    workerDetail(page).locator(".pane-identity .state-glyph.arc"),
  ).toBeVisible();
  const running = await page.evaluate(
    () =>
      document
        .getAnimations()
        .filter(
          (animation) =>
            animation.playState === "running" &&
            animation.effect?.getTiming().iterations === Infinity,
        ).length,
  );
  expect(running).toBe(0);
});

test("Overview owns the pipeline and activity lanes", async ({ page }) => {
  await serve(page, {
    ...fleet,
    loops: {
      milestones: [
        { milestone_id: "build-parser", phase: { kind: "building" } },
      ],
    },
  });
  await page.goto("/#/workers");
  const workers = page.locator("#workers");
  await expect(workers.getByLabel("Show milestones")).toBeVisible();
  await expect(workers.locator(".pipeline-sheet")).toBeHidden();
  await expect(page.locator(".milestone-link")).toHaveCount(0);
  await expect(workers.locator(".tl-strip")).toHaveCount(0);
  await workers.getByLabel("Show milestones").click();
  await expect(workers.locator(".pipeline-sheet")).toContainText(
    "build-parser",
  );
  await page.goto("/#/overview");
  await expect(page.locator("#overview .pipeline-sheet")).toBeVisible();
  await expect(page.locator("#overview .tl-strip")).toBeVisible();
});

test("a pinned nudge stays pending across navigation until acknowledged", async ({
  page,
}) => {
  await pinFirst(page);
  await serve(page, fleet);
  let acknowledge!: () => void;
  const ack = new Promise<void>((resolve) => {
    acknowledge = resolve;
  });
  await page.route("**/api/workers/*/nudge", async (route) => {
    await ack;
    await route.fulfill({ json: { delivered: true } });
  });
  await page.goto("/#/workers");
  await page
    .getByRole("row", { name: /Build the parser/ })
    .locator(".worker-summary")
    .click();
  const pane = workerDetail(page);
  await pane.getByRole("button", { name: "Nudge" }).click();
  await pane.getByLabel("Nudge message").fill("Check the parser");
  const sent = page.waitForRequest("**/api/workers/*/nudge");
  await pane.getByRole("button", { name: "Send", exact: true }).click();
  await sent;
  await page.goto("/#/overview");
  const mark = dock(page).getByRole("img", { name: "Nudge pending" });
  await expect(mark).toBeVisible();
  acknowledge();
  await expect(mark).toHaveCount(0);
  await dock(page).locator(".tray-chip").click();
  await expect(pane.getByLabel("Nudge receipt")).toContainText("Delivered");
});

test("read-only mode is quiet and a worker without a resume command gets guidance", async ({
  page,
}) => {
  await serve(page, {
    ...fleet,
    "auth/session": { interactive: false },
    workers: { workers: [{ ...PINNED, harness: "custom" }] },
  });
  await page.goto("/#/workers");
  await expect(page.locator(".topbar-mode")).toHaveText("Read-only");
  await expect(page.locator(".topbar-mode")).not.toHaveClass(/pill/);
  await page.locator(".worker-summary").click();
  const pane = workerDetail(page);
  await expect(pane.locator(".ctrl-bar")).not.toContainText("Read-only");
  await pane.locator(".pane-details > summary").click();
  await pane.locator(".pane-attach > summary").click();
  await expect(pane.locator(".cli-attach")).toContainText("no resume command");
  await expect(
    pane.locator(".cli-attach code, .cli-attach button"),
  ).toHaveCount(0);
});

test("restored control keeps terminal commands behind both disclosures", async ({
  page,
}) => {
  await pinFirst(page);
  await page.addInitScript(
    (key) =>
      sessionStorage.setItem(
        "keel.cli_leases",
        JSON.stringify({
          [key]: {
            milestone: "build-parser",
            reservedAt: 1,
            resumeCommand: "resume parser",
          },
        }),
      ),
    PINNED.id,
  );
  await serve(page, fleet);
  await page.goto("/#/overview");
  await dock(page).locator(".tray-chip").click();
  const pane = workerDetail(page);
  await expect(pane.locator(".ctrl-bar")).toContainText("Control restored");
  await expect(pane.locator(".ctrl-bar")).toContainText("You're in control");
  const command = pane.getByText("resume parser", { exact: true });
  await expect(command).toBeHidden();
  await pane.locator(".pane-details > summary").click();
  await expect(command).toBeHidden();
  await pane.locator(".pane-attach > summary").click();
  await expect(command).toBeVisible();
  await expect(
    pane.getByRole("button", { name: "Copy resume parser" }),
  ).toBeVisible();
});
for (const theme of ["light", "dark"] as const)
  test(`keyboard triage and single-row filters (${theme})`, async ({
    page,
  }) => {
    await page.emulateMedia({ colorScheme: theme, reducedMotion: "reduce" });
    await page.addInitScript(
      (value) => localStorage.setItem("keel.theme", value),
      theme,
    );
    await serve(page, fleet);
    const mutations: string[] = [];
    page.on("request", (request) => {
      if (request.method() === "POST" && request.url().includes("/takeover"))
        mutations.push(request.url());
    });
    await page.goto("/#/workers");
    const row = page.getByRole("row", { name: ASKING });
    await expect(row).toBeVisible();
    const filters = page.locator(".worker-filters");
    for (const [width, height] of [
      [1440, 900],
      [1100, 800],
    ]) {
      await page.setViewportSize({ width, height });
      const centers = await filters
        .locator("button,select")
        .evaluateAll((nodes) =>
          nodes.map((node) => {
            const rect = node.getBoundingClientRect();
            return rect.y + rect.height / 2;
          }),
        );
      expect(centers).toHaveLength(7);
      expect(Math.max(...centers) - Math.min(...centers)).toBeLessThan(3);
    }
    await row.focus();
    const press = (key: string) => page.keyboard.press(key);
    await press("j");
    await expect(
      workerDetail(page).getByRole("heading", {
        name: "Restarting after handback",
      }),
    ).toBeVisible();
    await press("k");
    await expect(row).toBeFocused();
    await press("ArrowDown");
    await press("N");
    await expect(row).toBeFocused();
    await press("g");
    await press("m");
    await expect(filters.getByLabel("Group")).toHaveValue("machine");
    await press("g");
    await press("a");
    await expect(filters.getByLabel("Group")).toHaveValue("attention");
    await press("/");
    const active = filters.getByRole("button", { name: /^All ·/ });
    await expect(active).toBeFocused();
    await press("?");
    const sheet = page.getByRole("dialog", { name: "Worker shortcuts" });
    await expect(sheet).toBeVisible();
    await press("Tab");
    await expect(sheet.getByRole("button", { name: "Close" })).toBeFocused();
    await press("Escape");
    await expect(active).toBeFocused();
    await press("n");
    await press("Enter");
    const card = workerDetail(page).locator(".decision-card");
    await expect(card).toBeFocused();
    await press("B");
    await expect(card.getByRole("radio").nth(1)).toHaveAttribute(
      "aria-checked",
      "true",
    );
    await press("A");
    await expect(card.getByRole("radio").first()).toHaveAttribute(
      "aria-checked",
      "true",
    );
    await card.focus();
    await press("T");
    const confirm = page.getByRole("dialog", { name: "Take control?" });
    await expect(confirm).toBeVisible();
    await press("Shift+Tab");
    await expect(confirm.locator(":focus")).toHaveCount(1);
    await press("Escape");
    await expect(card).toBeFocused();
    expect(mutations).toEqual([]);
    await press("R");
    const input = page.getByLabel("Nudge message");
    await expect(input).toBeFocused();
    await page.keyboard.type("jkNnTgma?/L");
    await expect(input).toHaveValue("jkNnTgma?/L");
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await card.focus();
    await press("L");
    await expect(card).toContainText("Still in the queue");
    await press("Escape");
    await expect(row).toBeFocused();
    await page.goto("/#/overview");
    await expect(page.locator("#workers")).toBeHidden();
    await press("?");
    await expect(sheet).toBeVisible();
    await press("Escape");
    await expect(sheet).toBeHidden();
  });
