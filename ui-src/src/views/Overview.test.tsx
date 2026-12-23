import {
  act,
  fireEvent,
  cleanup,
  render,
  screen,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, expect, it, vi } from "vitest";
import { ConsoleProvider, type Console } from "../console/store";
import { GIB, MIB } from "../format";
import { OverviewView } from "./Overview";
import { DecisionsView } from "./Decisions";
import { StopBanner } from "../components/Strip";

// The stage motion clock reads the reduced-motion query at module load.
vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
afterAll(() => vi.unstubAllGlobals());
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  window.localStorage?.removeItem("keel.overview.setup");
});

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
  control: { paused: false, block_new: false },
  shell: { meta: { config_loaded: true }, hosts_meta: { alpha: host } },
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

function mount(
  e: Record<string, unknown> = evidence,
  connected = true,
  decisionsChecking = false,
) {
  vi.spyOn(Date, "now").mockReturnValue(timestamp * 1000);
  const open = vi.fn();
  const show = vi.fn();
  const openSetupHub = vi.fn();
  const context = {
    view: "overview",
    factory: "",
    connected,
    decisionsChecking,
    e,
    open,
    show,
    openSetupHub,
  };
  render(
    <ConsoleProvider value={context as unknown as Console}>
      <OverviewView />
    </ConsoleProvider>,
  );
  return { open, show, openSetupHub };
}

it("reports current readiness and links each stat to its detail", async () => {
  const user = userEvent.setup();
  const { show, open } = mount();
  expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
    "Needs you · 2",
  );
  expect(screen.getByText("1 machine online · 1 agent working")).toBeTruthy();
  expect(screen.queryByText(/Live|Snapshot/)).toBeNull();
  expect(document.querySelectorAll("#overview .primary")).toHaveLength(1);
  await user.click(screen.getByRole("button", { name: "Review" }));
  const summary = within(
    screen.getByRole("region", { name: "Control summary" }),
  );
  await user.click(summary.getByRole("button", { name: /Capacity.*Ready/ }));
  const quota = summary.getByRole("button", { name: /Quota/ });
  expect(quota.textContent).toMatch(
    /Available.*Codex 81% · Claude 92% · Antigravity 64% \(old\)/,
  );
  await user.click(quota);
  expect(summary.queryByRole("button", { name: /Network/ })).toBeNull();
  expect(screen.queryByText(/Open Floor/)).toBeNull();
  expect(open).toHaveBeenCalledWith(
    "Governor",
    "Local governor GREEN",
    expect.any(Function),
  );
  expect(show.mock.calls).toEqual([["decisions"], ["machines"]]);
});

