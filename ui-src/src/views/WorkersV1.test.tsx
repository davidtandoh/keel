import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState, type ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as api from "../api";
import { SidebarRail } from "../components/Strip";
import { WorkerDock } from "../components/WorkerDock";
import { needsYouQueue } from "../console/headline";
import { openHost, workerDecision } from "../console/inspectors";
import { inFactory, scopedWorkersFrom } from "../console/model";
import { ConsoleProvider, type Console } from "../console/store";
import { LIFECYCLE_STATES, workerKey, type Worker } from "../model";
import { OverviewView } from "./Overview";
import { WorkerDetail } from "./WorkerDetail";
import { WorkerShortcuts } from "./WorkerShortcuts";
import { WorkersView } from "./Workers";
import { attentionLanes } from "./attentionLanes";

let narrowViewport = false;
vi.hoisted(() => {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("reduce") ? true : false,
    addEventListener() {},
    removeEventListener() {},
  }));
});

beforeEach(() => {
  narrowViewport = false;
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("reduce")
      ? true
      : query.includes("1099.98")
        ? narrowViewport
        : false,
    addEventListener() {},
    removeEventListener() {},
  }));
  vi.stubGlobal(
    "fetch",
    vi.fn(async () =>
      Response.json({ projects: [{ name: "sample", path: "/work/sample" }] }),
    ),
  );
  vi.spyOn(api, "useResource").mockReturnValue({
    data: { events: [] },
    loading: false,
    error: "",
  } as unknown as ReturnType<typeof api.useResource>);
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  window.localStorage?.removeItem("keel.workers.group");
});

const INTERACTIVE = {
  interactive: true,
  mode: "local_interactive",
};

function makeConsole(
  eOver: Record<string, unknown> = {},
  over: Partial<Console> = {},
): Console {
  return {
    view: "workers",
    factory: "",
    connected: true,
    revision: 0,
    unavailable: 0,
    drawer: null,
    floor: null,
    stage: { current: null },
    theme: "dark",
    sessionsNote: "",
    open: vi.fn(),
    close: vi.fn(),
    show: vi.fn(),
    plan: vi.fn(),
    pin: vi.fn(),
    unpin: vi.fn(),
    select: vi.fn(),
    takeover: vi.fn(),
    handback: vi.fn(),
    refresh: vi.fn(),
    showWorkersOn: vi.fn(),
    openPalette: vi.fn(),
    setFactory: vi.fn(),
    leases: {},
    controlled: {},
    busyWorkers: {},
    paneControls: { session: INTERACTIVE },
    ...over,
    e: {
      shell: { meta: { config_loaded: true }, hosts_meta: {} },
      status: { hosts: [] },
      governor: { state: "GREEN", allow_background_spawns: true, reasons: [] },
      control: { paused: false, block_new: false, revoke_l3: false },
      decisions: { items: [] },
      workers: { workers: [] },
      factories: [],
      loops: [],
      jobs: [],
      session: INTERACTIVE,
      ...eOver,
    },
  } as unknown as Console;
}

function mountWorkers(
  eOver: Record<string, unknown> = {},
  over: Partial<Console> = {},
  initialHost = "",
) {
  const plan = vi.fn();
  const refresh = vi.fn();
  const show = vi.fn();
  const handback = vi.fn();
  let drawerBody: ((c: Console) => ReactNode) | null = null;
  function Harness() {
    const [host, setHost] = useState(initialHost);
    const [detail, select] = useState<Worker | null>(null);
    const [drawer, setDrawer] = useState<((c: Console) => ReactNode) | null>(
      null,
    );
    const c = makeConsole(eOver, {
      plan,
      refresh,
      show,
      handback,
      detail,
      select,
      open: (_eyebrow, _title, body) => {
        drawerBody = body;
        setDrawer(() => body);
      },
      ...over,
    });
    return (
      <ConsoleProvider value={c}>
        <WorkersView host={host} onHost={setHost} />
        {(drawer ?? drawerBody) && (
          <aside aria-label="drawer">{(drawer ?? drawerBody)!(c)}</aside>
        )}
      </ConsoleProvider>
    );
  }
  render(<Harness />);
  return { plan, refresh, show, handback };
}

