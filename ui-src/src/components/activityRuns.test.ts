// Folding a worker's activity into conversation cards and work runs (W3).
import { describe, expect, it } from "vitest";
import { foldActivity, runSummary, workedFor } from "./activityRuns";

const at = (seconds: number) =>
  new Date(Date.UTC(2026, 11, 20, 9, 0, seconds)).toISOString();

describe("foldActivity", () => {
  it("folds the work between two conversation events into one run", () => {
    const items = foldActivity([
      { kind: "user", preview: "Fix it", timestamp: at(0) },
      { kind: "tool", label: "Read", timestamp: at(1) },
      { kind: "thought", preview: "hmm", timestamp: at(30) },
      { kind: "status", label: "Running", timestamp: at(126) },
      { kind: "output", preview: "Done", timestamp: at(130) },
    ]);
    expect(items.map((item) => item.kind)).toEqual(["event", "run", "event"]);
    const run = items[1];
    if (run.kind !== "run") throw new Error("expected a run");
    expect(run.events).toHaveLength(3);
    expect(run.durationMs).toBe(125_000);
    expect(run.failed).toBe(false);
    expect(runSummary(run.events.length, run.durationMs)).toBe(
      "3 events · Worked for 2m 05s",
    );
  });

  it("returns nothing for an empty feed and leaves conversation unfolded", () => {
    expect(foldActivity([])).toEqual([]);
    const items = foldActivity([
      { kind: "user", preview: "a" },
      { kind: "output", preview: "b" },
    ]);
    expect(items.every((item) => item.kind === "event")).toBe(true);
  });

  it("says 1 event for a single-event run with no measurable span", () => {
    const [run] = foldActivity([{ kind: "tool", timestamp: at(5) }]);
    if (run.kind !== "run") throw new Error("expected a run");
    expect(run.durationMs).toBe(0);
    expect(runSummary(1, run.durationMs)).toBe("1 event · Worked for 0s");
  });

  it.each([
    ["missing", [{ kind: "tool", timestamp: at(0) }, { kind: "tool" }]],
    [
      "invalid",
      [
        { kind: "tool", timestamp: at(0) },
        { kind: "tool", timestamp: "not a time" },
      ],
    ],
    [
      "out of order",
      [
        { kind: "tool", timestamp: at(9) },
        { kind: "tool", timestamp: at(3) },
      ],
    ],
  ])("omits the duration when a timestamp is %s", (_, events) => {
    const [run] = foldActivity(events);
    if (run.kind !== "run") throw new Error("expected a run");
    expect(run.durationMs).toBeNull();
    expect(runSummary(run.events.length, run.durationMs)).toBe("2 events");
  });

  it("flags a run that contains an error", () => {
    const [, run] = foldActivity([
      { kind: "user", preview: "go" },
      { kind: "tool" },
      { kind: "error", preview: "exit 1" },
    ]);
    if (run.kind !== "run") throw new Error("expected a run");
    expect(run.failed).toBe(true);
  });

  it("keys a run by its first event so it stays open as events arrive", () => {
    const keyOf = (event: Record<string, unknown>) => String(event.id);
    const before = foldActivity([{ kind: "tool", id: "a" }], keyOf);
    const after = foldActivity(
      [
        { kind: "tool", id: "a" },
        { kind: "tool", id: "b" },
      ],
      keyOf,
    );
    expect(after[0].key).toBe(before[0].key);
  });
});

describe("workedFor", () => {
  it.each([
    [0, "0s"],
    [59_400, "59s"],
    [60_000, "1m 00s"],
    [3_599_000, "59m 59s"],
    [3_600_000, "1h 00m"],
    [-5, "0s"],
  ])("formats %d ms as %s", (ms, text) => {
    expect(workedFor(ms)).toBe(text);
  });
});
