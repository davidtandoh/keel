import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
import { afterAll, afterEach, beforeEach, expect, it, vi } from "vitest";
import * as api from "../api";
import { SidebarRail, StopBanner } from "../components/Strip";
import { WorkerDock } from "../components/WorkerDock";
import type { Evidence } from "../console/model";
import {
  CORE_VIEWS,
  ConsoleProvider,
  VIEWS,
  visibleViews,
  type Console,
} from "../console/store";
import { readCliLease } from "../model";
import { DecisionsView } from "./Decisions";
import { ExperimentsSheet, ProposalsHousekeepSheet } from "./MethodEvidence";
import { OverviewView } from "./Overview";
import { WorkersView } from "./Workers";

// The stage motion clock reads this query when the views are imported.
vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
beforeEach(() => {
  sessionStorage.clear();
  window.localStorage?.removeItem("keel.overview.setup");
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

const railNav = () => {
  const rail = within(
    screen.getByRole("complementary", { name: "Keel navigation" }),
  );
  const sections = Object.fromEntries(
    rail.getAllByRole("heading").map((heading) => [
      heading.textContent,
      within(rail.getByRole("navigation", { name: heading.textContent ?? "" }))
        .getAllByRole("button")
        .map((button) => button.textContent),
    ]),
  );
  return { rail, sections };
};

it("shows only Overview, Workers, Machines and Tracing on the Day-0 rail", async () => {
  const user = userEvent.setup();
  const toggleViews = vi.fn();
  mount(<SidebarRail open onClose={vi.fn()} />, {}, { toggleViews });
  const { rail, sections } = railNav();
  expect(sections).toEqual({
    Operate: ["Overview", "Workers"],
    Improve: ["Tracing"],
    System: ["Machines"],
  });
  const toggle = rail.getByRole("button", { name: /Show all views/ });
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  expect(within(toggle).getByLabelText("6 more views")).toBeTruthy();
  await user.click(toggle);
  expect(toggleViews).toHaveBeenCalledTimes(1);
});

it("keeps the Day-0 rail to four views and lists all ten when expanded", () => {
  expect(CORE_VIEWS).toEqual(["overview", "workers", "machines", "flows"]);
  expect(visibleViews(false, "overview")).toEqual([
    "overview",
    "machines",
    "workers",
    "flows",
  ]);
  expect(visibleViews(true, "overview")).toEqual(VIEWS.map(([id]) => id));
  expect(visibleViews(true, "overview")).toHaveLength(10);
  // The open view and views with work waiting stay listed while collapsed.
  expect(visibleViews(false, "security")).toContain("security");
  expect(visibleViews(false, "overview", ["decisions"])).toContain("decisions");
  expect(visibleViews(false, "overview")).not.toContain("decisions");
});

it("reveals every workspace in the four quiet rail sections when expanded", () => {
  mount(
    <SidebarRail open onClose={vi.fn()} />,
    {},
    { expanded: true, toggleViews: vi.fn() },
  );
  const { rail, sections } = railNav();
  expect(VIEWS).toHaveLength(10);
  expect(sections).toEqual({
    Operate: ["Overview", "Workers", "Decisions", "Floor"],
    Improve: ["Method", "Tracing"],
    Work: ["Projects"],
    System: ["Machines", "Network", "Security"],
  });
  expect(Object.values(sections).flat()).toHaveLength(VIEWS.length);
  expect(
    rail
      .getByRole("button", { name: "Show fewer views" })
      .getAttribute("aria-expanded"),
  ).toBe("true");
});

it("lists a deep-linked secondary view and flags a suggested full rail", () => {
  mount(
    <SidebarRail open onClose={vi.fn()} />,
    {},
    {
      view: "method",
      signals: ["3 hosts declared"],
      toggleViews: vi.fn(),
    },
  );
  const { rail, sections } = railNav();
  expect(sections).toEqual({
    Operate: ["Overview", "Workers"],
    Improve: ["Method", "Tracing"],
    System: ["Machines"],
  });
  expect(
    rail.getByRole("button", { name: "Method" }).getAttribute("aria-current"),
  ).toBe("page");
  const toggle = rail.getByRole("button", { name: /Show all views/ });
  expect(toggle.title).toContain("3 hosts declared");
  expect(
    within(toggle).getByLabelText("5 more views, suggested for this fleet"),
  ).toBeTruthy();
});

it("puts only actionable waiting count on the Decisions rail badge and uses plain rail labels", () => {
  mount(
    <>
      <StopBanner />
      <SidebarRail open onClose={vi.fn()} />
    </>,
    {
      shell: { meta: { config_loaded: true, rung: 1 } },
      control: { paused: true, block_new: true, revoke_l3: true },
      decisions: {
        items: [
          { severity: "urgent", title: "Sign in", source: "keel_account" },
          { severity: "warning", title: "Review job", source: "keel_job" },
          {
            severity: "info",
            title: "Pressure coverage: unavailable",
            source: "Pressure coverage",
          },
        ],
      },
    },
  );
  const decisions = screen.getByRole("button", { name: /Decisions/ });
  expect(within(decisions).getByLabelText("Needs you · 2")).toBeTruthy();
  expect(screen.getByText("Local")).toBeTruthy();
  expect(screen.queryByText(/^R1$/)).toBeNull();
  const stop = screen.getByRole("alert");
  expect(stop.textContent).toContain("Autonomous actions revoked");
  expect(stop.textContent).not.toContain("L3");
});

it("does not badge Decisions for a proposal outside the selected factory", () => {
  mount(
    <SidebarRail open onClose={vi.fn()} />,
    {
      shell: { meta: { config_loaded: true } },
      decisions: {
        items: [],
        mcp_proposals: [
          { proposal_id: "p1", status: "pending_review", factory: "b" },
        ],
      },
    } as Partial<Evidence>,
    { factory: "a" },
  );
  const decisions = screen.queryByRole("button", { name: /Decisions/ });
  expect(decisions?.querySelector("[aria-label^='Needs you']")).toBeFalsy();
});

it("separates Health from System and keeps running jobs neutral", () => {
  mount(
    <SidebarRail open onClose={vi.fn()} />,
    { jobs: [{ status: "running" }] },
    { expanded: true },
  );
  expect(screen.getByText("Health").closest("summary")).toBeTruthy();
  expect(screen.getByText("System").tagName).toMatch(/^H[1-6]$/);
  const jobs = screen.getByRole("button", { name: /Jobs/ });
  const count = within(jobs).getByLabelText("1 running");
  expect(count.textContent).toBe("1");
  expect(count.matches(".warn, .bad")).toBe(false);
});

it("shows the shared fleet headline in the rail footer, never a bare GREEN", () => {
  const decision = { source: "keel_job", severity: "warning", title: "Job" };
  mount(<SidebarRail open onClose={vi.fn()} />, {
    shell: { meta: { config_loaded: true } },
    governor: { state: "GREEN", reasons: [] },
    decisions: { items: [decision, decision] },
  } as Partial<Evidence>);
  const summary = screen.getByText("Health").closest("summary")!;
  const state = summary.querySelector(".rail-state")!;
  expect(state.textContent).toBe("Needs you · 2");
  expect(state.getAttribute("title")).toBe("Needs you · 2");
  expect(state.classList.contains("warn")).toBe(true);
  expect(summary.textContent).not.toMatch(/GREEN|healthy/);
});

it.each([
  // Amber checks keep step 2 from counting as complete, but the walkthrough
  // still moves on to step 3.
  [null, "Set up this machine", 0, 0],
  ["GREEN", "See your first agent", 2, 1],
  ["YELLOW", "See your first agent", 2, 1],
  ["RED", "Check it's ready", 1, 1],
] as const)(
  "only expands the current setup step (%s)",
  async (state, title, current, completed) => {
    const steps0 = (g: ReturnType<typeof within>) => g.getAllByRole("listitem");
    const user = userEvent.setup();
    mount(<OverviewView />, {
      shell: {
        hosts_meta: state ? { alpha: { resources: {} } } : {},
        meta: { config_loaded: Boolean(state) },
      },
      status: {
        hosts: state
          ? [
              {
                id: "alpha",
                data: {
                  metrics: {
                    ram_total_bytes: 100,
                    ram_used_bytes: 30,
                    free_disk_bytes: 1024,
                    swap_used_bytes: 0,
                  },
                },
              },
            ]
          : [],
      },
      governor: state ? { state } : null,
      workers: { workers: [] },
      decisions: { items: [] },
    });
    const guide = within(
      screen.getByRole("region", { name: "First-run onboarding" }),
    );
    expect(
      screen.queryByRole("region", { name: "Control summary" }),
    ).toBeNull();
    expect(guide.getByText(`Setup · ${completed}/3 complete`)).toBeTruthy();
    if (state === "GREEN" || state === "YELLOW")
      expect(steps0(guide)[1].querySelector(".sr-only")?.textContent).toBe(
        "Needs attention · ",
      );
    const steps = guide.getAllByRole("listitem");
    expect(
      steps.map((step) => step.querySelector("strong")?.lastChild?.textContent),
    ).toEqual([
      "Set up this machine",
      "Check it's ready",
      "See your first agent",
    ]);
    expect(steps[current].textContent).toContain(title);
    expect(steps[current].getAttribute("aria-current")).toBe("step");
    expect(guide.getAllByRole("button", { name: /^Copy / })).toHaveLength(1);
    if (current === 1)
      expect(
        guide.getByRole("button", { name: "Copy keel doctor" }),
      ).toBeTruthy();
    await user.click(guide.getByRole("button", { name: "Hide setup" }));
    const summary = within(
      screen.getByRole("region", { name: "Control summary" }),
    );
    expect(
      within(summary.getByRole("button", { name: /Machines/ })).getByText(
        state ? "1/1 online" : "Not reported",
      ),
    ).toBeTruthy();
    if (state)
      expect(
        summary.getByText(
          state === "GREEN"
            ? "Ready"
            : state === "YELLOW"
              ? "1 under pressure"
              : "1 can't take work",
        ),
      ).toBeTruthy();
    expect(summary.getByText("Nothing waiting")).toBeTruthy();
  },
);

const agent = {
  host: "alpha",
  harness: "codex",
  pid: 41,
  state: "working",
  summary: "Run checks",
  branch: "fix",
  cpu_percent: 12,
  rss_mb: 80,
};
function roster(
  workers: (typeof agent)[],
  interactive = true,
  context: Partial<Console> = {},
) {
  const open = vi.fn();
  const value = {
    view: "workers",
    factory: "",
    open,
    pin: vi.fn(),
    takeover: vi.fn(),
    handback: vi.fn(),
    ...context,
    e: {
      factories: [],
      loops: [],
      workers: { workers },
      session: {
        interactive,
        mode: interactive ? "local_interactive" : "read_only",
      },
    },
  } as unknown as Console;
  mount(<WorkersView host="" onHost={vi.fn()} />, value.e, value);
  return value;
}

it("opens workers and routes both kinds of handback to the correct agent", async () => {
  const user = userEvent.setup();
  const human = {
    ...agent,
    pid: 42,
    summary: "Review",
    state: "human_driving",
  };
  const local = { ...agent, pid: 43, summary: "Build" };
  const select = vi.fn();
  const value = roster([agent, human, local], true, {
    controlled: { "alpha:43": true },
    select,
  });
  expect(screen.queryByText("Local interactive")).toBeNull();
  expect(screen.queryByText(/PID|CPU|Take control/)).toBeNull();
  for (const worker of [agent, human, local]) {
    const row = within(
      screen.getByRole("row", { name: new RegExp(worker.summary) }),
    );
    expect(row.getByText("alpha").closest(".worker-host")).toBeTruthy();
    expect(
      row.getByText(worker === agent ? "Working" : "You're in control"),
    ).toBeTruthy();
    await user.click(row.getByText(worker.summary));
    if (worker !== agent)
      await user.click(row.getByRole("button", { name: /Hand back .* on / }));
    else expect(row.queryByRole("button", { name: /Hand back/ })).toBeNull();
  }
  expect(select).toHaveBeenNthCalledWith(1, agent);
  expect(select).toHaveBeenNthCalledWith(2, human);
  expect(select).toHaveBeenNthCalledWith(3, local);
  expect(value.pin).not.toHaveBeenCalled();
  expect(value.takeover).not.toHaveBeenCalled();
  expect(value.handback).toHaveBeenNthCalledWith(1, human);
  expect(value.handback).toHaveBeenNthCalledWith(2, local);
});

it("keeps the session command behind the empty roster's action", async () => {
  const user = userEvent.setup();
  roster([]);
  expect(screen.queryByRole("table")).toBeNull();
  expect(screen.queryByRole("button", { name: "Working only" })).toBeNull();
  expect(screen.getByText("No agents running")).toBeTruthy();
  await user.click(screen.getByText("Start an interactive session instead"));
  await user.click(screen.getByRole("button", { name: "Copy codex" }));
  expect(await navigator.clipboard.readText()).toBe("codex");
});

it("lists real recent runs under an empty roster, and nothing without jobs", () => {
  const open = vi.fn();
  const e = {
    factories: [],
    loops: [],
    workers: { workers: [] },
    session: { interactive: true, mode: "local_interactive" },
    jobs: [
      {
        job_id: "j1",
        status: "success",
        kind: "sync",
        started_utc: "2026-12-18T09:00:00Z",
      },
      {
        job_id: "j2",
        status: "failure",
        kind: "doctor",
        started_utc: "2026-12-18T10:00:00Z",
      },
    ],
  };
  mount(<WorkersView host="" onHost={vi.fn()} />, e as Partial<Evidence>, {
    view: "workers",
    open,
  });
  const runs = screen.getByRole("region", { name: "Recent runs" });
  expect(
    within(runs)
      .getAllByRole("button")
      .map((button) => button.textContent?.split("2026")[0]),
  ).toEqual(["failuredoctor", "successsync"]);
  cleanup();
  roster([]);
  expect(screen.queryByRole("region", { name: "Recent runs" })).toBeNull();
});

it("does not show the empty activity message on a failed request", () => {
  vi.spyOn(api, "useResource").mockReturnValue({
    data: {},
    loading: false,
    error: "Transcript unavailable",
  });
  render(<WorkerDock workers={[agent]} onWorkers={vi.fn()} revision={0} />);
  expect(screen.getByText("Transcript unavailable")).toBeTruthy();
  expect(screen.queryByText(/No transcript activity/)).toBeNull();
});

/** The real `/api/workers/{id}/takeover` contract: a CLI-only lease. */
const cliLease = {
  write_enabled: false,
  terminal_transport: "cli_only",
  mode: "takeover",
  milestone: "m1-feature",
  receipt: {},
};

it("reserves a CLI lease with required milestone, keeps errors inside the dialog, and asserts exact JSON body", async () => {
  const user = userEvent.setup();
  vi.spyOn(api, "useResource").mockReturnValue({
    data: {},
    loading: false,
    error: "",
  });
  const post = vi
    .spyOn(api, "postJson")
    .mockRejectedValueOnce(new Error("Request failed (409). Conflict."))
    .mockResolvedValueOnce(cliLease)
    .mockResolvedValueOnce({
      write_enabled: false,
      mode: "watch",
      milestone: "m1-feature",
    });
  render(
    <WorkerDock
      workers={[{ ...agent, has_loop_lease: true }]}
      onWorkers={vi.fn()}
      revision={0}
      session={{ interactive: true, mode: "local_interactive" }}
    />,
  );
  const dock = within(
    screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  );
  expect(dock.queryByRole("button", { name: "Watch" })).toBeNull();
  const reserve = () => dock.getByRole("button", { name: "Take control" });
  expect(
    dock.getByText("Agent driving", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
  expect(dock.getByRole("tab", { name: "Split" })).toBeTruthy();
  expect(dock.queryByText(/Take over|Human Driving/)).toBeNull();
  expect(dock.queryByRole("button", { name: "Hand back" })).toBeNull();
  await user.click(reserve());
  const dialog = within(screen.getByRole("dialog", { name: "Take control?" }));
  expect(post).not.toHaveBeenCalled();
  expect(
    dialog.getByText(
      "Keel pauses automated work on this task. You continue in your own terminal.",
    ),
  ).toBeTruthy();
  expect(dialog.getByText("Add a task ID to continue.")).toBeTruthy();
  const details = dialog.getByText("Control details").closest("details")!;
  expect(details.open).toBe(false);
  await user.click(dialog.getByText("Control details"));
  expect(details.textContent).not.toMatch(/lease/i);
  expect(details.querySelector("input")).toBeNull();
  expect(dialog.queryByRole("note")).toBeNull();

  const confirm = dialog.getByRole("button", { name: "Take control" });
  await user.type(
    dialog.getByLabelText("Why are you taking over?"),
    "Inspect output",
  );
  expect((confirm as HTMLButtonElement).disabled).toBe(true);

  await user.type(dialog.getByLabelText("Task ID"), "---");
  expect((confirm as HTMLButtonElement).disabled).toBe(true);
  expect(dialog.getByText(/Use 2–64 characters/)).toBeTruthy();

  await user.clear(dialog.getByLabelText("Task ID"));
  await user.type(dialog.getByLabelText("Task ID"), "M1 Feature");
  expect((confirm as HTMLButtonElement).disabled).toBe(false);

  // First click rejects -> error stays visible INSIDE the open dialog.
  await user.click(confirm);
  expect((await dialog.findByRole("alert")).textContent).toContain(
    "Request failed (409). Conflict.",
  );

  // Retry succeeds.
  expect(dock.queryByText("Operator lease active")).toBeNull();
  await user.click(confirm);
  expect(
    await dock.findByText("You're in control", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
  expect(dock.queryByText("Operator lease active")).toBeNull();
  expect(dock.getByText("Continue in your own terminal")).toBeTruthy();
  expect(readCliLease("alpha:41")?.milestone).toBe("m1-feature");
  await user.click(dock.getByText("Details"));
  await user.click(dock.getByText("Continue in your terminal"));
  const note = within(dock.getByRole("note", { name: "CLI attach" }));
  await user.click(
    note.getByRole("button", { name: "Copy codex resume --last" }),
  );
  expect(await navigator.clipboard.readText()).toBe("codex resume --last");
  expect(note.getByText(/own terminal/)).toBeTruthy();
  expect(note.getByText(/m1-feature/)).toBeTruthy();
  expect(
    note.getByText("codex resume --last", { selector: "code" }),
  ).toBeTruthy();
  expect(dock.queryByRole("button", { name: "Take control" })).toBeNull();
  await user.click(dock.getByRole("button", { name: "Hand back" }));
  const handbackDialog = within(
    screen.getByRole("dialog", { name: "Hand back control?" }),
  );
  await user.click(handbackDialog.getByRole("button", { name: "Hand back" }));
  expect(
    await dock.findByText("Agent driving", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
  expect(readCliLease("alpha:41")).toBeNull();
  // Attach instructions fall back to their unreserved form under Details.
  expect(
    dock.getByRole("note", { name: "CLI attach" }).closest(".pane-attach"),
  ).toBeTruthy();
  expect(dock.getByRole("note", { name: "CLI attach" }).textContent).toContain(
    "after taking control",
  );
  expect(reserve()).toBeTruthy();
  expect(post.mock.calls).toEqual([
    [
      "/api/workers/alpha%3A41/takeover",
      { reason: "Inspect output", milestone: "m1-feature", host: "alpha" },
    ],
    [
      "/api/workers/alpha%3A41/takeover",
      { reason: "Inspect output", milestone: "m1-feature", host: "alpha" },
    ],
    [
      "/api/workers/alpha%3A41/handback",
      { reason: "Inspect output", milestone: "m1-feature", host: "alpha" },
    ],
  ]);
});

/** Take control of task m1-feature from the pane and wait for the lease. */
async function reserveTask(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("button", { name: "Take control" }));
  const dialog = within(screen.getByRole("dialog", { name: "Take control?" }));
  const field = dialog.getByLabelText("Task ID") as HTMLInputElement;
  if (field.closest("details")) {
    expect(field.closest("details")?.open).toBe(false);
    expect(field.value).toBe("worker-alpha-41");
    await user.click(dialog.getByText("Control details"));
    await user.clear(field);
  }
  await user.type(dialog.getByLabelText("Task ID"), "m1-feature");
  await user.type(dialog.getByLabelText("Why are you taking over?"), "Inspect");
  await user.click(dialog.getByRole("button", { name: "Take control" }));
  expect(
    await screen.findByText("You're in control", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
}

it("restores persisted CLI lease and milestone across reloads and handles stale lease release", async () => {
  const user = userEvent.setup();
  vi.spyOn(api, "useResource").mockReturnValue({
    data: {},
    loading: false,
    error: "",
  });
  const post = vi
    .spyOn(api, "postJson")
    .mockResolvedValueOnce(cliLease)
    .mockRejectedValueOnce(new Error("Request failed (404). Not Found."));

  const first = render(
    <WorkerDock
      workers={[agent]}
      onWorkers={vi.fn()}
      revision={0}
      session={{ interactive: true, mode: "local_interactive" }}
    />,
  );
  await reserveTask(user);
  first.unmount();

  // Simulate page reload where process probe still reports "working".
  render(
    <WorkerDock
      workers={[agent]}
      onWorkers={vi.fn()}
      revision={1}
      session={{ interactive: true, mode: "local_interactive" }}
    />,
  );
  expect(
    screen.getByText("You're in control", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
  expect(screen.getByText("Control restored")).toBeTruthy();

  await user.click(screen.getByRole("button", { name: "Hand back" }));
  expect(post.mock.calls[1]).toEqual([
    "/api/workers/alpha%3A41/handback",
    { reason: "Operator handback", milestone: "m1-feature", host: "alpha" },
  ]);
  expect((await screen.findByRole("alert")).textContent).toContain("404");
  await user.click(screen.getByRole("button", { name: "Clear saved control" }));
  expect(
    screen.getByText("Agent driving", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
  expect(readCliLease("alpha:41")).toBeNull();
});

it("does not offer Clear saved control when handback fails with generic 400 lock contention or 5xx", async () => {
  const user = userEvent.setup();
  vi.spyOn(api, "useResource").mockReturnValue({
    data: {},
    loading: false,
    error: "",
  });
  vi.spyOn(api, "postJson")
    .mockResolvedValueOnce(cliLease)
    .mockRejectedValueOnce(new Error("Request failed (400). Bad Request."))
    .mockRejectedValueOnce(
      new Error("Request failed (503). Check the host or configuration."),
    );

  render(
    <WorkerDock
      workers={[{ ...agent, has_loop_lease: true }]}
      onWorkers={vi.fn()}
      revision={0}
      session={{ interactive: true, mode: "local_interactive" }}
    />,
  );
  await reserveTask(user);

  await user.click(screen.getByRole("button", { name: "Hand back" }));
  await user.click(
    within(
      screen.getByRole("dialog", { name: "Hand back control?" }),
    ).getByRole("button", { name: "Hand back" }),
  );
  expect((await screen.findByRole("alert")).textContent).toContain("400");
  expect(
    screen.queryByRole("button", { name: "Clear saved control" }),
  ).toBeNull();

  await user.click(screen.getByRole("button", { name: "Hand back" }));
  await user.click(
    within(
      screen.getByRole("dialog", { name: "Hand back control?" }),
    ).getByRole("button", { name: "Hand back" }),
  );
  expect((await screen.findByRole("alert")).textContent).toContain("503");
  expect(
    screen.queryByRole("button", { name: "Clear saved control" }),
  ).toBeNull();
  expect(readCliLease("alpha:41")?.milestone).toBe("m1-feature");
  expect(
    screen.getByText("You're in control", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
});

it("disables row handback while a request is busy", () => {
  roster(
    [agent, { ...agent, summary: "Review", pid: 42, state: "human_driving" }],
    true,
    {
      busyWorkers: { "alpha:41": true, "alpha:42": true },
      pinNotice: "You're controlling 4 agents. Hand one back first.",
    },
  );
  expect(
    screen.getByText("You're controlling 4 agents. Hand one back first."),
  ).toBeTruthy();
  expect(
    (
      screen.getByRole("button", {
        name: /Hand back .* on /,
      }) as HTMLButtonElement
    ).disabled,
  ).toBe(true);
});

it("prefers a backend resume command and blocks reservation when read-only", async () => {
  const user = userEvent.setup();
  vi.spyOn(api, "useResource").mockReturnValue({
    data: {},
    loading: false,
    error: "",
  });
  const post = vi.spyOn(api, "postJson");
  const resumable = {
    ...agent,
    harness: "agy",
    resume_command: "herdr terminal attach keel-41",
  };
  render(
    <WorkerDock
      workers={[resumable]}
      onWorkers={vi.fn()}
      revision={0}
      session={{ interactive: false, mode: "read_only" }}
    />,
  );
  const dock = within(
    screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  );
  expect(
    dock.getByText("Agent driving", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
  const takeControl = dock.getByRole("button", {
    name: "Take control",
  }) as HTMLButtonElement;
  expect(takeControl.disabled).toBe(true);
  expect(takeControl.title).toMatch(/cannot reserve/);
  await user.click(dock.getByText("Details"));
  await user.click(dock.getByText("Continue in your terminal"));
  expect(
    dock.getByText("herdr terminal attach keel-41", { selector: "code" }),
  ).toBeTruthy();
  expect(dock.getByText(/Reported by the session backend/)).toBeTruthy();
  expect(post).not.toHaveBeenCalled();
});

it("draws both pilot receipt arms with their sample size and provenance", () => {
  mount(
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
  mount(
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
    for (const summary of card.queryAllByText(/^Show .*command$/))
      await user.click(summary);
    for (const command of commands) {
      expect(card.getByText(command, { selector: "code" })).toBeTruthy();
      await user.click(card.getByRole("button", { name: `Copy ${command}` }));
      expect(await navigator.clipboard.readText()).toBe(command);
    }
  }
});

it("only celebrates a settled empty decision queue without notices", () => {
  for (const [decisions, checking, clear] of [
    [null, false, false],
    [{ items: [] }, true, false],
    [
      {
        items: [
          { source: "Operator evidence", severity: "info", title: "Missing" },
        ],
      },
      false,
      false,
    ],
    [{ items: [] }, false, true],
  ] as const) {
    mount(
      <DecisionsView />,
      { decisions },
      { view: "decisions", decisionsChecking: checking },
    );
    expect(Boolean(screen.queryByText("Nothing needs you"))).toBe(clear);
    expect(
      Boolean(screen.queryByText("Approvals and sign-ins will appear here.")),
    ).toBe(clear);
    cleanup();
  }
});

it("draws the decision queue as a Day-0 workspace in plain words and separates coverage notices", () => {
  mount(
    <DecisionsView />,
    {
      decisions: {
        items: [
          {
            severity: "urgent",
            source: "keel_account",
            host: "alpha",
            title: "codex: sign_in_required",
            why: "Sign in to keep quota visible.",
          },
          {
            severity: "warning",
            source: "keel_loop",
            host: "alpha",
            title: "Review task",
          },
          {
            severity: "info",
            source: "Operator evidence",
            host: "local",
            title: "Operator evidence incomplete",
          },
        ],
      },
    },
    { view: "decisions" },
  );
  const page = within(screen.getByRole("region", { name: "Decisions" }));
  expect(page.getByRole("heading", { name: "Waiting on you" })).toBeTruthy();
  expect(page.getByText("Needs you · 2 · 1 urgent · 1 notice")).toBeTruthy();
  expect(page.getByText("codex: Sign-in required")).toBeTruthy();
  expect(
    page.getByText("Milestone", { selector: ".decision-source-part" }),
  ).toBeTruthy();
  expect(page.getByText("Coverage & status notices")).toBeTruthy();
  expect(page.queryByText("Loop")).toBeNull();
});

it("only treats explicit /handback missing-lease errors as safe to clear locally", () => {
  expect(
    api.isCertainMissingLeaseError(
      new api.ApiError(
        "/api/auth/session",
        404,
        "Session check unavailable (HTTP 404).",
      ),
    ),
  ).toBe(false);
  expect(
    api.isCertainMissingLeaseError(
      new api.ApiError("/api/workers/alpha%3A41/handback", 400, "lock busy"),
    ),
  ).toBe(false);
  expect(
    api.isCertainMissingLeaseError(
      new api.ApiError(
        "/api/workers/alpha%3A41/handback",
        404,
        "Request failed (404).",
      ),
    ),
  ).toBe(true);
  expect(
    api.isCertainMissingLeaseError(
      new api.ApiError(
        "/api/workers/alpha%3A41/handback",
        400,
        "No active takeover lease",
      ),
    ),
  ).toBe(true);
});

it("does not use an automatic task ID if a scan identifies a managed worker", async () => {
  const user = userEvent.setup();
  vi.spyOn(api, "useResource").mockReturnValue({
    data: {},
    loading: false,
    error: "",
  });
  const dock = (managed: boolean) => (
    <WorkerDock
      workers={[{ ...agent, has_loop_lease: managed }]}
      session={{ interactive: true }}
      revision={0}
      onWorkers={vi.fn()}
    />
  );
  const view = render(dock(false));
  await user.click(screen.getByRole("button", { name: "Take control" }));
  const dialog = within(screen.getByRole("dialog"));
  expect((dialog.getByLabelText("Task ID") as HTMLInputElement).value).toBe(
    "worker-alpha-41",
  );
  view.rerender(dock(true));
  expect((dialog.getByLabelText("Task ID") as HTMLInputElement).value).toBe("");
  expect(
    (dialog.getByRole("button", { name: "Take control" }) as HTMLButtonElement)
      .disabled,
  ).toBe(true);
});