it("renders the three governor levels, compact readings and host footer", () => {
  mount();
  const card = screen.getByRole("button", { name: /^alpha\b/ });
  const hostCard = within(card);
  expect(hostCard.getByText("station · Trace Store")).toBeTruthy();
  expect(hostCard.getByText("Direct")).toBeTruthy();
  for (const [label, value, level] of [
    ["RAM", "23/36G", "lvl-14"],
    ["Swap", "180M", "lvl-0"],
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
  expect(hostCard.getByText("Packet size OK")).toBeTruthy();
});

it("opens the host inspector by pointer, Enter and Space", async () => {
  const user = userEvent.setup();
  const { open } = mount();
  const card = screen.getByRole("button", { name: /^alpha\b/ });
  await user.click(within(card).getByText("94G free"));
  await user.keyboard("{Enter}[Space]");
  expect(open.mock.calls).toEqual(
    Array(3).fill(["Host engine bay", "alpha", expect.any(Function)]),
  );
});

it("offers one Floor entry and network receipts for multiple machines", async () => {
  const user = userEvent.setup();
  const { show } = mount({
    ...evidence,
    shell: { hosts_meta: { alpha: host, beta: host } },
    network: null,
  });
  await user.click(screen.getByRole("button", { name: /Open Floor/ }));
  await user.click(
    screen.getByRole("button", { name: /Network.*Open Network for details/ }),
  );
  expect(show.mock.calls).toEqual([["floor"], ["network"]]);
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
  expect(screen.getByText("1/1 online").classList.contains("good")).toBe(true);
  expect(screen.getByText("1 machine needs attention")).toBeTruthy();
  const clock = screen.getByText(/decisions 12:35 UTC/);
  expect(clock.closest('[role="status"], [aria-live]')).toBeNull();
  const governor = screen.getByRole("button", { name: /Capacity/ });
  expect(
    within(governor).getByText("1 under pressure").classList.contains("warn"),
  ).toBe(true);
  const card = screen.getByRole("button", { name: /^alpha\b/ });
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
  expect(screen.getByText("1 can't take work").classList.contains("bad")).toBe(
    true,
  );
  expect(cell("Capacity").textContent).toContain("Review affected machines");
  const alpha = screen.getByRole("button", { name: /^alpha\b/ });
  expect(within(alpha).getByText("Disk low")).toBeTruthy();
  expect(
    within(alpha).getByText("Critical").closest(".ov-gbar")?.textContent,
  ).toContain("Disk");
  expect(alpha.querySelector(".ov-fill.bad.lvl-20")).toBeTruthy();
  expect(screen.getByRole("button", { name: /Network/ }).textContent).toMatch(
    /0 of 2 direct.*1 relayed · 1 old reading/,
  );
  expect(
    within(screen.getByRole("button", { name: /beta/ })).getByText(
      "Old network reading",
    ),
  ).toBeTruthy();
});

it("renders loading evidence and keeps unmeasured hosts inspectable", () => {
  mount({ shell: { hosts_meta: { alpha: host } }, probing: true }, false);
  expect(screen.getByText("Checking your machines…")).toBeTruthy();
  expect(document.querySelector("#overview .primary")).toBeNull();
  expect(
    screen
      .getAllByText("Checking…")
      .every((n) => !n.classList.contains("good")),
  ).toBe(true);
  expect(screen.queryByText(/Set up this machine/)).toBeNull();
  const card = screen.getByRole("button", { name: /^alpha\b/ });
  expect(within(card).getAllByText("Not reported")).toHaveLength(3);
  expect(card.textContent).not.toContain("—");
  expect(screen.queryByRole("button", { name: /Quota/ })).toBeNull();
  expect(within(card).queryByText("Direct")).toBeNull();
});

it("leads Day-0 setup with one button and keeps the init command behind it when no fleet manifest is loaded", async () => {
  const user = userEvent.setup();
  const { openSetupHub } = mount({
    ...evidence,
    shell: { meta: { config_loaded: false } },
  });
  expect(screen.getByText("Let's set up this machine")).toBeTruthy();
  expect(document.querySelectorAll("#overview .primary")).toHaveLength(1);
  const strip = within(
    screen.getByRole("region", { name: "First-run onboarding" }),
  );
  await user.click(strip.getByRole("button", { name: "Create fleet config" }));
  expect(openSetupHub).toHaveBeenCalledOnce();
  await user.click(strip.getByText("Show command"));
  await user.click(strip.getByRole("button", { name: /^Copy keel init / }));
  expect(await navigator.clipboard.readText()).toBe("keel init --write");
});

it("shows the loading state before any hosts are declared", () => {
  mount({ probing: true }, false);
  expect(
    screen.getByRole("heading", { name: "Checking your machines…" }),
  ).toBeTruthy();
  expect(screen.getByText("Loading machines…")).toBeTruthy();
});

it("describes YELLOW admission from allow_background_spawns, not the state alone", () => {
  for (const [allow, words] of [
    [true, "Background spawns allowed under the Yellow worker cap"],
    [false, "Background spawns held at YELLOW"],
  ] as const) {
    mount({
      ...evidence,
      governor: {
        state: "YELLOW",
        reasons: [],
        allow_background_spawns: allow,
      },
    });
    const governor = screen.getByRole("button", { name: /Capacity/ });
    expect(governor.textContent).toContain(words);
    expect(document.body.textContent).not.toMatch(/Worker admission paused/);
    cleanup();
  }
});

it("keeps Day-0 cards free of internal jargon and unloaded network guesses", () => {
  mount({ ...evidence, network: undefined });
  expect(screen.queryByRole("button", { name: /Network/ })).toBeNull();
  expect(document.body.textContent).not.toMatch(
    /Rung|SSE|Ready · Limit · Hold|Escapement|5-layer|Spec \d|Tier 2/,
  );
});

it("separates informational coverage notices from actionable waiting counts and links proposals to Method", async () => {
  const user = userEvent.setup();
  const { show } = mount({
    ...evidence,
    decisions: {
      items: [
        decision,
        {
          severity: "info",
          source: "Pressure coverage",
          host: "alpha",
          title: "Pressure coverage: unavailable",
        },
        {
          severity: "info",
          source: "Operator evidence",
          host: "local",
          title: "Operator evidence incomplete",
        },
      ],
    },
    methodEvidence: {
      proposals: [{ id: "p1", status: "pending" }],
    },
  });
  const waiting = screen.getByRole("button", { name: /Needs you/ });
  expect(within(waiting).getByText("1 waiting")).toBeTruthy();
  expect(within(waiting).getByText(/2 coverage notices/)).toBeTruthy();
  expect(screen.getByText("Needs you · 1")).toBeTruthy();

  const proposalsBtn = screen.getByRole("button", {
    name: /1 proposal in Method/,
  });
  expect(waiting.contains(proposalsBtn)).toBe(false);
  await user.click(proposalsBtn);
  await user.click(waiting);
  expect(show.mock.calls).toEqual([["method"], ["decisions"]]);
});

it("uses backend governor verdict for local admission counts without contradicting spawn status", () => {
  mount({
    ...evidence,
    status: {
      hosts: [
        {
          id: "alpha",
          data: {
            metrics: { ...metrics, swap_used_bytes: 2 * GIB },
          },
        },
      ],
    },
    governor: {
      state: "GREEN",
      allow_background_spawns: true,
      reasons: [],
    },
  });
  const readiness = screen.getByRole("button", { name: /Capacity/ });
  expect(within(readiness).getByText("Ready")).toBeTruthy();
  expect(readiness.textContent).toContain("Background spawns allowed");
});

it("keeps host card OK / GREEN when cold swap has no active pressure", () => {
  mount({
    ...evidence,
    shell: {
      hosts_meta: {
        alpha: {
          ...host,
          connection_kind: "local",
          swap_red_bytes: 3 * GIB,
          resources: {
            ...host.resources,
            max_swap_mb: 1024,
          },
        },
      },
    },
    status: {
      hosts: [
        {
          id: "alpha",
          data: {
            metrics: {
              ...metrics,
              swap_used_bytes: 6.5 * GIB,
              active_memory_pressure: false,
            },
          },
        },
      ],
    },
    governor: {
      state: "GREEN",
      allow_background_spawns: true,
      soft_yellow_eligible: false,
      reasons: [],
    },
  });
  const card = screen.getByRole("button", { name: /^alpha\b/ });
  expect(within(card).getAllByText("OK").length).toBeGreaterThanOrEqual(2);
  expect(within(card).getByText("Swap high")).toBeTruthy();
  expect(
    within(card).getByRole("button", { name: "Review swap" }),
  ).toBeTruthy();
  expect(within(card).queryByText("Swap RED")).toBeNull();
  expect(within(card).queryByText("Critical")).toBeNull();
});

it("shows a relayed, swap-high machine as advisory, never as pressure", () => {
  mount({
    ...evidence,
    shell: {
      meta: { config_loaded: true },
      hosts_meta: {
        alpha: { ...host, connection_kind: "local" },
        beta: { ...host, connection_kind: "ssh" },
      },
    },
    status: {
      hosts: [
        { id: "alpha", data: { metrics } },
        {
          id: "beta",
          data: { metrics: { ...metrics, swap_used_bytes: 3 * GIB } },
        },
      ],
    },
    network: {
      hosts: [
        { id: "alpha", data: { latest: sample } },
        { id: "beta", data: { latest: { ...sample, direct: 0, relay: 2 } } },
      ],
    },
  });
  const card = screen.getByRole("button", { name: /^beta\b/ });
  expect(within(card).getByText("Relay")).toBeTruthy();
  expect(within(card).getByText("Swap high")).toBeTruthy();
  // The only offer is to review the advisory swap reading.
  expect(
    within(card).getByRole("button", { name: "Review swap" }),
  ).toBeTruthy();
  expect(
    within(card).queryByRole("button", { name: /Review options|Free up/ }),
  ).toBeNull();
  const summary = within(
    screen.getByRole("region", { name: "Control summary" }),
  );
  expect(summary.queryByText(/under pressure/)).toBeNull();
});

it("offers no recovery for a healthy machine that is only relayed", () => {
  mount({
    ...evidence,
    network: {
      hosts: [
        { id: "alpha", data: { latest: { ...sample, direct: 0, relay: 1 } } },
      ],
    },
  });
  const card = screen.getByRole("button", { name: /^alpha\b/ });
  expect(within(card).getByText("Relay")).toBeTruthy();
  expect(within(card).queryByRole("button")).toBeNull();
});

const clear = {
  ...evidence,
  decisions: { items: [] },
  control: { paused: false, block_new: false },
};

it.each([
  [{ stale: true }, "Stale roster"],
  [{ partial: true, hosts_unavailable: ["alpha"] }, "Partial scan"],
] as const)("labels incomplete worker coverage %#", (coverage, label) => {
  mount({ ...clear, workers: { workers: [], ...coverage } });
  expect(screen.getByText(label)).toBeTruthy();
  expect(screen.queryByText("All clear")).toBeNull();
});

it.each([
  [{ partial: true, hosts_unavailable: ["beta"] }, "Partial scan"],
  [{ stale: true }, "Stale roster"],
] as const)("keeps worker attention visible with %s", (coverage, label) => {
  mount({
    ...clear,
    workers: {
      ...coverage,
      workers: [
        {
          host: "alpha",
          pid: 1,
          harness: "codex",
          state: "waiting",
          lifecycle: "needs_captain",
        },
      ],
    },
  });
  const cell = screen.getByText(label).closest(".ov-cell")!;
  expect(cell.querySelector("strong")?.textContent).toBe("1 needs you");
  expect(cell.querySelector("strong")?.classList.contains("warn")).toBe(true);
});

it("keeps the working count and subline on a stale roster", () => {
  mount({
    ...clear,
    workers: {
      stale: true,
      workers: [{ host: "alpha", pid: 1, state: "working", harness: "codex" }],
    },
  });
  const cell = screen.getByText("Stale roster").closest(".ov-cell")!;
  expect(cell.querySelector("strong")?.textContent).toBe("1 working");
  expect(screen.getByText(/1 agent working/)).toBeTruthy();
});

it("requires verified evidence before reporting a quiet machine", () => {
  mount({
    ...clear,
    quota: { providers: [{ provider: "codex", status: "unavailable" }] },
  });
  expect(screen.getByText("All clear")).toBeTruthy();
  expect(screen.getByText("Nothing waiting")).toBeTruthy();
  expect(screen.queryByText("Quota")).toBeNull();
  expect(document.querySelector("#overview .primary")).toBeNull();
});

it.each([
  { shell: null },
  { shell: { hosts_meta: { alpha: host } } },
  { status: null },
  { status: { hosts: [] } },
  { status: { hosts: [{ id: "alpha", data: { metrics: {} } }] } },
  { governor: null },
  { workers: null },
  { workers: { workers: [], hosts_unavailable: ["alpha"] } },
  { decisions: { items: [], account_evidence: "partial" } },
  { decisions: { items: [], coordinator_evidence: "unavailable" } },
  {
    decisions: {
      items: [],
      pressure_coverage: [{ host: "alpha", status: "unavailable" }],
    },
  },
  { decisions: { items: [], stale: true } },
  { control: null },
  { decisions: null },
  { decisions: {} },
  {
    decisions: {
      items: [
        {
          source: "Operator evidence",
          severity: "info",
          title: "Operator evidence incomplete",
        },
      ],
    },
  },
])("keeps incomplete checks out of the all-clear verdict (%#)", (missing) => {
  mount({ ...clear, ...missing });
  expect(screen.getByText("Some checks are unavailable")).toBeTruthy();
  expect(screen.getByRole("button", { name: "View details" })).toBeTruthy();
  expect(screen.queryByText("All clear")).toBeNull();
});
it("keeps old clear decisions neutral while revalidating", () => {
  mount(clear, true, true);
  expect(screen.getByText("Checking your machines…")).toBeTruthy();
  const waiting = screen.getByRole("button", { name: /Needs you/ });
  expect(
    within(waiting).getByText("Checking…").classList.contains("good"),
  ).toBe(false);
  expect(screen.queryByText("Nothing waiting")).toBeNull();
});
it("opens the affected machine when offline, even with incomplete decisions", async () => {
  const user = userEvent.setup();
  const { open } = mount({
    ...clear,
    decisions: null,
    status: { hosts: [{ id: "alpha", error: "offline" }] },
  });
  expect(screen.getByText("0/1 online").classList.contains("bad")).toBe(true);
  await user.click(screen.getByRole("button", { name: "View machine" }));
  expect(open).toHaveBeenCalledWith(
    "Host engine bay",
    "alpha",
    expect.any(Function),
  );
});
it("resets copy feedback and offers manual selection on failure", async () => {
  const user = userEvent.setup();
  mount({ ...clear, workers: { workers: [] } });
  const button = screen.getByRole("button", {
    name: "Copy codex",
  });
  vi.useFakeTimers();
  await act(async () => {
    fireEvent.click(button);
  });
  expect(button.textContent).toBe("Copied");
  act(() => vi.advanceTimersByTime(2000));
  expect(button.textContent).toBe("Copy");
  vi.useRealTimers();
  vi.spyOn(navigator.clipboard, "writeText").mockRejectedValue(
    new Error("denied"),
  );
  await user.click(button);
  expect(button.textContent).toBe("Select and copy");
  expect(window.getSelection()?.toString()).toBe("codex");
});

it("flags low disk without overriding connectivity or local admission", () => {
  mount({
    ...clear,
    status: {
      hosts: [
        {
          id: "alpha",
          data: { metrics: { ...metrics, free_disk_bytes: GIB } },
        },
      ],
    },
  });
  expect(screen.getByText("1 machine needs attention")).toBeTruthy();
  expect(screen.getByText("1/1 online").classList.contains("good")).toBe(true);
  expect(screen.getByText("Disk low")).toBeTruthy();
  expect(screen.getByText("1 under pressure")).toBeTruthy();
});
it("counts an offline and a pressured host once each and prioritises the offline one", async () => {
  const user = userEvent.setup();
  const { open } = mount({
    ...clear,
    shell: {
      meta: { config_loaded: true },
      hosts_meta: { alpha: { ...host, connection_kind: "local" }, beta: host },
    },
    governor: { state: "YELLOW" },
    status: {
      hosts: [...clear.status.hosts, { id: "beta", error: "offline" }],
    },
  });
  expect(screen.getByText("2 machines need attention")).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "View machine" }));
  expect(open).toHaveBeenCalledWith(
    "Host engine bay",
    "beta",
    expect.any(Function),
  );
});

