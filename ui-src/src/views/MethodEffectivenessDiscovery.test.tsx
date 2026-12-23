import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.hoisted(() =>
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} })),
);
import { EffectivenessDiscoverySheet } from "./MethodEffectivenessDiscovery";

afterEach(cleanup);

describe("EffectivenessDiscoverySheet", () => {
  it("shows safe defaults when no local evidence is loaded", () => {
    render(<EffectivenessDiscoverySheet evidence={{}} />);
    expect(screen.getByText(/Attention default: off/)).toBeTruthy();
    expect(screen.getByText(/Min arm floor: 5/)).toBeTruthy();
    expect(screen.getByText(/No cohort data/)).toBeTruthy();
    expect(screen.getByText(/No snapshots/)).toBeTruthy();
  });

  it("hides headline rate when attention coverage is missing and shows abstention + advisory-only status", () => {
    render(
      <EffectivenessDiscoverySheet
        evidence={{
          effectiveness: {
            attention_tracking_default: "off",
            min_tasks_per_arm: 5,
            reports: [
              {
                recommendations_enabled: false,
                baseline: {
                  cohort_id: "wk-12",
                  tasks_total: 4,
                  verified_outcomes: 3,
                  total_rework: 1,
                  defect_rate: { numerator: 0, denominator: 4, rate: 0 },
                  verified_outcomes_per_human_hour: null,
                  headline_suppressed_reasons: ["missing_attention_coverage"],
                  attention_coverage: {
                    enabled: true,
                    tasks_covered: 3,
                    tasks_total: 4,
                  },
                },
              },
            ],
          },
          benchmark_discovery: {
            advisor_mode: "deterministic_no_ai",
            reports: [
              {
                window_id: "win-1",
                coverage: { state: "partial" },
                split_manifest: {
                  sealed_holdout_ids: ["t-9"],
                  retired_holdout_families: [{ family: "fam-old" }],
                },
                abstention: { reason: "partial_or_unavailable_coverage" },
              },
              {
                window_id: "win-2",
                coverage: { state: "complete" },
                split_manifest: {
                  sealed_holdout_ids: ["t-10"],
                  retired_holdout_families: [],
                },
                proposed_comparison: {
                  pattern_key: "narrow_verify",
                  jobs_started: 0,
                },
              },
            ],
          },
        }}
      />,
    );
    expect(
      screen.getByText(/Hidden \(Missing attention coverage\)/),
    ).toBeTruthy();
    expect(screen.getByText("Abstained")).toBeTruthy();
    expect(screen.getByText("Advisory only")).toBeTruthy();
    expect(screen.getByText(/Narrow verify \(jobs started: 0\)/)).toBeTruthy();
  });

  it("displays verified and rejected live advisor findings with budget envelopes", () => {
    render(
      <EffectivenessDiscoverySheet
        evidence={{
          benchmark_discovery: {
            advisor_mode: "live_advisor_validated",
            advisor_budget_enforced: true,
            reports: [
              {
                window_id: "live-ok",
                coverage: { state: "complete" },
                split_manifest: {
                  sealed_holdout_ids: ["t-9"],
                  retired_holdout_families: [],
                },
                advisor_validation: {
                  accepted: true,
                  rejected_reasons: [],
                  recomputed_affected_count: 4,
                },
                advisor_budget: {
                  provider: "openai",
                  max_tokens: 2048,
                  max_cost_microdollars: 50000,
                  observed_input_tokens: 200,
                  observed_output_tokens: 150,
                  observed_cost_microdollars: 3250,
                  budget_enforced: true,
                },
                proposed_comparison: {
                  pattern_key: "narrow_verify",
                  jobs_started: 0,
                },
              },
              {
                window_id: "live-bad",
                coverage: { state: "complete" },
                split_manifest: {
                  sealed_holdout_ids: ["t-10"],
                  retired_holdout_families: [],
                },
                advisor_validation: {
                  accepted: false,
                  rejected_reasons: ["inflated_or_mismatched_count"],
                  recomputed_affected_count: 4,
                },
                advisor_budget: {
                  provider: "anthropic",
                  max_tokens: 1024,
                  max_cost_microdollars: 25000,
                  estimated_max_cost_microdollars: 12000,
                  budget_enforced: true,
                },
              },
            ],
          },
        }}
      />,
    );
    expect(screen.getByText("Advisor verified")).toBeTruthy();
    expect(screen.getByText("Advisor rejected")).toBeTruthy();
    expect(screen.getByText(/Verified \(count: 4\)/)).toBeTruthy();
    expect(screen.getByText(/Rejected \(Count mismatch\)/)).toBeTruthy();
    expect(
      screen.getByText(/openai · \$0\.0033 \/ \$0\.0500 · 350 \/ 2048 tok/),
    ).toBeTruthy();
    expect(
      screen.getByText(/anthropic · est\. \$0\.0120 \/ \$0\.0250 · ≤ 1024 tok/),
    ).toBeTruthy();
  });
});
