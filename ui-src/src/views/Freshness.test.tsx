import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { Freshness } from "./Freshness";
vi.hoisted(() =>
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
    addEventListener: () => {},
  })),
);

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});
const check = {
  worker: "west",
  repository: "team/core",
  branch: "main",
  state: "synced",
  dirty: false,
  observed_utc: "2026-12-12T14:00:00Z",
  operation: "resume",
  elapsed_ms: 200,
  blocking_ms: 10,
  local_head: "a".repeat(40),
  remote_head: "a".repeat(40),
};
function load(body: unknown) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => new Response(JSON.stringify(body))),
  );
  render(<Freshness revision={1} onClose={() => {}} />);
}
it("filters recorded states and recalculates blocking percentiles independently of elapsed time", async () => {
  load({
    status: "ready",
    snapshots: [
      "stale",
      "unpublished",
      "failed",
      "diverged",
      "unknown",
      "synced",
    ].map((state, i) => ({
      ...check,
      state,
      repository: "core-" + i,
      dirty: i === 0,
      blocking_ms: i * 10,
      verified: state !== "failed",
      reason: state === "failed" ? "Check unavailable" : "Revision verified",
    })),
  });
  await screen.findByText("core-0");
  expect(screen.getByText("Dirty")).toBeTruthy();
  expect(screen.getByText("p50 20 ms")).toBeTruthy();
  expect(screen.getByText("p95 50 ms")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Failed 1" }));
  expect(screen.queryByText("core-0")).toBeNull();
  expect(screen.getByText("core-2")).toBeTruthy();
  expect(screen.getByText("Not verified")).toBeTruthy();
  expect(screen.getByText("p95 20 ms")).toBeTruthy();
});
it("shows the recorded verdict independently of matching heads and discloses full revisions", async () => {
  const expected = "B".repeat(64);
  load({
    status: "ready",
    snapshots: [
      { ...check, verified: true, reason: "Revision verified", expected },
      { ...check, dirty: true, verified: false, reason: "Local edits" },
      { ...check, verified: true, reason: "Other reason" },
      { ...check, expected },
    ],
  });
  const table = await screen.findByRole("table");
  const [, exact, edited, unknown, legacy] = within(table).getAllByRole("row");
  expect(within(exact).getByText("Verified")).toBeTruthy();
  expect(within(exact).getByText("Revision verified")).toBeTruthy();
  expect(within(edited).getByText("Not verified")).toBeTruthy();
  expect(within(edited).getByText("Dirty")).toBeTruthy();
  expect(within(edited).getByText("Local edits")).toBeTruthy();
  expect(within(unknown).getByText("Other reason")).toBeTruthy();
  expect(within(legacy).getByText("Not recorded")).toBeTruthy();
  expect(within(table).queryByRole("link")).toBeNull();
  for (const [label, head] of [
    ["Local", check.local_head],
    ["Remote", check.remote_head],
    ["Expected", expected],
  ]) {
    const summary = within(exact)
      .getByText(label, { exact: true })
      .closest("summary")!;
    fireEvent.click(summary);
    expect(summary.parentElement?.hasAttribute("open")).toBe(true);
    expect(within(summary.parentElement!).getByText(head)).toBeTruthy();
  }
});
it("keeps a failed refresh visible if a superseded read finishes after reopening", async () => {
  const ready = () =>
    new Response(JSON.stringify({ status: "ready", snapshots: [check] }));
  let finish!: (response: Response) => void;
  const delayed = new Promise<Response>((resolve) => {
    finish = resolve;
  });
  const fetch = vi
    .fn()
    .mockResolvedValueOnce(ready())
    .mockReturnValueOnce(delayed)
    .mockResolvedValueOnce(
      new Response("private fixture error", { status: 503 }),
    );
  vi.stubGlobal("fetch", fetch);
  const first = render(<Freshness revision={1} onClose={() => {}} />);
  await screen.findByText(check.repository);
  first.unmount();
  const reopened = render(<Freshness revision={1} onClose={() => {}} />);
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
  reopened.rerender(<Freshness revision={2} onClose={() => {}} />);
  await screen.findByText(/Could not load the local export/);
  await act(async () => {
    finish(ready());
  });
  expect(screen.getByText(/Could not load the local export/)).toBeTruthy();
  expect(screen.queryByText(check.repository)).toBeNull();
  expect(screen.queryByText(/private fixture error/)).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(3);
});
it.each([
  ["missing", /No local export/],
  ["invalid", /Invalid export/],
  ["ready", /No checks recorded/],
] as const)("explains %s evidence", async (status, message) => {
  load({ status, snapshots: [] });
  await screen.findByText(message);
});
