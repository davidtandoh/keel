// Visual & UX uplift Phase 2 in a real browser: shape-coded glyphs, the
// structured decision card, one "Needs you" count, machine tints, grouping,
// connection cues and rail reveal motion.
import { expect, test, type Page } from "@playwright/test";
import { DECISIONS, WORKERS, phase2 } from "./fixtures/phase2";
import { serve } from "./fixtures/wave2-e";
import { floorEvidence, serveFloor } from "./fixtures/floor";
import { workerDetail } from "./fixtures/workers";
import { contrast } from "./fixtures/contrast";

const interactive = {
  ...phase2,
  "auth/session": {
    interactive: true,
    mode: "local_interactive",
    csrf_token: "test-token",
  },
  "actions/plan": {
    plan_id: "plan-1",
    action_id: "mcp.proposal_decide",
    summary: "Dismiss proposal p1",
    blast_radius: "Closes the proposal without changes.",
    expires_utc: "2026-12-18T13:00:00Z",
  },
};

const setTheme = (page: Page, theme: string) =>
  page.addInitScript(
    (value) => localStorage.setItem("keel.theme", value),
    theme,
  );

for (const theme of ["dark", "light"])
  test(`worker states read by shape, and Working is never green (${theme})`, async ({
    page,
  }) => {
    await setTheme(page, theme);
    await serve(page, phase2);
    await page.goto("/#/workers");
    const shapes: Record<string, string> = {};
    for (const [summary, word] of [
      ["Build the parser", "Working"],
      ["Waiting on tool output", "Waiting"],
      ["Asks about the migration", "Needs you"],
      ["Finished lint run", "Stopped"],
    ]) {
      const row = page.getByRole("row", { name: new RegExp(summary) });
      await expect(row).toHaveAccessibleName(new RegExp(word));
      expect((await row.innerText()).split(word)).toHaveLength(2);
      shapes[word] =
        (await row
          .locator(".worker-status .state-glyph")
          .getAttribute("data-shape")) ?? "";
    }
    expect(shapes).toEqual({
      Working: "arc",
      Waiting: "dashed-ring",
      "Needs you": "diamond",
      Stopped: "square",
    });
    const working = page
      .getByRole("row", { name: /Build the parser/ })
      .locator(".state-glyph");
    const [glyph, green] = await working.evaluate((node) => [
      getComputedStyle(node).color,
      getComputedStyle(node).getPropertyValue("--status-good"),
    ]);
    const probe = await page.evaluate((value) => {
      const el = document.createElement("i");
      el.style.color = value;
      document.body.append(el);
      const color = getComputedStyle(el).color;
      el.remove();
      return color;
    }, green.trim());
    expect(glyph).not.toBe(probe);
    // Greyscale screenshots still separate the states because shapes differ.
    // CSP forbids inline style tags; the CSSOM may still set a filter.
    await page.evaluate(() => {
      document.documentElement.style.filter = "grayscale(1)";
    });
    await expect(page.locator("html")).toHaveCSS("filter", "grayscale(1)");
    await expect(page.locator(".worker-status .state-glyph")).toHaveCount(5);
    expect(new Set(Object.values(shapes)).size).toBe(4);
  });

test("one Needs you count on the Overview banner, rail badge and rail footer", async ({
  page,
}) => {
  await serve(page, phase2);
  await page.goto("/#/overview");
  await expect(page.locator(".ov-head h1")).toHaveText("Needs you · 2");
  const rail = page.getByRole("complementary", { name: "Keel navigation" });
  await expect(rail.getByLabel("Needs you · 2")).toHaveText("2");
  await expect(rail.locator(".rail-state")).toHaveText("Needs you · 2");
  // Advisor findings are advice, outside the count.
  await expect(
    rail.getByRole("group", { name: "Advice, not blocking" }),
  ).toBeVisible();
});

