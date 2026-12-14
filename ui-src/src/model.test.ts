import { describe, it, expect } from "vitest";
import { fuzzyMatch, pinWorker, parseDiff, workerKey, readPins } from "./model";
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
