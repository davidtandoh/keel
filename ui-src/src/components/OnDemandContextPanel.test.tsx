import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.hoisted(() => {
  if (typeof window.matchMedia === "function") return;
  const noop = () => {};
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    value: (media: string) => ({
      matches: false,
      media,
      onchange: null,
      addListener: noop,
      removeListener: noop,
      addEventListener: noop,
      removeEventListener: noop,
      dispatchEvent: () => false,
    }),
  });
});

import { OnDemandContextPanel } from "./OnDemandContextPanel";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const jsonResponse = (body: unknown, _ok = true, status = 200) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });

const SAMPLE = {
  schema: "keel.on-demand-context.summary.v1",
  status: "available",
  retrieval_contract: "spec56_pinned_snapshot_receipt_0o600",
  reports: [
    {
      trace_id: "demo-01",
      core_budget: {
        total_lines: 32,
        max_lines: 100,
        total_bytes: 1620,
        max_bytes: 12288,
        estimated_tokens: 405,
        passed: true,
        volatile_findings: 0,
      },
      prefix: {
        renderer_version: "keel.prefix.v1",
        prefix_bytes: 1200,
        variable_bytes: 600,
        cacheable_prefix_ratio: 0.667,
        prefix_digest: "deadbeef01234567",
        volatile_findings: 0,
      },
      retrieval: {
        answered: 3,
        abstained: 1,
        denied: 0,
        receipt_mode: "0o600",
      },
      context_report: {
        schema: "keel.context.report.v1",
        trace_id: "demo-01",
        cache_read_share: { value: 0.448 },
        repeated_reads: { numerator: 1 },
        large_outputs: { numerator: 1 },
        discovery_turns: { numerator: 1 },
        opportunities: ["1 repeated overlapping read(s) of unchanged content"],
      },
      evaluation: {
        verdict: "insufficient_evidence",
        proposal_eligible: false,
        tasks_observed: 2,
        min_tasks_required: 20,
      },
    },
  ],
  limitations: [
    "Token estimates use ceil(UTF-8 bytes / 4) and are labelled estimated.",
  ],
};

describe("OnDemandContextPanel", () => {
  it("renders budgets, prefix ratio, retrieval counts and honest eval status", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse(SAMPLE)),
    );
    render(<OnDemandContextPanel />);
    expect(
      await screen.findByText("32/100 lines · 1,620/12,288 B"),
    ).toBeTruthy();
    expect(screen.getByText("66.7% stable")).toBeTruthy();
    expect(screen.getByText("3 answered · 1 abstained")).toBeTruthy();
    expect(screen.getByText("insufficient_evidence")).toBeTruthy();
    expect(screen.getByText(/2\/20 tasks · proposal blocked/)).toBeTruthy();
    expect(screen.getByText(/Spec 56 · 0o600 receipts/)).toBeTruthy();
    expect(screen.getByText(/1 repeated overlapping read/)).toBeTruthy();
  });

  it("shows empty state when no evidence exists", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        jsonResponse({
          schema: "keel.on-demand-context.summary.v1",
          status: "no_data",
          reports: [],
          limitations: [],
        }),
      ),
    );
    render(<OnDemandContextPanel />);
    expect(await screen.findByText(/No evidence yet/)).toBeTruthy();
    expect(screen.getByText(/No on-demand context reports found/)).toBeTruthy();
  });

  it("surfaces fetch failures clearly and supports refresh", async () => {
    const user = userEvent.setup();
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(jsonResponse({ error: "unavailable" }, false, 503))
      .mockResolvedValueOnce(jsonResponse(SAMPLE));
    vi.stubGlobal("fetch", fetchMock);
    render(<OnDemandContextPanel />);
    expect((await screen.findByRole("alert")).textContent).toContain(
      "/api/on-demand-context",
    );
    await user.click(screen.getByRole("button", { name: "Refresh" }));
    expect(await screen.findByText("66.7% stable")).toBeTruthy();
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });
});
