import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState, type ReactNode } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ConsoleProvider, type Console } from "../console/store";
import { workerKey, type Worker } from "../model";
import { WorkersView } from "./Workers";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
beforeEach(() => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () =>
      Response.json({ projects: [{ name: "sample", path: "/work/sample" }] }),
    ),
  );
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function mount(e: Record<string, unknown> = {}, over: Partial<Console> = {}) {
  const plan = vi.fn();
  function Harness() {
    const [host, setHost] = useState("");
    const [detail, select] = useState<Worker | null>(null);
    const [takeover, requestControl] = useState<{
      key: string;
      sequence: number;
    }>();
    const [drawer, setDrawer] = useState<((c: Console) => ReactNode) | null>(
      null,
    );
    const value = {
      view: "workers",
      detail,
      select,
      takeover: (worker: Worker) =>
        requestControl({ key: workerKey(worker), sequence: 1 }),
      revision: 0,
      paneControls: {
        takeover,
        session: {
          interactive: true,
          mode: "local_interactive",
          capabilities: { nudge: true },
        },
      },
      factory: "",
      unavailable: 0,
      plan,
      show: vi.fn(),
      open: (_: string, __: string, body: (c: Console) => ReactNode) =>
        setDrawer(() => body),
      ...over,
      e: {
        factories: [],
        loops: [],
        workers: { workers: [] },
        session: { interactive: true },
        ...e,
      },
    } as unknown as Console;
    return (
      <ConsoleProvider value={value}>
        <WorkersView host={host} onHost={setHost} />
        {drawer && <aside aria-label="drawer">{drawer(value)}</aside>}
      </ConsoleProvider>
    );
  }
  render(<Harness />);
  return { plan };
}

