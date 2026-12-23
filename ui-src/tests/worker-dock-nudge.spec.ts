// Issue 223 in a real browser: nudge delivery receipts wired to the server
// receipt schema, and keyboard-accessible collapsed work summaries in the
// Worker Dock, in both themes with reduced motion.
import { expect, test, type Page } from "@playwright/test";
import { WORKERS, phase2 } from "./fixtures/phase2";
import { serve } from "./fixtures/wave2-e";

const at = (second: number) =>
  new Date(Date.UTC(2026, 11, 18, 12, 0, second)).toISOString();

const ACTIVITY = {
  state: "working",
  events: [
    {
      kind: "user",
      label: "user",
      preview: "Fix the parser",
      timestamp: at(0),
    },
    { kind: "tool", label: "shell", preview: "cargo test", timestamp: at(2) },
    {
      kind: "thought",
      label: "thought",
      preview: "Check the lexer",
      timestamp: at(30),
    },
    { kind: "tool", label: "shell", preview: "cargo fmt", timestamp: at(62) },
    {
      kind: "output",
      label: "output",
      preview: "Parser fixed.",
      timestamp: at(70),
    },
    {
      kind: "tool",
      label: "shell",
      preview: "cargo clippy",
      timestamp: at(71),
      status: "failed",
    },
  ],
};

async function openDock(page: Page, theme: string) {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.addInitScript((value) => {
    localStorage.setItem("keel.theme", value);
    localStorage.setItem("keel.dock.view", "Activity");
  }, theme);
  await serve(page, {
    ...phase2,
    "auth/session": {
      interactive: true,
      mode: "local_interactive",
      csrf_token: "test-token",
      nudge_hosts: ["builder"],
    },
    "workers/activity": ACTIVITY,
  });
  await page.addInitScript(
    (pins) => localStorage.setItem("keel.pins", pins),
    JSON.stringify(WORKERS.filter((worker) => worker.pid === 103)),
  );
  await page.goto("/#dock");
  return page.getByRole("complementary", { name: /Watching 1 agent/ });
}

for (const theme of ["dark", "light"]) {
  test(`nudge receipts follow the server receipt (${theme})`, async ({
    page,
  }) => {
    const dock = await openDock(page, theme);
    const receipts = [
      { status: "failed", evidence: "none", reason: "the host is unreachable" },
      {
        status: "unknown",
        evidence: "none",
        reason: "timed out waiting for the session",
      },
      { status: "sent", evidence: "write_only" },
    ];
    const bodies: Record<string, unknown>[] = [];
    await page.route("**/api/workers/*/nudge", (route) => {
      bodies.push(route.request().postDataJSON());
      const receipt =
        receipts[Math.min(bodies.length - 1, receipts.length - 1)];
      return route.fulfill({
        json: {
          message_id: `nudge-${bodies.length}`,
          worker_id: "builder:103",
          host: "builder",
          backend: "tmux",
          transport: "ssh",
          sent_utc: at(80),
          confirmed_utc: null,
          ...receipt,
        },
      });
    });
    await dock.getByRole("button", { name: "Nudge" }).click();
    const form = dock.getByRole("form", { name: /Nudge/ });
    await form
      .getByRole("textbox", { name: "Nudge message" })
      .fill("Rebase first");
    await form.getByRole("button", { name: "Send" }).click();
    const status = dock
      .getByRole("group", { name: "Nudge receipt" })
      .getByRole("status");
    await expect(status).toContainText("Not delivered");
    await expect(status.locator("svg[data-shape='square-bad']")).toHaveCount(1);
    await status.getByRole("button", { name: "Retry" }).click();
    await expect(status).toContainText("Outcome unknown");
    await status.getByRole("button", { name: "Check again" }).click();
    await expect(status).toHaveText("Sent · confirming on next check");
    expect(bodies.map((body) => body.text)).toEqual([
      "Rebase first",
      "Rebase first",
      "Rebase first",
    ]);
    // A failed receipt retries as a new nudge; checking an unknown one reuses its id.
    expect(bodies[1].client_message_id).not.toBe(bodies[0].client_message_id);
    expect(bodies[2].client_message_id).toBe(bodies[1].client_message_id);
    await expect(status).toHaveCSS("box-shadow", "none");
    const size = await status.evaluate((node) =>
      parseFloat(getComputedStyle(node).fontSize),
    );
    expect(size).toBeGreaterThanOrEqual(12);
  });

  test(`work summaries collapse and open from the keyboard (${theme})`, async ({
    page,
  }) => {
    const dock = await openDock(page, theme);
    const work = dock.locator("details.work-summary");
    await expect(work).toHaveCount(2);
    const first = work.first();
    const line = first.locator("summary");
    await expect(line).toHaveText("›3 events · Worked for 1m 00s");
    await expect(first).not.toHaveAttribute("open", "");
    await expect(dock.getByText("cargo fmt")).toHaveCount(0);
    // A failed tool result names the failure on its collapsed summary line.
    const failed = work.nth(1).locator("summary");
    await expect(failed).toContainText("error");
    await expect(failed.locator("svg[data-shape='square-bad']")).toHaveCount(1);
    // Native details: Enter opens, Space closes, with a visible focus ring.
    await page.keyboard.press("Shift");
    await line.focus();
    await expect(line).toHaveCSS("outline-style", "solid");
    await page.keyboard.press("Enter");
    await expect(first).toHaveAttribute("open", "");
    await expect(dock.getByText("cargo fmt")).toBeVisible();
    await page.keyboard.press("Space");
    await expect(first).not.toHaveAttribute("open", "");
    const size = await line.evaluate((node) =>
      parseFloat(getComputedStyle(node).fontSize),
    );
    expect(size).toBeGreaterThanOrEqual(12);
    await expect(first).toHaveCSS("box-shadow", "none");
    // Preserve the shared detail filters: matching events are unfolded.
    await dock.getByRole("button", { name: "Conversation" }).click();
    await expect(work).toHaveCount(0);
    await expect(dock.getByText("Parser fixed.")).toBeVisible();
    await dock.getByRole("button", { name: "Tools" }).click();
    await expect(work).toHaveCount(0);
    await expect(dock.getByText("cargo fmt")).toBeVisible();
    await expect(dock.getByText("Parser fixed.")).toHaveCount(0);
  });
}