it("keeps sparkbars non-negative with skewed workers and renders all five quota bars accurately", () => {
  const workers = Array.from({ length: 64 }, (_, i) => ({
    host: i < 32 ? "alpha" : "beta",
    pid: 100 + i,
    harness: "codex",
    state: i < 62 ? "working" : "idle",
    current_action:
      i < 62 ? "Thinking" : i === 62 ? "Waiting for user" : "Idle",
  }));
  mount({
    ...clear,
    quota: {
      providers: [
        {
          provider: "codex",
          remaining_percent: 91,
        },
        {
          provider: "claude",
          remaining_percent: 0,
        },
        {
          provider: "agy",
          remaining_percent: 50,
        },
        {
          provider: "cursor",
          remaining_percent: 71,
        },
        {
          provider: "kiro",
          remaining_percent: 100,
        },
      ],
    },
    workers: { workers },
  });
  const workersCell = screen.getByRole("button", { name: /Workers/ });
  const fills = workersCell.querySelectorAll(".ov-spark-fill");
  expect(fills.length).toBe(3);
  for (const el of fills) {
    expect(Number(el.getAttribute("width"))).toBeGreaterThanOrEqual(0);
  }
  const quotaCell = screen.getByRole("button", { name: /Quota/ });
  expect(quotaCell.querySelectorAll(".ov-spark-track").length).toBe(5);
  expect(quotaCell.querySelectorAll(".ov-spark-fill").length).toBe(4);
});