for (const theme of ["dark", "light"])
  test(`decision card: two pills at most, readable options, A/B/C and Enter (${theme})`, async ({
    page,
  }) => {
    await setTheme(page, theme);
    const planned: unknown[] = [];
    await serve(page, interactive);
    await page.route("**/api/actions/plan", (route) => {
      planned.push(route.request().postDataJSON());
      return route.fulfill({ json: interactive["actions/plan"] });
    });
    await page.goto("/#/decisions");
    const card = page.getByRole("article", {
      name: DECISIONS.items[0].title,
    });
    await expect(card).toBeVisible();
    expect(await card.locator(".pill").count()).toBeLessThanOrEqual(2);
    await expect(card.locator(".decision-q")).toHaveCSS("font-size", "14px");
    await expect(card.locator(".decision-q")).toHaveCSS("font-weight", "600");
    for (const selector of [
      ".decision-option.is-checked .decision-option-label",
      ".decision-option:not(.is-checked) .decision-option-label",
      ".decision-option-detail",
    ])
      expect(
        await contrast(page, `article.decision-card ${selector}`),
        selector,
      ).toBeGreaterThanOrEqual(4.5);
    // Key hints appear only on focus.
    const hint = card.locator(".decision-key-hint").first();
    await card.getByRole("radio", { name: /^Approve/ }).focus();
    await expect(hint).toHaveCSS("opacity", "1");
    await page.keyboard.press("b");
    await expect(card.getByRole("radio", { name: /^Dismiss/ })).toHaveAttribute(
      "aria-checked",
      "true",
    );
    await page.keyboard.press("Enter");
    // Plan → Confirm: the answer opens a preview; nothing is confirmed yet.
    await expect(
      page.getByRole("button", { name: "Dismiss proposal" }),
    ).toBeVisible();
    expect(planned).toEqual([
      {
        action_id: "mcp.proposal_decide",
        params: { proposal_id: "p1", approve: false },
      },
    ]);
  });

test("the worker pane hides Nudge when the server cannot deliver one", async ({
  page,
}) => {
  await serve(page, interactive);
  await page.goto("/#/workers");
  await page.getByRole("row", { name: /Asks about the migration/ }).click();
  const dock = workerDetail(page);
  await expect(
    dock.getByRole("button", { name: /Take control/ }),
  ).toBeVisible();
  await expect(dock.getByRole("button", { name: "Nudge" })).toHaveCount(0);
});

test("the worker pane carries the worker's decision and connection cue", async ({
  page,
}) => {
  await serve(page, {
    ...interactive,
    "auth/session": {
      ...interactive["auth/session"],
      capabilities: { nudge: true },
    },
  });
  await page.goto("/#/workers");
  await page.getByRole("row", { name: /Asks about the migration/ }).click();
  const dock = workerDetail(page);
  const decision = dock.getByRole("region", {
    name: "Decision for this worker",
  });
  await expect(
    decision.getByRole("article", { name: DECISIONS.items[0].title }),
  ).toBeVisible();
  await expect(
    dock.getByRole("button", { name: /Take control/ }),
  ).toBeVisible();
  await expect(dock.getByRole("button", { name: "Nudge" })).toBeVisible();
  await expect(dock.locator(".pane-title .conn-cue")).toHaveText(/SSH polling/);
});

test("group by machine: tinted headers with counts, remembered, animated collapse", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await serve(page, phase2);
  await page.goto("/#/workers");
  await page.getByRole("combobox", { name: "Group" }).selectOption("machine");
  const builder = page.getByRole("rowgroup", { name: /builder/ });
  const head = builder.locator(".machine-group-head");
  await expect(head).toContainText("3 workers");
  await expect(head).toContainText("Needs you · 1");
  await expect(head).toContainText("SSH polling");
  await expect(
    page.getByRole("rowgroup", { name: /studio/ }).locator(".conn-cue"),
  ).toHaveCount(0);
  // The tint paints the visible header cell (not hidden under an opaque
  // card background), stays under 6% and keeps the text at 4.5:1.
  for (const theme of ["dark", "light"]) {
    await page.evaluate((value) => {
      document.documentElement.dataset.theme = value;
    }, theme);
    for (const selector of [
      ".machine-group-head > th.group-tinted",
      ".worker-row > td.group-tinted",
    ]) {
      await expect
        .poll(
          () =>
            page
              .locator(selector)
              .first()
              .evaluate((node) => {
                const paint = (el: Element) =>
                  getComputedStyle(el).backgroundColor;
                const card = document.createElement("i");
                card.style.background = "var(--card)";
                node.closest("table")!.append(card);
                const plain = paint(card);
                card.remove();
                return paint(node) !== plain && !paint(node).endsWith(" 0)");
              }),
          { message: `${theme} ${selector}` },
        )
        .toBe(true);
    }
    await expect
      .poll(() => contrast(page, ".machine-group-name"), { message: theme })
      .toBeGreaterThanOrEqual(4.5);
    await expect
      .poll(() => contrast(page, ".worker-row > td .worker-host-name"), {
        message: theme,
      })
      .toBeGreaterThanOrEqual(4.5);
  }
  await page.reload();
  await expect(page.getByRole("combobox", { name: "Group" })).toHaveValue(
    "machine",
  );
  const toggle = page
    .getByRole("rowgroup", { name: /builder/ })
    .getByRole("button", { name: /builder/ });
  await toggle.click();
  const row = page.getByRole("row", { name: /Finished lint run/ });
  // Mid-collapse the rows run a 180ms fade, then leave.
  await expect(row).toHaveCSS("animation-duration", "0.18s");
  await expect(row).toHaveCount(0);
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
});

