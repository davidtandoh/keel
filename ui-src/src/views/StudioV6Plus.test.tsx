import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
import { afterAll, afterEach, expect, it, vi } from "vitest";
import * as api from "../api";
import { SidebarRail } from "../components/Strip";
import { WorkerDock } from "../components/WorkerDock";
import type { Evidence } from "../console/model";
import { ConsoleProvider, VIEWS, type Console } from "../console/store";
import { ExperimentsSheet, ProposalsHousekeepSheet } from "./MethodEvidence";
import { OverviewView } from "./Overview";
import { WorkersView } from "./Workers";

// The stage motion clock reads this query when the views are imported.
vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
afterEach(cleanup);
afterAll(() => vi.unstubAllGlobals());

function mount(
  view: ReactElement,
  evidence: Partial<Evidence> = {},
  context: Partial<Omit<Console, "e">> = {},
) {
  const value = {
    view: "overview",
    factory: "",
    ...context,
    e: { factories: [], loops: [], ...evidence },
  };
  return render(
    <ConsoleProvider value={value as Console}>{view}</ConsoleProvider>,
  );
}

it("groups exactly eight views into the four quiet rail sections", () => {
  mount(<SidebarRail open onClose={vi.fn()} />);
  const rail = within(
    screen.getByRole("complementary", { name: "Keel navigation" }),
  );
  const groups = {
    Operate: ["Overview", "Floor 3D", "Workers"],
    Improve: ["Method", "Flows"],
    Work: ["Projects"],
    System: ["Machines", "Network"],
  };
  expect(VIEWS).toHaveLength(8);
  expect(rail.getAllByRole("heading").map((h) => h.textContent)).toEqual(
    Object.keys(groups),
  );
  for (const [name, labels] of Object.entries(groups)) {
    const nav = within(rail.getByRole("navigation", { name }));
    expect(nav.getAllByRole("button").map((b) => b.textContent)).toEqual(
      labels,
    );
  }
});

it("separates Health from System and keeps running jobs neutral", () => {
  mount(<SidebarRail open onClose={vi.fn()} />, {
    jobs: [{ status: "running" }],
  });
  expect(screen.getByText("Health").closest("summary")).toBeTruthy();
  expect(screen.getByText("System").tagName).toMatch(/^H[1-6]$/);
  const jobs = screen.getByRole("button", { name: /Jobs/ });
  const count = within(jobs).getByLabelText("1 running");
  expect(count.textContent).toBe("1");
  expect(count.matches(".warn, .bad")).toBe(false);
});

it.each([
  {
    state: null,
    health: "No hosts declared",
    counts: [0, 0, 0],
    progress: "0/3 complete",
  },
  {
    state: "GREEN",
    health: "1/1 online",
    counts: [1, 0, 0],
    progress: "2/3 complete",
  },
  {
    state: "YELLOW",
    health: "1/1 online",
    counts: [0, 1, 0],
    progress: "2/3 complete",
  },
  {
    state: "RED",
    health: "1/1 online",
    counts: [0, 0, 1],
    progress: "2/3 complete",
  },
])(
  "shows control counts and ordered first-run steps with zero workers ($health, $state)",
  ({ state, health, counts, progress }) => {
    mount(<OverviewView />, {
      shell: {
        hosts_meta: state ? { alpha: {} } : {},
        meta: { config_loaded: Boolean(state) },
      },
      status: { hosts: state ? [{ id: "alpha", data: {} }] : [] },
      governor: state ? { state } : null,
      workers: { workers: [] },
      decisions: {
        items: state
          ? [{ source: "keel_job", title: "Review job", severity: "warning" }]
          : [],
      },
    });
    const summary = within(
      screen.getByRole("region", { name: "Control summary" }),
    );
    expect(summary.getByText("Fleet Health")).toBeTruthy();
    expect(summary.getByText(health)).toBeTruthy();
    const admission = within(
      summary.getByRole("button", { name: /Graduated Admission/ }),
    );
    for (const [index, color] of ["Green", "Yellow", "Red"].entries()) {
      expect(admission.getByText(`${color} ${counts[index]}`)).toBeTruthy();
    }
    const waiting = within(
      summary.getByRole("button", { name: /Waiting Decisions/ }),
    );
    expect(waiting.getByText(state ? "1 waiting" : "0 clear")).toBeTruthy();

    const strip = within(
      screen.getByRole("region", { name: "First-run onboarding" }),
    );
    expect(
      strip
        .getAllByText(/^(Init|Doctor|First Worker)$/)
        .map((step) => step.textContent),
    ).toEqual(["Init", "Doctor", "First Worker"]);
    expect(
      strip.getByText(
        "keel init --profile laptop --output ~/.config/keel/fleet.yaml --apply",
        { selector: "code" },
      ),
    ).toBeTruthy();
    expect(strip.getByText(progress)).toBeTruthy();
  },
);

