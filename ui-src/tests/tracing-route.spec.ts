import { expect, test, type Page } from "@playwright/test";

test.beforeEach(async ({ page }) => {
  await page.route("**/api/**", (route) =>
    route.request().url().endsWith("/events")
      ? route.fulfill({ contentType: "text/event-stream", body: ": ready\n\n" })
      : route.fulfill({ json: {} }),
  );
});

async function expectTracing(page: Page) {
  await expect(page).toHaveURL(/#\/tracing$/);
  await expect(
    page.getByRole("region", { name: "Tracing", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("navigation", { name: "Breadcrumb" }),
  ).toContainText("Tracing");
  expect(await page.evaluate(() => localStorage.getItem("keel.view"))).toBe(
    "tracing",
  );
}

test("redirects old bookmarks, including a repeat link on Tracing", async ({
  page,
}) => {
  await page.goto("/?sample=1#/flows");
  await expectTracing(page);
  await expect(page).toHaveURL(/\?sample=1#\/tracing$/);
  await page.evaluate(() => {
    location.hash = "#/flows";
  });
  await expectTracing(page);
});

test("migrates the saved workspace and keeps Tracing on key 6", async ({
  page,
}) => {
  await page.addInitScript(() => localStorage.setItem("keel.view", "flows"));
  await page.goto("/");
  await expectTracing(page);
  await page.keyboard.press("1");
  await expect(page).toHaveURL(/#\/overview$/);
  await page.keyboard.press("6");
  await expectTracing(page);
});

/** Sessions and memory moved from Tracing to a tab on Method. */
async function openMemory(page: Page) {
  await page.goto("/#/method");
  await page.getByRole("button", { name: "Memory", exact: true }).click();
}

test("filters only the open vault, then opens all-session search", async ({
  page,
}) => {
  const recent = [
    { session_id: "build", harness: "claude", preview: "Check releases" },
    { session_id: "docs", harness: "claude", preview: "Update guides" },
    { session_id: "other", harness: "codex", preview: "Check releases" },
  ];
  await page.route("**/api/sessions", (route) =>
    route.fulfill({ json: { recent } }),
  );
  const searches: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("/sessions/search"))
      searches.push(request.url());
  });
  await openMemory(page);
  const drawer = page.locator("#drawer");
  await page.locator(".tier-col button").filter({ hasText: "Claude" }).click();
  const field = drawer.getByRole("searchbox", {
    name: "Filter these sessions",
  });
  await expect(drawer.getByRole("article")).toHaveCount(2);
  await field.fill(" RELEASES ");
  await expect(drawer.getByRole("heading", { level: 4 })).toHaveText(["build"]);
  await field.fill("docs");
  await expect(drawer.getByRole("heading", { level: 4 })).toHaveText(["docs"]);
  await field.fill("missing");
  await expect(drawer.getByText("No matching sessions.")).toBeVisible();
  await field.clear();
  await expect(drawer.getByRole("article")).toHaveCount(2);
  expect(searches).toEqual([]);
  await drawer.getByRole("button", { name: /Search all sessions/ }).click();
  await expect(
    page.getByRole("combobox", { name: "Search commands" }),
  ).toBeFocused();
});

test("checks the selected instruction and updates the open drawer", async ({
  page,
}) => {
  let lines = 150;
  await page.route("**/api/method*", (route) => {
    if (route.request().url().endsWith("/method?refresh=1")) lines = 210;
    return route.fulfill({ json: { core: { lines } } });
  });
  await openMemory(page);
  await page.getByRole("button", { name: /Shared source/ }).click();
  const drawer = page.locator("#drawer");
  await expect(drawer.getByText("Within budget")).toBeVisible();
  const command = drawer.getByText("keel retro hygiene --config fleet.yaml", {
    exact: true,
  });
  await expect(command).toBeHidden();
  await drawer.getByText("Show command").click();
  await expect(command).toBeVisible();
  await drawer.getByRole("button", { name: "Check instruction sizes" }).click();
  await expect(drawer.getByText("10 lines over budget")).toBeVisible();
  await expect(drawer.getByText("210 of 200 budget")).toBeVisible();
});

test("refreshes memory file sizes and the retro hygiene count without planning a run", async ({
  page,
}) => {
  let lines = 170;
  let oversized = 0;
  const forced: string[] = [];
  const writes: string[] = [];
  page.on("request", (request) => {
    if (request.method() !== "GET") writes.push(request.url());
  });
  await page.route(/\/api\/(method|advise)(\?|$)/, (route) => {
    const url = new URL(route.request().url());
    const method = url.pathname === "/api/method";
    if (url.searchParams.has("refresh")) {
      forced.push(route.request().method() + " " + url.pathname);
      if (method) lines = 250;
      else oversized++;
    }
    return route.fulfill({
      json: method
        ? { core: { lines } }
        : { backpass_hygiene: { oversized_instructions: oversized } },
    });
  });
  await openMemory(page);
  const drawer = page.locator("#drawer");
  const check = drawer.getByRole("button", { name: "Check instruction sizes" });
  await page.getByRole("button", { name: /^L0 hot/ }).click();
  await check.click();
  await expect(drawer.getByText("250 lines")).toBeVisible();
  await expect(drawer.getByText("1", { exact: true })).toBeVisible();
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: /^L1 skills/ }).press("Enter");
  await check.click();
  await expect(drawer.getByText("2", { exact: true })).toBeVisible();
  expect(writes).toEqual([]);
  expect(forced.sort()).toEqual([
    "GET /api/advise",
    "GET /api/advise",
    "GET /api/method",
  ]);
});

test("keeps all-session search available for an empty vault", async ({
  page,
}) => {
  await page.route("**/api/sessions", (route) =>
    route.fulfill({ json: { recent: [] } }),
  );
  await openMemory(page);
  await page
    .getByRole("region", { name: /Verbatim session vault/ })
    .getByRole("button", { name: /Codex/ })
    .click();
  const drawer = page.locator("#drawer");
  await expect(
    drawer.getByText("No recent sessions for this harness."),
  ).toBeVisible();
  await expect(drawer.getByRole("searchbox")).toHaveCount(0);
  await expect(
    drawer.getByRole("button", { name: /Search all sessions/ }),
  ).toBeEnabled();
});

test("reports a failed hygiene check even when the file sizes loaded", async ({
  page,
}) => {
  await page.route("**/api/method?refresh=1", (route) =>
    route.fulfill({ json: { core: { lines: 135 } } }),
  );
  await page.route("**/api/advise?refresh=1", (route) =>
    route.fulfill({ status: 503, json: {} }),
  );
  await openMemory(page);
  await page.getByRole("button", { name: /^L0 hot/ }).click();
  const drawer = page.locator("#drawer");
  const check = drawer.getByRole("button", { name: "Check instruction sizes" });
  await check.click();
  await expect(drawer.getByText("Refresh failed. Try again.")).toBeVisible();
  await expect(check).toBeEnabled();
});