it("shows doctor results as pass, warn and fail words beside the step", () => {
  mount({
    ...clear,
    workers: { workers: [] },
    toolMatrix: {
      codex: { hosts: { alpha: { present: false } } },
      claude: { hosts: { alpha: { present: true } } },
    },
    status: {
      hosts: [
        {
          id: "alpha",
          data: {
            metrics: {
              ...metrics,
              ram_used_bytes: 30 * GIB,
              free_disk_bytes: 5 * GIB,
              swap_used_bytes: undefined,
            },
          },
        },
      ],
    },
    governor: { state: "RED", reasons: ["Disk below floor"] },
  });
  const doctor = screen.getByLabelText("Doctor results");
  expect([...doctor.children].map((row) => row.textContent)).toEqual([
    "MachineOnline",
    "RAMCaution",
    "SwapNot reported",
    "DiskCritical",
    "AgentsClaude",
  ]);
  expect(doctor.querySelectorAll(".ov-icon.bad")).toHaveLength(1);
  expect(screen.getByRole("button", { name: "Run doctor" })).toBeTruthy();
});

it("never calls step 2 done beside an amber check row", () => {
  mount({
    ...clear,
    workers: { workers: [] },
    toolMatrix: { codex: { hosts: { alpha: { present: false } } } },
  });
  const doctor = screen.getByLabelText("Doctor results");
  expect(doctor.lastElementChild?.textContent).toBe("AgentsNone installed");
  expect(screen.getByText("Checks ran · 1 needs attention")).toBeTruthy();
  expect(screen.queryByText("The checks are done.")).toBeNull();
  // The headline agrees with the step instead of saying all clear.
  expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
    "Setup incomplete",
  );
  expect(document.body.textContent).not.toMatch(/healthy|All clear/i);
});