const agent = { host: "alpha", harness: "codex", pid: 41, state: "working" };

it("routes Watch, Take over and Hand back to the correct roster worker", async () => {
  const user = userEvent.setup();
  const human = { ...agent, pid: 42, state: "human_driving" };
  const local = { ...agent, pid: 43 };
  const pin = vi.fn();
  const takeover = vi.fn();
  const handback = vi.fn();
  mount(
    <WorkersView host="" onHost={vi.fn()} />,
    { workers: { workers: [agent, human, local] } },
    {
      view: "workers",
      controlled: { "alpha:43": true },
      pin,
      takeover,
      handback,
    },
  );
  expect(screen.getByRole("columnheader", { name: "Controller" })).toBeTruthy();
  for (const worker of [agent, human, local]) {
    const row = within(
      screen.getByRole("row", { name: new RegExp(`codex · ${worker.pid}`) }),
    );
    const isAgent = worker === agent;
    expect(
      row.getByRole("cell", { name: isAgent ? "Agent" : "Human takeover" }),
    ).toBeTruthy();
    expect(
      row.queryByRole("button", { name: isAgent ? "Hand back" : "Take over" }),
    ).toBeNull();
    await user.click(row.getByRole("button", { name: "Watch" }));
    await user.click(
      row.getByRole("button", { name: isAgent ? "Take over" : "Hand back" }),
    );
  }
  expect(pin.mock.calls).toEqual([[agent], [human], [local]]);
  expect(takeover.mock.calls).toEqual([[agent]]);
  expect(handback.mock.calls).toEqual([[human], [local]]);
});

it("shows the dock controller and valid actions through takeover and handback", async () => {
  const user = userEvent.setup();
  vi.spyOn(api, "useResource").mockReturnValue({
    data: {},
    loading: false,
    error: "",
  });
  const post = vi
    .spyOn(api, "postJson")
    .mockResolvedValueOnce({ write_enabled: true })
    .mockResolvedValueOnce({});
  render(<WorkerDock workers={[agent]} onWorkers={vi.fn()} revision={0} />);
  const dock = within(
    screen.getByRole("complementary", { name: "Operator Dock" }),
  );
  const watch = () => dock.getByRole("button", { name: "Watch" });
  const takeOver = () => dock.getByRole("button", { name: "Take over" });
  expect(dock.getByText("Agent")).toBeTruthy();
  expect(watch().getAttribute("aria-pressed")).toBe("true");
  expect(dock.queryByRole("button", { name: "Hand back" })).toBeNull();
  await user.click(takeOver());
  const dialog = within(
    screen.getByRole("dialog", { name: "Take over this worker?" }),
  );
  expect(post).not.toHaveBeenCalled();
  await user.type(dialog.getByLabelText("Operator reason"), "Inspect output");
  await user.click(dialog.getByRole("button", { name: "Confirm Take Over" }));
  expect(await dock.findByText("Human takeover")).toBeTruthy();
  expect(watch().getAttribute("aria-pressed")).toBe("false");
  expect(dock.queryByRole("button", { name: "Take over" })).toBeNull();
  await user.click(dock.getByRole("button", { name: "Hand back" }));
  expect(await dock.findByText("Agent")).toBeTruthy();
  expect(watch().getAttribute("aria-pressed")).toBe("true");
  expect(takeOver()).toBeTruthy();
  expect(dock.queryByRole("button", { name: "Hand back" })).toBeNull();
  expect(post.mock.calls.map(([path]) => path)).toEqual([
    "/api/workers/alpha%3A41/takeover",
    "/api/workers/alpha%3A41/handback",
  ]);
});

