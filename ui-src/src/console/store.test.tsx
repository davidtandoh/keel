import { cleanup, renderHook } from "@testing-library/react";
import { afterAll, afterEach, expect, it, vi } from "vitest";
import { useEvidence } from "./store";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
afterAll(() => vi.unstubAllGlobals());
afterEach(cleanup);

const roster = { workers: [{ host: "alpha", pid: 1 }], stale: false };
let response: { data: object; error: string };
vi.mock("../api", () => ({
  useResource: (path: string) =>
    path === "/api/workers"
      ? { ...response, loading: false }
      : { data: {}, error: "", loading: false },
}));

it.each([
  ["unavailable", { data: { status: "unavailable" }, error: "" }],
  ["fetch error", { data: roster, error: "offline" }],
] as const)(
  "preserves settled freshness across pending before and after %s",
  (_, failure) => {
    response = { data: roster, error: "" };
    const { result, rerender } = renderHook(() =>
      useEvidence(0, false, { view: "workers", expanded: false }),
    );
    const pending = { data: { status: "pending", workers: [] }, error: "" };
    response = pending;
    rerender();
    expect(result.current.e.workers).toBe(roster);
    response = failure;
    rerender();
    const stale = result.current.e.workers;
    expect(stale).toEqual({ ...roster, stale: true });
    response = pending;
    rerender();
    expect(result.current.e.workers).toBe(stale);
    response = { data: roster, error: "" };
    rerender();
    expect(result.current.e.workers).toBe(roster);
  },
);
