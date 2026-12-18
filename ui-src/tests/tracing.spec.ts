import { test, expect, type Page } from "@playwright/test";
import {
  degradedTracing,
  healthyTracing,
  serveTracing,
} from "./fixtures/tracing";

const open = (page: Page) => page.goto("/#/flows");
const part = (page: Page, name: RegExp) =>
  page
    .getByRole("group", { name: "Trace pipeline" })
    .getByRole("button", { name });

test("Tracing names both panels and explains their former names", async ({
  page,
}) => {
  await serveTracing(page);
  await open(page);
  for (const [name, former] of [
    ["Trace pipeline", "trace conduit"],
    ["Run timeline", "trace story"],
  ]) {
    const panel = page.getByRole("article", { name });
    await expect(panel.getByRole("heading", { name })).toBeVisible();
    await panel.getByRole("button", { name, exact: true }).click();
    await expect(panel.getByRole("note", { name })).toContainText(former);
  }
});

test("the trace list opens on the newest run that needs a look", async ({
  page,
}) => {
  await serveTracing(page);
  await open(page);
  const rows = page.locator(".trace-row");
  await expect(rows).toHaveCount(4);
  const loop = rows.nth(1);
  await expect(loop).toHaveAttribute("aria-pressed", "true");
  await expect(loop.getByRole("img", { name: "Retry loop" })).toBeVisible();
  await expect(loop).toContainText("5 m 12 s");
  await expect(loop).toContainText("47 min ago");
  await expect(page.locator(".trace-list")).not.toContainText(/\d ms|Model:/);

  const story = page.locator(".trace-story");
  await expect(story).toContainText("cargo test ran 4 times in a row");
  await rows.nth(2).click();
  await expect(
    story.getByRole("heading", { name: "Migrate the billing schema" }),
  ).toBeVisible();
  await expect(story.getByText("Secrets hidden")).toHaveCount(1);
  await expect(page.locator("#flows")).not.toContainText("[REDACTED]");
});

test("pipeline labels stay at least 12px, with or without a drawer", async ({
  page,
}) => {
  await serveTracing(page, { tracing: degradedTracing });
  await open(page);
  const smallest = () =>
    page.locator("svg.conduit").evaluate((el) => {
      const svg = el as SVGSVGElement;
      const scale =
        svg.getBoundingClientRect().width / svg.viewBox.baseVal.width;
      return Math.min(
        ...[...svg.querySelectorAll("text")].map(
          (text) => parseFloat(getComputedStyle(text).fontSize) * scale,
        ),
      );
    });
  await expect(part(page, /^Trace collector\. No response/)).toBeVisible();
  await expect.poll(smallest).toBeGreaterThanOrEqual(12);
  await part(page, /^Trace viewer/).click();
  await expect(page.locator("#drawer")).toHaveClass(/is-open/);
  await expect.poll(smallest).toBeGreaterThanOrEqual(12);
  await expect(part(page, /^Trace viewer/)).toBeInViewport({ ratio: 0.9 });
});

/** Fully inside its scroller and the viewport, with nothing drawn over it. */
const hiddenParts = (page: Page) =>
  page.locator("svg.conduit").evaluate((svg) => {
    const scroller = svg.parentElement!;
    const view = scroller.getBoundingClientRect();
    const right = Math.min(view.left + scroller.clientWidth, innerWidth);
    const bottom = Math.min(view.top + scroller.clientHeight, innerHeight);
    return [...svg.querySelectorAll(".hop, .hop text")]
      .filter((part) => {
        const box = part.getBoundingClientRect();
        const hit = document.elementFromPoint(
          box.x + box.width / 2,
          box.y + box.height / 2,
        );
        const inside =
          box.left >= Math.max(view.left, 0) - 0.5 &&
          box.top >= Math.max(view.top, 0) - 0.5 &&
          box.right <= right + 0.5 &&
          box.bottom <= bottom + 0.5;
        return !inside || hit?.closest(".hop") !== part.closest(".hop");
      })
      .map((part) => part.getAttribute("aria-label") ?? part.textContent);
  });

for (const [scenario, tracing] of [
  ["healthy", healthyTracing],
  ["degraded", degradedTracing],
] as const)
  test(`every ${scenario} pipeline part stays visible beside an open drawer`, async ({
    page,
  }) => {
    await serveTracing(page, {
      tracing,
      method: { core: { lines: 150 }, instructions: [], skills: [] },
    });
    await page.setViewportSize({ width: 1440, height: 900 });
    await open(page);
    const drawer = page.locator("#drawer");
    const openers = [part(page, /^Trace collector/), part(page, /^Codex/)];
    for (const opener of openers) {
      await expect(page.locator("svg.conduit .hop").first()).toBeVisible();
      await opener.press("Enter");
      await expect(drawer).toHaveClass(/is-open/);
      await expect.poll(() => hiddenParts(page)).toEqual([]);
      // The run timeline keeps its rows on screen too.
      await expect(page.locator(".trace-row").first()).toBeInViewport({
        ratio: 1,
      });
      // The pipeline still works beside the drawer, and Escape still closes it.
      await part(page, /^Trace store/).click();
      await expect(drawer.getByRole("heading", { level: 2 })).toHaveText(
        "Trace store",
      );
      await page.keyboard.press("Escape");
      await expect(drawer).not.toHaveClass(/is-open/);
    }
  });

