import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

vi.hoisted(() => {
  if (typeof window !== "undefined" && !window.matchMedia) {
    Object.defineProperty(window, "matchMedia", {
      writable: true,
      value: (query: string) => ({
        matches: false,
        media: query,
        onchange: null,
        addListener: () => {},
        removeListener: () => {},
        addEventListener: () => {},
        removeEventListener: () => {},
        dispatchEvent: () => false,
      }),
    });
  }
});

import { MethodBenchmarks } from "./MethodBenchmarks";

const BASE_LIMITS = {
  quick: {
    max_tasks: 3,
    pairs_per_task: 1,
    deadline_seconds: 450,
    run_ceiling_microdollars: 7_500_000,
  },
};

const HOLD_VERDICT = {
  id: "demo-hold-quick",
  profile: "quick",
  rules_version: "spec55-v1",
  provenance: "demo_simulated",
  baseline: "model-current",
  challenger: "model-next",
  verdict: "hold",
  reason: "more_lost_than_won",
  headline: "Hold your current model",
  can_propose: false,
  valid_pairs: 3,
  informative_tasks: 3,
  timeouts: 0,
  cost_cap_stops: 0,
  refused_commands: 6,
  total_usd_list_price: 3.76,
  ceiling_usd: 7.5,
  cost_limit_mode: "enforced",
  plan_sha256: "a".repeat(64),
  arms: {
    baseline: {
      label: "model-current",
      passed: 3,
      planned: 3,
      median_seconds: 41,
      retries: 4,
      tokens: 4_564_000,
      cost_usd: 1.7,
    },
    challenger: {
      label: "model-next",
      passed: 2,
      planned: 3,
      median_seconds: 30,
      retries: 7,
      tokens: 6_780_000,
      cost_usd: 2.06,
    },
  },
  tasks: [
    {
      id: "t1",
      title: "Allow overhead in session ensure timeout",
      repo: "sample-api",
      source: "repo_history",
      baseline: "passed",
      challenger: "passed",
    },
    {
      id: "t2",
      title: "Skip refresh nudge in validation worktrees",
      repo: "sample-kit",
      source: "repo_history",
      baseline: "passed",
      challenger: "failed",
    },
    {
      id: "t3",
      title: "Run cache cleanup commands from home directory",
      repo: "sample-tools",
      source: "repo_history",
      baseline: "passed",
      challenger: "passed",
    },
  ],
  cli_command: "keel benchmark try model-next --against model-current --demo",
};

describe("MethodBenchmarks (Spec 55)", () => {
  it("renders the before state with challenger, baseline, limits, and Run benchmark", () => {
    const onPlan = vi.fn();
    render(
      <MethodBenchmarks
        data={{
          provenance: "demo_simulated",
          state: "before",
          rules_version: "spec55-v1",
          suite_id: "demo-quick",
          plan_sha256: "b".repeat(64),
          baseline: "model-current",
          challenger: "model-next",
          checked_tasks: HOLD_VERDICT.tasks,
          limits: BASE_LIMITS,
        }}
        interactive
        actionCatalog={new Set(["benchmark.prepare", "benchmark.run"])}
        multiHost
        onPlan={onPlan}
      />,
    );

    expect(screen.getByText("Demo · Simulated data")).toBeTruthy();
    expect(screen.getByText("Local host")).toBeTruthy();
    expect(screen.getByLabelText("Challenger model")).toBeTruthy();
    expect(screen.getByText("Run benchmark")).toBeTruthy();
    fireEvent.click(screen.getByText("Run benchmark"));
    expect(onPlan).toHaveBeenCalledWith(
      "benchmark.run",
      expect.objectContaining({ suite_id: "demo-quick" }),
    );
  });

  it("renders the running state with icon+word statuses and Cancel", () => {
    const onCancel = vi.fn();
    render(
      <MethodBenchmarks
        data={{
          provenance: "demo_simulated",
          state: "running",
          rules_version: "spec55-v1",
          baseline: "model-current",
          challenger: "model-next",
          active_job: { job_id: "demo-bench-01", elapsed_seconds: 56 },
          running_tasks: [
            {
              id: "t1",
              title: "Task one",
              repo: "sample-api",
              baseline: "working",
              challenger: "cost_limit",
            },
          ],
          limits: BASE_LIMITS,
        }}
        actionCatalog={null}
        onCancel={onCancel}
      />,
    );

    expect(screen.getByText("Working")).toBeTruthy();
    expect(screen.getByText("Cost limit")).toBeTruthy();
    fireEvent.click(screen.getByText("Cancel"));
    expect(onCancel).toHaveBeenCalledWith("demo-bench-01");
  });

  it("renders the after verdict without Propose retirement or ON vs OFF copy", () => {
    render(
      <MethodBenchmarks
        data={{
          provenance: "demo_simulated",
          state: "after",
          rules_version: "spec55-v1",
          baseline: "model-current",
          challenger: "model-next",
          latest: HOLD_VERDICT,
          history: [HOLD_VERDICT],
          limits: BASE_LIMITS,
        }}
        interactive
        actionCatalog={new Set(["benchmark.prepare"])}
      />,
    );

    const text = document.body.textContent ?? "";
    expect(screen.getByText("Hold your current model")).toBeTruthy();
    expect(screen.getByText("Run thorough check")).toBeTruthy();
    expect(screen.getByText("Details")).toBeTruthy();
    expect(text).not.toMatch(/propose retirement/i);
    expect(text).not.toMatch(/on vs off/i);
  });

  it("renders unknown cost and tokens explicitly instead of zero", () => {
    const unknownRun = {
      ...HOLD_VERDICT,
      id: "demo-unknown",
      verdict: "inconclusive",
      reason: "not_enough_evidence",
      headline: "Not enough evidence",
      total_usd_list_price: null,
      arms: {
        baseline: {
          label: "model-current",
          passed: 2,
          planned: 3,
          median_seconds: 66,
          retries: 2,
          tokens: null,
          cost_usd: null,
        },
        challenger: {
          label: "model-candidate-c",
          passed: 1,
          planned: 3,
          median_seconds: 84,
          retries: null,
          tokens: null,
          cost_usd: null,
        },
      },
    };
    render(
      <MethodBenchmarks
        data={{
          provenance: "demo_simulated",
          state: "after",
          latest: unknownRun,
          history: [unknownRun],
          limits: BASE_LIMITS,
        }}
        actionCatalog={null}
      />,
    );

    expect(screen.getAllByText("unknown").length).toBeGreaterThanOrEqual(3);
  });
});