test("selecting a machine on the Floor filters Workers with a clear chip", async ({
  page,
}) => {
  const evidence = floorEvidence();
  evidence.workers = {
    workers: [
      {
        id: "b1",
        pid: 7,
        host: "builder-1",
        harness: "codex",
        state: "running",
        lifecycle: "working",
        summary: "Remote build",
      },
      {
        id: "s1",
        pid: 8,
        host: "station",
        harness: "claude",
        state: "running",
        lifecycle: "working",
        summary: "Local edit",
      },
    ],
  };
  await serveFloor(page, evidence);
  await page.goto("/#/floor");
  const card = page.locator(".fm-card").filter({ hasText: "builder-1" });
  await expect(card).toHaveClass(/group-bar group-tinted/);
  await expect(card.locator(".conn-cue")).toHaveText(/SSH polling/);
  await expect(
    card.locator(".fm-status .glyph-layer:not(.is-out) .state-glyph"),
  ).toBeVisible();
  await expect(
    page
      .locator(".fm-card")
      .filter({ hasText: "station" })
      .locator(".conn-cue"),
  ).toHaveCount(0);
  for (const theme of ["dark", "light"]) {
    await page.evaluate((value) => {
      document.documentElement.dataset.theme = value;
    }, theme);
    // Buttons fade their background on a theme flip; read the settled value.
    await expect
      .poll(() => contrast(page, ".fm-card.group-tinted .fm-name"), {
        message: theme,
      })
      .toBeGreaterThanOrEqual(4.5);
  }
  // Keyboard focus on a card with a workers button still shows details.
  await page.keyboard.press("Tab");
  await card.focus();
  await expect(card).toBeFocused();
  await expect(
    page.locator(".fm-node").filter({ has: card }).locator(".fm-more"),
  ).toHaveCSS("opacity", "1");
  await page
    .getByRole("button", { name: "Show 1 worker on builder-1" })
    .click();
  await expect(page.locator("section#workers")).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Machine" })).toHaveValue(
    "builder-1",
  );
  await expect(page.getByRole("row", { name: /Local edit/ })).toHaveCount(0);
  await page.getByRole("combobox", { name: "Machine" }).selectOption("");
  await expect(page.getByRole("row", { name: /Local edit/ })).toBeVisible();
});

