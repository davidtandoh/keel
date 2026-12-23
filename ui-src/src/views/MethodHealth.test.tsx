import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.hoisted(() =>
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} })),
);
import { healthReadings, MethodHealth } from "./MethodHealth";

afterEach(cleanup);

const slo = (budget_state: string, sample: string, violations?: number) => ({
  budget_state,
  sample_sufficiency: sample,
  recommended_autonomy: "L3",
  ...(violations == null ? {} : { tier_2: { violations } }),
});
const tones = (report: ReturnType<typeof slo>) =>
  healthReadings(report).map(({ tone }) => tone);

describe("Method health", () => {
  it("is green only with enough runs and no problem", () => {
    expect(tones(slo("intact", "sufficient", 0))).toEqual(["good", "good", ""]);
    expect(tones(slo("intact", "low", 0))).toEqual(["", "", ""]);
    expect(tones(slo("intact", "sufficient"))).toEqual(["good", "", ""]);
  });

  it("keeps a problem visible even when few runs back it", () => {
    expect(tones(slo("burning", "low", 1))).toEqual(["warn", "bad", ""]);
    expect(tones(slo("exhausted", "sufficient", 0))[0]).toBe("bad");
  });

  it("passes an unknown state through without a colour", () => {
    expect(healthReadings(slo("paused", "sufficient", 0))[0]).toMatchObject({
      tone: "",
      word: "paused",
    });
  });

  it("shows explicit unconfigured, loading, and unavailable states instead of hiding", async () => {
    const user = userEvent.setup();
    const { rerender } = render(<MethodHealth slo={null} />);
    const unconfiguredBtn = screen.getByRole("button", {
      name: "Health · Unconfigured",
    });
    await user.click(unconfiguredBtn);
    expect(
      screen.getByText(/No local SLO receipts or milestones are configured/),
    ).toBeTruthy();

    rerender(
      <MethodHealth slo={null} state={{ status: "loading" }} multiHost />,
    );
    expect(
      screen.getByRole("button", { name: "Health · Loading…" }),
    ).toBeTruthy();
    expect(screen.getByText("Local host")).toBeTruthy();

    rerender(
      <MethodHealth
        slo={null}
        state={{ status: "error", error: "HTTP 502 from /api/slo" }}
        multiHost
      />,
    );
    expect(
      screen.getByRole("button", { name: "Health · Unavailable" }),
    ).toBeTruthy();
    expect(screen.getByText("HTTP 502 from /api/slo")).toBeTruthy();
  });

  it("leads with the worst reading and keeps raw codes in tooltips", async () => {
    const user = userEvent.setup();
    render(<MethodHealth slo={slo("intact", "sufficient", 2)} />);
    const button = screen.getByRole("button", {
      name: "Health · 2 violations",
    });
    expect(screen.queryByText("Autonomy")).toBeNull();
    await user.click(button);
    expect(screen.getByText("Level 3")).toBeTruthy();
    expect(screen.queryByText(/SLO|Tier-2/)).toBeNull();
    expect(screen.getByTitle("Tier-2 safety: 2 violations")).toBeTruthy();
    await user.keyboard("{Escape}");
    expect(screen.queryByText("Autonomy")).toBeNull();
    expect(document.activeElement).toBe(button);
  });
});
