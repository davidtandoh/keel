import { describe, expect, it, vi } from "vitest";

// The decision matcher lives beside UI modules that read matchMedia on load.
vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
import type { Worker } from "../model";
import type { Api } from "../console/model";
import {
  attentionLanes,
  decisionRank,
  elapsedSeconds,
  laneSummary,
  machinesByUrgency,
  type Lane,
} from "./attentionLanes";

const worker = (over: Partial<Worker> & { pid: number }): Worker => ({
  host: "host-a",
  harness: "codex",
  state: "running",
  ...over,
});

// Twelve workers on three machines; three wait on a decision.
const FLEET: Worker[] = [
  worker({ host: "host-c", pid: 1, lifecycle: "working", elapsed: "10:00" }),
  worker({ host: "host-a", pid: 2, lifecycle: "needs_captain" }),
  worker({ host: "host-b", pid: 3, lifecycle: "working", elapsed: "02:00" }),
  worker({ host: "host-a", pid: 4, lifecycle: "stopped", elapsed: "50:00" }),
  worker({ host: "host-b", pid: 5, lifecycle: "needs_captain" }),
  worker({ host: "host-c", pid: 6, lifecycle: "recovering" }),
  worker({ host: "host-c", pid: 7, lifecycle: "unknown" }),
  worker({ host: "host-a", pid: 8, state: "blocked" }),
  worker({ host: "host-b", pid: 9, lifecycle: "waiting", elapsed: "1:00:00" }),
  worker({ host: "host-c", pid: 10, lifecycle: "needs_captain" }),
  worker({ host: "host-a", pid: 11, lifecycle: "stopping", elapsed: "05:00" }),
  worker({ host: "host-b", pid: 12, lifecycle: "starting", elapsed: "00:05" }),
];
const DECISIONS: Api[] = [
  // p1, asked later: after the older p1.
  {
    id: "d-late",
    severity: "warning",
    priority: "p1",
    asked_utc: "2026-12-20T10:00:00Z",
    worker_ref: { host: "host-a", worker_id: "host-a:2" },
  },
  // No explicit priority: urgent maps to p0.
  { id: "d-urgent", severity: "urgent", worker_id: "host-c:10" },
  {
    id: "d-early",
    severity: "warning",
    priority: "p1",
    asked_utc: "2026-12-20T09:00:00Z",
    action_params: { host: "host-b", pid: 5 },
  },
];

const keys = (lane: Lane) => lane.items.map((item) => item.key);
const lane = (lanes: Lane[], id: string) =>
  lanes.find((entry) => entry.id === id)!;

