// Focused Motion Craft verification: instant Command Palette, flat card hover,
// gliding segmented pill, modal backdrop blur, and reduced-motion parity.
import { expect, test } from "@playwright/test";
import { evidence, schedules, serve } from "./fixtures/wave2-e";

test("command palette stays instant (0ms) and card hover stays flat", async ({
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
  const border = await card.evaluate((el) => getComputedStyle(el).borderColor);
  await card.hover();
  // Hover changes the border, never the transform or the shadow.
  await expect
    .poll(() => card.evaluate((el) => getComputedStyle(el).borderColor))
    .not.toBe(border);
  expect(await card.evaluate((el) => getComputedStyle(el).transform)).toBe(
    "none",
  );
  expect(await card.evaluate((el) => getComputedStyle(el).boxShadow)).toBe(
    "none",
  );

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
    name: "Filter workers",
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

test("nothing loops at idle, even with a working worker on screen", async ({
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
      ],
    },
  });
  await page.goto("/#/workers");
  // Working is an accent arc that turns only while working (P2-1).
  await expect(
    page.locator(".worker-status .state-glyph.arc.is-live").first(),
  ).toBeVisible();
  // Finite entry transitions are allowed; only looping ones are filtered in.
  const looping = await page.evaluate(() =>
    document
      .getAnimations()
      .filter(
        (animation) =>
          animation.effect?.getComputedTiming().iterations === Infinity &&
          !(
            animation.effect instanceof KeyframeEffect &&
            animation.effect.target instanceof Element &&
            animation.effect.target.closest(
              ".keel-spinner, .state-glyph.arc.is-live",
            )
          ),
      )
      .map((animation) =>
        animation instanceof CSSAnimation ? animation.animationName : "js",
      ),
  );
  expect(looping).toEqual([]);
});

test("idle diagrams draw one still frame, with no SVG mutating", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await serve(page, {
    ...evidence,
    shell: { ...(evidence.shell as Record<string, unknown>), schedules },
    // An aligned harness and a ready collector make the conduit's ducts live.
    tracing: {
      healthy: true,
      warnings: [],
      harnesses: { codex: { present: true, aligned: true } },
      collector: { ready: { http_status: 200 } },
    },
    method: {
      hooks: [
        { stage: "PreToolUse", role: "guard", name: "guard" },
        { stage: "Stop", role: "advisor", name: "advisor" },
      ],
    },
  });
  // The tracing conduit, the hook gate conveyor and the scheduled-job wheel.
  for (const [view, diagram] of [
    ["flows", "svg.conduit"],
    ["method", "svg.conveyor"],
    ["machines", "svg.escapement"],
  ]) {
    // A fresh load per view, so each diagram mounts and joins the clock.
    await page.goto(`/#/${view}`);
    await page.reload();
    await expect(page.locator(`section#${view} ${diagram}`)).toBeVisible();
    if (view === "flows")
      await expect(page.locator("svg.conduit .bead").first()).toBeAttached();
    // Let entry transitions and data refreshes settle, then watch.
    await page.waitForTimeout(500);
    const mutated = await page.evaluate(
      (selector) =>
        new Promise<string[]>((resolve) => {
          const changes: string[] = [];
          const observer = new MutationObserver((records) => {
            for (const record of records)
              if (record.target instanceof SVGElement)
                changes.push(
                  `${record.target.tagName}.${record.target.getAttribute("class")} @${record.attributeName}`,
                );
          });
          for (const svg of document.querySelectorAll(selector))
            observer.observe(svg, { attributes: true, subtree: true });
          setTimeout(() => {
            observer.disconnect();
            resolve(changes);
          }, 1500);
        }),
      diagram,
    );
    expect(mutated, `${view}: ${diagram} mutated at idle`).toEqual([]);
  }
});
