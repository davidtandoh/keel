import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import { DecisionQueue, decisionNextStep, decisionWhy } from "./inspectors";
import type { Console } from "./store";

// The stage motion clock reads the reduced-motion query at module load.
vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
afterAll(() => vi.unstubAllGlobals());
afterEach(cleanup);

const SYNC =
  "keel method sync --source . --harness claude --target-dir ~/.claude";

function mount(items: Record<string, unknown>[]) {
  const plan = vi.fn();
  const c = (list: Record<string, unknown>[]) =>
    ({
      e: { decisions: { items: list } },
      factory: "",
      plan,
      open: vi.fn(),
    }) as unknown as Console;
  const { rerender } = render(<DecisionQueue c={c(items)} />);
  return {
    plan,
    replace: (next: Record<string, unknown>[]) =>
      rerender(<DecisionQueue c={c(next)} />),
  };
}

/** Visible means not tucked inside a closed <details>. */
const visible = (node: Element) => {
  const details = node.closest("details");
  return !details || details.open;
};

describe("decisionNextStep", () => {
  it("names the method kit for a method sync command", () => {
    expect(decisionNextStep({ command_hint: SYNC })).toEqual({
      step: "Update the Claude instruction kit",
      command: SYNC,
    });
  });

  it("keeps a prose hint as the step and offers no command", () => {
    expect(
      decisionNextStep({ command_hint: "Open Settings and sign in again." }),
    ).toEqual({ step: "Open Settings and sign in again.", command: null });
  });

  it("falls back to a plain step for unknown commands and empty hints", () => {
    expect(
      decisionNextStep({ command_hint: "frobnicate --all", host: "builder" }),
    ).toEqual({
      step: "Run the suggested command on builder",
      command: "frobnicate --all",
    });
    expect(decisionNextStep({ source: "keel_job" }).step).toBe(
      "Open the job to see what it needs",
    );
    expect(decisionNextStep({}).step).toBe("Review this item");
  });
});

describe("decisionWhy", () => {
  it("rewrites an embedded command as a plain step and keeps the command", () => {
    expect(
      decisionWhy("Run `keel housekeep` on `node-1` to reclaim caches."),
    ).toEqual({
      text: "Clean up reclaimable files on node-1 to reclaim caches.",
      commands: ["keel housekeep"],
    });
  });

  it("replaces an unknown inline command without losing it", () => {
    expect(decisionWhy("Swap is high; use `keel frob --x` first.")).toEqual({
      text: "Swap is high; run the suggested command first.",
      commands: ["keel frob --x"],
    });
  });

  it("leaves prose and non-command code spans alone", () => {
    expect(decisionWhy("Host `node-1` is low on disk.")).toEqual({
      text: "Host node-1 is low on disk.",
      commands: [],
    });
    expect(decisionWhy(undefined)).toEqual({ text: "", commands: [] });
  });
});

describe("DecisionCard", () => {
  it("never shows a raw command in the explanation", () => {
    mount([
      {
        id: "host_swap:node-1",
        source: "keel_job",
        severity: "warning",
        host: "node-1",
        title: "node-1: cold swap",
        why: "Run `keel housekeep` on `node-1` to reclaim caches.",
        command_hint: "keel housekeep --host node-1 --tier safe --apply",
      },
    ]);
    const card = screen.getByRole("article");
    expect(card.querySelector(".decision-context")?.textContent).toBe(
      "Clean up reclaimable files on node-1 to reclaim caches.",
    );
    for (const node of within(card).queryAllByText(/keel housekeep/))
      expect(visible(node)).toBe(false);
  });

  it("does not hand an expanded command to a replacement card", async () => {
    const user = userEvent.setup();
    const job = (id: string) => ({
      id: `job:${id}`,
      source: "keel_job",
      severity: "warning",
      title: `Job ${id}`,
      command_hint: `keel jobs logs ${id}`,
    });
    const { replace } = mount([job("1")]);
    await user.click(screen.getByText("Show command"));
    expect(visible(screen.getByText("keel jobs logs 1"))).toBe(true);
    replace([job("2")]);
    expect(visible(screen.getByText("keel jobs logs 2"))).toBe(false);
    const copy = screen
      .getByRole("article")
      .querySelector("button[aria-label^='Copy']");
    expect(copy && visible(copy)).toBe(false);
  });

  it("shows a plain next step and hides the command behind Show command", () => {
    mount([
      {
        source: "keel_coordinator",
        severity: "warning",
        host: "local",
        title: "Claude method kit is out of date",
        why: "The installed kit is older than the source.",
        action_id: null,
        command_hint: SYNC,
      },
    ]);
    const card = screen.getByRole("article");
    expect(
      within(card).getByText("Update the Claude instruction kit"),
    ).toBeTruthy();
    const code = within(card).getByText(SYNC);
    expect(visible(code)).toBe(false);
    const copy = card.querySelector("button[aria-label^='Copy']");
    expect(copy && visible(copy)).toBe(false);
    expect(within(card).getByText("Show command").tagName).toBe("SUMMARY");
    // No button outside the disclosure asks the operator to copy anything.
    for (const button of within(card).queryAllByRole("button"))
      expect(visible(button) && /copy/i.test(button.textContent ?? "")).toBe(
        false,
      );
  });

  it("uses the guarded action as the primary button, with no bare command", async () => {
    const user = userEvent.setup();
    const { plan } = mount([
      {
        source: "keel_coordinator",
        severity: "urgent",
        host: "local",
        title: "Fleet config drifted",
        why: "Two hosts disagree.",
        action_id: "fleet.sync_preview",
        action_params: { host: "local" },
        command_hint: "keel fleet sync --config fleet.yaml",
      },
    ]);
    const card = screen.getByRole("article");
    const action = within(card).getByRole("button", {
      name: "Check fleet drift",
    });
    expect(action.className).toContain("primary");
    expect(within(card).queryByText("Next step")).toBeNull();
    expect(
      visible(within(card).getByText("keel fleet sync --config fleet.yaml")),
    ).toBe(false);
    await user.click(action);
    expect(plan).toHaveBeenCalledWith("fleet.sync_preview", { host: "local" });
  });

  it("gives every card either an action button or a plain next step", () => {
    mount([
      { source: "keel_account", severity: "warning", title: "a", host: "x" },
      {
        source: "keel_job",
        severity: "warning",
        title: "b",
        id: "job:1",
        command_hint: "keel jobs logs 1",
      },
      {
        source: "keel_account",
        severity: "warning",
        title: "c",
        action_id: "account.refresh_token",
      },
    ]);
    const cards = screen.getAllByRole("article");
    expect(cards).toHaveLength(3);
    for (const card of cards) {
      const primary = card.querySelector("button.primary");
      const step = card.querySelector(".decision-next");
      expect(Boolean(primary) || Boolean(step?.textContent)).toBe(true);
    }
    expect(
      within(screen.getByRole("article", { name: "b" })).getByText(
        "Read the job log",
      ),
    ).toBeTruthy();
  });
});