test("the pipeline fades only the sides that hold more of it", async ({
  page,
}) => {
  await serveTracing(page);
  await open(page);
  const frame = page.locator(".conduit-frame");
  const fades = () =>
    frame.evaluate((el) => {
      const style = getComputedStyle(el);
      return ["--fade-start", "--fade-end"].map(
        (side) => parseFloat(style.getPropertyValue(side)) > 0,
      );
    });
  await expect(part(page, /^Trace viewer/)).toBeVisible();
  await expect.poll(fades).toEqual([false, false]);
  await page.setViewportSize({ width: 390, height: 844 });
  await expect.poll(fades).toEqual([false, true]);
  await frame.evaluate((el) => {
    el.scrollLeft = (el.scrollWidth - el.clientWidth) / 2;
  });
  await expect.poll(fades).toEqual([true, true]);
  await frame.evaluate((el) => {
    el.scrollLeft = el.scrollWidth;
  });
  await expect.poll(fades).toEqual([true, false]);
});

test("an inspector shows its own problem once and re-checks from a button", async ({
  page,
}) => {
  await serveTracing(page, { tracing: degradedTracing });
  await open(page);
  await expect(page.getByText("4 parts need attention")).toBeVisible();
  const drawer = page.locator("#drawer");
  const problems = drawer.getByRole("list", { name: "What to fix" });

  await part(page, /^Trace collector/).click();
  await expect(
    drawer.getByText("Trace pipeline", { exact: true }),
  ).toBeVisible();
  await expect(problems.getByRole("listitem")).toHaveCount(1);
  await expect(problems).toContainText("isn't responding");
  await expect(drawer).not.toContainText("404");
  await expect(drawer.locator("code:visible")).toHaveCount(0);
  const probe = page.waitForRequest(/\/api\/tracing\?refresh=1/);
  await drawer.getByRole("button", { name: "Re-check tracing" }).click();
  await probe;
  await expect(drawer.getByText("Updated.")).toBeVisible();

  await part(page, /^Privacy filter/).click();
  await expect(drawer).toContainText("Removes tokens");
  await expect(problems).toHaveCount(0);

  await part(page, /^Claude\. Not set up/).click();
  await expect(drawer).toContainText("Claude isn't sending traces yet.");
  await expect(drawer).not.toContainText(/true|false/);
  await drawer.getByRole("button", { name: "Set up tracing" }).click();
  await expect(
    page.getByRole("dialog", { name: "Configure Keel Studio" }),
  ).toBeVisible();
});

test("Send test trace asks for a plan and never runs on its own", async ({
  page,
}) => {
  await serveTracing(page, { interactive: true });
  const posts: string[] = [];
  page.on("request", (request) => {
    if (request.method() === "POST")
      posts.push(new URL(request.url()).pathname);
  });
  await open(page);
  await part(page, /^Trace store/).click();
  const planned = page.waitForRequest("**/api/actions/plan");
  await page
    .locator("#drawer")
    .getByRole("button", { name: "Send test trace" })
    .click();
  expect((await planned).postDataJSON()).toMatchObject({
    action_id: "tracing.canary",
  });
  expect(posts).not.toContain("/api/actions/confirm");
});

test("without tracing the page teaches it and offers one setup button", async ({
  page,
}) => {
  await serveTracing(page, {
    tracing: { status: "unconfigured" },
    traces: { status: "unconfigured" },
    declared: false,
  });
  await open(page);
  const flows = page.locator("#flows");
  await expect(
    flows.getByRole("heading", { name: /See what each agent run did/ }),
  ).toBeVisible();
  await expect(flows).not.toContainText("fleet.yaml");
  const setup = flows.getByRole("button", { name: "Set up tracing" });
  await expect(setup).toHaveCount(1);
  await setup.click();
  await expect(
    page.getByRole("dialog", { name: "Configure Keel Studio" }),
  ).toBeVisible();
});

test("a sign-in problem keeps its command under Advanced", async ({ page }) => {
  await serveTracing(page, {
    traces: { status: "auth_required", source_backend: "mlflow" },
  });
  await open(page);
  const story = page.locator(".trace-story");
  await expect(story).toContainText("Sign in to see your traces");
  await expect(story.locator("code")).toBeHidden();
  await story.getByText("Advanced").click();
  await expect(story.locator("code")).toContainText("keel tracing auth init");
  await expect(
    story.getByRole("button", { name: "Check again" }),
  ).toBeVisible();
});
