import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.hoisted(() => {
  if (!window.matchMedia) {
    window.matchMedia = () =>
      ({
        matches: false,
        media: "",
        onchange: null,
        addListener: () => {},
        removeListener: () => {},
        addEventListener: () => {},
        removeEventListener: () => {},
        dispatchEvent: () => false,
      }) as MediaQueryList;
  }
});

import { PatchLoopsPanel } from "./PatchLoopsPanel";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("PatchLoopsPanel", () => {
  it("renders coverage honesty, task signals, and architecture_candidate hotspots", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        Response.json({
          schema: "keel.patch-loops.report.v1",
          coverage: {
            edits: "observed",
            checks: "observed",
            usage: "missing",
            hotspots: "observed",
          },
          totals: {
            iterating: 1,
            watch: 0,
            suspected_thrash: 1,
            unknown: 1,
          },
          tasks: [
            {
              task_id: "task-17",
              class: "suspected_thrash",
              points: 5,
              module: "src/parse",
              signals: [
                { id: "repeat_edit", count: 4, threshold: 4, points: 2 },
                { id: "repeat_failure", count: 3, threshold: 3, points: 3 },
                { id: "burn", count: null, points: 0, reason: "usage_missing" },
              ],
              intervention: { eligible: "ask", taken: "none" },
            },
          ],
          hotspots: [
            {
              path: "src/parse/date.rs",
              module: "src/parse",
              commits: 6,
              changed_lines: 180,
              architecture_candidate: true,
              looping_task_count: 2,
              hypotheses: [
                {
                  kind: "coupled_check",
                  label: "hypothesis",
                  count: 2,
                  detail: "check date_roundtrip failed in 2 tasks",
                },
              ],
            },
          ],
          hotspots_meta: {
            window_days: 7,
            skipped_bulk_commits: 1,
            coverage: "observed",
          },
        }),
      ),
    );

    render(<PatchLoopsPanel active />);

    expect(await screen.findByText("src/parse/date.rs")).toBeTruthy();
    expect(screen.getByText("Thrash: 1")).toBeTruthy();
    expect(screen.getByText("Unknown: 1")).toBeTruthy();
    expect(screen.getByText("usage: missing")).toBeTruthy();
    expect(screen.getByText("Suspected thrash")).toBeTruthy();
    expect(screen.getByText(/null \(usage_missing\)/)).toBeTruthy();
    expect(screen.getByText("Candidate · 2")).toBeTruthy();
    expect(screen.getByText(/coupled_check/)).toBeTruthy();
    expect(screen.getByText(/Set aside 1 bulk commit/)).toBeTruthy();
  });

  it("surfaces API errors cleanly without claiming tasks are healthy", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("boom", { status: 500 })),
    );

    render(<PatchLoopsPanel active />);
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.getByText(/Could not load \/api\/patch-loops/)).toBeTruthy();
  });
});
