import { expect, test, type Page } from "@playwright/test";
import { sampled, serve, unsampled } from "./fixtures/wave2-e";

const fits = (page: Page) =>
  page.evaluate(() => document.documentElement.scrollWidth - innerWidth);

test("a project card gives one reason and opens the catalog guide", async ({
  page,
}) => {
  await serve(page);
  await page.goto("/#/projects");
  const card = page.locator(".proj", { hasText: "payments-api" });
  await expect(card.getByText("Needs context hub")).toBeVisible();
  await expect(page.getByText(/keel catalog init/)).toHaveCount(0);
  const neighbour = page.locator(".proj", { hasText: "docs-site" });
  const height = (await neighbour.boundingBox())!.height;
  await card.getByRole("button", { name: /^Details/ }).click();
  await expect(card.getByText("One check script")).toBeVisible();
  // Opening one card must not stretch the cards beside it.
  expect((await neighbour.boundingBox())!.height).toBe(height);
  await expect(page.locator("#drawer")).not.toHaveClass(/is-open/);
  await card.getByRole("button", { name: /^Create catalog entry/ }).click();
  const drawer = page.locator("#drawer");
  await expect(drawer).toHaveClass(/is-open/);
  await expect(drawer.getByText(/--dry-run/)).toBeHidden();
  await drawer.getByText("Show commands").click();
  await expect(drawer.getByText(/--dry-run/)).toBeVisible();
  expect(await fits(page)).toBe(0);
});

test("an empty workspace explains itself and a re-scan finds new repos", async ({
  page,
}) => {
  await serve(page, { projects: { status: "unavailable" } });
  await page.goto("/#/projects");
  await expect(
    page.getByRole("heading", { name: "No projects found in ~/workspace" }),
  ).toBeVisible();
  await expect(
    page.getByRole("group", { name: "Filter projects" }),
  ).toHaveCount(0);
  await serve(page);
  await page.getByRole("button", { name: "Look again" }).click();
  await expect(page.locator(".proj")).toHaveCount(5);
});

test("Machines leads with problems and keeps the grid one click away", async ({
  page,
}) => {
  await serve(page);
  await page.goto("/#/machines");
  await expect(page.getByText("git: missing on builder")).toBeVisible();
  await expect(page.locator(".dots")).toHaveCount(0);
  await page.getByRole("button", { name: "Show full grid" }).click();
  await expect(
    page.getByRole("table", { name: "Tool versions by host" }),
  ).toBeVisible();
  const jobs = page.getByRole("article", { name: "Scheduled jobs" });
  expect((await jobs.boundingBox())!.height).toBeLessThan(60);
  await page
    .getByRole("button", { name: "Fix sign-in for codex-default on studio" })
    .click();
  await expect(page.locator("#drawer")).toContainText("Guided Sign-In");
});

for (const width of [1440, 390])
  test(`Network separates measured and unmeasured machines at ${width}px`, async ({
    page,
  }) => {
    await serve(page, {
      network: {
        hosts: [sampled("studio", { dns: false }), unsampled("laptop")],
      },
    });
    await page.setViewportSize({ width, height: 900 });
    await page.goto("/#/network");
    const links = page.getByRole("list", { name: "Links from studio" });
    await expect(
      links
        .getByRole("listitem")
        .filter({ hasText: "Names (DNS)" })
        .getByRole("img", { name: "failing" }),
    ).toBeVisible();
    await expect(
      page.getByRole("heading", {
        name: "Network checks haven't run on laptop yet",
      }),
    ).toBeVisible();
    const reason = page.getByText(/sampler not installed/);
    await expect(reason).toBeHidden();
    await page.getByText("Details", { exact: true }).click();
    await expect(reason).toBeVisible();
    expect(await fits(page)).toBe(0);
  });
