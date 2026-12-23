// Type floor and type scale (uplift P1-1, kept through Phase 2): no visible
// text under 12px and at most six distinct font sizes, on every page, in
// both themes and widths, with Phase 2 surfaces on screen.
import { expect, test } from "@playwright/test";
import { evidence, schedules, serve } from "./fixtures/wave2-e";
import { phase2 } from "./fixtures/phase2";

const VIEWS = [
  "overview",
  "floor",
  "machines",
  "network",
  "workers",
  "flows",
  "method",
  "projects",
  "decisions",
  "security",
];
const SCALE = [12, 13, 14, 16, 20, 24];

for (const theme of ["dark", "light"])
  for (const width of [1440, 1000])
    test(`text stays on the scale and at least 12px (${theme}, ${width}px)`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 900 });
      await page.addInitScript((value) => {
        localStorage.setItem("keel.theme", value);
        // Phase 2: audit the machine group headers too.
        localStorage.setItem("keel.workers.group", "machine");
      }, theme);
      // Scheduled jobs draw the 1000-unit timeline, so its captions are
      // audited. Phase 2 states (glyphs, decision cards, connection cues,
      // group headers) are on screen as well.
      await serve(page, {
        ...phase2,
        shell: { ...(phase2.shell as Record<string, unknown>), schedules },
      });
      for (const view of VIEWS) {
        await page.goto(`/#/${view}`);
        await expect(page.locator(`section#${view}`)).toBeVisible();
        if (view === "machines")
          await expect(page.locator("svg.escapement")).toBeVisible();
        const audit = () =>
          page.evaluate(() => {
            const small: string[] = [];
            const sizes = new Set<number>();
            const walker = document.createTreeWalker(
              document.body,
              NodeFilter.SHOW_TEXT,
            );
            for (let node = walker.nextNode(); node; node = walker.nextNode()) {
              const parent = node.parentElement;
              if (!parent || !node.textContent?.trim()) continue;
              // The brand-mark lettering is logo art, exempt from the floor.
              if (parent.closest("svg.brand-mark, .sr-only, .xterm")) continue;
              const box = parent.getBoundingClientRect();
              const style = getComputedStyle(parent);
              if (
                !box.width ||
                !box.height ||
                style.visibility === "hidden" ||
                !parent.checkVisibility?.({ opacityProperty: true })
              )
                continue;
              const size = parseFloat(style.fontSize);
              const svg = parent.closest("svg");
              const scale = (svg as SVGGraphicsElement | null)?.getScreenCTM?.()
                ?.a;
              // Round away float noise only; anything under 12px fails.
              const rendered =
                Math.round((svg && scale ? size * scale : size) * 100) / 100;
              if (!svg) sizes.add(size);
              if (rendered < 12)
                small.push(
                  `${rendered.toFixed(1)}px ${parent.tagName.toLowerCase()}.${parent.className} "${node.textContent.trim().slice(0, 30)}"`,
                );
            }
            return { small, sizes: [...sizes].sort((a, b) => a - b) };
          });
        // Scaled SVG captions are measured once layout settles: under a
        // loaded runner a diagram can be read mid-resize. Text that stays
        // under 12px still fails.
        await expect
          .poll(async () => (await audit()).small, {
            message: `${view}: text under 12px`,
          })
          .toEqual([]);
        const { sizes } = await audit();
        expect(
          sizes.filter((size) => !SCALE.includes(size)),
          `${view}: sizes off the scale`,
        ).toEqual([]);
        expect(sizes.length, `${view}: no text audited`).toBeGreaterThan(0);
        expect(sizes.length).toBeLessThanOrEqual(6);
      }
    });
