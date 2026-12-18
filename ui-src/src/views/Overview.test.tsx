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
    "2 things need you",
  );
  expect(
    screen.getByText("1 machine online · 1 agent working · updated 12:34"),
  ).toBeTruthy();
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
  const clock = screen.getByText(/updated 12:35/);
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
  expect(screen.getByText("Disk below floor")).toBeTruthy();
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
  expect(screen.getByText("1 thing needs you")).toBeTruthy();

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
  expect(within(card).getAllByText("OK").length).toBeGreaterThanOrEqual(3);
  expect(within(card).queryByText("Swap high")).toBeNull();
  expect(within(card).queryByText("Swap RED")).toBeNull();
  expect(within(card).queryByText("Critical")).toBeNull();
});

const clear = {
  ...evidence,
  decisions: { items: [] },
  control: { paused: false, block_new: false },
};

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
  expect(screen.getByText("Ready")).toBeTruthy();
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
