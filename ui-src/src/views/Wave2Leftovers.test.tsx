import { cleanup, render, screen, within } from "@testing-library/react";
import { afterAll, afterEach, expect, it, vi } from "vitest";
import { ConsoleProvider, type Console } from "../console/store";
import { GIB } from "../format";
import { OverviewView } from "./Overview";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
afterAll(() => vi.unstubAllGlobals());
afterEach(cleanup);

function overview(
  state: "RED" | "GREEN",
  ram: number,
  disk: number,
  codex = 80,
) {
  const resources = {
    max_ram_used_percent: 85,
    red_ram_used_percent: 95,
    max_swap_mb: 1024,
    min_free_disk_gb: 20,
  };
  const metrics = {
    ram_total_bytes: 100 * GIB,
    ram_used_bytes: ram * GIB,
    swap_used_bytes: 0,
    free_disk_bytes: disk * GIB,
  };
  const value = {
    view: "overview",
    connected: true,
    e: {
      shell: {
        meta: { config_loaded: true },
        hosts_meta: { local: { resources } },
      },
      status: { hosts: [{ id: "local", data: { metrics } }] },
      governor: { state },
      workers: {
        workers:
          state === "RED" ? [] : [{ host: "local", pid: 1, state: "working" }],
      },
      decisions: { items: [] },
      quota: {
        providers: [
          { provider: "codex", remaining_percent: codex },
          { provider: "agy", remaining_percent: 35 },
        ],
      },
    },
  };
  render(
    <ConsoleProvider value={value as unknown as Console}>
      <OverviewView />
    </ConsoleProvider>,
  );
}

it.each([
  [95, 50, "RAM", "RAM critical", "Free up memory"],
  [89, 1, "Disk", "Disk low", "Free up disk"],
] as const)(
  "names the critical resource on the card and in setup (%s%% RAM, %s GiB free)",
  (ram, disk, resource, badge, action) => {
    overview("RED", ram, disk);
    const guide = within(
      screen.getByRole("region", { name: "First-run onboarding" }),
    );
    expect(
      guide.getByText(`${resource} is critical on local. Select ${action}.`),
    ).toBeTruthy();
    expect(guide.getByRole("button", { name: action })).toBeTruthy();
    const card = within(
      screen.getByRole("button", { name: new RegExp(badge) }),
    );
    expect(card.getByRole("button", { name: action })).toBeTruthy();
  },
);

it.each([
  [36, "Antigravity quota low", "Antigravity quota is low"],
  [0, "2 providers low", "2 provider quotas are low"],
] as const)(
  "summarizes low providers in both tile and headline when Codex has %s%% left",
  (codex, summary, heading) => {
    overview("GREEN", 25, 50, codex);
    const tile = within(screen.getByRole("button", { name: /Quota/ }));
    expect(tile.getByText(summary)).toBeTruthy();
    expect(
      screen.getByRole("heading", { level: 1, name: heading }),
    ).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "All clear" })).toBeNull();
  },
);