it("keeps the headline clear and step 2 done for a GREEN machine with high swap", () => {
  window.localStorage.setItem("keel.overview.setup", "show");
  mount({
    ...clear,
    workers: { workers: [] },
    toolMatrix: { codex: { hosts: { alpha: { present: true } } } },
    status: {
      hosts: [
        {
          id: "alpha",
          data: { metrics: { ...metrics, swap_used_bytes: 4 * GIB } },
        },
      ],
    },
  });
  expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
    "All clear",
  );
  // The swap reading stays visible as advice, without an amber row.
  const doctor = screen.getByLabelText("Doctor results");
  expect([...doctor.children].map((row) => row.textContent)).toEqual([
    "MachineOnline",
    "RAMOK",
    "SwapSwap high",
    "DiskOK",
    "AgentsCodex",
  ]);
  expect(doctor.querySelectorAll(".ov-icon.warn, .ov-icon.bad")).toHaveLength(
    0,
  );
  expect(screen.getByText("The checks are done.")).toBeTruthy();
  expect(document.body.textContent).not.toMatch(/needs? attention/);
});

it("keeps step 2 incomplete while a decision is open and checks pass", () => {
  window.localStorage.setItem("keel.overview.setup", "show");
  mount({
    ...clear,
    workers: { workers: [] },
    decisions: { items: [decision] },
  });
  expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
    "Needs you · 1",
  );
  const step = screen.getAllByRole("listitem")[1];
  expect(step.textContent).toContain("Checks ran · Needs you · 1");
  expect(screen.queryByText("The checks are done.")).toBeNull();
  expect(step.querySelector(".sr-only")?.textContent).toBe(
    "Needs attention · ",
  );
  expect(step.classList.contains("is-done")).toBe(false);
});

it("drops the checkmark and Complete status beside an amber row", () => {
  mount({
    ...clear,
    workers: { workers: [] },
    toolMatrix: { codex: { hosts: { alpha: { present: false } } } },
  });
  const step = screen.getAllByRole("listitem")[1];
  expect(step.classList.contains("is-done")).toBe(false);
  expect(step.querySelector(".ov-step-number")?.textContent).toBe("2");
  expect(step.textContent).not.toContain("Complete");
});

it("says quota is not reported for a fleet instead of drawing dashes", () => {
  mount({
    ...clear,
    shell: {
      meta: { config_loaded: true },
      hosts_meta: { alpha: host, beta: host },
    },
    quota: { providers: [{ provider: "codex", status: "unavailable" }] },
  });
  expect(screen.getByRole("button", { name: /Quota/ }).textContent).toBe(
    "QuotaNot reportedNo provider shared its usage",
  );
});

it("stops saying Checking once a silent machine has had its turn", () => {
  mount({ ...clear, status: { hosts: [] } });
  for (const name of [/^Machines/, /^Capacity/])
    expect(
      within(screen.getByRole("button", { name })).getByText("Not reported"),
    ).toBeTruthy();
  expect(screen.queryByText("Checking…")).toBeNull();
});

it("never paints a Working count or its spark segment green", () => {
  mount({
    ...evidence,
    workers: {
      working: 1,
      workers: [{ host: "alpha", pid: 1, state: "working", harness: "codex" }],
    },
    decisions: { items: [] },
  });
  const value = screen
    .getAllByText("1 working")
    .find((node) => node.tagName === "STRONG")!;
  expect(value.closest(".ov-cell")).toBeTruthy();
  expect(value.classList.contains("good")).toBe(false);
  const cell = value.closest(".ov-cell")!;
  expect(cell.querySelector(".ov-spark-fill.good")).toBeNull();
  expect(cell.querySelector(".ov-spark-fill.accent")).toBeTruthy();
});

