import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, expect, it, vi } from "vitest";
import { ConsoleProvider, type Console } from "../console/store";
import { GIB, MIB } from "../format";
import { OverviewView } from "./Overview";

// The stage motion clock reads the reduced-motion query at module load.
vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
afterAll(() => vi.unstubAllGlobals());
afterEach(cleanup);

const timestamp = Date.UTC(2026, 4, 1, 12, 34, 56) / 1000;
const host = {
  profile: "station",
  roles: ["trace_store"],
  resources: {
    min_free_disk_gb: 20,
    red_free_disk_gb: 10,
    max_ram_used_percent: 80,
    red_ram_used_percent: 90,
    max_swap_mb: 512,
  },
};
const metrics = {
  ram_used_bytes: 23 * GIB,
  ram_total_bytes: 36 * GIB,
  swap_used_bytes: 180 * MIB,
  free_disk_bytes: 94 * GIB,
  load_1m: 2.1,
};
const sample = { timestamp, direct: 2, relay: 0, gateway_mtu: true };
const decision = {
  source: "keel_job",
  severity: "warning",
  title: "Review job",
};
const evidence = {
  shell: { hosts_meta: { alpha: host } },
  status: { hosts: [{ id: "alpha", data: { metrics } }] },
  network: { hosts: [{ id: "alpha", data: { latest: sample } }] },
  governor: { state: "GREEN", reasons: [] },
  quota: {
    providers: [
      { provider: "claude", remaining_percent: 92 },
      { provider: "agy", remaining_percent: 64, status: "stale" },
      { provider: "codex", remaining_percent: 81 },
    ],
  },
  workers: {
    working: 1,
    workers: [
      { host: "alpha", pid: 1, state: "working", harness: "codex" },
      { host: "alpha", pid: 2, state: "idle", harness: "claude" },
    ],
  },
  decisions: { items: [decision, decision] },
};

function mount(e: Record<string, unknown> = evidence, connected = true) {
  vi.spyOn(Date, "now").mockReturnValue(timestamp * 1000);
  const open = vi.fn();
  const show = vi.fn();
  const context = { view: "overview", factory: "", connected, e, open, show };
  render(
    <ConsoleProvider value={context as unknown as Console}>
      <OverviewView />
    </ConsoleProvider>,
  );
  return { open, show };
}

it("reports current readiness and links each stat to its detail", async () => {
  const user = userEvent.setup();
  const { show, open } = mount();
  expect(screen.getByText(/SSE live/).textContent).toContain(
    "1 host · 12:34:56 UTC",
  );
  const ribbon = within(
    screen.getByRole("region", { name: "Fleet readiness summary" }),
  );
  const stats = ribbon.getAllByRole("button");
  expect(stats).toHaveLength(4);
  expect(stats[0].textContent).toMatch(/Governor.*Admitting.*All floors clear/);
  expect(stats[1].textContent).toMatch(
    /Provider Quota.*81% \/ 92% \/ ~64%.*Codex · Claude · Antigravity/,
  );
  expect(stats[2].textContent).toMatch(/Mesh & Network.*1\/1 Direct.*MTU OK/);
  expect(stats[3].textContent).toMatch(/Active Workers.*1 running.*2 waiting/);
  for (const button of stats) await user.click(button);
  expect(open).toHaveBeenCalledWith(
    "Governor",
    "Local governor GREEN",
    expect.any(Function),
  );
  expect(show.mock.calls).toEqual([["machines"], ["network"], ["workers"]]);
});

it("renders the three governor levels, compact readings and host footer", () => {
  mount();
  const card = screen.getByRole("button", { name: /alpha/ });
  const hostCard = within(card);
  expect(hostCard.getByText("station · Trace Store")).toBeTruthy();
  expect(hostCard.getByText("Direct")).toBeTruthy();
  for (const [label, value, level] of [
    ["RAM", "23/36G", "lvl-14"],
    ["Swap", "180M", "lvl-2"],
    ["Disk", "94G free", "lvl-2"],
  ]) {
    const row = hostCard.getByText(label).closest(".ov-gbar")!;
    expect(row.textContent).toContain(value);
    expect(row.textContent).toContain("OK");
    expect(
      row.querySelector(".ov-track > .ov-fill")?.classList.contains(level),
    ).toBe(true);
  }
  expect(card.querySelector("[style]")).toBeNull();
  expect(hostCard.getByText(/Load 2\.1.*2 workers/)).toBeTruthy();
  expect(hostCard.getByText("MTU OK")).toBeTruthy();
});

it("opens the host inspector by pointer, Enter and Space", async () => {
  const user = userEvent.setup();
  const { open } = mount();
  const card = screen.getByRole("button", { name: /alpha/ });
  await user.click(within(card).getByText("94G free"));
  await user.keyboard("{Enter}[Space]");
  expect(open.mock.calls).toEqual(
    Array(3).fill(["Host engine bay", "alpha", expect.any(Function)]),
  );
});

