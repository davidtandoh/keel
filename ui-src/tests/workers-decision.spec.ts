// Workers detail decision card (W4) in a real browser: a structured question
// answered in place from the keyboard, letters in the answer field kept out
// of option keys, honest receipts, the same card on Decisions, and contrast
// in both themes.
import { expect, test, type Page } from "@playwright/test";
import { contrast } from "./fixtures/contrast";
import { DECISIONS, WORKERS, phase2 } from "./fixtures/phase2";
import { serve } from "./fixtures/wave2-e";
import { workerDetail } from "./fixtures/workers";

/** A structured question for the asking worker, matched by `worker_ref`. */
const QUESTION = {
  id: "decision:migration",
  source: "keel_worker",
  severity: "warning",
  priority: "p0",
  host: "builder",
  title: "Run the migration on the shared database?",
  why: "Derived why line.",
  context: "The migration rewrites one table; the schema has two readers.",
  worker_ref: { host: "builder", worker_id: "builder:103" },
  allow_free_text: true,
  recommendation: { option_id: "staging" },
  options: [
    {
      id: "staging",
      label: "Staging first",
      detail: "Run it on staging, then report back",
      kind: "reply",
      reply_text: "Run it on staging first.",
    },
    {
      id: "go",
      label: "Run it now",
      kind: "reply",
      reply_text: "Run it now.",
    },
    {
      id: "preview",
      label: "Preview the sync",
      kind: "action",
      action_id: "fleet.sync_preview",
      action_params: { host: "builder" },
    },
  ],
  evidence: { derived_from: ["approval_request"], complete: true },
};

const ASKING = /Asks about the migration/;

async function open(page: Page, theme: string) {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.addInitScript(
    (value) => localStorage.setItem("keel.theme", value),
    theme,
  );
  await serve(page, {
    ...phase2,
    workers: { workers: WORKERS },
    decisions: { ...DECISIONS, items: [QUESTION] },
    "auth/session": {
      interactive: true,
      mode: "local_interactive",
      csrf_token: "test-token",
      capabilities: { nudge: true },
    },
    "workers/activity": { events: [] },
  });
  await page.goto("/#/workers");
  await page
    .getByRole("row", { name: ASKING })
    .locator(".worker-summary")
    .click();
  const card = workerDetail(page)
    .getByRole("region", { name: "Decision for this worker" })
    .getByRole("article");
  await expect(card).toBeVisible();
  return card;
}

for (const theme of ["dark", "light"]) {
  test(`the detail pane answers a structured question from the keyboard (${theme})`, async ({
    page,
  }) => {
    const card = await open(page, theme);
    await expect(card.locator(".pill").first()).toHaveText("Urgent");
    await expect(card.locator(".decision-context")).toHaveText(
      QUESTION.context,
    );
    const radios = card.getByRole("radio");
    await expect(radios).toHaveCount(3);
    await expect(card.getByText("Recommended", { exact: true })).toHaveCount(1);
    await expect(radios.first()).toHaveAttribute("aria-checked", "true");

    // A–F hints show while focus is in the card, not in the answer field.
    await radios.first().focus();
    const hint = card.locator(".decision-key-hint").first();
    await expect(hint).toHaveCSS("opacity", "1");
    await page.keyboard.press("c");
    await expect(radios.nth(2)).toHaveAttribute("aria-checked", "true");
    await expect(
      card.getByRole("button", { name: "Preview the sync" }),
    ).toBeVisible();
    await page.keyboard.press("b");
    await expect(radios.nth(1)).toHaveAttribute("aria-checked", "true");

    const bodies: Record<string, unknown>[] = [];
    await page.route("**/api/workers/*/nudge", (route) => {
      bodies.push(route.request().postDataJSON());
      return route.fulfill({
        json: { status: "sent", evidence: "write_only", message_id: "n-1" },
      });
    });
    const field = card.getByRole("textbox", { name: "Answer or details" });
    await field.focus();
    await expect(hint).toHaveCSS("opacity", "0");
    await page.keyboard.type("abc");
    // Letters in the field never moved the choice.
    await expect(radios.nth(1)).toHaveAttribute("aria-checked", "true");
    await field.fill("");

    // Enter on the selected reply option sends its reply text.
    await radios.nth(1).focus();
    await page.keyboard.press("Enter");
    const status = card.getByRole("status");
    await expect(status).toHaveText("Sent · confirming on next check");
    await expect(status).toHaveAttribute("aria-live", "polite");
    expect(bodies.map((body) => body.text)).toEqual(["Run it now."]);

    // The Decisions page shows the same card and the same answer.
    await page.goto("/#/decisions");
    const pageCard = page
      .getByRole("region", { name: "Decisions" })
      .getByRole("article", { name: QUESTION.title });
    await expect(pageCard.getByRole("radio")).toHaveCount(3);
    await expect(pageCard.locator(".pill").first()).toHaveText("Urgent");
    await expect(
      pageCard.getByRole("textbox", { name: "Answer or details" }),
    ).toBeVisible();
  });

  test(`the detail decision card is flat and legible (${theme})`, async ({
    page,
  }) => {
    const card = await open(page, theme);
    await card.getByRole("radio").first().focus();
    const within = (selector: string) =>
      `.worker-detail .dock-decision ${selector}`;
    for (const selector of [
      ".decision-q",
      ".decision-context",
      ".decision-option-label",
      ".decision-option-detail",
      ".decision-recommended",
      ".decision-key-hint",
      ".pill",
    ])
      expect(
        await contrast(page, within(selector)),
        selector,
      ).toBeGreaterThanOrEqual(4.5);
    const shadows = await page
      .locator(within(".decision-card, .decision-option, .decision-answer"))
      .evaluateAll((nodes) =>
        nodes.map((node) => getComputedStyle(node).boxShadow),
      );
    expect(shadows.every((shadow) => shadow === "none")).toBe(true);
    await expect(card).toHaveCSS("animation-name", "none");
  });
}