describe("Workers v1 — single-machine matrix", () => {
  it("SM-W01: renders all 8 lifecycle states with OQ-1 neutral waiting and amber needs-you", () => {
    const workers: Worker[] = LIFECYCLE_STATES.map((lc, i) => ({
      host: "workstation-a",
      pid: 100 + i,
      harness: "codex",
      state: lc === "working" ? "working" : "idle",
      lifecycle: lc,
      summary: `Job ${lc}`,
    }));
    const c = makeConsole({
      workers: {
        workers,
        lifecycle_counts: Object.fromEntries(
          LIFECYCLE_STATES.map((s) => [s, 1]),
        ),
      },
    });
    mountWorkers(c.e as unknown as Record<string, unknown>);

    const needsRow = screen.getByRole("row", { name: /Job needs_captain/ });
    expect(within(needsRow).getByText("Needs you").className).toContain("warn");
    expect(needsRow.querySelector(".diamond")).toBeTruthy();

    const waitingRow = screen.getByRole("row", { name: /Job waiting/ });
    const waitingWord = within(waitingRow).getByText("Waiting");
    expect(waitingWord.className).not.toContain("warn");
    expect(waitingWord.className).not.toContain("good");

    const workingRow = screen.getByRole("row", { name: /Job working/ });
    const workingWord = within(workingRow).getByText("Working");
    expect(workingWord.className).not.toContain("good");

    const unknownRow = screen.getByRole("row", { name: /Job unknown/ });
    expect(within(unknownRow).getByText("Unknown").className).toContain("bad");

    const filterGroup = screen.getByRole("group", { name: "Filter workers" });
    expect(
      within(filterGroup).getByRole("button", { name: "Needs you · 1" })
        .className,
    ).toContain("is-warn");

    // Overview v1 parity (OQ-1): pure waiting is neutral, never amber.
    cleanup();
    const overviewConsole = makeConsole(
      {
        shell: {
          meta: { config_loaded: true },
          hosts_meta: {
            "workstation-a": {
              connection_kind: "local",
              resources: {
                min_free_disk_gb: 20,
                max_ram_used_percent: 85,
                red_ram_used_percent: 95,
                max_swap_mb: 1024,
              },
            },
          },
        },
        status: {
          hosts: [
            {
              id: "workstation-a",
              data: {
                metrics: {
                  ram_used_bytes: 8 * 1024 ** 3,
                  ram_total_bytes: 32 * 1024 ** 3,
                  swap_used_bytes: 0,
                  free_disk_bytes: 100 * 1024 ** 3,
                },
              },
            },
          ],
        },
        workers: {
          workers: [
            {
              host: "workstation-a",
              pid: 201,
              harness: "codex",
              state: "idle",
              lifecycle: "waiting",
              summary: "Waiting IO",
            },
          ],
        },
      },
      { view: "overview" },
    );
    render(
      <ConsoleProvider value={overviewConsole}>
        <OverviewView />
      </ConsoleProvider>,
    );
    const workersCell = screen.getByRole("button", { name: /Workers/ });
    expect(workersCell.querySelector(".warn, .good")).toBeNull();

    // Rail badge parity: amber when needs_captain or urgent decision > 0 (never red for needs-input).
    cleanup();
    const railConsole = makeConsole({
      workers: {
        workers: [
          {
            host: "workstation-a",
            pid: 301,
            harness: "codex",
            state: "idle",
            lifecycle: "needs_captain",
            summary: "Needs answer",
          },
        ],
      },
      decisions: {
        items: [{ id: "d1", severity: "urgent", title: "Urgent question" }],
      },
    });
    render(
      <ConsoleProvider value={railConsole}>
        <SidebarRail open onClose={() => {}} />
      </ConsoleProvider>,
    );
    const workersNav = screen.getByRole("button", { name: /Workers/ });
    expect(workersNav.innerHTML).toContain("warn");
    const decisionsNav = screen.getByRole("button", { name: /Decisions/ });
    expect(decisionsNav.innerHTML).toContain("warn");
    expect(decisionsNav.querySelector(".rail-badge.bad")).toBeNull();
  });

  it("SM-W02: enforces K03 parity across needsYouQueue, Workers, WorkerDetail and elsewhere count", async () => {
    const user = userEvent.setup();
    const barePidWorker: Worker = {
      host: "workstation-a",
      pid: 4242,
      harness: "codex",
      state: "running",
      lifecycle: "working",
      summary: "Bare ref worker",
    };
    const decisionlessWorker: Worker = {
      host: "workstation-a",
      pid: 4243,
      harness: "claude",
      state: "idle",
      lifecycle: "needs_captain",
      summary: "Decisionless asking",
    };
    const leasedWorker: Worker = {
      host: "workstation-a",
      pid: 4244,
      harness: "codex",
      state: "running",
      lifecycle: "working",
      summary: "Leased loop worker",
    };
    const busyWorker: Worker = {
      host: "workstation-a",
      pid: 4245,
      harness: "codex",
      state: "running",
      lifecycle: "working",
      summary: "Pure working",
    };
    const decisions = [
      {
        id: "dec-bare",
        severity: "warning",
        title: "Approve bare ref?",
        worker_ref: { host: "workstation-a", worker_id: "4242" },
      },
      {
        id: "loop:m-lease",
        severity: "warning",
        title: "Approve leased milestone?",
        milestone: "m-lease",
      },
      {
        id: "account:login",
        severity: "warning",
        title: "Sign in required",
      },
    ];
    const c = makeConsole(
      {
        workers: {
          workers: [
            barePidWorker,
            decisionlessWorker,
            leasedWorker,
            busyWorker,
          ],
        },
        decisions: { items: decisions },
      },
      {
        leases: {
          [workerKey(leasedWorker)]: { milestone: "m-lease", reservedAt: 1 },
        },
      },
    );

    // K03: 3 decisions + 1 decisionless needs_captain = 4 unique needs-you items (zero double count).
    const queue = needsYouQueue(c);
    expect(queue.decisionCount).toBe(3);
    expect(queue.workerOnlyCount).toBe(1);
    expect(queue.count).toBe(4);

    // Shared workerDecision matches bare-PID worker_ref and lease milestone.
    expect(workerDecision(decisions, barePidWorker)?.id).toBe("dec-bare");
    expect(
      workerDecision(decisions, leasedWorker, "m-lease", c.e.loops)?.id,
    ).toBe("loop:m-lease");

    mountWorkers(c.e as unknown as Record<string, unknown>, {
      leases: c.leases,
    });
    expect(
      screen.getByRole("button", { name: "1 more in Decisions" }),
    ).toBeTruthy();

    // Filtering to Working must NEVER inflate "N more in Decisions".
    await user.click(screen.getByRole("button", { name: /^Working · / }));
    expect(
      screen.getByRole("button", { name: "1 more in Decisions" }),
    ).toBeTruthy();
  });

  it("SM-W04: unifies factory scoping via worktree and branch", () => {
    const e = makeConsole({
      factories: [
        {
          id: "fac-alpha",
          repos: [{ path: "/repos/alpha-service" }],
        },
      ],
      workers: {
        workers: [
          {
            host: "workstation-a",
            pid: 1,
            harness: "codex",
            state: "working",
            worktree: "alpha-service",
          },
          {
            host: "workstation-a",
            pid: 2,
            harness: "codex",
            state: "working",
            branch: "feature/alpha-service/fix",
          },
          {
            host: "workstation-a",
            pid: 3,
            harness: "codex",
            state: "working",
            worktree: "other-repo",
          },
        ],
      },
    }).e;
    expect(scopedWorkersFrom(e, "fac-alpha").map((w) => w.pid)).toEqual([1, 2]);
    expect(inFactory(e, "fac-alpha", { worktree: "alpha-service" })).toBe(true);
    expect(
      inFactory(e, "fac-alpha", { branch: "feature/alpha-service/fix" }),
    ).toBe(true);
    expect(inFactory(e, "fac-alpha", { worktree: "other-repo" })).toBe(false);
  });

  it("SM-W03: shows stale banner, SSE disconnect notice and source-qualified observed_utc without fabricating time", () => {
    mountWorkers(
      {
        workers: {
          stale: true,
          observed_utc: "2026-12-21T15:04:05Z",
          workers: [
            {
              host: "workstation-a",
              pid: 10,
              harness: "codex",
              state: "working",
              lifecycle: "working",
              summary: "Active job",
            },
          ],
        },
        decisions: {
          generated_utc: "2026-12-21T19:59:59Z",
          items: [],
        },
      },
      { connected: false },
    );
    expect(screen.getByText("workers 15:04 UTC")).toBeTruthy();
    expect(
      screen.getByText(/Stale readings — latest worker scan failed/),
    ).toBeTruthy();
    expect(
      screen.getByText(/Snapshot \(disconnected\) — live updates paused/),
    ).toBeTruthy();

    // Without observed_utc, never reuse decisions.generated_utc.
    cleanup();
    mountWorkers({
      workers: {
        workers: [
          {
            host: "workstation-a",
            pid: 11,
            harness: "codex",
            state: "working",
            summary: "No timestamp",
          },
        ],
      },
      decisions: {
        generated_utc: "2026-12-21T19:59:59Z",
        items: [],
      },
    });
    expect(screen.queryByText(/19:59/)).toBeNull();
    expect(screen.queryByText(/workers \d\d:\d\d UTC/)).toBeNull();
  });

  it("SM-W05: enforces emergency stop banner and blocks Start a worker; shows amber for revoke_l3 only", async () => {
    const user = userEvent.setup();
    for (const control of [
      { paused: true, block_new: true, reason: "maintenance" },
      { paused: false, block_new: true },
      { pause_dispatch: true },
    ]) {
      cleanup();
      mountWorkers({ control, workers: { workers: [] } });
      expect(screen.getByRole("alert").textContent).toContain(
        "keel stop --clear",
      );
      expect(screen.queryByText(/Start one/)).toBeNull();
      expect(
        screen.queryByRole("button", { name: /Start a worker/ }),
      ).toBeNull();
    }

    cleanup();
    mountWorkers({
      governor: { state: "RED", stopped: true },
      workers: {
        workers: [
          {
            host: "workstation-a",
            pid: 20,
            harness: "codex",
            state: "working",
            summary: "Running worker",
          },
        ],
      },
    });
    const startBtn = screen.getByRole("button", {
      name: /Start a worker/,
    }) as HTMLButtonElement;
    expect(startBtn.disabled).toBe(true);

    // revoke_l3 alone shows amber restricted notice, not red stop.
    cleanup();
    mountWorkers({
      control: { paused: false, block_new: false, revoke_l3: true },
      workers: { workers: [] },
    });
    expect(screen.getByText(/Autonomous actions revoked/)).toBeTruthy();

    // Non-empty header includes compact hub-local Start a worker trigger (OQ-4).
    cleanup();
    mountWorkers({
      workers: {
        workers: [
          {
            host: "workstation-a",
            pid: 21,
            harness: "codex",
            state: "working",
            summary: "Existing worker",
          },
        ],
      },
    });
    await user.click(screen.getByRole("button", { name: /Start a worker/ }));
    expect(
      screen.getByText(/Hub-local only in v1 — starts on this hub/),
    ).toBeTruthy();
  });

  it("SM-W06: renders distinct loading, scan failure, Day-0, and true zero states", async () => {
    const user = userEvent.setup();
    mountWorkers({ workers: null, workersChecking: true });
    expect(
      screen
        .getAllByRole("status")
        .every((el) => el.textContent?.includes("Scanning hosts")),
    ).toBe(true);
    expect(screen.getAllByText(/Scanning hosts/).length).toBeGreaterThanOrEqual(
      2,
    );

    cleanup();
    const { refresh } = mountWorkers({ workers: null, workersChecking: false });
    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain("Worker scan unavailable");
    expect(alert.textContent).toContain("keel workers --json");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(refresh).toHaveBeenCalledWith(true);

    cleanup();
    const { plan } = mountWorkers({
      shell: { meta: { config_loaded: false }, hosts_meta: {} },
      workers: { workers: [] },
    });
    expect(screen.getByText("No fleet configuration yet")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Start a worker/ })).toBeNull();
    await user.click(
      screen.getByRole("button", { name: "Create fleet config" }),
    );
    expect(plan).toHaveBeenCalledWith("fleet.init");
  });

  it("SM-W07: guards read-only mode, exited detail, OQ-2 handback confirm, OQ-3 nudge gate, activity retry and OQ-6 copy", async () => {
    const user = userEvent.setup();
    const loopWorker: Worker = {
      host: "workstation-a",
      pid: 500,
      harness: "keel-loop",
      state: "human_driving",
      has_loop_lease: true,
      summary: "Loop task",
    };
    const adhocWorker: Worker = {
      host: "workstation-a",
      pid: 501,
      harness: "codex",
      state: "human_driving",
      summary: "Adhoc task",
    };
    const { handback } = mountWorkers({
      workers: { workers: [loopWorker, adhocWorker] },
    });

    // Ad-hoc handback fires immediately (1-click, OQ-2).
    await user.click(
      screen.getByRole("button", {
        name: "Hand back Adhoc task on workstation-a",
      }),
    );
    expect(handback).toHaveBeenCalledTimes(1);

    // Loop-leased handback requires Spec 39 confirmation (OQ-2).
    await user.click(
      screen.getByRole("button", {
        name: "Hand back Loop task on workstation-a",
      }),
    );
    expect(handback).toHaveBeenCalledTimes(1);
    const dialog = within(
      screen.getByRole("dialog", { name: "Hand back control?" }),
    );
    await user.click(dialog.getByRole("button", { name: "Hand back" }));
    expect(handback).toHaveBeenCalledTimes(2);

    // Exited detail banner & disabled controls + OQ-3 Nudge hidden without capabilities.nudge.
    cleanup();
    vi.spyOn(api, "useResource").mockReturnValue({
      data: {},
      loading: false,
      error: "Request failed (503). Service Unavailable.",
    } as unknown as ReturnType<typeof api.useResource>);
    const exitedWorker: Worker = {
      host: "workstation-a",
      pid: 999,
      harness: "codex",
      state: "working",
      summary: "Gone worker",
    };
    const detailConsole = makeConsole({
      workers: { workers: [] },
    });
    render(
      <ConsoleProvider value={detailConsole}>
        <WorkerDetail worker={exitedWorker} onClose={vi.fn()} />
      </ConsoleProvider>,
    );
    expect(
      screen.getByText("This worker is no longer in the active roster."),
    ).toBeTruthy();
    expect(
      (
        screen.getByRole("button", {
          name: "Take control",
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(true);
    expect(screen.queryByRole("button", { name: "Nudge" })).toBeNull();
    expect(
      screen.getByText(/Activity feed is busy with another check/),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();

    // OQ-6 updated global shortcuts copy.
    cleanup();
    render(<WorkerShortcuts />);
    await user.click(screen.getByRole("button", { name: "Worker shortcuts" }));
    expect(screen.getByText(/Press \? anywhere in Studio/)).toBeTruthy();

    // Narrow viewport focus restoration uses the active switched pinned chip.
    cleanup();
    narrowViewport = true;
    const onClose = vi.fn();
    render(
      <ConsoleProvider value={detailConsole}>
        <WorkerDetail worker={exitedWorker} onClose={onClose} />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: /Workers/ }));
    expect(onClose).toHaveBeenCalledWith(true);
  });
});

describe("Workers v1 — multi-machine matrix", () => {
  it("MM-W01: isolates equal PIDs across workstation-a and node-b and qualifies demo dock pop-out URLs", () => {
    const localW: Worker = {
      host: "workstation-a",
      pid: 4242,
      harness: "codex",
      state: "working",
      lifecycle: "working",
      summary: "Local build",
    };
    const remoteW: Worker = {
      host: "node-b",
      pid: 4242,
      harness: "codex",
      state: "working",
      lifecycle: "working",
      summary: "Remote build",
    };
    const decisions = [
      {
        id: "dec-remote",
        severity: "warning",
        title: "Merge on node-b?",
        worker_ref: { host: "node-b", worker_id: "4242" },
      },
    ];
    const lanes = attentionLanes([localW, remoteW], { decisions });
    expect(
      lanes.find((l) => l.id === "needs-you")?.items.map((i) => i.key),
    ).toEqual(["node-b:4242"]);
    expect(
      lanes.find((l) => l.id === "working")?.items.map((i) => i.key),
    ).toEqual(["workstation-a:4242"]);

    const openSpy = vi.spyOn(window, "open").mockImplementation(() => null);
    render(
      <WorkerDock
        workers={[localW, remoteW]}
        demo
        onWorkers={vi.fn()}
        revision={0}
      />,
    );
    const popout = screen.getByRole("button", { name: "Pop out" });
    popout.click();
    expect(openSpy).toHaveBeenCalledWith(
      expect.stringContaining("#dock/workstation-a%3A4242,node-b%3A4242"),
      "keel-worker-dock",
      expect.any(String),
    );
  });

  it("MM-W02/W03/W04: preserves partial coverage under all filters, includes declared offline hosts, never says SSH polling or empty host", async () => {
    const user = userEvent.setup();
    mountWorkers({
      shell: {
        meta: { config_loaded: true },
        hosts_meta: {
          "workstation-a": { connection_kind: "local" },
          "node-b": { connection_kind: "ssh" },
          "node-c": { connection_kind: "ssh" },
        },
      },
      status: {
        hosts: [
          { id: "workstation-a", data: { os: "macos", metrics: {} } },
          { id: "node-b", data: { os: "linux", metrics: {} } },
          { id: "node-c", status: "unavailable", error: "connection refused" },
        ],
      },
      workers: {
        workers: [
          {
            host: "node-b",
            pid: 77,
            harness: "codex",
            state: "working",
            lifecycle: "working",
            summary: "Remote healthy",
          },
        ],
        hosts_unavailable: [],
      },
    });

    // Declared offline node-c appears in Machine dropdown even though absent from workers & hosts_unavailable.
    const machineSelect = screen.getByLabelText("Machine");
    expect(
      within(machineSelect).getByRole("option", { name: "node-c" }),
    ).toBeTruthy();

    // Partial coverage banner persists under All, Working, and Needs you.
    for (const chip of [/^All · /, /^Working · /, /^Needs you · /]) {
      await user.click(screen.getByRole("button", { name: chip }));
      expect(
        screen.getByText(/Partial coverage — could not scan node-c/),
      ).toBeTruthy();
    }

    // Never shows "SSH polling" for offline node-c.
    await user.click(screen.getByRole("button", { name: /^All · / }));
    const scanRow = screen.getByRole("row", { name: /node-c/ });
    expect(scanRow.textContent).toContain("offline");
    expect(scanRow.textContent).not.toContain("SSH polling");

    // Selecting unavailable node-c under Working NEVER says "No workers on node-c right now."
    await user.selectOptions(machineSelect, "node-c");
    await user.click(screen.getByRole("button", { name: /^Working · / }));
    expect(
      screen.getByText(/node-c could not be scanned \(offline\)/),
    ).toBeTruthy();
    expect(screen.queryByText(/No workers on node-c right now/)).toBeNull();
    expect(
      screen.getByRole("button", { name: "Show all machines" }),
    ).toBeTruthy();
  });

  it("MM-W05: hub-local emergency stop keeps remote workers Working and discloses hub-local dispatch target", async () => {
    const user = userEvent.setup();
    mountWorkers(
      {
        shell: {
          meta: { config_loaded: true },
          hosts_meta: {
            "workstation-a": { connection_kind: "local" },
            "node-b": { connection_kind: "ssh" },
          },
        },
        control: { paused: true, block_new: true, reason: "hub check" },
        workers: {
          workers: [
            {
              host: "node-b",
              pid: 88,
              harness: "codex",
              state: "working",
              lifecycle: "working",
              summary: "Remote still working",
            },
          ],
        },
      },
      {},
      "node-b",
    );
    expect(screen.getByRole("alert").textContent).toContain(
      "New dispatch held on hub",
    );
    const remoteRow = screen.getByRole("row", { name: /Remote still working/ });
    expect(within(remoteRow).getByText("Working")).toBeTruthy();
    expect(remoteRow.textContent).not.toContain("Stopped");
    expect(
      (
        screen.getByRole("button", {
          name: /Start a worker/,
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(true);
    expect(user).toBeTruthy();
  });

  it("OQ-5: blocks remote loop-leased takeover with explanatory message and discloses hub-local scope for remote ad-hoc", async () => {
    const user = userEvent.setup();
    const remoteLoop: Worker = {
      host: "node-b",
      pid: 901,
      harness: "keel-loop",
      has_loop_lease: true,
      state: "working",
      lifecycle: "working",
      summary: "Remote loop job",
    };
    const remoteAdhoc: Worker = {
      host: "node-b",
      pid: 902,
      harness: "codex",
      state: "working",
      lifecycle: "working",
      summary: "Remote adhoc job",
    };
    const hostsMeta = {
      "workstation-a": { connection_kind: "local" },
      "node-b": { connection_kind: "ssh" },
    };
    const c = makeConsole({
      shell: { meta: { config_loaded: true }, hosts_meta: hostsMeta },
      workers: { workers: [remoteLoop, remoteAdhoc] },
    });
    render(
      <ConsoleProvider value={c}>
        <WorkerDetail worker={remoteLoop} onClose={vi.fn()} />
      </ConsoleProvider>,
    );
    expect(
      (
        screen.getByRole("button", {
          name: "Take control",
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(true);
    expect(
      screen.getByText(/remote lease propagation is not yet implemented/),
    ).toBeTruthy();

    cleanup();
    render(
      <ConsoleProvider value={c}>
        <WorkerDetail worker={remoteAdhoc} onClose={vi.fn()} />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Take control" }));
    expect(c.takeover).toHaveBeenCalledWith(remoteAdhoc);
  });

  it("MM-W06: openHost 'Open workers on this host' routes through showWorkersOn", async () => {
    const user = userEvent.setup();
    const showWorkersOn = vi.fn();
    let drawerRender: ((c: Console) => ReactNode) | null = null;
    const c = makeConsole(
      {
        shell: {
          meta: { config_loaded: true },
          hosts_meta: {
            "node-b": {
              connection_kind: "ssh",
              profile: "laptop",
              resources: {
                min_free_disk_gb: 20,
                max_ram_used_percent: 85,
                red_ram_used_percent: 95,
                max_swap_mb: 1024,
              },
            },
          },
        },
        status: {
          hosts: [{ id: "node-b", data: { os: "linux", metrics: {} } }],
        },
      },
      {
        showWorkersOn,
        floor: {
          hosts: [
            {
              id: "node-b",
              tone: "good",
              health: "Healthy",
              profile: "laptop",
              roles: [],
              issues: [],
              red: false,
              workers: { active: 0 },
              gauges: [],
              capabilities: [],
            },
          ],
        } as unknown as Console["floor"],
        open: (_eyebrow, _title, body) => {
          drawerRender = body;
        },
      },
    );
    openHost(c, "node-b");
    expect(drawerRender).not.toBeNull();
    render(<ConsoleProvider value={c}>{drawerRender!(c)}</ConsoleProvider>);
    await user.click(
      screen.getByRole("button", { name: "Open workers on this host" }),
    );
    expect(showWorkersOn).toHaveBeenCalledWith("node-b");
  });
});
