import { expect, test, type Locator, type Page } from "@playwright/test";
import { floorEvidence, serveFloor } from "./fixtures/floor";

const open = async (page: Page, theme = "dark", evidence = floorEvidence()) => {
  await page.addInitScript(
    (value) => localStorage.setItem("keel.theme", value),
    theme,
  );
  await serveFloor(page, evidence);
  await page.goto("/#/floor");
  const floor = page.getByRole("region", { name: "Floor" });
  await expect(floor.getByRole("button", { name: /^station/ })).toBeVisible();
  return floor;
};

/** The WCAG contrast of an element's colour against its first solid backdrop. */
const contrast = (locator: Locator, property: "color" | "stroke" = "color") =>
  locator.evaluate((node, property) => {
    const context = document.createElement("canvas").getContext("2d")!;
    const rgba = (color: string) => {
      context.clearRect(0, 0, 1, 1);
      context.fillStyle = color;
      context.fillRect(0, 0, 1, 1);
      return context.getImageData(0, 0, 1, 1).data;
    };
    const light = (color: string) => {
      const [r, g, b] = [...rgba(color)].map((channel) => {
        const value = channel / 255;
        return value <= 0.04045
          ? value / 12.92
          : ((value + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    let back: Element | null = node;
    while (back && rgba(getComputedStyle(back).backgroundColor)[3] < 255)
      back = back.parentElement;
    const pair = [
      light(getComputedStyle(node)[property]),
      light(getComputedStyle(back ?? document.body).backgroundColor),
    ].sort((a, b) => b - a);
    return (pair[0] + 0.05) / (pair[1] + 0.05);
  }, property);

test("the flat map is the default and names each machine's state", async ({
  page,
}) => {
  const floor = await open(page);
  await expect(floor.locator("canvas")).toHaveCount(0);
  await expect(floor.getByRole("button", { name: "Map" })).toHaveAttribute(
    "aria-pressed",
    "true",
  );
  await expect(floor.getByRole("heading", { level: 2 })).toHaveText(
    "2 of 4 machines need attention",
  );
  for (const name of [
    "station, Healthy",
    "builder-1, Warning",
    "builder-2, Healthy",
    "travel, Offline",
  ])
    await expect(
      floor.getByRole("button", { name, exact: true }),
    ).toBeVisible();
});

test("secondary facts wait for hover, focus or selection", async ({ page }) => {
  const floor = await open(page);
  const card = floor.getByRole("button", { name: /^builder-1/ });
  const facts = floor.locator('[data-host="builder-1"] .fm-more');
  await expect(facts).toBeHidden();
  await card.hover();
  await expect(facts).toBeVisible();
  await expect(facts).toContainText("Load 6.40 / 8 cores");
  await page.mouse.move(400, 800);
  await expect(facts).toBeHidden();
  await floor.getByRole("button", { name: /^station/ }).focus();
  await page.keyboard.press("Tab");
  await expect(card).toBeFocused();
  await expect(facts).toBeVisible();
  await page.keyboard.press("Enter");
  await expect(page.locator("#drawer")).toContainText("builder-1");
  await expect(card).toHaveAttribute("aria-pressed", "true");
  // The drawer narrows the map, and the row still holds together.
  const tops = await floor
    .locator(".fm-row")
    .last()
    .locator(".fm-card")
    .evaluateAll((cards) => cards.map((c) => c.getBoundingClientRect().top));
  expect(new Set(tops.map(Math.round)).size).toBe(1);
  // "Fly into engine bay" needs the 3D stage.
  await expect(
    page.getByRole("button", { name: "Fly into engine bay" }),
  ).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(card).toHaveAttribute("aria-pressed", "false");
});

test("a wire opens its connection from the pointer and the keyboard", async ({
  page,
}) => {
  const floor = await open(page);
  const wire = floor.getByRole("button", {
    name: "Traces from builder-1 to station",
  });
  await expect(wire.locator("text")).toHaveCSS("opacity", "0");
  await wire.focus();
  await expect(wire.locator("text")).toHaveCSS("opacity", "1");
  await page.keyboard.press("Enter");
  await expect(page.locator("#drawer")).toContainText("builder-1");
  await page.keyboard.press("Escape");
  const spot = await wire.locator(".fm-line").evaluate((node) => {
    const path = node as SVGPathElement;
    const point = path.getPointAtLength(path.getTotalLength() * 0.3);
    const { x, y } = path.ownerSVGElement!.getBoundingClientRect();
    return { x: x + point.x, y: y + point.y };
  });
  await page.mouse.click(spot.x, spot.y);
  await expect(page.locator("#drawer")).toContainText("builder-1");
});

test("one Layers menu shows and hides each layer", async ({ page }) => {
  const floor = await open(page);
  const trigger = floor.getByRole("button", { name: "Layers" });
  const menu = floor.getByRole("group", { name: "Layers" });
  await expect(menu).toBeHidden();
  await trigger.click();
  await expect(trigger).toHaveAttribute("aria-expanded", "true");
  await expect(menu.getByRole("checkbox")).toHaveCount(5);
  const traces = floor.getByRole("button", { name: /^Traces from/ });
  await expect(traces).toHaveCount(2);
  await menu.getByRole("checkbox", { name: /Traces/ }).uncheck();
  await expect(traces).toHaveCount(0);
  await expect(floor.getByRole("button", { name: /Codex/ })).toHaveCount(0);
  await menu.getByRole("checkbox", { name: /AI provider limits/ }).check();
  await expect(floor.getByRole("button", { name: /Codex/ })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(menu).toBeHidden();
  await expect(trigger).toBeFocused();
  await trigger.click();
  await page.mouse.click(400, 800);
  await expect(menu).toBeHidden();
});

test("3D is one click away and the choice survives a reload", async ({
  page,
}) => {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const floor = await open(page);
  await floor.getByRole("button", { name: "3D", exact: true }).click();
  const stage = floor.getByRole("application", {
    name: "Interactive 3D fleet floor",
  });
  await expect(stage).toBeVisible();
  await floor.getByRole("button", { name: "Layers" }).click();
  const camera = floor.getByRole("checkbox", { name: /Isometric camera/ });
  await expect(camera).not.toBeChecked();
  await page.keyboard.press("Escape");
  await stage.focus();
  await page.keyboard.press("Space");
  await floor.getByRole("button", { name: "Layers" }).click();
  await expect(camera).toBeChecked();
  await floor
    .getByRole("button", { name: "Fly to builder-2, Healthy" })
    .click();
  await expect(
    floor.getByRole("button", { name: "Back to fleet" }),
  ).toBeVisible();
  await page.reload();
  await expect(stage).toBeVisible();
  await floor.getByRole("button", { name: "Map" }).click();
  await expect(floor.locator("canvas")).toHaveCount(0);
  await page.reload();
  await expect(floor.getByRole("button", { name: /^station/ })).toBeVisible();
  await expect(floor.locator("canvas")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("a single machine offers buttons and tucks commands away", async ({
  page,
}) => {
  const floor = await open(page, "dark", floorEvidence(true));
  await expect(floor.getByRole("heading", { level: 2 })).toHaveText(
    "This machine is healthy",
  );
  await floor.getByRole("button", { name: "Add a machine" }).click();
  const drawer = page.locator("#drawer");
  await expect(drawer.getByText("Done. Keel has a fleet file")).toBeVisible();
  for (const command of await drawer.locator("code").all())
    await expect(command).toBeHidden();
  await drawer.getByRole("button", { name: "Check machines" }).click();
  await expect(drawer.getByText("Updated.")).toBeVisible();
  await drawer.getByText("Show command").last().click();
  await expect(
    drawer.getByText("keel status --config fleet.yaml", { exact: true }),
  ).toBeVisible();
  await drawer.getByRole("button", { name: "Find a machine" }).click();
  await expect(page.getByRole("dialog")).toBeVisible();
});

for (const theme of ["dark", "light"])
  test(`${theme} map text, lines and 3D labels stay legible`, async ({
    page,
  }) => {
    const floor = await open(page, theme);
    await floor.getByRole("button", { name: "Layers" }).click();
    for (const layer of [/Private network/, /AI provider limits/])
      await floor.getByRole("checkbox", { name: layer }).check();
    const words = floor.locator(
      ".fm-name, .fm-status, .fm-net-label, .floor-verdict, .floor-tools button, .floor-menu .hint, .fm-providers .hint",
    );
    expect(await words.count()).toBeGreaterThan(12);
    for (const word of await words.all()) {
      expect(await contrast(word)).toBeGreaterThanOrEqual(4.5);
      expect(
        await word.evaluate((node) =>
          Number.parseFloat(getComputedStyle(node).fontSize),
        ),
      ).toBeGreaterThanOrEqual(12);
    }
    // Graphics need 3:1.
    for (const line of await floor.locator(".fm-line").all())
      expect(await contrast(line, "stroke")).toBeGreaterThanOrEqual(3);
    // The canvas draws its words with these palette colours.
    const probe = page.locator("body");
    for (const key of ["ink", "muted", "good", "warn", "bad"]) {
      await probe.evaluate((node, key) => {
        node.style.color = `var(--gl-${key})`;
        node.style.backgroundColor = "var(--gl-paper)";
      }, key);
      expect(await contrast(probe), key).toBeGreaterThanOrEqual(4.5);
    }
  });

test("reduced motion shows facts without movement", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  const floor = await open(page);
  await expect(floor.locator(".fm-more").first()).toHaveCSS(
    "transition-duration",
    "0s",
  );
  await floor.getByRole("button", { name: "3D", exact: true }).click();
  await expect(floor.getByRole("application")).toBeVisible();
});

test("a phone gets the map and the whole Layers menu", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const floor = await open(page);
  await expect(
    floor.getByRole("button", { name: /^station/ }),
  ).toBeInViewport();
  await floor.getByRole("button", { name: "Layers" }).click();
  const menu = floor.getByRole("group", { name: "Layers" });
  await expect(menu).toBeInViewport({ ratio: 1 });
  await page.keyboard.press("Escape");
  await floor.getByRole("button", { name: "3D", exact: true }).click();
  await expect(floor.getByRole("application")).toBeInViewport({ ratio: 0.9 });
  await expect(
    floor.getByRole("button", { name: "Fly to travel, Offline" }),
  ).toBeInViewport();
});
