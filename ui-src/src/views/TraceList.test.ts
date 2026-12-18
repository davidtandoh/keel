import { describe, expect, it, vi } from "vitest";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
import { ago, defaultTrace, traceStatus } from "./Flows";

describe("trace list", () => {
  it("gives each run one status, failure first", () => {
    const loop = { arize_loop_warning: true };
    expect(traceStatus({ state: "OK" })).toEqual({
      tone: "good",
      word: "Succeeded",
    });
    expect(traceStatus({ state: "OK", ...loop }).word).toBe("Retry loop");
    expect(traceStatus({ state: "ERROR", ...loop }).word).toBe("Failed");
    // A missing or unknown state never reads as healthy.
    expect(traceStatus({}).tone).toBe("");
    expect(traceStatus({ state: "PENDING" }).tone).toBe("");
  });

  it("opens the newest run that needs a look, else the newest", () => {
    const ok = { trace_id: "new", state: "OK", timestamp_ms: 30 };
    const bad = { trace_id: "bad", state: "ERROR", timestamp_ms: 20 };
    const old = { trace_id: "old", state: "ERROR", timestamp_ms: 10 };
    expect(defaultTrace([old, ok, bad])).toBe("bad");
    expect(defaultTrace([ok])).toBe("new");
    expect(defaultTrace([])).toBeNull();
  });

  it("words ages at their boundaries", () => {
    const minute = 60_000;
    const at = (minutes: number) => ago(0, minutes * minute);
    expect(at(0.9)).toBe("just now");
    expect(at(1)).toBe("1 min ago");
    expect(at(59)).toBe("59 min ago");
    expect(at(60)).toBe("1 h ago");
    expect(at(24 * 60)).toBe("1 day ago");
    expect(ago(5, 0)).toBe("just now");
  });
});