// Spec 43: deterministic single-machine and multi-machine acceptance.
const captainWorker = {
  host: "workstation-a",
  pid: 42,
  harness: "codex",
  state: "waiting",
  lifecycle: "needs_captain",
};
function modeEvidence(multi = false) {
  const hosts = multi ? ["workstation-a", "node-b"] : ["workstation-a"];
  return {
    ...clear,
    quota: null,
    shell: {
      meta: { config_loaded: true },
      hosts_meta: Object.fromEntries(
        hosts.map((id, i) => [
          id,
          { ...host, connection_kind: i ? "ssh" : "local" },
        ]),
      ),
    },
    status: { hosts: hosts.map((id) => ({ id, data: { metrics } })) },
    network: { hosts: hosts.map((id) => ({ id, data: { latest: sample } })) },
    governor: { state: "GREEN", allow_background_spawns: true, reasons: [] },
    workers: {
      workers: [{ ...captainWorker, lifecycle: "working", state: "working" }],
    },
  };
}
function cell(label: string) {
  return within(
    screen.getByRole("region", { name: "Control summary" }),
  ).getByRole("button", { name: new RegExp(`^${label}`) });
}
for (const multi of [false, true]) {
  const mode = multi ? "multi-machine" : "single-machine";
  it.each(["waiting", "legacy-waiting", "mixed", "decision"])(
    `${mode} OQ-1: %s reserves amber for an open request`,
    (kind) => {
      const base = modeEvidence(multi);
      const worker = {
        ...captainWorker,
        host: multi ? "node-b" : "workstation-a",
        lifecycle: kind === "legacy-waiting" ? undefined : "waiting",
      };
      mount({
        ...base,
        workers: {
          workers:
            kind === "mixed"
              ? [worker, { ...base.workers.workers[0], pid: 43 }]
              : [worker],
        },
        decisions: {
          items:
            kind === "decision"
              ? [{ ...decision, worker_id: `${worker.host}:42` }]
              : [],
        },
      });
      const workersCell = cell("Workers");
      expect(workersCell.querySelector(".good")).toBeNull();
      if (kind === "decision") {
        expect(workersCell.querySelector("strong.warn")).toBeTruthy();
        expect(workersCell.textContent).toContain("1 needs you");
      } else {
        expect(workersCell.querySelector(".warn")).toBeNull();
        expect(workersCell.textContent).toContain("1 waiting");
      }
    },
  );
  it.each(["worker-only", "matching", "unrelated"])(
    `${mode} K03: %s counts and links the request once`,
    (kind) => {
      const worker = {
        ...captainWorker,
        host: multi ? "node-b" : "workstation-a",
      };
      const items =
        kind === "worker-only"
          ? []
          : [
              {
                ...decision,
                id: "request",
                worker_id:
                  kind === "matching" ? `${worker.host}:42` : "other:42",
              },
            ];
      const { show } = mount({
        ...modeEvidence(multi),
        workers: { workers: [worker] },
        decisions: { items },
      });
      expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
        `Needs you · ${kind === "unrelated" ? 2 : 1}`,
      );
      expect(cell("Workers").querySelector(".warn")).toBeTruthy();
      expect(cell("Workers").querySelector(".bad")).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: "Review" }));
      expect(show).toHaveBeenLastCalledWith(
        kind === "worker-only" ? "workers" : "decisions",
      );
    },
  );
  it(`${mode} K03: clears only when worker and decision are resolved`, () => {
    const base = modeEvidence(multi);
    const worker = {
      ...captainWorker,
      host: multi ? "node-b" : "workstation-a",
    };
    const context = {
      view: "overview",
      factory: "",
      connected: true,
      unavailable: 0,
      show: vi.fn(),
      open: vi.fn(),
      e: {
        ...base,
        workers: { workers: [worker] },
        decisions: { items: [{ ...decision, worker_id: `${worker.host}:42` }] },
      },
    } as unknown as Console;
    const { rerender } = render(
      <ConsoleProvider value={context}>
        <OverviewView />
      </ConsoleProvider>,
    );
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
      "Needs you · 1",
    );
    const update = (e: Console["e"]) =>
      rerender(
        <ConsoleProvider value={{ ...context, e }}>
          <OverviewView />
        </ConsoleProvider>,
      );
    update({ ...context.e, decisions: { items: [] } });
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
      "Needs you · 1",
    );
    update({ ...context.e, workers: base.workers });
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
      "Needs you · 1",
    );
    update({ ...context.e, workers: base.workers, decisions: { items: [] } });
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
      "All clear",
    );
  });
  it.each([{ paused: true }, { block_new: true }, { pause_dispatch: true }])(
    `${mode}: stop dominates and suppresses every green status (%#)`,
    (flags) => {
      mount({
        ...modeEvidence(multi),
        control: { ...flags, reason: "maintenance" },
        workers: { workers: [captainWorker] },
      });
      expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
        "Emergency stop active",
      );
      expect(cell("Capacity").textContent).toContain("Stopped");
      expect(screen.getAllByText(/maintenance/).length).toBeGreaterThan(0);
      expect(
        document.querySelectorAll("#overview .good, #overview .spark-good"),
      ).toHaveLength(0);
      expect(cell("Workers").querySelector(".warn")).toBeTruthy();
    },
  );
  it(`${mode}: stale roster is historical and cannot clear the headline`, () => {
    mount({
      ...modeEvidence(multi),
      workers: { ...modeEvidence(multi).workers, stale: true },
    });
    expect(screen.queryByText("All clear")).toBeNull();
    expect(cell("Workers").textContent).toMatch(/stale/i);
  });
  it(`${mode}: stale empty decisions are not an affirmative empty queue`, () => {
    mount({ ...modeEvidence(multi), decisions: { items: [], stale: true } });
    expect(screen.queryByText("All clear")).toBeNull();
    expect(cell("Needs you").querySelector(".good")).toBeNull();
  });
  it(`${mode}: disconnected snapshot cannot say All clear`, () => {
    mount(modeEvidence(multi), false);
    expect(screen.queryByText("All clear")).toBeNull();
    expect(screen.getByText(/snapshot \(disconnected\)/)).toBeTruthy();
  });
}
it("single-machine: revoke-L3 is restricted rather than a dispatch stop", () => {
  mount({
    ...modeEvidence(),
    control: { paused: false, block_new: false, revoke_l3: true },
  });
  expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
    "Autonomous actions revoked",
  );
  expect(screen.queryByText("Stopped")).toBeNull();
});
it("single-machine: stale-only quota cannot claim Available", () => {
  mount({
    ...modeEvidence(),
    quota: {
      providers: [{ provider: "codex", remaining_percent: 90, stale: true }],
    },
  });
  expect(cell("Quota").textContent).toContain("Old readings");
  expect(cell("Quota").querySelector(".good")).toBeNull();
});
it("multi-machine: partial worker scans do not fall back to metrics counts", () => {
  const base = modeEvidence(true);
  mount({
    ...base,
    status: {
      hosts: base.status.hosts.map((h) => ({
        ...h,
        data: { metrics: { ...metrics, active_workers: 7 } },
      })),
    },
    workers: { ...base.workers, hosts_unavailable: ["node-b"] },
  });
  expect(cell("Workers").textContent).toMatch(/node-b.*unavailable/);
  const card = screen.getByRole("button", { name: /^node-b\b/ });
  expect(card.textContent).toContain("Workers not reported");
  expect(card.textContent).not.toContain("7 workers");
});
it.each(["offline", "pressure", "disk"])(
  "multi-machine: remote %s agrees across headline and Capacity",
  (kind) => {
    const base = modeEvidence(true);
    mount({
      ...base,
      status: {
        hosts: [
          base.status.hosts[0],
          kind === "offline"
            ? { id: "node-b", error: "ssh timeout" }
            : {
                id: "node-b",
                data: {
                  metrics: {
                    ...metrics,
                    ...(kind === "pressure"
                      ? { active_memory_pressure: true }
                      : { free_disk_bytes: GIB }),
                  },
                },
              },
        ],
      },
    });
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
      "1 machine needs attention",
    );
    expect(cell("Capacity").textContent).not.toContain(
      "Background spawns allowed",
    );
    expect(cell("Capacity").textContent).not.toContain("Ready");
  },
);
it.each(["gateway", "gateway_mtu", "ipv4", "dns", "https4", "udp"])(
  "multi-machine: network %s failure is not Direct/green",
  (key) => {
    const base = modeEvidence(true);
    mount({
      ...base,
      network: {
        hosts: [
          base.network.hosts[0],
          { id: "node-b", data: { latest: { ...sample, [key]: false } } },
        ],
      },
    });
    expect(cell("Network").querySelector(".bad")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: /^node-b\b/ }).textContent,
    ).not.toMatch(/Direct/);
  },
);
it("multi-machine: missing receipt remains in the network denominator", () => {
  const base = modeEvidence(true);
  mount({ ...base, network: { hosts: [base.network.hosts[0]] } });
  expect(cell("Network").textContent).toContain("1 of 2 direct");
  expect(cell("Network").querySelector(".good")).toBeNull();
});

