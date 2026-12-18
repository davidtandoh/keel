import { expect, test, type Page } from "@playwright/test";
import { serveTracing } from "./fixtures/tracing";

const method = (page: Page) => page.locator("#method");
async function openMethod(page: Page, tab?: string) {
  await page.goto("/#/method");
  if (tab)
    await method(page).getByRole("button", { name: tab, exact: true }).click();
}

test("Tracing keeps only the pipeline and the run timeline", async ({
  page,
}) => {
  await serveTracing(page);
  await page.goto("/#/tracing");
  const panels = page.locator("#flows").getByRole("article");
  await expect(panels).toHaveCount(2);
  const [pipeline, timeline] = await Promise.all(
    [0, 1].map(async (index) => (await panels.nth(index).boundingBox())!),
  );
  // The pipeline is a strip; the timeline fills the rest of the page.
  expect(timeline.width).toBe(pipeline.width);
  expect(timeline.height).toBeGreaterThan(pipeline.height);
  expect(timeline.y + timeline.height).toBeGreaterThan(860);
});

for (const width of [1000, 1440])
  test(`an open drawer never covers the run timeline at ${width}px`, async ({
    page,
  }) => {
    await serveTracing(page);
    await page.setViewportSize({ width, height: 900 });
    await page.goto("/#/tracing");
    await page.getByRole("button", { name: /^Trace collector/ }).click();
    const drawer = page.locator("#drawer.is-open");
    await expect(drawer).toBeVisible();
    for (const selector of [".conduit-sheet", ".story-sheet", ".trace-story"])
      await expect
        .poll(async () => {
          const panel = (await page.locator(selector).boundingBox())!;
          return panel.x + panel.width - (await drawer.boundingBox())!.x;
        })
        .toBeLessThanOrEqual(0);
  });

test("Method Memory opens the vault, instruction and skills drawers", async ({
  page,
}) => {
  await serveTracing(page, {
    method: { core: { lines: 150 }, instructions: [], skills: [] },
  });
  await openMethod(page, "Memory");
  const drawer = page.locator("#drawer");
  const tier = (text: string) =>
    page.locator(".tier-col button").filter({ hasText: text });
  for (const [opener, title] of [
    [tier("Claude"), "Claude"],
    [tier("Shared source"), "Shared source · core.md"],
    [page.getByRole("button", { name: /^L1 skills/ }), "L1 skills and retro"],
  ] as const) {
    await opener.press("Enter");
    await expect(drawer.getByRole("heading", { level: 2 })).toHaveText(title);
    await page.keyboard.press("Escape");
    await expect(drawer).not.toHaveClass(/is-open/);
  }
});

test("the palette finds memory and sessions on Method", async ({ page }) => {
  await serveTracing(page);
  await page.goto("/#/tracing");
  await page.locator("#search").click();
  await page
    .getByRole("combobox", { name: "Search commands" })
    .fill("memory and sessions");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/#\/method$/);
  await expect(
    page.getByRole("article", { name: "What agents remember" }),
  ).toBeVisible();
});

test("the skills drawer shows one list and keeps the retro counts in Details", async ({
  page,
}) => {
  await serveTracing(page);
  await page.route(/\/api\/advise/, (route) =>
    route.fulfill({
      json: {
        method_and_skills: {
          active_skill_count: 6,
          review_needed_skill_count: 2,
          dormant_skill_count: 3,
        },
        backpass_hygiene: { high_friction_skills: 2, dormant_skills: 3 },
      },
    }),
  );
  await openMethod(page, "Memory");
  await page.getByRole("button", { name: /^L1 skills/ }).press("Enter");
  const drawer = page.locator("#drawer");
  await expect(drawer.getByText("Dormant", { exact: true })).toBeVisible();
  const repeat = drawer.getByText("Dormant skills", { exact: true });
  await expect(repeat).toBeHidden();
  await drawer.getByText("Details", { exact: true }).click();
  await expect(repeat).toBeVisible();
});

const slo = {
  budget_state: "intact",
  sample_sufficiency: "low",
  recommended_autonomy: "L3",
  tier_2: { violations: 0 },
};

/** Method with nothing recorded yet, in a console that can run actions. */
async function serveEmptyMethod(page: Page) {
  await serveTracing(page, { interactive: true });
  for (const [path, json] of Object.entries({
    method: { instructions: [], hooks: [], skills: [], rules: [] },
    coordinators: { hosts: [], recommendations: [] },
    "method-evidence": { experiments: [], proposals: [] },
    housekeep: { candidates: [], tier2_proposals: [] },
    slo,
  }))
    await page.route(new RegExp(`/api/${path}(\\?|$)`), (route) =>
      route.fulfill({ json }),
    );
}

test("the Health popover opens, stays on screen and closes with Escape", async ({
  page,
}) => {
  await serveEmptyMethod(page);
  await openMethod(page);
  const button = method(page).getByRole("button", { name: /^Health/ });
  await expect(method(page)).not.toContainText(/SLO|Tier-2/);
  for (const width of [1440, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await button.click();
    const popover = method(page).getByRole("group", { name: "Health" });
    for (const name of ["Reliability", "Safety", "Autonomy"])
      await expect(popover.getByText(name, { exact: true })).toBeVisible();
    const box = (await popover.boundingBox())!;
    expect(box.x).toBeGreaterThanOrEqual(0);
    expect(box.x + box.width).toBeLessThanOrEqual(width);
    await page.keyboard.press("Escape");
    await expect(popover).toHaveCount(0);
    await expect(button).toBeFocused();
  }
});

test("empty Method diagrams teach in one line and show no bare commands", async ({
  page,
}) => {
  await serveEmptyMethod(page);
  await openMethod(page);
  for (const text of [
    /^No instruction files yet\./,
    /^No hooks yet\./,
    /^No skills yet\./,
  ])
    await expect(method(page).getByText(text)).toBeVisible();
  await expect(method(page).locator("svg.conveyor, svg.fan")).toHaveCount(0);
  await expect(method(page).locator(".command:visible")).toHaveCount(0);
});

test("Plan benchmark explains the steps and Preview cleanup opens a plan", async ({
  page,
}) => {
  await serveEmptyMethod(page);
  await openMethod(page);
  const drawer = page.locator("#drawer");
  await method(page).getByRole("button", { name: "Plan benchmark" }).click();
  await expect(drawer.getByRole("listitem")).toHaveCount(3);
  const refreshed = page.waitForRequest(/\/api\/method-evidence\?refresh=1/);
  await drawer.getByRole("button", { name: "Check for results" }).click();
  expect((await refreshed).method()).toBe("GET");
  await expect(drawer.getByText("Updated.")).toBeVisible();

  const planned = page.waitForRequest("**/api/actions/plan");
  await method(page).getByRole("button", { name: "Preview cleanup" }).click();
  expect((await planned).postDataJSON()).toMatchObject({
    action_id: "housekeep.safe_reclaim",
  });
});

test("the Coordinator tab teaches what a coordinator is and leads to Machines", async ({
  page,
}) => {
  await serveEmptyMethod(page);
  await openMethod(page, "Coordinator");
  const empty = method(page).locator(".mates");
  await expect(empty).toContainText("one lead agent that hands out work");
  await expect(empty.getByText("fleet.yaml")).toBeHidden();
  await empty.getByText("Show details").click();
  await expect(empty.getByText("fleet.yaml")).toBeVisible();
  await empty.getByRole("button", { name: "Choose a machine" }).click();
  await expect(page).toHaveURL(/#\/machines$/);
});
