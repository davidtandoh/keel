import { cleanup, render } from "@testing-library/react";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import { ChipGroup } from "./ChipGroup";
import { CheckDraw, LiveSpinner } from "./kit";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({
    matches: false,
    addEventListener() {},
  }));
});

afterEach(cleanup);
afterAll(() => vi.unstubAllGlobals());

describe("Motion craft primitives", () => {
  it("renders LiveSpinner and CheckDraw as decorative inline SVGs", () => {
    const { container } = render(
      <>
        <LiveSpinner size={14} />
        <CheckDraw size={14} />
      </>,
    );
    const spinner = container.querySelector("svg.keel-spinner");
    const check = container.querySelector("svg.keel-check");
    expect(spinner?.getAttribute("aria-hidden")).toBe("true");
    expect(check?.getAttribute("aria-hidden")).toBe("true");
    expect(spinner?.querySelector("path")).not.toBeNull();
    expect(check?.querySelector("path")).not.toBeNull();
  });

  it("renders ChipGroup with glide class and preserves button semantics", () => {
    const { getByRole, container } = render(
      <ChipGroup role="group" aria-label="Sample filter">
        <button type="button" aria-pressed="true">
          All
        </button>
        <button type="button" aria-pressed="false">
          Working
        </button>
      </ChipGroup>,
    );
    const group = getByRole("group", { name: "Sample filter" });
    expect(group.className).toContain("chips");
    expect(group.className).toContain("has-glide");
    expect(container.querySelectorAll("button")).toHaveLength(2);
  });
});