it("teaches the empty roster and plans a worker only from complete input", async () => {
  const user = userEvent.setup();
  const { plan } = mount();
  expect(screen.queryByRole("table")).toBeNull();
  await user.click(screen.getByRole("button", { name: "Start a worker" }));
  const form = within(await screen.findByRole("dialog"));
  const review = form.getByRole("button", { name: "Review plan" });
  // The project comes from a list, not a typed path.
  await form.findByRole("radio", { name: /sample/ });
  expect(form.queryByLabelText("Folder")).toBeNull();
  await user.click(review);
  expect(form.getByRole("alert").textContent).toMatch(/Pick a project/);
  await user.click(form.getByRole("radio", { name: /sample/ }));
  await user.click(review);
  expect(form.getByRole("alert").textContent).toMatch(/task/);
  expect(plan).not.toHaveBeenCalled();
  await user.click(form.getByText("Start an interactive session instead"));
  expect(form.getByText("cd /work/sample && codex")).toBeTruthy();
  await user.click(form.getByRole("radio", { name: "Claude" }));
  expect(form.getByText("cd /work/sample && claude")).toBeTruthy();
  await user.type(form.getByLabelText("Task"), "Fix the tests");
  await user.click(review);
  expect(plan).toHaveBeenCalledExactlyOnceWith(
    "job.dispatch",
    { agent: "claude", cwd: "/work/sample", prompt: "Fix the tests" },
    expect.objectContaining({
      agent: "claude",
      project: "sample",
      isolation: "folder",
      local: true,
    }),
  );
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("omits empty milestone controls and the activity strip", () => {
  mount();
  expect(screen.queryByText("No milestones running")).toBeNull();
  expect(screen.queryByLabelText("Show milestones")).toBeNull();
  expect(document.querySelector(".tl-strip")).toBeNull();
  for (const [e, over] of [
    [{ overviewChecking: true }, {}],
    [{}, { unavailable: 1 }],
  ] as const) {
    cleanup();
    mount(e, over);
    expect(screen.queryByText("No milestones running")).toBeNull();
  }
});

it("highlights the current stage of each milestone", async () => {
  mount({
    loops: [
      { milestone_id: "alpha", phase: { kind: "building" } },
      {
        milestone_id: "beta",
        phase: { kind: "paused", previous_phase: { kind: "cross_model_qa" } },
      },
      { milestone_id: "gamma", phase: { kind: "complete" } },
      { milestone_id: "delta", phase: { kind: "mystery" } },
    ],
  });
  const toggle = screen.getByLabelText("Show milestones");
  expect(toggle.closest("details")?.open).toBe(false);
  await userEvent.setup().click(toggle);
  expect(screen.getByText("3 running · 1 complete")).toBeTruthy();
  const rows = screen.getAllByRole("listitem");
  const read = rows.map((row) => [
    row.textContent,
    row.querySelectorAll(".is-done").length,
    row.querySelectorAll(".is-current").length,
  ]);
  expect(read).toEqual([
    ["alphaBuild", 2, 1],
    ["betaWaiting at Review", 3, 1],
    ["deltaStage not reported", 0, 0],
    ["gammaComplete", 6, 0],
  ]);
  expect(document.body.textContent).not.toContain("No active evidence");
});

const idle = (pid: number) => ({
  host: "host-b",
  pid,
  harness: "codex",
  state: "idle",
  lifecycle: "stopped",
  summary: `Done ${pid}`,
});
const LANE_FLEET = {
  workers: {
    hosts_unavailable: ["host-c"],
    workers: [
      {
        host: "host-b",
        pid: 1,
        harness: "codex",
        state: "running",
        lifecycle: "working",
        summary: "Busy one",
      },
      {
        host: "host-a",
        pid: 2,
        harness: "claude",
        state: "running",
        lifecycle: "needs_captain",
        summary: "Asking one",
      },
      ...[3, 4, 5, 6].map(idle),
    ],
  },
  decisions: {
    items: [{ id: "worker:host-a:2", severity: "urgent", title: "Merge?" }],
  },
};

it("renders attention lanes urgent-first with an unscanned machine row", async () => {
  const user = userEvent.setup();
  mount(LANE_FLEET);
  expect(
    screen.getByText("1 needs you · 1 needs a look · 1 working · 4 idle"),
  ).toBeTruthy();
  const lanes = screen
    .getAllByRole("rowgroup")
    .map((group) => group.getAttribute("id"))
    .filter(Boolean);
  expect(lanes).toEqual([
    "lane-needs-you",
    "lane-needs-look",
    "lane-working",
    "lane-idle",
  ]);
  const order = [...document.querySelectorAll(".worker-row, .scan-row")].map(
    (row) => row.textContent?.match(/Asking one|host-c|Busy one/)?.[0],
  );
  expect(order).toEqual(["Asking one", "host-c", "Busy one"]);
  expect(
    screen.getByRole("row", { name: /host-c.*scan incomplete/ }),
  ).toBeTruthy();
  expect(screen.getByText("↳ Merge?")).toBeTruthy();
  // Idle & done holds four, so it starts collapsed.
  const toggle = screen.getByRole("button", { name: /Idle & done/ });
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  expect(screen.queryByText("Done 3")).toBeNull();
  await user.click(toggle);
  expect(screen.getByText("Done 3")).toBeTruthy();
  // No other decisions wait elsewhere: the counts agree with the queue.
  expect(screen.queryByText(/more in Decisions/)).toBeNull();
});

it("groups by machine, most urgent machine first, unscanned shown", async () => {
  const user = userEvent.setup();
  window.localStorage?.removeItem("keel.workers.group");
  mount(LANE_FLEET);
  await user.selectOptions(screen.getByLabelText("Group"), "machine");
  const heads = [...document.querySelectorAll(".machine-group-name")].map(
    (node) => node.textContent,
  );
  expect(heads).toEqual(["host-a", "host-c", "host-b"]);
  const unscanned = screen.getByRole("rowgroup", { name: /host-c/ });
  expect(within(unscanned).getByText("Unknown · scan incomplete")).toBeTruthy();
  const first = screen.getByRole("rowgroup", { name: /host-a/ });
  expect(within(first).getByText("Needs you · 1")).toBeTruthy();
  window.localStorage?.removeItem("keel.workers.group");
});

it("points at queued decisions no listed worker answers for", () => {
  const { workers } = LANE_FLEET;
  const show = vi.fn();
  mount(
    {
      workers,
      decisions: {
        items: [{ id: "account:x", severity: "warning", title: "Sign in" }],
      },
    },
    { show },
  );
  expect(
    screen.getByText("1 needs you · 1 needs a look · 1 working · 4 idle"),
  ).toBeTruthy();
  screen.getByRole("button", { name: "1 more in Decisions" }).click();
  expect(show).toHaveBeenCalledWith("decisions");
});

it("offers Clear filters when filters hide every worker", async () => {
  const user = userEvent.setup();
  mount({
    workers: {
      workers: [
        {
          host: "host-a",
          pid: 9,
          harness: "codex",
          state: "idle",
          lifecycle: "waiting",
          summary: "Quiet one",
        },
      ],
    },
  });
  await user.click(screen.getByRole("button", { name: /^Needs you · / }));
  expect(screen.getByText("No workers match these filters")).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "Clear filters" }));
  expect(screen.getByText("Quiet one")).toBeTruthy();
});