it("opens both topology destinations", async () => {
  const user = userEvent.setup();
  const { show } = mount();
  await user.click(screen.getByRole("button", { name: "Open 3D Floor →" }));
  const topology = within(
    screen.getByRole("complementary", { name: "Fleet topology" }),
  );
  await user.click(topology.getByRole("button", { name: "Floor 3D" }));
  await user.click(topology.getByRole("button", { name: "Machines" }));
  expect(show.mock.calls).toEqual([["floor"], ["floor"], ["machines"]]);
});

it("shows caution at the RAM warning limit and the latest evidence time", () => {
  mount({
    ...evidence,
    status: {
      hosts: [
        {
          id: "alpha",
          data: {
            metrics: {
              ...metrics,
              ram_used_bytes: 8 * GIB,
              ram_total_bytes: 10 * GIB,
            },
          },
        },
      ],
    },
    governor: { state: "YELLOW", reasons: ["RAM at warning limit"] },
    decisions: { items: [], generated_utc: "2026-05-01T12:35:00Z" },
  });
  const clock = screen.getByText(/12:35:00 UTC/);
  expect(clock.closest('[role="status"], [aria-live]')).toBeNull();
  const governor = screen.getByRole("button", { name: /Governor Caution/ });
  expect(within(governor).getByText("Caution").classList.contains("warn")).toBe(
    true,
  );
  const card = screen.getByRole("button", { name: /alpha/ });
  expect(within(card).getByText("RAM high")).toBeTruthy();
  expect(
    within(card).getByText("Caution").closest(".ov-gbar")?.textContent,
  ).toContain("RAM");
  expect(card.querySelector(".ov-fill.warn.lvl-18")).toBeTruthy();
});

it("distinguishes governor pressure, relay routes and stale receipts", () => {
  mount({
    ...evidence,
    shell: {
      hosts: [
        { id: "alpha", ...host },
        { id: "beta", ...host },
      ],
    },
    status: {
      hosts: [
        {
          id: "alpha",
          data: { metrics: { ...metrics, free_disk_bytes: 5 * GIB } },
        },
      ],
    },
    governor: { state: "RED", reasons: ["Disk below floor"] },
    network: {
      hosts: [
        { id: "alpha", data: { latest: { ...sample, relay: 1 } } },
        {
          id: "beta",
          data: { latest: { ...sample, timestamp: timestamp - 300 } },
        },
      ],
    },
  });
  expect(screen.getByText("Hold").classList.contains("bad")).toBe(true);
  expect(screen.getByText("Disk below floor")).toBeTruthy();
  const alpha = screen.getByRole("button", { name: /alpha/ });
  expect(within(alpha).getByText("Disk low")).toBeTruthy();
  expect(
    within(alpha).getByText("Critical").closest(".ov-gbar")?.textContent,
  ).toContain("Disk");
  expect(alpha.querySelector(".ov-fill.bad.lvl-20")).toBeTruthy();
  expect(
    screen.getByRole("button", { name: /Mesh & Network/ }).textContent,
  ).toMatch(/0\/2 Direct.*1 relay/);
  expect(
    within(screen.getByRole("button", { name: /beta/ })).getByText("Stale"),
  ).toBeTruthy();
});

it("renders loading evidence and keeps unmeasured hosts inspectable", () => {
  mount({ shell: { hosts_meta: { alpha: host } }, probing: true }, false);
  expect(screen.getByText(/SSE offline/)).toBeTruthy();
  expect(screen.getByText("Probing", { selector: ".ov-stat *" })).toBeTruthy();
  const card = screen.getByRole("button", { name: /alpha/ });
  expect(within(card).getAllByText("—").length).toBeGreaterThanOrEqual(3);
  expect(within(card).getAllByText("No data")).toHaveLength(3);
  expect(
    screen.getByRole("button", { name: /Provider Quota/ }).textContent,
  ).toContain("— / — / —");
  expect(within(card).queryByText("Direct")).toBeNull();
});

it("copies the laptop init command when no fleet manifest is loaded", async () => {
  const user = userEvent.setup();
  mount({ shell: { meta: { config_loaded: false } } });
  const strip = within(
    screen.getByRole("region", { name: "First-run onboarding" }),
  );
  await user.click(strip.getByRole("button", { name: /^Copy keel init / }));
  expect(await navigator.clipboard.readText()).toBe(
    "keel init --profile laptop --output ~/.config/keel/fleet.yaml --apply",
  );
});

it("shows the loading state before any hosts are declared", () => {
  mount({ probing: true }, false);
  expect(screen.getByRole("heading", { name: "Overview" })).toBeTruthy();
  expect(screen.getByText("Loading fleet hosts…")).toBeTruthy();
});