test("connection cues: same words on Machines, quiet, and reconnecting never shifts", async ({
  page,
}) => {
  const withMode = (mode: string) => ({
    ...phase2,
    shell: {
      ...(phase2.shell as Record<string, unknown>),
      hosts_meta: {
        ...((phase2.shell as { hosts_meta: Record<string, unknown> })
          .hosts_meta ?? {}),
        builder: {
          connection_kind: "ssh",
          connection_mode: mode,
          resources: {},
        },
      },
    },
  });
  await serve(page, withMode("live"));
  await page.goto("/#/machines");
  const cue = page
    .locator("#acct-title")
    .locator("xpath=ancestor::article")
    .locator("th .conn-cue");
  await expect(cue).toHaveText(/^Live/);
  await expect(cue).toHaveAttribute(
    "title",
    "Live updates from Keel's remote helper on this machine",
  );
  await expect(cue).toHaveCSS("font-size", "12px");
  const live = await cue.boundingBox();
  await page.unrouteAll();
  await serve(page, withMode("reconnecting"));
  await page.reload();
  await expect(cue).toHaveText(/^Reconnecting…/);
  const reconnecting = await cue.boundingBox();
  expect(reconnecting?.width).toBe(live?.width);
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("Show all views reveals with a 160ms fade and the footer never moves", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  // Advisor findings load only with the full rail; they must not move the
  // footer when they arrive.
  await serve(page, phase2);
  await page.addInitScript(() =>
    localStorage.setItem("keel.views.all", "core"),
  );
  await page.goto("/#/overview");
  const rail = page.getByRole("complementary", { name: "Keel navigation" });
  const foot = page.locator(".rail-foot");
  await expect(foot).toBeVisible();
  const before = await foot.boundingBox();
  await page.getByRole("button", { name: /Show all views/ }).click();
  const floor = page.locator(".rail-item.is-revealed").first();
  await expect(floor).toHaveCSS("animation-name", "keel-rail-reveal");
  await expect(floor).toHaveCSS("animation-duration", "0.16s");
  // Wait for the expanded evidence to settle: Advice is now populated.
  const advice = rail.getByRole("group", { name: "Advice, not blocking" });
  await expect(advice).toBeVisible();
  await expect(foot.getByRole("group", { name: /Advice/ })).toHaveCount(0);
  await page.waitForLoadState("networkidle");
  const after = await foot.boundingBox();
  expect(after?.y).toBe(before?.y);
  expect(after?.height).toBe(before?.height);
  // The reveal runs once; navigating while expanded never replays it.
  await expect(page.locator(".rail-item.is-revealed")).toHaveCount(0);
  await rail.getByRole("button", { name: /^Floor/ }).click();
  await rail.getByRole("button", { name: /^Workers/ }).click();
  await expect(page.locator(".rail-item.is-revealed")).toHaveCount(0);
});

test("attention lanes: urgent first, unscanned machine row, legible and flat in both themes", async ({
  page,
}) => {
  await serve(page, {
    ...phase2,
    workers: { workers: WORKERS, hosts_unavailable: ["spare"] },
  });
  await page.goto("/#/workers");
  const workers = page.locator("#workers");
  await expect(
    workers.getByText("1 needs you · 2 need a look · 2 working · 1 idle"),
  ).toBeVisible();
  await expect(workers.locator(".lane-head .lane-name")).toHaveText([
    "Needs you",
    "Needs a look",
    "Working",
    "Idle & done",
  ]);
  await expect(workers.locator("tr.worker-row, tr.scan-row")).toHaveText([
    /Asks about the migration/,
    /spare.*scan incomplete/,
    /Restarting after handback/,
    /Build the parser/,
    /Waiting on tool output/,
    /Finished lint run/,
  ]);
  for (const theme of ["dark", "light"]) {
    await page.evaluate((value) => {
      document.documentElement.dataset.theme = value;
    }, theme);
    for (const selector of [
      ".lane-head .lane-name",
      ".lane-head .lane-count",
      ".scan-row .worker-host-name",
      ".worker-identity",
      ".worker-summary",
      ".worker-age",
      ".worker-question",
      ".worker-status > span.warn",
      ".worker-host .conn-cue",
    ])
      await expect
        .poll(() => contrast(page, selector), {
          message: `${theme} ${selector}`,
        })
        .toBeGreaterThanOrEqual(4.5);

    for (const selector of [
      ".worker-row .group-swatch",
      ".scan-row .group-swatch",
      ".worker-status .state-glyph.warn",
      ".worker-status .state-glyph.info",
      ".worker-status .state-glyph.muted",
      ".scan-row .state-glyph",
    ]) {
      await expect
        .poll(() => contrast(page, selector), {
          message: theme + " " + selector,
        })
        .toBeGreaterThanOrEqual(3);
    }
  }
  // Flat: no shadows and no row motion inside the lanes.
  const styles = await workers
    .locator(".attention-lane tr")
    .evaluateAll((rows) =>
      rows.map((row) => {
        const style = getComputedStyle(row);
        return [style.boxShadow, style.animationName];
      }),
    );
  for (const [shadow, animation] of styles) {
    expect(shadow).toBe("none");
    expect(animation).toBe("none");
  }
  await page.getByRole("combobox", { name: "Group" }).selectOption("machine");
  await expect(workers.locator(".machine-group-name")).toHaveText([
    "builder",
    "spare",
    "studio",
  ]);
  await expect(page.getByRole("rowgroup", { name: /spare/ })).toContainText(
    "Unknown · scan incomplete",
  );
  for (const theme of ["dark", "light"]) {
    await page.evaluate((value) => {
      document.documentElement.dataset.theme = value;
    }, theme);
    await expect
      .poll(() => contrast(page, ".machine-group-needs.is-zero"), {
        message: theme,
      })
      .toBeGreaterThanOrEqual(4.5);
  }
});

test("compact rows keep identity, machine, age and the question below 720px", async ({
  page,
}) => {
  await serve(page, phase2);
  await page.goto("/#/workers");
  const row = page.getByRole("row", { name: /Asks about the migration/ });
  for (const width of [720, 719, 375]) {
    await page.setViewportSize({ width, height: 850 });
    await expect(row.locator(".worker-question")).toHaveText(
      "↳ " + DECISIONS.items[0].title,
    );
    await expect(row.locator(".worker-question")).toBeVisible();
    for (const selector of [
      ".worker-identity .brand-mark",
      ".worker-host .conn-mark",
      ".worker-host-name",
      ".worker-age",
    ])
      await expect(row.locator(selector)).toBeVisible();
    const identity = await row.locator(".worker-identity").boundingBox();
    const machine = await row.locator(".worker-host").boundingBox();
    expect(identity!.y === machine!.y).toBe(width < 720);
    expect(await row.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
      true,
    );
  }
  await row.press("Space");
  // Below 1100 px the detail replaces the list; the row stays selected.
  await expect(workerDetail(page)).toBeVisible();
  const selected = page.locator('.worker-row[data-worker-key="builder:103"]');
  await expect(selected).toBeHidden();
  await expect(selected).toHaveAttribute("aria-selected", "true");
});