it("shows the previous observation and the failed host's reason", () => {
  mount({
    workers: {
      workers: [],
      stale: true,
      partial: true,
      as_of: 1700000000,
      last_seen: { peer: 1699900000 },
      hosts_unavailable: ["peer"],
      host_failures: { peer: "missing_python3" },
    },
  });
  expect(screen.getByText(/Stale roster/).textContent).toContain("2023-11-14");
  expect(screen.getByText(/Partial scan/)).toBeTruthy();
  const row = screen.getByRole("row", { name: /peer.*stale/ });
  expect(within(row).getByText(/Python 3 missing/)).toBeTruthy();
  expect(within(row).getByText(/last seen 2023-11-13/)).toBeTruthy();
});

it("shows the same decision and worker identity in either grouping", async () => {
  const user = userEvent.setup();
  const select = vi.fn();
  const worker = {
    ...LANE_FLEET.workers.workers[1],
    project: "sample",
    branch: "topic",
    elapsed: "8m",
    current_action: "Needs captain review",
  };
  mount(
    {
      ...LANE_FLEET,
      workers: { workers: [worker], hosts_unavailable: ["host-c"] },
      shell: {
        hosts_meta: {
          "host-a": { connection_kind: "ssh" },
          "host-c": { connection_kind: "ssh" },
        },
      },
    },
    { select },
  );
  const scan = screen.getByRole("row", { name: /host-c.*scan incomplete/ });
  expect(scan.querySelector(".group-swatch")).toBeTruthy();
  expect(within(scan).getByText("SSH polling")).toBeTruthy();
  expect(scan.querySelector(".square-bad")).toBeTruthy();
  for (const grouped of [false, true]) {
    if (grouped)
      await user.selectOptions(screen.getByLabelText("Group"), "machine");
    const row = screen.getByRole("row", { name: /Asking one/ });
    expect(row.querySelector(".worker-identity")?.textContent).toContain(
      "Claude · sample · topic",
    );
    expect(row.querySelector(".worker-identity svg")).toBeTruthy();
    expect(row.querySelector(".worker-host")?.textContent).toMatch(
      /host-a.*SSH polling.*8m/,
    );
    expect(within(row).getByText("↳ Merge?")).toBeTruthy();
    expect(row.textContent).not.toContain("Needs captain review");
    expect(screen.queryByRole("columnheader")).toBeNull();
    expect(within(row).queryByRole("button", { name: /^Watch/ })).toBeNull();
    await user.click(within(row).getByText("Asking one"));
    await user.click(row);
    expect(screen.queryByLabelText("drawer")).toBeNull();
  }
  // A row opens the detail pane; it never pins or opens the side drawer.
  expect(select.mock.calls).toEqual([[worker], [worker], [worker], [worker]]);
  window.localStorage?.removeItem("keel.workers.group");
});

