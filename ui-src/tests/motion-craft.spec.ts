// Focused Motion Craft verification: instant Command Palette, tactile hover
// lift, gliding segmented pill, modal backdrop blur, and reduced-motion parity.
import { expect, test } from "@playwright/test";
import { evidence, serve } from "./fixtures/wave2-e";

test("command palette stays instant (0ms) while cards lift on hover", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  const errors: string[] = [];
  page.on("pageerror", (err) => errors.push(err.message));
  await serve(page, evidence);
  await page.goto("/#/overview");
  await expect(page.locator("main section#overview")).toBeVisible();

  const paletteDuration = await page
    .locator("dialog.palette")
    .evaluate((el) => getComputedStyle(el).transitionDuration);
  expect(paletteDuration).toBe("0s");

  const card = page.locator("#overview .ov-host").first();
  await expect(card).toBeVisible();
  await card.hover();
  await expect
    .poll(() => card.evaluate((el) => getComputedStyle(el).transform))
    .not.toBe("none");

  expect(errors).toEqual([]);
});

test("segmented chip group glides its active pill on selection", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await serve(page, {
    ...evidence,
    workers: {
      workers: [
        {
          id: "w1",
          pid: 101,
          host: "studio",
          harness: "claude",
          surface: "rex",
          title: "Running task",
          state: "running",
          lifecycle: "working",
        },
        {
          id: "w2",
          pid: 102,
          host: "builder",
          harness: "codex",
          surface: "rex",
          title: "Waiting task",
          state: "waiting",
          lifecycle: "waiting",
        },
      ],
    },
  });
  await page.goto("/#/workers");
  await expect(page.locator("main section#workers")).toBeVisible();

  const group = page.getByRole("group", {
    name: "Filter workers by lifecycle",
  });
  const glide = group.locator(".chips-glide");
  await expect(glide).toBeVisible();
  const initialTransform = await glide.evaluate(
    (el) => (el as HTMLElement).style.transform,
  );

  await group.getByRole("button", { name: /Working/i }).click();
  await expect
    .poll(() => glide.evaluate((el) => (el as HTMLElement).style.transform))
    .not.toBe(initialTransform);
});

test("prefers-reduced-motion disables hover lifts and view reveal animations", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await serve(page, evidence);
  await page.goto("/#/overview");
  const overview = page.locator("main section#overview");
  await expect(overview).toBeVisible();

  const viewAnim = await overview.evaluate(
    (el) => getComputedStyle(el).animationName,
  );
  expect(viewAnim).toBe("none");

  const card = page.locator("#overview .ov-host").first();
  await card.hover();
  const transform = await card.evaluate((el) => getComputedStyle(el).transform);
  expect(transform).toBe("none");
});
