import { cleanup, render, screen, within } from "@testing-library/react";
import { afterAll, afterEach, expect, it, vi } from "vitest";
import { SidebarRail } from "../components/Strip";
import { ConsoleProvider, type Console } from "../console/store";
import { DecisionsView } from "./Decisions";
import { MatrixView } from "./Matrix";
import { SecurityView } from "./Security";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
afterAll(() => vi.unstubAllGlobals());
afterEach(cleanup);

function makeConsole(
  evidence: Record<string, unknown>,
  extra: Partial<Console> = {},
): Console {
  return {
    view: "machines",
    connected: true,
    expanded: true,
    show: vi.fn(),
    open: vi.fn(),
    close: vi.fn(),
    plan: vi.fn(),
    refresh: vi.fn(),
    toggleAllViews: vi.fn(),
    e: {
      factories: [],
      loops: [],
      shell: {
        meta: { config_loaded: true },
        adapters: [],
        schedules: [],
        hosts_meta: {
          studio: {
            kind: "mac",
            connection_kind: "local",
            tailscale_health: {
              online: true,
              key_expiring_soon: true,
              key_expiry: "2026-12-20",
            },
          },
          builder: { kind: "linux", connection_kind: "ssh" },
        },
        topology: {},
      },
      decisions: { items: [] },
      workers: { workers: [] },
      accounts: {
        profiles: [],
        summary: { signed_in: 0, total: 0, attention: 0 },
      },
      mates: { hosts: [] },
      toolMatrix: {
        tools: [
          {
            name: "git",
            hosts: {
              studio: { present: true, version: "2.48.0" },
              builder: { present: true, version: "2.48.0" },
            },
          },
        ],
      },
      ...evidence,
    },
    ...extra,
  } as unknown as Console;
}

it("does not show an amber Network rail dot when no machine has been sampled yet", () => {
  const c = makeConsole(
    {
      network: {
        hosts: [{ id: "studio", error: "network receipt unavailable" }],
      },
    },
    { view: "overview" },
  );
  render(
    <ConsoleProvider value={c}>
      <SidebarRail open={true} onClose={() => {}} />
    </ConsoleProvider>,
  );
  const netButton = screen.getByRole("button", { name: /^Network/ });
  expect(netButton.querySelector(".rail-dot")).toBeNull();
});

it("shows an amber Network rail dot when a measured sample is stale", () => {
  const c = makeConsole(
    {
      network: {
        hosts: [
          {
            id: "studio",
            data: { latest: { timestamp: 1, gateway: true } },
          },
        ],
      },
    },
    { view: "overview" },
  );
  render(
    <ConsoleProvider value={c}>
      <SidebarRail open={true} onClose={() => {}} />
    </ConsoleProvider>,
  );
  const netButton = screen.getByRole("button", { name: /^Network/ });
  expect(netButton.querySelector(".rail-dot.warn")).toBeTruthy();
});

it("surfaces Tailscale key-expiry warnings in Machines default problem list", () => {
  const c = makeConsole({}, { view: "machines" });
  render(
    <ConsoleProvider value={c}>
      <MatrixView />
    </ConsoleProvider>,
  );
  const list = screen.getByRole("list", { name: "Tool problems" });
  expect(
    within(list).getByText(/Tailscale key expires soon \(2026-12-20\)/),
  ).toBeTruthy();
});

it("uses the shared StatusIcon on Decisions clear state and hides Security install commands by default", () => {
  const decisionsConsole = makeConsole({}, { view: "decisions" });
  render(
    <ConsoleProvider value={decisionsConsole}>
      <DecisionsView />
    </ConsoleProvider>,
  );
  expect(
    document.querySelector(".decisions-clear .status-icon.good"),
  ).toBeTruthy();
  cleanup();

  const secConsole = makeConsole(
    {
      security: {
        posture: { grade: "clean", open_findings: 0 },
        findings: [],
        watchdog: {
          installed: false,
          interval_seconds: 900,
          platform: "launchd",
        },
        sensors: [
          {
            id: "osquery",
            label: "osquery",
            installed: false,
            bootstrap_command: "brew install osquery",
          },
        ],
      },
    },
    { view: "security" },
  );
  render(
    <ConsoleProvider value={secConsole}>
      <SecurityView />
    </ConsoleProvider>,
  );
  const command = screen.getByText("brew install osquery");
  expect(command.closest("details")?.open).toBe(false);
});