it.each([undefined, "", "  ", 42])(
  "fails closed for an absent or unusable decision title %s",
  (title) => {
    mount({
      ...LANE_FLEET,
      decisions: {
        items:
          title === undefined
            ? []
            : [{ ...LANE_FLEET.decisions.items[0], title }],
      },
    });
    const row = screen.getByRole("row", { name: /Asking one/ });
    expect(
      within(row).getByText("↳ Waiting for your answer · no question recorded"),
    ).toBeTruthy();
  },
);

it("keeps useful context and drops state echoes and placeholders", () => {
  const actions = [
    "Stopped",
    "–",
    "Waiting on tool or model I/O",
    "Waiting for your answer",
    "Checking changes",
  ];
  mount({
    workers: {
      workers: actions.map((current_action, i) => ({
        ...idle(i + 1),
        lifecycle: i === 0 ? "stopped" : "waiting",
        current_action,
      })),
    },
  });
  expect(
    [...document.querySelectorAll(".worker-context")].map(
      (node) => node.textContent,
    ),
  ).toEqual(["Checking changes"]);
});

it("uses the summary's state word once and measures only observed time in state", () => {
  const snapshot = (elapsed: string, lifecycle = "waiting") => {
    const worker = {
      ...idle(1),
      elapsed,
      lifecycle,
      summary: "Waiting on tool output",
    };
    const c = {
      view: "workers",
      factory: "",
      e: { factories: [], loops: [], workers: { workers: [worker] } },
    } as unknown as Console;
    return (
      <ConsoleProvider value={c}>
        <WorkersView host="" onHost={vi.fn()} />
      </ConsoleProvider>
    );
  };
  const { rerender } = render(snapshot("03:25"));
  const row = screen.getByRole("row", { name: /Waiting on tool output/ });
  expect(row.textContent?.match(/Waiting/g)).toHaveLength(1);
  expect(row.textContent).toContain("age 03:25");
  rerender(snapshot("03:55"));
  expect(row.textContent).toContain("seen 30s");
  rerender(snapshot("04:05", "working"));
  expect(row.textContent).toContain("age 04:05");
  rerender(snapshot("04:09", "working"));
  expect(row.textContent).toContain("seen 4s");
  rerender(snapshot("00:02", "working"));
  expect(row.textContent).toContain("age 00:02");
});

it("uses a referenced decision even before the worker probe changes state", () => {
  mount({
    ...LANE_FLEET,
    decisions: {
      items: [
        {
          id: "review",
          severity: "urgent",
          worker_ref: { worker_id: "host-b:1" },
          title: "Publish now?",
        },
      ],
    },
  });
  const row = screen.getByRole("row", { name: /Busy one/ });
  expect(row.querySelector(".diamond")).toBeTruthy();
  expect(within(row).getByText("↳ Publish now?")).toBeTruthy();
});

it.each([true, false])(
  "counts scoped lanes with explicit lifecycle %s",
  async (explicit) => {
    const user = userEvent.setup();
    const workers = LANE_FLEET.workers.workers.slice(0, 2).map((worker) => ({
      ...worker,
      lifecycle: explicit ? worker.lifecycle : undefined,
    }));
    mount({ ...LANE_FLEET, workers: { workers } });
    const filters = within(
      screen.getByRole("group", { name: "Filter workers" }),
    );
    expect(filters.getAllByRole("button").map((b) => b.textContent)).toEqual([
      "Needs you · 1",
      "All · 2",
      "Working · 1",
    ]);
    await user.selectOptions(screen.getByLabelText("Harness"), "claude");
    expect(filters.getByText("All · 1")).toBeTruthy();
    expect(filters.getByText("Working · 0")).toBeTruthy();
    await user.selectOptions(screen.getByLabelText("Machine"), "host-b");
    expect(filters.getByText("Needs you · 0")).toBeTruthy();
    expect(filters.getByText("All · 0")).toBeTruthy();
  },
);