it("multi-machine K03: equal PIDs and duplicate roster rows do not merge distinct hosts", () => {
  const remote = { ...captainWorker, host: "node-b" };
  mount({
    ...modeEvidence(true),
    workers: { workers: [captainWorker, remote, remote] },
    decisions: { items: [{ ...decision, worker_id: "workstation-a:42" }] },
  });
  expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
    "Needs you · 2",
  );
  expect(
    screen.getByRole("button", { name: /1 worker needs input/ }),
  ).toBeTruthy();
});
it("multi-machine: Sync fleet opens one guarded plan", () => {
  const plan = vi.fn();
  const context = {
    view: "overview",
    factory: "",
    connected: true,
    e: modeEvidence(true),
    plan,
  } as unknown as Console;
  render(
    <ConsoleProvider value={context}>
      <OverviewView />
    </ConsoleProvider>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Sync fleet" }));
  expect(plan.mock.calls).toEqual([["fleet.sync"]]);
});
it("multi-machine: newly declared host remains unknown until measured", () => {
  const base = modeEvidence(true);
  mount({ ...base, status: { hosts: [base.status.hosts[0]] } });
  expect(
    screen.getByRole("button", { name: /^node-b\b/ }).textContent,
  ).toContain("Unknown");
  expect(screen.queryByText("All clear")).toBeNull();
  expect(cell("Machines").querySelector("strong.good")).toBeNull();
});
it("single-machine: stop remains visible through setup and loading, without green milestones", () => {
  localStorage.setItem("keel.overview.setup", "show");
  mount({
    ...modeEvidence(),
    overviewChecking: true,
    control: { paused: true, reason: "maintenance" },
    loops: [{ milestone_id: "example-task", stage: "build", state: "running" }],
  });
  expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
    "Emergency stop active",
  );
  expect(
    document.querySelectorAll(
      "#overview .good, #overview .ov-onboard .is-done",
    ),
  ).toHaveLength(0);
  expect(screen.queryByText("The checks are done.")).toBeNull();
});
it("single-machine: missing limits keeps measured values and explains the missing policy", () => {
  const base = modeEvidence();
  mount({
    ...base,
    shell: {
      ...base.shell,
      hosts_meta: { "workstation-a": { connection_kind: "local" } },
    },
  });
  expect(screen.getAllByText("Limits not configured")).toHaveLength(3);
  expect(screen.getByText("23/36G")).toBeTruthy();
});
it.each([false, true])(
  "retained decisions are visibly stale, including pending worker requests (%s)",
  (request) => {
    const context = {
      view: "overview",
      factory: "",
      connected: true,
      decisionsStale: true,
      e: {
        ...modeEvidence(),
        decisions: {
          items: request
            ? [{ ...decision, worker_id: "workstation-a:42" }]
            : [],
        },
        workers: {
          workers: request ? [captainWorker] : modeEvidence().workers.workers,
        },
      },
    } as unknown as Console;
    render(
      <ConsoleProvider value={context}>
        <OverviewView />
      </ConsoleProvider>,
    );
    expect(screen.queryByText("All clear")).toBeNull();
    expect(cell("Needs you").textContent).toContain("Stale decisions");
    expect(cell("Needs you").querySelector(".good")).toBeNull();
    if (request)
      expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
        "Needs you · 1",
      );
  },
);

