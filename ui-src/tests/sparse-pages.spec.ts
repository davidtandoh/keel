// Sparse-page composition (uplift P1-6): empty pages keep one reading width,
// sit their empty state in the upper middle and show its action unscrolled.
import { expect, test } from "@playwright/test";
import { serve } from "./fixtures/wave2-e";

const PAGES: { view: string; overrides: Parameters<typeof serve>[1] }[] = [
  { view: "workers", overrides: {} },
  { view: "projects", overrides: { projects: { projects: [] } } },
  { view: "network", overrides: { network: { hosts: [] } } },
  { view: "decisions", overrides: {} },
];

for (const { view, overrides } of PAGES)
  test(`empty ${view} is composed at 1440x900`, async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await serve(page, overrides);
    await page.goto(`/#/${view}`);
    const section = page.locator(`section#${view}`);
    const empty = section.locator(".roster-empty, .decisions-clear").first();
    // Wait for the settled empty state, not a loading placeholder.
    const heading = empty.locator("h2, h3").first();
    await expect(heading).toBeVisible();

    // One centred reading width of about 1120px.
    const [sectionBox, emptyBox] = await Promise.all([
      section.boundingBox(),
      empty.boundingBox(),
    ]);
    expect(emptyBox!.width).toBeLessThanOrEqual(1121);
    const sectionCentre = sectionBox!.x + sectionBox!.width / 2;
    expect(
      Math.abs(emptyBox!.x + emptyBox!.width / 2 - sectionCentre),
    ).toBeLessThanOrEqual(2);

    // Upper middle: below the top edge, with the heading above the fold.
    const headingBox = (await heading.boundingBox())!;
    expect(headingBox.y).toBeGreaterThan(sectionBox!.y + 60);
    expect(headingBox.y).toBeLessThan(900 / 2);

    // Its primary action, when it has one, is visible without scrolling.
    const action = empty.getByRole("button").first();
    if (await action.count()) {
      const box = (await action.boundingBox())!;
      expect(box.y + box.height).toBeLessThanOrEqual(900);
    }
  });
