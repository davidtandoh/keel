// K12 regression tests: explicit 0–100 percent vs 0–1 fraction unit contracts.
import { cleanup, render, screen, within } from "@testing-library/react";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import { ConsoleProvider, type Console } from "../console/store";
import { makeConsoleFixture } from "./consoleTestFixture";
import {
  ExperimentsSheet,
  formatFractionPercent,
  formatPercent,
  retroLedgerTotals,
  RetroLedgerSheet,
} from "./MethodEvidence";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});
afterAll(() => vi.unstubAllGlobals());

function makeConsole(): Console {
  return makeConsoleFixture({ hubOpeners: false });
}

describe("percentage and fraction formatting contracts (K12)", () => {
  it.each([
    [0, "0%"],
    [0.5, "1%"],
    [1, "1%"],
    [1.5, "2%"],
    [50, "50%"],
    [100, "100%"],
  ])(
    "formatPercent keeps 0–100 percent input %s as %s without rescaling",
    (input, expected) => {
      expect(formatPercent(input)).toBe(expected);
    },
  );

  it.each([null, undefined, Number.NaN, Number.POSITIVE_INFINITY, "50"])(
    "formatPercent returns em-dash for invalid input %s",
    (input) => {
      expect(formatPercent(input)).toBe("—");
    },
  );

  it.each([
    [0, "0%"],
    [0.5, "50%"],
    [1, "100%"],
    [1.5, "150%"],
    [50, "5000%"],
    [100, "10000%"],
  ])(
    "formatFractionPercent always multiplies 0–1 fraction input %s by 100 -> %s",
    (input, expected) => {
      expect(formatFractionPercent(input)).toBe(expected);
    },
  );

  it.each([null, undefined, Number.NaN, Number.POSITIVE_INFINITY, "0.5"])(
    "formatFractionPercent returns em-dash for invalid input %s",
    (input) => {
      expect(formatFractionPercent(input)).toBe("—");
    },
  );
});

describe("retroLedgerTotals percent contract (K12)", () => {
  it.each([0, 0.5, 1, 1.5, 50, 100])(
    "preserves explicit ratchet.code_guard_pct=%s verbatim",
    (value) => {
      expect(
        retroLedgerTotals({
          ratchet: { total_findings: 100, code_guard_pct: value },
          eval: { total_cases: 100 },
        }),
      ).toMatchObject({ total: 100, codeGuardPct: value });
    },
  );

  it("computes (code_guard / total) * 100 when code_guard_pct is omitted", () => {
    expect(
      retroLedgerTotals({
        ratchet: { total_findings: 100, tiers: { code_guard: 1 } },
      }),
    ).toEqual({ total: 100, tiers: [["code_guard", 1]], codeGuardPct: 1 });
    expect(retroLedgerTotals({ ratchet: { total_findings: 0 } })).toEqual({
      total: 0,
      tiers: [],
      codeGuardPct: null,
    });
  });
});

describe("RetroLedgerSheet rendered K12 regression coverage", () => {
  it.each([
    [0, "0%"],
    [0.5, "1%"],
    [1, "1%"],
    [1.5, "2%"],
    [50, "50%"],
    [100, "100%"],
  ])(
    "renders ratchet.code_guard_pct=%s as %s code guard (never rescaled)",
    (input, expectedPct) => {
      render(
        <RetroLedgerSheet
          retro={{
            ratchet: { total_findings: 100, code_guard_pct: input },
            eval: { total_cases: 100 },
          }}
        />,
      );
      const card = within(
        screen.getByRole("article", { name: "Retro ratchet & eval ledger" }),
      );
      expect(
        card.getByText(`100 findings · ${expectedPct} code guard`),
      ).toBeTruthy();
      if (input === 1) {
        expect(card.queryByText("100 findings · 100% code guard")).toBeNull();
      }
    },
  );

  it.each([
    [0, "0%"],
    [0.5, "1%"],
    [1, "1%"],
    [1.5, "2%"],
    [50, "50%"],
    [100, "100%"],
  ])(
    "renders eval.pass_rate_pct=%s as %s under the 0–100 percent contract",
    (input, expected) => {
      render(
        <RetroLedgerSheet
          retro={{
            ratchet: { total_findings: 100 },
            eval: { pass_rate_pct: input },
          }}
        />,
      );
      const card = within(
        screen.getByRole("article", { name: "Retro ratchet & eval ledger" }),
      );
      const row = card.getByText("pass rate pct").closest("div")!;
      expect(within(row).getByText(expected)).toBeTruthy();
    },
  );

  it.each([
    [0, "0%"],
    [0.5, "50%"],
    [1, "100%"],
  ])(
    "renders eval.pass_rate=%s as %s under the 0–1 fraction contract",
    (input, expected) => {
      render(
        <RetroLedgerSheet
          retro={{
            ratchet: { total_findings: 100 },
            eval: { pass_rate: input },
          }}
        />,
      );
      const card = within(
        screen.getByRole("article", { name: "Retro ratchet & eval ledger" }),
      );
      const row = card.getByText("pass rate").closest("div")!;
      expect(within(row).getByText(expected)).toBeTruthy();
    },
  );
});

describe("ExperimentsSheet fraction contract (K12)", () => {
  it("renders arm rates and pass_rate_delta on the 0–1 fraction scale", () => {
    const c = makeConsole();
    render(
      <ConsoleProvider value={c}>
        <ExperimentsSheet
          evidence={{
            experiments: [
              {
                id: "exp-half",
                title: "Half lift",
                arm_a: { label: "Off", planned: 2, accepted: 0, rate: 0 },
                arm_b: { label: "On", planned: 2, accepted: 1, rate: 0.5 },
                pass_rate_delta: 0.5,
              },
              {
                id: "exp-full",
                title: "Full pass",
                arm_a: { label: "Off", planned: 2, accepted: 0, rate: 0 },
                arm_b: { label: "On", planned: 2, accepted: 2, rate: 1 },
                pass_rate_delta: 1,
              },
            ],
          }}
        />
      </ConsoleProvider>,
    );
    expect(
      screen.getByRole("img", {
        name: "Paired comparison: Arm A Off 0/2 (0%) vs Arm B On 1/2 (50%)",
      }),
    ).toBeTruthy();
    expect(screen.getByText("Pass delta: +50 pts (ON vs OFF)")).toBeTruthy();
    expect(
      screen.getByRole("img", {
        name: "Paired comparison: Arm A Off 0/2 (0%) vs Arm B On 2/2 (100%)",
      }),
    ).toBeTruthy();
    expect(screen.getByText("Pass delta: +100 pts (ON vs OFF)")).toBeTruthy();
  });
});
