// @vitest-environment node
import { afterEach, expect, it, vi } from "vitest";
import { getJson, postJson } from "./api";
afterEach(() => vi.unstubAllGlobals());
it("bounds concurrent reads to four server request slots", async () => {
  const pending: ((value: Response) => void)[] = [];
  let inFlight = 0;
  let peak = 0;
  vi.stubGlobal(
    "fetch",
    vi.fn(() => {
      inFlight++;
      peak = Math.max(peak, inFlight);
      return new Promise<Response>((resolve) =>
        pending.push((value) => {
          inFlight--;
          resolve(value);
        }),
      );
    }),
  );
  const requests = Array.from({ length: 6 }, () => getJson("/api/health"));
  await vi.waitFor(() => expect(pending).toHaveLength(4));
  pending
    .splice(0)
    .forEach((resolve) => resolve(Response.json({ status: "ok" })));
  await vi.waitFor(() => expect(pending).toHaveLength(2));
  pending
    .splice(0)
    .forEach((resolve) => resolve(Response.json({ status: "ok" })));
  expect(await Promise.all(requests)).toHaveLength(6);
  expect(peak).toBe(4);
});
it("rejects oversized API responses", async () => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => new Response(" ".repeat(2 * 1024 * 1024 + 1))),
  );
  await expect(getJson("/api/status")).rejects.toThrow("safety limit");
});
it("refuses mutation when the auth session is read-only", async () => {
  const fetch = vi.fn(async () => Response.json({ interactive: false }));
  vi.stubGlobal("fetch", fetch);
  await expect(
    postJson("/api/actions/confirm", { plan_id: "test" }),
  ).rejects.toThrow("interactive loopback");
  expect(fetch).toHaveBeenCalledTimes(1);
});
