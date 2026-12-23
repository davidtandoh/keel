import { beforeEach, describe, it, expect } from "vitest";
import {
  attachPreview,
  clearCliLease,
  CLI_LEASES_KEY,
  fuzzyMatch,
  pinWorker,
  parseDiff,
  readCliLease,
  readCliLeases,
  readPins,
  sanitizeMilestoneKey,
  workerKey,
  writeCliLease,
} from "./model";
const a = { host: "node-1", pid: 1, harness: "codex", state: "working" };
const b = { ...a, pid: 2 };
const c = { ...a, pid: 3 };
const d = { ...a, pid: 4 };
const e = { ...a, pid: 5 };
describe("dock state", () => {
  it("pins up to four distinct workers and slides oldest on a fifth pin", () => {
    const four = pinWorker(pinWorker(pinWorker(pinWorker([a], b), c), d), a);
    expect(four).toEqual([a, b, c, d]);
    expect(pinWorker(four, e)).toEqual([b, c, d, e]);
    expect(workerKey(a)).not.toBe(workerKey({ ...a, host: "node-2" }));
  });
  it("rejects malformed persisted state and limits restored pins to four", () => {
    expect(readPins("not json")).toEqual([]);
    expect(readPins('[{"pid":0}]')).toEqual([]);
    expect(readPins(JSON.stringify([a, b, c, d, e]))).toEqual([a, b, c, d]);
  });
  it("protects leased pins from LRU eviction when pinning a fifth worker", () => {
    sessionStorage.clear();
    writeCliLease(workerKey(a), { milestone: "m1-keep", reservedAt: 1000 });
    expect(pinWorker([a, b, c, d], e)).toEqual([a, c, d, e]);

    // When all 4 pinned workers hold leases, pinWorker strictly enforces the 4-pane cap.
    for (const w of [b, c, d]) {
      writeCliLease(workerKey(w), {
        milestone: `m-${w.pid}`,
        reservedAt: 1000,
      });
    }
    expect(pinWorker([a, b, c, d], e)).toEqual([a, b, c, d]);
    // readPins prioritizes active-lease pins and stays capped at 4.
    expect(readPins(JSON.stringify([e, a, b, c, d]))).toEqual([a, b, c, d]);
    sessionStorage.clear();
  });
});
describe("palette search and bounded diff", () => {
  it("matches ordered subsequences, empty queries and rejects mismatches", () => {
    expect(fuzzyMatch("Worker node-1", "wn1")).toBe(true);
    expect(fuzzyMatch("worker", "")).toBe(true);
    expect(fuzzyMatch("worker", "zx")).toBe(false);
  });
  it("keeps headers distinct from additions and limits rendered lines", () => {
    expect(
      parseDiff("+++ b/a\n+added\n-removed\n@@ -1 +1 @@").map((x) => x.kind),
    ).toEqual(["header", "add", "remove", "header"]);
    expect(parseDiff("x\n".repeat(3000))).toHaveLength(2000);
  });
});

describe("milestone sanitization, session leases, and attach disclaimer", () => {
  beforeEach(() => {
    sessionStorage.clear();
  });

  it("mirrors backend milestone key validation", () => {
    expect(sanitizeMilestoneKey("M1 Feature!")).toBe("m1-feature");
    expect(sanitizeMilestoneKey("---")).toBeNull();
    expect(sanitizeMilestoneKey("a")).toBeNull();
    expect(sanitizeMilestoneKey("_bad")).toBeNull();
    expect(sanitizeMilestoneKey("x".repeat(65))).toBeNull();
  });

  it("persists bounded CLI leases in sessionStorage and clears them cleanly", () => {
    for (let i = 0; i < 20; i++) {
      writeCliLease(`node-1:${i + 1}`, {
        milestone: `m${i + 10}`,
        reservedAt: 1000 + i,
      });
    }
    const all = readCliLeases();
    expect(Object.keys(all)).toHaveLength(16);
    expect(readCliLease("node-1:20")?.milestone).toBe("m29");
    expect(readCliLease("node-1:1")).toBeNull();
    clearCliLease("node-1:20");
    expect(readCliLease("node-1:20")).toBeNull();
    sessionStorage.setItem(CLI_LEASES_KEY, "not-json");
    expect(readCliLeases()).toEqual({});
  });

  it("offers guidance without a command for an unsupported harness", () => {
    const preview = attachPreview({ ...a, harness: "custom" });
    expect(preview.command).toBe("");
    expect(preview.note).toContain("no resume command");
  });

  it("labels generated resume commands as session-reopening previews without process guarantee", () => {
    const preview = attachPreview(a);
    expect(preview.source).toBe("generated");
    expect(preview.command).toBe("codex resume --last");
    expect(preview.note).toMatch(/Session-reopen command/);
    expect(preview.note).toMatch(
      /cannot guarantee attaching to exact worker process PID 1/,
    );
  });
});
