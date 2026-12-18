import { expect, it, vi } from "vitest";
import type { HostView } from "../stage/stageEngine";

vi.hoisted(() =>
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
    addEventListener() {},
  })),
);
import { fleetVerdict, hostStatus, wirePath } from "./FloorMap";

const gauge = (tone: string) => ({ ratio: 0.2, tone, text: "" });
const host = (over: Partial<HostView> = {}) =>
  ({
    health: "Online",
    tone: "good",
    red: false,
    outline: "",
    gauges: { ram: gauge("good"), disk: gauge("good") },
    ...over,
  }) as HostView;

it("gives every machine one plain word", () => {
  const offline = host({ health: "Offline", tone: "bad", gauges: null });
  expect(hostStatus(host())).toEqual(["Healthy", "good"]);
  expect(hostStatus(host({ outline: "warn" }))).toEqual(["Warning", "warn"]);
  expect(hostStatus(host({ red: true, outline: "bad" }))).toEqual([
    "Critical",
    "bad",
  ]);
  expect(hostStatus(offline)).toEqual(["Offline", "bad"]);
  expect(hostStatus(host({ health: "Probing…", tone: "pending" }))).toEqual([
    "Checking",
    "",
  ]);
  expect(hostStatus(host({ health: "Unknown", tone: "pending" }))).toEqual([
    "Unknown",
    "",
  ]);
});

it("never calls a machine healthy on missing readings", () => {
  expect(hostStatus(host({ gauges: { ram: gauge("pending") } }))).toEqual([
    "Online",
    "",
  ]);
  expect(hostStatus(host({ gauges: null }))).toEqual(["Online", ""]);
});

it("sums the fleet up in one line", () => {
  const warn = host({ outline: "warn" });
  expect(fleetVerdict([host()])).toEqual(["This machine is healthy", "good"]);
  expect(fleetVerdict([host(), host()])).toEqual([
    "All 2 machines are healthy",
    "good",
  ]);
  expect(fleetVerdict([host(), warn])).toEqual([
    "1 of 2 machines needs attention",
    "warn",
  ]);
  expect(fleetVerdict([warn, host({ red: true })])).toEqual([
    "2 of 2 machines need attention",
    "bad",
  ]);
  expect(fleetVerdict([host(), host({ gauges: null })])[1]).toBe("");
  expect(fleetVerdict([])).toEqual(["No machines yet", ""]);
});

it("routes wires between rows and below cards that share a row", () => {
  const top = { x: 100, top: 0, bottom: 50 };
  const low = { x: 300, top: 200, bottom: 250 };
  expect(wirePath(top, low, 0)).toEqual({
    path: "M100 50C100 125 300 125 300 200",
    at: [200, 125],
  });
  expect(wirePath(low, top, 0).path).toMatch(/^M300 200.* 100 50$/);
  expect(wirePath(low, { ...low, x: 500 }, 0).at[1]).toBeGreaterThan(250);
});