describe("attentionLanes", () => {
  it("puts every Needs you worker first, p0 before p1, oldest question first", () => {
    const lanes = attentionLanes(FLEET, { decisions: DECISIONS });
    expect(lanes.map((entry) => entry.title)).toEqual([
      "Needs you",
      "Needs a look",
      "Working",
      "Idle & done",
    ]);
    expect(keys(lane(lanes, "needs-you"))).toEqual([
      "host-c:10",
      "host-b:5",
      "host-a:2",
    ]);
    const flat = lanes.flatMap(keys);
    expect(flat.slice(0, 3)).toEqual(keys(lanes[0]));
    expect(flat).toHaveLength(12);
  });

  it("orders Needs a look, Working and Idle & done", () => {
    const lanes = attentionLanes(FLEET, {
      decisions: DECISIONS,
      unavailable: ["host-d"],
    });
    expect(keys(lane(lanes, "needs-look"))).toEqual([
      "host-a:8",
      "machine:host-d",
      "host-c:7",
      "host-c:6",
    ]);
    expect(keys(lane(lanes, "working"))).toEqual([
      "host-b:12",
      "host-b:3",
      "host-c:1",
      "host-b:9",
    ]);
    expect(keys(lane(lanes, "idle"))).toEqual(["host-a:11", "host-a:4"]);
  });

  it("matches decisions by worker_ref and pulls a matched worker into Needs you", () => {
    const busy = worker({ host: "host-b", pid: 40, lifecycle: "working" });
    const [needsYou, , working] = attentionLanes([busy], {
      decisions: [{ id: "q", worker_ref: { host: "host-b", worker_id: "40" } }],
    });
    expect(keys(needsYou)).toEqual(["host-b:40"]);
    expect(working.items).toEqual([]);
    // A reference to the same pid on another machine does not match.
    const [other] = attentionLanes([busy], {
      decisions: [{ id: "q", worker_ref: { host: "host-c", worker_id: "40" } }],
    });
    expect(other.items).toEqual([]);
  });

  it("is stable across refreshes whatever order the probe returns", () => {
    const evidence = { decisions: DECISIONS, unavailable: ["host-d"] };
    const first = attentionLanes(FLEET, evidence).flatMap(keys);
    for (const order of [
      [...FLEET].reverse(),
      [...FLEET.slice(6), ...FLEET.slice(0, 6)],
    ])
      expect(attentionLanes(order, evidence).flatMap(keys)).toEqual(first);
  });

  it("returns four empty lanes for an empty roster", () => {
    const lanes = attentionLanes([]);
    expect(lanes.map((entry) => entry.items.length)).toEqual([0, 0, 0, 0]);
    expect(laneSummary(lanes)).toBe(
      "0 need you · 0 need a look · 0 working · 0 idle",
    );
  });

  it("summarises lanes in order and the counts add up", () => {
    const lanes = attentionLanes(FLEET, {
      decisions: DECISIONS,
      unavailable: ["host-d"],
    });
    expect(laneSummary(lanes)).toBe(
      "3 need you · 4 need a look · 4 working · 2 idle",
    );
    const single = attentionLanes([worker({ pid: 1, state: "blocked" })]);
    expect(laneSummary(single)).toBe(
      "0 need you · 1 needs a look · 0 working · 0 idle",
    );
  });
});

describe("machinesByUrgency", () => {
  it("orders machines by their most urgent row, not by name", () => {
    const lanes = attentionLanes(FLEET, {
      decisions: DECISIONS,
      unavailable: ["host-d"],
    });
    const machines = machinesByUrgency(lanes);
    expect(machines.map((m) => m.host)).toEqual([
      "host-c",
      "host-b",
      "host-a",
      "host-d",
    ]);
    expect(machines.map((m) => m.needsYou)).toEqual([1, 1, 1, 0]);
    // Rows inside a machine keep lane order.
    expect(machines[0].items.map((item) => item.key)).toEqual([
      "host-c:10",
      "host-c:7",
      "host-c:6",
      "host-c:1",
    ]);
    expect(machines[3]).toMatchObject({ unscanned: true, items: [] });
  });
});

describe("ranking helpers", () => {
  it("maps priority, then severity, to a rank", () => {
    expect(decisionRank({ priority: "p0" })).toBe(0);
    expect(decisionRank({ priority: "p3", severity: "urgent" })).toBe(3);
    expect(decisionRank({ severity: "urgent" })).toBe(0);
    expect(decisionRank({ severity: "warning" })).toBe(1);
    expect(decisionRank({ severity: "info" })).toBe(3);
    expect(decisionRank({ priority: "p9" })).toBe(1);
    expect(decisionRank(null)).toBe(1);
  });

  it("reads ps elapsed times and short unit forms", () => {
    expect(elapsedSeconds("00:05")).toBe(5);
    expect(elapsedSeconds("1:02:03")).toBe(3723);
    expect(elapsedSeconds("2-00:00:01")).toBe(172801);
    expect(elapsedSeconds("40m")).toBe(2400);
    expect(elapsedSeconds("")).toBe(Infinity);
    expect(elapsedSeconds(undefined)).toBe(Infinity);
    expect(elapsedSeconds("soon")).toBe(Infinity);
  });
});
