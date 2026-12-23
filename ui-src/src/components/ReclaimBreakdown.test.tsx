import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import {
  approvalCommands,
  ReclaimBreakdown,
  reclaimSummary,
} from "./ReclaimBreakdown";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});

afterEach(cleanup);

const report = {
  truncated: true,
  scan: { mode: "bounded" },
  approval_reclaimable_bytes: 3 * 1024 * 1024,
  build_outputs: [
    {
      path: "/w/web/node_modules",
      tier: "protected",
      status: "active",
      size_coverage: "timed_out",
      bytes: 4096,
    },
    {
      path: "/w/app/target",
      tier: "tier1",
      status: "idle",
      size_coverage: "complete",
      bytes: 1024 * 1024,
    },
  ],
  worktree_buckets: {
    merged_clean: [{ path: "/w/a", bytes: 2 * 1024 * 1024 }],
    unmerged_clean: [],
    dirty_or_active: [{ path: "/w/b", bytes: 10, reasons: ["dirty"] }],
    prunable: [],
  },
};

it("summarizes buckets, idle builds, and truncation from a cleanup report", () => {
  const summary = reclaimSummary(report)!;
  expect(summary.truncated).toBe(true);
  expect(summary.idleBuilds).toHaveLength(1);
  expect(summary.buckets.map((b) => [b.key, b.count, b.bytes])).toEqual([
    ["merged_clean", 1, 2 * 1024 * 1024],
    ["unmerged_clean", 0, 0],
    ["dirty_or_active", 1, 10],
    ["prunable", 0, 0],
  ]);
  expect(approvalCommands(summary)).toEqual([
    "keel cleanup --apply --tier safe --approve-build-outputs",
    "keel cleanup --apply --tier safe --approve-merged-worktrees",
    "keel cleanup --full --dry-run",
  ]);
});

it("stays hidden for reports without the generic reclaim fields", () => {
  expect(reclaimSummary(null)).toBeNull();
  expect(reclaimSummary({ candidates: [] })).toBeNull();
  const { container } = render(
    <ReclaimBreakdown report={{ candidates: [] }} />,
  );
  expect(container.innerHTML).toBe("");
});

it("renders the truncation notice and every worktree bucket", () => {
  render(<ReclaimBreakdown report={report} />);
  expect(screen.getByText(/totals are partial/)).toBeTruthy();
  expect(screen.getByText(/Merged & clean · 1 ·/)).toBeTruthy();
  expect(screen.getByText(/Dirty or active · 1 ·/)).toBeTruthy();
  expect(
    screen.getByText("Show approval commands (run on the host)"),
  ).toBeTruthy();
});

it("lists build outputs largest first with size and activity", () => {
  render(<ReclaimBreakdown report={report} />);
  const review = screen.getByText("Review 2 build outputs").closest("details")!;
  expect(
    [...review.querySelectorAll("dl > div")].map((row) => row.textContent),
  ).toEqual([
    "/w/app/target1.0 MiB · Idle",
    "/w/web/node_modulesAt least 4,096 B · In use",
  ]);
  expect(review.querySelector("button")).toBeNull();
});

it("caps the build output list and says how many are hidden", () => {
  const build_outputs = Array.from({ length: 15 }, (_, i) => ({
    ...report.build_outputs[1],
    path: `/w/${i}/target`,
  }));
  render(<ReclaimBreakdown report={{ ...report, build_outputs }} />);
  expect(screen.getByText(/^3 more in/)).toBeTruthy();
});