it("draws both pilot receipt arms with their sample size and provenance", () => {
  render(
    <ExperimentsSheet
      evidence={{
        experiments: [
          {
            title: "Review pilot",
            pilot_label: "Pilot v0.1",
            sample_n: 1,
            provenance: "operator_supplied",
            receipt_file: "review-pilot.json",
            arm_a: { label: "Baseline", accepted: 0, planned: 1, rate: 0 },
            arm_b: { label: "Challenger", accepted: 1, planned: 1, rate: 1 },
          },
        ],
      }}
    />,
  );
  expect(screen.getByText("Pilot v0.1 · N=1")).toBeTruthy();
  expect(screen.getByText("operator supplied")).toBeTruthy();
  expect(screen.getByText("review-pilot.json")).toBeTruthy();
  const chart = screen.getByRole("img", {
    name: "Paired comparison: Arm A Baseline 0/1 (0%) vs Arm B Challenger 1/1 (100%)",
  });
  expect(chart.tagName).toBe("svg");
  expect(within(chart).getByText("Arm A · Baseline")).toBeTruthy();
  expect(within(chart).getByText("Arm B · Challenger")).toBeTruthy();
  const baseline = chart.querySelector("rect.exp-fill-a");
  const challenger = chart.querySelector("rect.exp-fill-b");
  expect(baseline).toBeTruthy();
  expect(challenger).toBeTruthy();
  expect(Number(challenger?.getAttribute("width"))).toBeGreaterThan(
    Number(baseline?.getAttribute("width")),
  );
});

it("ties each proposal and housekeep item to its origin, risk, lifecycle and copyable CLI", async () => {
  const user = userEvent.setup();
  const status =
    "keel proposals status --store proposals --config fleet.json --id review";
  const rollback =
    "keel proposals rollback --store proposals --config fleet.json --grant review.json --apply";
  const dryRun = "keel housekeep --dry-run --json";
  const reclaim = "keel housekeep --tier safe --apply --json";
  render(
    <ProposalsHousekeepSheet
      evidence={{
        proposals: [
          {
            id: "review",
            case: "review",
            origin: "paired_benchmark",
            risk_tier: "review",
            status: "approved",
            affected_items: ["review-model"],
            cli_commands: { status, rollback },
          },
          {
            id: "budget",
            case: "budget",
            origin: "pilot",
            risk_tier: "safe",
            status: "rolled_back",
            affected_items: ["cost-limit"],
          },
        ],
      }}
      housekeep={{
        tier2_proposals: [
          { proposal_id: "archive-review", category: "archives" },
        ],
        candidates: [{ path: "cache/build", reclaimed: true }],
      }}
    />,
  );
  for (const { title, origin, risk, state, item, commands } of [
    {
      title: "Proposal · review",
      origin: "paired benchmark",
      risk: "Review",
      state: "Approved",
      item: "review-model",
      commands: [status, rollback],
    },
    {
      title: "Proposal · budget",
      origin: "pilot",
      risk: "Safe",
      state: "Rolled back",
      item: "cost-limit",
      commands: [],
    },
    {
      title: "Housekeep · archives",
      origin: "Housekeep",
      risk: "Manual",
      state: "Pending",
      item: "archive-review",
      commands: [dryRun],
    },
    {
      title: "Housekeep · Safe auto-reclaim candidates",
      origin: "Housekeep",
      risk: "Safe",
      state: "Applied",
      item: "cache/build",
      commands: [reclaim],
    },
  ]) {
    const card = within(
      screen.getByRole("heading", { name: title }).closest("section")!,
    );
    for (const label of [origin, risk, state, "Affected items", item]) {
      expect(card.getByText(label)).toBeTruthy();
    }
    for (const command of commands) {
      expect(card.getByText(command, { selector: "code" })).toBeTruthy();
      await user.click(card.getByRole("button", { name: `Copy ${command}` }));
      expect(await navigator.clipboard.readText()).toBe(command);
    }
  }
});
