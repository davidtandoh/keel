import type { ReactElement } from "react";
import { cleanup, render as draw, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ConsoleProvider, type Console } from "../console/store";
import { Proposals } from "./Proposals";

vi.hoisted(() =>
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
    addEventListener: () => {},
  })),
);

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const render = (view: ReactElement) =>
  draw(<ConsoleProvider value={{ e: {} } as Console}>{view}</ConsoleProvider>);

const empty = {
  checked_at: 10,
  mode: "shared" as const,
  partial: false,
  items: [],
};

it.each([
  ["stale", empty, /over a day old/],
  ["current", { ...empty, partial: true }, /Partial scan/],
  ["current", { ...empty, mode: "unavailable" }, /Verification unavailable/],
] as const)(
  "keeps empty totals unknown for %s %j",
  (state, snapshot, warning) => {
    render(<Proposals report={{ state, snapshot }} />);
    const status = screen.getByRole("status", {
      name: "Proposal verification",
    });
    expect(status.textContent).toMatch(warning);
    expect(status.textContent).toMatch(/totals unknown/i);
    expect(screen.queryByText("0")).toBeNull();
    expect(screen.queryByText(/No proposals/)).toBeNull();
  },
);

it("confirms zero for a complete current check", () => {
  render(<Proposals report={{ state: "current", snapshot: empty }} />);
  expect(screen.getAllByText("0")).toHaveLength(2);
  screen.getByText(/No proposals/);
});

it("warns before observed counts and retains local approval despite transfer failure", () => {
  render(
    <Proposals
      report={{
        state: "current",
        snapshot: {
          ...empty,
          mode: "unavailable",
          items: [
            {
              id: "kbp-20261213-1234abcd",
              decision: "approved",
              sync: "error",
            },
          ],
        },
      }}
    />,
  );
  const warning = screen.getByRole("status", { name: "Proposal verification" });
  expect(warning.textContent).toMatch(/Verification unavailable/);
  const count = screen.getByText("Observed approvals");
  expect(
    warning.compareDocumentPosition(count) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(count.nextElementSibling?.textContent).toBe("1");
  screen.getByText("Approved here");
  screen.getByText("Verification failed");
});
