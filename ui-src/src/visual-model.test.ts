import { describe, expect, it } from "vitest";
import { workerState } from "./model";
describe("worker display state", () => {
  for (const current_action of [
    "Thinking",
    "Running checks",
    "Editing src/main.rs",
    "Reporting error",
  ]) {
    it(`keeps ${current_action} working at low CPU`, () => {
      expect(
        workerState({
          host: "node-1",
          pid: 1,
          harness: "codex",
          state: "idle",
          cpu_percent: 0.1,
          current_action,
        }),
      ).toBe("Working");
    });
  }
  it("distinguishes active output from stale idle output", () => {
    expect(
      workerState({
        host: "node-1",
        pid: 1,
        harness: "codex",
        state: "idle",
        cpu_percent: 0.1,
        current_action: "Producing output",
      }),
    ).toBe("Idle");
    expect(
      workerState({
        host: "node-1",
        pid: 1,
        harness: "codex",
        state: "idle",
        cpu_percent: 2.5,
        current_action: "Producing output",
      }),
    ).toBe("Working");
  });
  it("preserves human and blocked precedence", () => {
    for (const [state, expected] of [
      ["human_driving", "Human Driving"],
      ["blocked", "Blocked"],
    ])
      expect(
        workerState({
          host: "node-1",
          pid: 1,
          harness: "codex",
          state,
          current_action: "Running",
        }),
      ).toBe(expected);
  });
  it("does not infer activity from waiting or idle actions", () => {
    for (const current_action of ["Idle", "Waiting for user"])
      expect(
        workerState({
          host: "node-1",
          pid: 1,
          harness: "codex",
          state: "idle",
          current_action,
        }),
      ).toBe("Idle");
  });
});

import { loopStage } from "./visual-model";
describe("live diagram evidence", () => {
  it("locates a paused or quota-blocked loop at its resume stage", () => {
    expect(
      loopStage({
        phase: { kind: "paused", previous_phase: { kind: "building" } },
      }),
    ).toEqual({ stage: "build", blocked: true, completed: false });
    expect(
      loopStage({
        phase: {
          kind: "awaiting_quota",
          resume_phase: { kind: "cross_model_q_a" },
        },
      }),
    ).toEqual({ stage: "review", blocked: true, completed: false });
    expect(
      loopStage({
        phase: {
          kind: "awaiting_quota",
          resume_phase: { kind: "cross_model_qa" },
        },
      }),
    ).toEqual({ stage: "review", blocked: true, completed: false });
    expect(loopStage({ phase: { kind: "complete" } })).toEqual({
      stage: "ship",
      blocked: false,
      completed: true,
    });
  });
});