it.each([false, true])(
  "single-machine: stop inspector keeps raw resource admission (%s)",
  (missingGovernor) => {
    const base = modeEvidence();
    const context = {
      view: "overview",
      factory: "",
      connected: true,
      e: {
        ...base,
        control: { paused: true, reason: "maintenance" },
        governor: missingGovernor
          ? null
          : {
              ...base.governor,
              state: "RED",
              stopped: true,
              resource_admission: { state: "GREEN" },
            },
      },
      open: vi.fn(),
    } as unknown as Console;
    render(
      <ConsoleProvider value={context}>
        <OverviewView />
        <StopBanner />
      </ConsoleProvider>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Review stop" }));
    const draw = vi.mocked(context.open).mock.calls[0][2];
    const { container } = render(
      <ConsoleProvider value={context}>{draw(context)}</ConsoleProvider>,
    );
    expect(container.textContent).toContain("maintenance");
    expect(container.textContent).toContain("keel stop --clear");
    expect(container.querySelector(".good")).toBeNull();
    expect(screen.getByRole("alert").textContent).toContain("maintenance");
    if (!missingGovernor)
      expect(container.textContent).toContain("Resource admission: GREEN");
  },
);
it.each([false, true])(
  "single-machine: worker-only Decisions queue stays actionable with known=%s",
  (known) => {
    const show = vi.fn();
    const context = {
      view: "decisions",
      factory: "",
      connected: true,
      e: {
        ...modeEvidence(),
        decisions: known ? { items: [] } : null,
        workers: { workers: [captainWorker] },
      },
      show,
    } as unknown as Console;
    render(
      <ConsoleProvider value={context}>
        <DecisionsView />
      </ConsoleProvider>,
    );
    expect(screen.queryByText("Nothing needs you")).toBeNull();
    expect(screen.queryByText("Nothing waiting on you.")).toBeNull();
    expect(screen.getByText("Needs you · 1")).toBeTruthy();
    fireEvent.click(
      screen.getByRole("button", { name: /1 worker needs input/ }),
    );
    expect(show).toHaveBeenCalledWith("workers");
  },
);
it.each([false, true])(
  "single-machine: factory-scoped worker attention is included=%s",
  (included) => {
    const context = {
      view: "overview",
      factory: "project-a",
      connected: true,
      e: {
        ...modeEvidence(),
        workers: {
          workers: [
            { ...captainWorker, factory: included ? "project-a" : "project-b" },
          ],
        },
      },
    } as unknown as Console;
    render(
      <ConsoleProvider value={context}>
        <OverviewView />
      </ConsoleProvider>,
    );
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
      included ? "Needs you · 1" : "All clear",
    );
  },
);
it("multi-machine: stop clear restores underlying pressure and preserves remote activity", () => {
  const base = modeEvidence(true);
  const context = {
    view: "overview",
    factory: "",
    connected: true,
    e: { ...base, control: { paused: true, reason: "maintenance" } },
  } as unknown as Console;
  const { rerender } = render(
    <ConsoleProvider value={context}>
      <OverviewView />
    </ConsoleProvider>,
  );
  expect(cell("Workers").textContent).toContain("1 working");
  expect(
    screen.getByRole("button", { name: /^node-b\b/ }).textContent,
  ).not.toContain("Stopped");
  rerender(
    <ConsoleProvider
      value={{
        ...context,
        e: {
          ...context.e,
          ...base,
          governor: {
            state: "YELLOW",
            reasons: ["Memory pressure"],
            allow_background_spawns: false,
          },
        },
      }}
    >
      <OverviewView />
    </ConsoleProvider>,
  );
  expect(screen.queryByText("Emergency stop active")).toBeNull();
  expect(cell("Capacity").textContent).toContain("under pressure");
  expect(screen.queryByText("All clear")).toBeNull();
});
it("multi-machine: remote timeline and keyboard card route to the correct host", () => {
  const remote = { ...captainWorker, host: "node-b" };
  const pin = vi.fn();
  const open = vi.fn();
  const context = {
    view: "overview",
    factory: "",
    connected: true,
    e: { ...modeEvidence(true), workers: { workers: [captainWorker, remote] } },
    pin,
    open,
  } as unknown as Console;
  render(
    <ConsoleProvider value={context}>
      <OverviewView />
    </ConsoleProvider>,
  );
  fireEvent.click(
    screen.getByRole("button", { name: /Watch Codex #42 · node-b/ }),
  );
  expect(pin).toHaveBeenCalledWith(remote);
  fireEvent.keyDown(screen.getByRole("button", { name: /^node-b\b/ }), {
    key: "Enter",
  });
  expect(open).toHaveBeenCalledWith(
    "Host engine bay",
    "node-b",
    expect.any(Function),
  );
});
