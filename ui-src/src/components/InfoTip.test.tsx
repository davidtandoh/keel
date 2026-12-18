import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import { InfoTip } from "./kit";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});

afterEach(cleanup);
afterAll(() => vi.unstubAllGlobals());

describe("InfoTip", () => {
  it("toggles accessible popover on click and dismisses with Escape and outside click", async () => {
    const user = userEvent.setup();
    const { container } = render(
      <div>
        <InfoTip
          label="L0 budget"
          text="Instruction files load into every session (200-line budget)."
        />
        <button type="button">Outside target</button>
      </div>,
    );

    const trigger = screen.getByRole("button", { name: "L0 budget" });
    expect(trigger.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("note")).toBeNull();
    expect(container.querySelector("[style]")).toBeNull();

    await user.click(trigger);
    expect(trigger.getAttribute("aria-expanded")).toBe("true");
    const pop = screen.getByRole("note", { name: "L0 budget" });
    expect(pop.textContent).toContain("200-line budget");
    expect(container.querySelector("[style]")).toBeNull();

    // Escape closes popover and restores focus to trigger
    await user.keyboard("{Escape}");
    expect(trigger.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("note")).toBeNull();
    expect(document.activeElement).toBe(trigger);

    // Re-open and close on outside click
    await user.click(trigger);
    expect(screen.getByRole("note", { name: "L0 budget" })).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Outside target" }));
    expect(trigger.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("note")).toBeNull();

    // Re-open and close when keyboard focus moves away via Tab; Escape elsewhere does not hijack focus
    await user.click(trigger);
    expect(trigger.getAttribute("aria-expanded")).toBe("true");
    await user.tab();
    expect(document.activeElement).toBe(
      screen.getByRole("button", { name: "Outside target" }),
    );
    expect(trigger.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("note")).toBeNull();
    await user.keyboard("{Escape}");
    expect(document.activeElement).toBe(
      screen.getByRole("button", { name: "Outside target" }),
    );
  });
});
