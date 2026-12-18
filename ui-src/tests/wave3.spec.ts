import { expect, test } from "@playwright/test";
import { serve, unsampled } from "./fixtures/wave2-e";

test("Projects cards stay roomy and keep footer buttons on one line beside an open drawer", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await serve(page);
  await page.goto("/#/projects");
  await page.getByRole("button", { name: "payments-api", exact: true }).click();
  await expect(page.locator("#drawer")).toHaveClass(/is-open/);

  const card = page
    .locator("article.proj")
    .filter({ hasText: "payments-api" })
    .first();
  const box = (await card.boundingBox())!;
  expect(box.width).toBeGreaterThanOrEqual(240);

  const detailsBtn = card.getByRole("button", { name: "Details" });
  const catalogBtn = card.getByRole("button", {
    name: "Create catalog entry",
  });
  const [dBox, cBox] = await Promise.all([
    detailsBtn.boundingBox(),
    catalogBtn.boundingBox(),
  ]);
  // Both footer controls share the same horizontal row instead of wrapping.
  expect(Math.abs(dBox!.y - cBox!.y)).toBeLessThanOrEqual(4);
});

test("Method stage diagrams keep rendered labels at least 12px", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await serve(page, {
    method: {
      core: { lines: 88 },
      instructions: [
        { harness: "claude", sync_status: "synced", present: true, lines: 96 },
        { harness: "codex", sync_status: "drifted", present: true, lines: 214 },
      ],
      hooks: [
        {
          event: "PreToolUse",
          kind: "guard",
          name: "check-guard",
          path: "hooks/guard.py",
        },
        {
          event: "PostToolUse",
          kind: "advisor",
          name: "sync-advisor",
          path: "hooks/advisor.py",
        },
      ],
      skills: [],
      rules: [],
    },
  });
  await page.goto("/#/method");

  for (const selector of ["svg.fan", "svg.conveyor"]) {
    await expect(page.locator(selector)).toBeVisible();
    const smallest = await page.locator(selector).evaluate((el) => {
      const svg = el as SVGSVGElement;
      const scale =
        svg.getBoundingClientRect().width / svg.viewBox.baseVal.width;
      return Math.min(
        ...[...svg.querySelectorAll("text")].map(
          (text) => parseFloat(getComputedStyle(text).fontSize) * scale,
        ),
      );
    });
    expect(smallest).toBeGreaterThanOrEqual(11.9);
  }
});

test("Unsampled Network leaves the left rail calm and hides bare CLI commands in drawers", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await serve(page, {
    network: { hosts: [unsampled("studio"), unsampled("builder")] },
  });
  await page.goto("/#/overview");
  const netNav = page
    .getByRole("complementary", { name: "Keel navigation" })
    .getByRole("button", { name: /^Network/ });
  await expect(netNav.locator(".rail-dot")).toHaveCount(0);

  // Open the governor drawer and confirm CLI commands sit collapsed behind Show commands.
  await page.getByRole("button", { name: /^Capacity/ }).click();
  const drawer = page.locator("#drawer.is-open");
  await expect(drawer).toBeVisible();
  await expect(drawer.locator("code:visible")).toHaveCount(0);
  await drawer.getByText("Show commands", { exact: true }).click();
  await expect(drawer.locator("code:visible").first()).toBeVisible();
});