it("navigates visible rows, groups and returns from the shortcut sheet", async () => {
  const user = userEvent.setup();
  mount(LANE_FLEET);
  const asking = screen.getByRole("row", { name: /Asking one/ });
  asking.focus();
  await user.keyboard("j");
  expect(document.activeElement?.textContent).toContain("Busy one");
  await user.keyboard("k");
  expect(document.activeElement).toBe(asking);
  await user.keyboard("{Control>}j{/Control}{Alt>}n{/Alt}");
  expect(document.activeElement).toBe(asking);
  await user.keyboard("jN");
  expect(document.activeElement).toBe(asking);
  await user.keyboard("jn");
  expect(document.activeElement).toBe(asking);
  await user.keyboard("gxm");
  expect(screen.getByDisplayValue("Attention")).toBeTruthy();
  await user.keyboard("gm");
  expect(
    (screen.getByLabelText("Group") as HTMLSelectElement).value === "machine",
  ).toBeTruthy();
  await user.keyboard("ga/");
  expect(screen.getByDisplayValue("Attention")).toBeTruthy();
  const filter = screen.getByText("All · 6");
  expect(document.activeElement).toBe(filter);
  await user.keyboard("?");
  expect(screen.getByRole("dialog", { name: "Worker shortcuts" })).toBeTruthy();
  await user.keyboard("{Escape}");
  expect(document.activeElement).toBe(filter);
});

it("enters a decision, guards typing and returns from confirmation without applying", async () => {
  const user = userEvent.setup();
  mount(LANE_FLEET);
  const row = screen.getByRole("row", { name: /Asking one/ });
  row.focus();
  await user.keyboard("{Enter}");
  const card = await screen.findByRole("article", { name: "Merge?" });
  await vi.waitFor(() => expect(document.activeElement).toBe(card));
  await user.keyboard("L");
  expect(screen.getByText("Still in the queue")).toBeTruthy();
  await user.keyboard("T");
  const dialog = await screen.findByRole("dialog", { name: "Take control?" });
  expect(within(dialog).getByText("Cancel")).toBeTruthy();
  await user.keyboard("{Escape}");
  await vi.waitFor(() => expect(document.activeElement).toBe(card));
  await user.keyboard("R");
  const input = screen.getByLabelText("Nudge message");
  expect(document.activeElement).toBe(input);
  await user.keyboard("nNjkTgma?/");
  expect((input as HTMLInputElement).value).toBe("nNjkTgma?/");
  expect(screen.queryByRole("dialog")).toBeNull();
  card.focus();
  await user.keyboard("{Escape}");
  await vi.waitFor(() => expect(document.activeElement).toBe(row));
});

it("wraps between questions and skips collapsed or filtered rows", async () => {
  const user = userEvent.setup();
  const second = {
    ...LANE_FLEET.workers.workers[1],
    pid: 8,
    host: "host-b",
    summary: "Asking two",
  };
  mount({
    ...LANE_FLEET,
    workers: { workers: [...LANE_FLEET.workers.workers, second] },
  });
  const first = screen.getByRole("row", { name: /Asking one/ });
  const other = screen.getByRole("row", { name: /Asking two/ });
  first.focus();
  await user.keyboard("N");
  expect(document.activeElement).toBe(other);
  await user.keyboard("n");
  expect(document.activeElement).toBe(first);
  await user.keyboard("gm");
  await user.click(screen.getByRole("button", { name: /host-a/ }));
  await user.keyboard("n");
  expect(document.activeElement).toBe(
    screen.getByRole("row", { name: /Asking two/ }),
  );
  await user.click(screen.getByRole("button", { name: /^Working · / }));
  await user.keyboard("j");
  expect(document.activeElement?.textContent).toContain("Busy one");
  await user.keyboard("n");
  expect(document.activeElement?.textContent).toContain("Busy one");
  await user.keyboard("ga");
  expect(screen.getByDisplayValue("Attention")).toBeTruthy();
});
