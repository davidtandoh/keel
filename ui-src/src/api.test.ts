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
it("parses bounded JSON error details without calling response.text()", async () => {
  const res = new Response(JSON.stringify({ error: "host unreachable" }), {
    status: 503,
  });
  const textSpy = vi.spyOn(res, "text");
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => res),
  );
  await expect(getJson("/api/status")).rejects.toThrow(
    "Request failed (503): host unreachable",
  );
  expect(textSpy).not.toHaveBeenCalled();
});
it("bounds oversized error responses to MAX_RESPONSE without reading past the limit", async () => {
  const chunk = new Uint8Array(1024 * 1024).fill(32);
  let pulls = 0;
  let cancelled = false;
  const body = new ReadableStream<Uint8Array>({
    pull(controller) {
      pulls += 1;
      controller.enqueue(chunk);
    },
    cancel() {
      cancelled = true;
    },
  });
  const res = new Response(body, { status: 502 });
  const textSpy = vi.spyOn(res, "text");
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => res),
  );
  await expect(getJson("/api/status")).rejects.toThrow(
    "Request failed (502). Check the host or configuration.",
  );
  expect(textSpy).not.toHaveBeenCalled();
  expect(pulls).toBeLessThanOrEqual(4);
  expect(cancelled).toBe(true);
});
it("refuses mutation when the auth session is read-only", async () => {
  const fetch = vi.fn(async () => Response.json({ interactive: false }));
  vi.stubGlobal("fetch", fetch);
  await expect(
    postJson("/api/actions/confirm", { plan_id: "test" }),
  ).rejects.toThrow("interactive loopback");
  expect(fetch).toHaveBeenCalledTimes(1);
});
