import { Profiler } from "react";
import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, beforeEach, expect, it, vi } from "vitest";

// The stage engine reads these browser features when it loads and mounts.
vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  // jsdom has no canvas; the floor engine degrades without a context.
  HTMLCanvasElement.prototype.getContext = (() =>
    null) as unknown as HTMLCanvasElement["getContext"];
  // Some Node releases shadow jsdom storage; the rail choice needs a real one.
  const items = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => void items.set(key, value),
    removeItem: (key: string) => void items.delete(key),
    clear: () => items.clear(),
  });
});
import App from "./App";
import { CORE_SOURCES, SOURCES, VIEWS } from "./console/store";

let latestEventSource: FakeEventSource | null = null;
class FakeEventSource {
  onopen: (() => void) | null = null;
  onmessage: (() => void) | null = null;
  onerror: (() => void) | null = null;
  constructor() {
    latestEventSource = this;
  }
  close() {}
}

const DAY0 = [
  "/api/shell",
  "/api/status",
  "/api/workers",
  "/api/decisions",
  "/api/control",
  "/api/auth/session",
  "/api/jobs",
  "/api/quota",
];
const SECONDARY = [
  "/api/method",
  "/api/method-evidence",
  "/api/housekeep",
  "/api/accounts",
  "/api/coordinators",
  "/api/factories",
  "/api/traces",
  "/api/projects",
  "/api/sessions",
  "/api/inspect",
  "/api/slo",
  "/api/loops",
  "/api/front-door",
  "/api/network",
  "/api/tracing",
  "/api/advise",
  "/api/ci",
];

let requested: string[] = [];
let requestedUrls: string[] = [];
function serve(
  hosts: string[] = ["laptop"],
  handler?: (
    url: string,
    init?: RequestInit,
  ) => Response | undefined | Promise<Response | undefined>,
) {
  const bodies: Record<string, unknown> = {
    "/api/shell": {
      meta: { version: "0.1.1", config_loaded: true, rung: 1 },
      hosts_meta: Object.fromEntries(
        hosts.map((id, index) => [
          id,
          { connection_kind: index ? "ssh" : "local", resources: {} },
        ]),
      ),
      topology: {},
      adapters: [],
      schedules: [],
    },
    "/api/status": {
      status: { hosts: [] },
      governor: { state: "GREEN", allow_background_spawns: true, reasons: [] },
      tool_matrix: {},
    },
    "/api/workers": { workers: [] },
    "/api/decisions": { items: [] },
    "/api/control": { paused: false, block_new: false, revoke_l3: false },
    "/api/auth/session": {
      interactive: true,
      mode: "local_interactive",
      csrf_token: "token",
    },
    "/api/jobs": { jobs: [] },
  };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: string, init?: RequestInit) => {
      const url = String(input);
      const path = url.split("?")[0];
      requested.push(path);
      requestedUrls.push(url);
      if (handler) {
        const custom = await handler(url, init);
        if (custom) return custom;
      }
      return Response.json(bodies[path] ?? {});
    }),
  );
}

const unique = () => [...new Set(requested)].sort();
const settle = () => act(() => new Promise((resolve) => setTimeout(resolve)));
const rail = () =>
  within(screen.getByRole("complementary", { name: "Keel navigation" }));
const railViews = () =>
  rail()
    .getAllByRole("navigation")
    .filter((nav) => nav.getAttribute("aria-label") !== "Attention")
    .flatMap((nav) =>
      within(nav)
        .getAllByRole("button")
        .map((button) => button.textContent),
    );

beforeEach(() => {
  requested = [];
  requestedUrls = [];
  localStorage.clear();
  sessionStorage.clear();
  history.replaceState(null, "", "/");
  vi.stubGlobal("EventSource", FakeEventSource);
});
afterEach(cleanup);
afterAll(() => vi.unstubAllGlobals());

it("fetches only the Day-0 sources on the first Overview mount", async () => {
  serve();
  render(<App />);
  await waitFor(() => expect(unique()).toEqual([...DAY0].sort()));
  await settle();
  expect(unique()).toEqual([...DAY0].sort());
  expect(DAY0.length).toBeLessThanOrEqual(8);
  for (const path of SECONDARY) expect(requested).not.toContain(path);
  expect(CORE_SOURCES.map((key) => SOURCES[key])).toEqual(
    expect.arrayContaining(DAY0.filter((path) => path !== "/api/quota")),
  );
  expect(railViews()).toEqual(["Overview", "Workers", "Tracing", "Machines"]);
  expect(location.hash).toBe("#/overview");
});

it("reveals all views on demand and loads each workspace only when opened", async () => {
  const user = userEvent.setup();
  serve();
  render(<App />);
  await waitFor(() => expect(unique()).toEqual([...DAY0].sort()));
  await user.click(rail().getByRole("button", { name: /Show all views/ }));
  expect(localStorage.getItem("keel.views.all")).toBe("all");
  expect(railViews()).toHaveLength(VIEWS.length);
  expect(railViews()).toEqual(
    expect.arrayContaining([
      "Overview",
      "Floor",
      "Machines",
      "Network",
      "Workers",
      "Tracing",
      "Method",
      "Projects",
      "Decisions",
      "Security",
    ]),
  );
  // The full rail shows health signals, so their sources load now.
  await waitFor(() => expect(requested).toContain("/api/network"));
  await settle();
  for (const path of ["/api/method", "/api/accounts", "/api/traces"])
    expect(requested).not.toContain(path);

  await user.click(rail().getByRole("button", { name: "Method" }));
  await waitFor(() => expect(requested).toContain("/api/method"));
  expect(requested).toContain("/api/method-evidence");
  expect(requested).not.toContain("/api/traces");
  expect(location.hash).toBe("#/method");

  await user.click(rail().getByRole("button", { name: "Show fewer views" }));
  expect(localStorage.getItem("keel.views.all")).toBe("core");
  // The open view stays listed so the operator never loses their place.
  expect(railViews()).toEqual([
    "Overview",
    "Workers",
    "Method",
    "Tracing",
    "Machines",
  ]);
});

it("opens a deep-linked secondary view without unlocking the full rail", async () => {
  history.replaceState(null, "", "/#/projects");
  serve();
  render(<App />);
  await waitFor(() => expect(requested).toContain("/api/projects"));
  expect(railViews()).toEqual([
    "Overview",
    "Workers",
    "Tracing",
    "Projects",
    "Machines",
  ]);
  expect(requested).not.toContain("/api/method");
  act(() => {
    location.hash = "#/decisions";
    window.dispatchEvent(new HashChangeEvent("hashchange"));
  });
  expect(
    rail()
      .getByRole("button", { name: /Decisions/ })
      .getAttribute("aria-current"),
  ).toBe("page");
});

it("only reports an instruction update when the selected file is available", async () => {
  const user = userEvent.setup();
  history.replaceState(null, "", "/#/method");
  let available = true;
  serve(undefined, (url) => {
    if (url.startsWith("/api/method"))
      return Response.json(
        available ? { core: { lines: 0 } } : { instructions: [] },
      );
  });
  render(<App />);
  await user.click(screen.getByRole("button", { name: "Memory" }));
  await user.click(
    await screen.findByRole("button", { name: /Shared source/ }),
  );
  const check = screen.getByRole("button", { name: "Check instruction sizes" });
  await user.click(check);
  expect(await screen.findByText("Updated.")).toBeTruthy();

  available = false;
  await user.click(check);
  expect(await screen.findByText("Instruction file unavailable.")).toBeTruthy();
  expect(screen.queryByText("Updated.")).toBeNull();

  available = true;
  await user.click(check);
  expect(await screen.findByText("Within budget")).toBeTruthy();
  expect(screen.getByText("Updated.")).toBeTruthy();

  // A later snapshot can remove the file while the drawer stays open.
  available = false;
  act(() => latestEventSource?.onmessage?.());
  expect(await screen.findByText("Instruction file unavailable.")).toBeTruthy();
  expect(screen.queryByText("Updated.")).toBeNull();
});

it("auto-unlocks every view for a multi-host fleet", async () => {
  serve(["laptop", "station"]);
  render(<App />);
  await waitFor(() => expect(railViews()).toHaveLength(VIEWS.length));
  expect(rail().getByRole("button", { name: "Show fewer views" })).toBeTruthy();
  await waitFor(() => expect(requested).toContain("/api/network"));
});

it("respects an explicit Day-0 choice and marks the suggestion", async () => {
  localStorage.setItem("keel.views.all", "core");
  serve(["laptop", "station"]);
  render(<App />);
  const toggle = await screen.findByRole("button", {
    name: /6 more views, suggested for this fleet/,
  });
  expect(toggle.title).toContain("2 hosts declared");
  expect(railViews()).toEqual(["Overview", "Workers", "Tracing", "Machines"]);
  await settle();
  expect(requested).toContain("/api/network");
});

// Decisions is off the Day-0 rail until something waits on the operator,
// so data-loading tests open it by deep link, as a Needs You link would.
function openDecisions() {
  act(() => {
    location.hash = "#/decisions";
    window.dispatchEvent(new HashChangeEvent("hashchange"));
  });
}

/**
 * Pin a worker to the dock: a row opens the detail pane, its Pin toggle keeps
 * the worker in the dock, and closing the detail shows the dock again.
 */
async function pinRow(user: ReturnType<typeof userEvent.setup>, name: RegExp) {
  await user.click(
    within(await screen.findByRole("row", { name })).getByRole("gridcell"),
  );
  const detail = within(screen.getByRole("region", { name: "Worker detail" }));
  const pin = detail.getByRole("button", { name: /^Pin/ });
  if (pin.getAttribute("aria-pressed") !== "true") await user.click(pin);
  await user.click(detail.getByRole("button", { name: "Close worker detail" }));
}

async function takeControl(user: ReturnType<typeof userEvent.setup>) {
  await pinRow(user, /Job 41/);
  const pane = within(
    screen
      .getByRole("button", { name: /Unpin .* on .* \(PID 41\)/ })
      .closest("article")!,
  );
  await user.click(pane.getByRole("button", { name: "Take control" }));
}

it("does not flash setup or All clear while the first worker scan is pending", async () => {
  let finish!: (response: Response) => void;
  serve(["laptop"], (url) => {
    if (url === "/api/workers")
      return new Promise<Response>((resolve) => {
        finish = resolve;
      });
    if (url === "/api/status")
      return Response.json({
        status: {
          hosts: [
            {
              id: "laptop",
              data: {
                metrics: {
                  ram_total_bytes: 1024,
                  ram_used_bytes: 256,
                  free_disk_bytes: 10000,
                  swap_used_bytes: 0,
                },
              },
            },
          ],
        },
        governor: { state: "GREEN" },
      });
  });
  render(<App />);
  act(() => latestEventSource?.onopen?.());
  await waitFor(() => expect(unique()).toEqual([...DAY0].sort()));
  await settle();
  expect(
    screen.getByRole("heading", { level: 1, name: "Checking your machines…" }),
  ).toBeTruthy();
  expect(
    screen.queryByRole("region", { name: "First-run onboarding" }),
  ).toBeNull();
  finish(Response.json({ workers: [] }));
  expect(
    await screen.findByRole("heading", { level: 1, name: "All clear" }),
  ).toBeTruthy();
  expect(screen.getByRole("button", { name: "Copy codex" })).toBeTruthy();
});

it("settles with bounded commits on CLI reservation and reconciles across App reload", async () => {
  const user = userEvent.setup();
  const posts: { url: string; body: unknown }[] = [];
  serve(["laptop"], async (url, init) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      return Response.json({
        workers: [
          {
            host: "laptop",
            pid: 41,
            summary: "Job 41",
            harness: "codex",
            state: "working",
          },
        ],
      });
    }
    if (
      path === "/api/workers/laptop%3A41/takeover" &&
      init?.method === "POST"
    ) {
      posts.push({ url, body: JSON.parse(String(init.body ?? "{}")) });
      return Response.json({
        write_enabled: false,
        terminal_transport: "cli_only",
        mode: "takeover",
        milestone: "m1-feature",
        receipt: {},
      });
    }
    return undefined;
  });

  let commits = 0;
  const first = render(
    <Profiler
      id="app"
      onRender={() => {
        commits += 1;
      }}
    >
      <App />
    </Profiler>,
  );
  await user.click(rail().getByRole("button", { name: "Workers" }));
  await takeControl(user);
  const dialog = within(screen.getByRole("dialog", { name: "Take control?" }));
  await user.click(dialog.getByText("Control details"));
  await user.clear(dialog.getByLabelText("Task ID"));
  await user.type(dialog.getByLabelText("Task ID"), "m1-feature");
  await user.type(
    dialog.getByLabelText("Why are you taking over?"),
    "Inspect output",
  );
  const commitsBefore = commits;
  await user.click(dialog.getByRole("button", { name: "Take control" }));

  const dock = within(
    screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  );
  expect(
    await dock.findByText("You're in control", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
  await settle();
  expect(commits - commitsBefore).toBeLessThan(20);
  expect(posts).toEqual([
    {
      url: "/api/workers/laptop%3A41/takeover",
      body: {
        reason: "Inspect output",
        milestone: "m1-feature",
        host: "laptop",
      },
    },
  ]);

  // Simulate reload: unmount and mount fresh App.
  first.unmount();
  render(<App />);
  const reloadedDock = within(
    screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  );
  expect(
    await reloadedDock.findByText("You're in control", {
      selector: ".ctrl-pill",
    }),
  ).toBeTruthy();
  expect(reloadedDock.getByText("Control restored")).toBeTruthy();
});

it("gives the store single ownership of /api/network without duplicate expanded deep-link calls", async () => {
  const user = userEvent.setup();
  history.replaceState(null, "", "/#/network");
  serve(["laptop", "station"], async (url) => {
    if (url.startsWith("/api/network")) {
      return Response.json({
        hosts: [
          {
            id: "laptop",
            data: {
              latest: { timestamp: Date.now() / 1000, gateway: true },
            },
          },
        ],
      });
    }
    return undefined;
  });

  render(<App />);
  await waitFor(() => expect(railViews()).toHaveLength(VIEWS.length));
  await settle();
  expect(requested.filter((path) => path === "/api/network")).toHaveLength(1);

  await user.click(
    screen.getByRole("button", { name: "Check for new results" }),
  );
  await waitFor(() =>
    expect(requestedUrls).toContain("/api/network?refresh=1"),
  );

  await user.click(rail().getByRole("button", { name: "Overview" }));
  await user.click(rail().getByRole("button", { name: "Network" }));
  await waitFor(() =>
    expect(requested.filter((path) => path === "/api/network")).toHaveLength(3),
  );
});

it("loads accounts and coordinators on Decisions and revalidates stale decisions", async () => {
  const user = userEvent.setup();
  let decisionCalls = 0;
  serve(["laptop"], async (url) => {
    const path = url.split("?")[0];
    if (path === "/api/accounts") {
      return Response.json({
        summary: { signed_in: 0, total_checks: 1, needs_attention: 1 },
        hosts: [{ host: "laptop", reachable: true }],
        profiles: [{ id: "codex", host: "laptop", label: "codex" }],
      });
    }
    if (path === "/api/coordinators") {
      return Response.json({ hosts: [] });
    }
    if (path === "/api/decisions") {
      decisionCalls += 1;
      return Response.json(
        decisionCalls === 1
          ? {
              items: [
                {
                  severity: "info",
                  source: "Operator evidence",
                  host: "local",
                  title: "Operator evidence incomplete",
                },
              ],
              account_evidence: "unavailable",
              coordinator_evidence: "unavailable",
            }
          : {
              items: [
                {
                  severity: "urgent",
                  source: "keel_account",
                  host: "laptop",
                  title: "codex: sign_in_required",
                },
              ],
              account_evidence: "available",
              coordinator_evidence: "available",
            },
      );
    }
    return undefined;
  });

  render(<App />);
  await waitFor(() => expect(decisionCalls).toBe(1));
  openDecisions();
  await waitFor(() => expect(requested).toContain("/api/accounts"));
  await waitFor(() => expect(requested).toContain("/api/coordinators"));
  expect(await screen.findByText("codex: Sign-in required")).toBeTruthy();
  expect(decisionCalls).toBe(2);
});

it("counts unavailable errors only for active sources", async () => {
  const user = userEvent.setup();
  serve(["laptop"], async (url) => {
    if (url.split("?")[0] === "/api/method-evidence") {
      return Response.json({ error: "boom" }, { status: 500 });
    }
    return undefined;
  });

  render(<App />);
  await user.click(rail().getByRole("button", { name: /Show all views/ }));
  await user.click(rail().getByRole("button", { name: "Method" }));
  expect(await screen.findByText(/1 unavailable/)).toBeTruthy();

  await user.click(rail().getByRole("button", { name: "Overview" }));
  await settle();
  expect(screen.queryByText(/1 unavailable/)).toBeNull();
});

it("does not replay stale roster handback after unpin, repin, and new milestone reservation", async () => {
  const user = userEvent.setup();
  let handbackCalls = 0;
  const takeovers: unknown[] = [];
  serve(["laptop"], async (url, init) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      return Response.json({
        workers: [
          {
            host: "laptop",
            pid: 41,
            summary: "Job 41",
            harness: "codex",
            state: "working",
          },
        ],
      });
    }
    if (
      path === "/api/workers/laptop%3A41/takeover" &&
      init?.method === "POST"
    ) {
      const body = JSON.parse(String(init.body ?? "{}")) as {
        milestone?: string;
      };
      takeovers.push(body);
      return Response.json({
        write_enabled: false,
        terminal_transport: "cli_only",
        mode: "takeover",
        milestone: body.milestone ?? "m1-first",
        receipt: {},
      });
    }
    if (
      path === "/api/workers/laptop%3A41/handback" &&
      init?.method === "POST"
    ) {
      handbackCalls += 1;
      return Response.json({ write_enabled: false, mode: "watch" });
    }
    return undefined;
  });

  render(<App />);
  await user.click(rail().getByRole("button", { name: "Workers" }));
  const row = () => within(screen.getByRole("row", { name: /Job 41/ }));
  await takeControl(user);
  let dialog = within(screen.getByRole("dialog", { name: "Take control?" }));
  await user.click(dialog.getByText("Control details"));
  await user.clear(dialog.getByLabelText("Task ID"));
  await user.type(dialog.getByLabelText("Task ID"), "m1-first");
  await user.type(
    dialog.getByLabelText("Why are you taking over?"),
    "First lease",
  );
  await user.click(dialog.getByRole("button", { name: "Take control" }));

  const dock = () =>
    within(
      screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
    );
  expect(
    await dock().findByText("You're in control", { selector: ".ctrl-pill" }),
  ).toBeTruthy();

  // Release from the Workers table row, then unpin the pane.
  await user.click(row().getByRole("button", { name: /Hand back .* on / }));
  expect(
    await dock().findByText("Agent driving", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
  expect(handbackCalls).toBe(1);

  await user.click(
    dock().getByRole("button", { name: /Unpin .* on .* \(PID 41\)/ }),
  );
  expect(
    screen.queryByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  ).toBeNull();

  // Re-pin and reserve a new milestone: the previous handback must NOT replay.
  await takeControl(user);
  dialog = within(screen.getByRole("dialog", { name: "Take control?" }));
  await user.click(dialog.getByText("Control details"));
  await user.clear(dialog.getByLabelText("Task ID"));
  await user.type(dialog.getByLabelText("Task ID"), "m2-second");
  await user.clear(dialog.getByLabelText("Why are you taking over?"));
  await user.type(
    dialog.getByLabelText("Why are you taking over?"),
    "Second lease",
  );
  await user.click(dialog.getByRole("button", { name: "Take control" }));

  expect(
    await dock().findByText("You're in control", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
  await settle();
  expect(handbackCalls).toBe(1);
  expect(takeovers).toHaveLength(2);
  expect(dock().getByText("m2-second")).toBeTruthy();
});

it("reconciles pinned workers against live /api/workers state and protects leased pins", async () => {
  const user = userEvent.setup();
  let workerStateNow = "working";
  const allWorkers = [1, 2, 3, 4, 5].map((n) => ({
    host: "laptop",
    pid: 40 + n,
    summary: `Job ${40 + n}`,
    harness: "codex",
    state: n === 1 ? workerStateNow : "working",
  }));
  serve(["laptop"], async (url, init) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      return Response.json({
        workers: allWorkers.map((w) =>
          w.pid === 41 ? { ...w, state: workerStateNow } : w,
        ),
      });
    }
    if (
      path === "/api/workers/laptop%3A41/takeover" &&
      init?.method === "POST"
    ) {
      return Response.json({
        write_enabled: false,
        terminal_transport: "cli_only",
        mode: "takeover",
        milestone: "m1-keep",
        receipt: {},
      });
    }
    return undefined;
  });

  const first = render(<App />);
  await user.click(rail().getByRole("button", { name: "Workers" }));
  for (const pid of [41, 42, 43, 44])
    await pinRow(user, new RegExp(`Job ${pid}`));
  const dock = within(
    screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  );
  await takeControl(user);
  const dialog = within(screen.getByRole("dialog", { name: "Take control?" }));
  await user.click(dialog.getByText("Control details"));
  await user.clear(dialog.getByLabelText("Task ID"));
  await user.type(dialog.getByLabelText("Task ID"), "m1-keep");
  await user.type(
    dialog.getByLabelText("Why are you taking over?"),
    "Hold lease",
  );
  await user.click(dialog.getByRole("button", { name: "Take control" }));
  expect(
    await dock.findByText("You're in control", { selector: ".ctrl-pill" }),
  ).toBeTruthy();

  // Pinning a 5th worker must evict pid 42 (unleased), keeping leased pid 41.
  const r45 = within(screen.getByRole("row", { name: /Job 45/ }));
  await pinRow(user, /Job 45/);
  expect(dock.getByRole("article", { name: /^Job 41 · / })).toBeTruthy();
  expect(dock.queryByRole("article", { name: /^Job 42 · / })).toBeNull();
  expect(
    dock.getByText("You're in control", { selector: ".ctrl-pill" }),
  ).toBeTruthy();

  // Simulate reload where /api/workers now reports pid 41 as idle.
  workerStateNow = "idle";
  first.unmount();
  render(<App />);
  const reloadedDock = within(
    screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  );
  expect(await reloadedDock.findByText("Control restored")).toBeTruthy();
});

it("does not abort an in-flight expanded /api/network request when switching to Network", async () => {
  const user = userEvent.setup();
  let resolveNetwork!: (res: Response) => void;
  let aborted = 0;
  serve(["laptop", "station"], (url, init) => {
    if (url.startsWith("/api/network")) {
      init?.signal?.addEventListener("abort", () => {
        aborted += 1;
      });
      return new Promise<Response>((resolve) => {
        resolveNetwork = resolve;
      });
    }
    return undefined;
  });

  render(<App />);
  await waitFor(() =>
    expect(requested.filter((p) => p === "/api/network")).toHaveLength(1),
  );
  await user.click(rail().getByRole("button", { name: "Network" }));
  await settle();
  expect(aborted).toBe(0);
  expect(requested.filter((p) => p === "/api/network")).toHaveLength(1);

  resolveNetwork(
    Response.json({
      hosts: [
        {
          id: "laptop",
          data: { latest: { timestamp: Date.now() / 1000, gateway: true } },
        },
      ],
    }),
  );
  expect(await screen.findByText("Healthy")).toBeTruthy();
});

it("revalidates Decisions only after updated accounts and coordinators settle", async () => {
  const user = userEvent.setup();
  let resolveAccounts!: (res: Response) => void;
  let decisionCalls = 0;
  serve(["laptop"], (url) => {
    const path = url.split("?")[0];
    if (path === "/api/accounts") {
      return new Promise<Response>((resolve) => {
        resolveAccounts = resolve;
      });
    }
    if (path === "/api/coordinators") {
      return Response.json({ hosts: [] });
    }
    if (path === "/api/decisions") {
      decisionCalls += 1;
      return Response.json(
        decisionCalls === 1
          ? {
              items: [],
              account_evidence: "available",
              coordinator_evidence: "available",
            }
          : {
              items: [
                {
                  severity: "urgent",
                  source: "keel_account",
                  host: "laptop",
                  title: "codex: sign_in_required",
                },
              ],
              account_evidence: "available",
              coordinator_evidence: "available",
            },
      );
    }
    return undefined;
  });

  render(<App />);
  await waitFor(() => expect(decisionCalls).toBe(1));
  openDecisions();
  await waitFor(() => expect(requested).toContain("/api/accounts"));
  // While accounts is still pending, decisions must show Checking decisions… (not Nothing needs you).
  await settle();
  expect(decisionCalls).toBe(1);
  expect(screen.getAllByText("Checking decisions…").length).toBeGreaterThan(0);
  expect(screen.queryByText("Nothing needs you")).toBeNull();

  resolveAccounts(
    Response.json({
      summary: { signed_in: 0, total_checks: 1, needs_attention: 1 },
      hosts: [{ host: "laptop", reachable: true }],
      profiles: [{ id: "codex", host: "laptop", label: "codex" }],
    }),
  );
  expect(await screen.findByText("codex: Sign-in required")).toBeTruthy();
  expect(decisionCalls).toBe(2);
});

it("serializes per-worker takeover, protects busy pins, and publishes lease even if unpinned mid-flight", async () => {
  const user = userEvent.setup();
  let resolveTakeover!: (res: Response) => void;
  let takeoverCalls = 0;
  const allWorkers = [1, 2, 3, 4, 5].map((n) => ({
    host: "laptop",
    pid: 40 + n,
    summary: `Job ${40 + n}`,
    harness: "codex",
    state: "working",
  }));
  serve(["laptop"], (url, init) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      return Response.json({ workers: allWorkers });
    }
    if (
      path === "/api/workers/laptop%3A41/takeover" &&
      init?.method === "POST"
    ) {
      takeoverCalls += 1;
      return new Promise<Response>((resolve) => {
        resolveTakeover = resolve;
      });
    }
    return undefined;
  });

  render(<App />);
  await user.click(rail().getByRole("button", { name: "Workers" }));
  for (const pid of [41, 42, 43, 44])
    await pinRow(user, new RegExp(`Job ${pid}`));
  const row41 = () => within(screen.getByRole("row", { name: /Job 41/ }));
  await takeControl(user);
  const dialog = within(screen.getByRole("dialog", { name: "Take control?" }));
  await user.click(dialog.getByText("Control details"));
  await user.clear(dialog.getByLabelText("Task ID"));
  await user.type(dialog.getByLabelText("Task ID"), "m1-busy");
  await user.type(
    dialog.getByLabelText("Why are you taking over?"),
    "Hold busy",
  );
  await user.click(dialog.getByRole("button", { name: "Take control" }));

  // Close the dialog while POST is still in flight, then verify row & dock serialize and protect pid 41.
  await waitFor(() => expect(takeoverCalls).toBe(1));
  await user.click(dialog.getByRole("button", { name: "Cancel" }));
  const dock = within(
    screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  );
  const pane41 = within(dock.getByRole("article", { name: /^Job 41 · / }));
  expect(
    (
      pane41.getByRole("button", {
        name: "Take control",
      }) as HTMLButtonElement
    ).disabled,
  ).toBe(true);
  expect(
    (
      pane41.getByRole("button", {
        name: /Unpin .* on .* \(PID 41\)/,
      }) as HTMLButtonElement
    ).disabled,
  ).toBe(true);

  const row45 = within(screen.getByRole("row", { name: /Job 45/ }));
  await pinRow(user, /Job 45/);
  expect(dock.getByRole("article", { name: /^Job 41 · / })).toBeTruthy();
  expect(dock.queryByRole("article", { name: /^Job 42 · / })).toBeNull();

  resolveTakeover(
    Response.json({
      write_enabled: false,
      terminal_transport: "cli_only",
      mode: "takeover",
      milestone: "m1-busy",
      receipt: {},
    }),
  );
  await waitFor(() =>
    expect(
      row41().getByRole("button", { name: /Hand back .* on / }),
    ).toBeTruthy(),
  );
  expect(
    await pane41.findByText("You're in control", { selector: ".ctrl-pill" }),
  ).toBeTruthy();
  expect(sessionStorage.getItem("keel.cli_leases")).toContain("m1-busy");
});

it("refuses a 5th pane with an inline status hint when all 4 pinned workers hold leases", async () => {
  const user = userEvent.setup();
  const allWorkers = [1, 2, 3, 4, 5].map((n) => ({
    host: "laptop",
    pid: 40 + n,
    summary: `Job ${40 + n}`,
    harness: "codex",
    state: n <= 4 ? "human_driving" : "working",
  }));
  serve(["laptop"], (url) => {
    if (url.split("?")[0] === "/api/workers") {
      return Response.json({ workers: allWorkers });
    }
    return undefined;
  });

  render(<App />);
  await user.click(rail().getByRole("button", { name: "Workers" }));
  for (const pid of [41, 42, 43, 44])
    await pinRow(user, new RegExp(`Job ${pid}`));
  expect(
    screen.getAllByRole("article", { name: /^Job 4[1-4] · / }),
  ).toHaveLength(4);

  const row45 = within(screen.getByRole("row", { name: /Job 45/ }));
  await pinRow(user, /Job 45/);
  expect(
    screen.getAllByText("You're controlling 4 agents. Hand one back first.")
      .length,
  ).toBeGreaterThan(0);
  const dock = within(
    screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  );
  expect(dock.queryByRole("article", { name: /^Job 45 · / })).toBeNull();
});

it("preserves forced /api/network?refresh=1 across unrelated SSE fleet events", async () => {
  const user = userEvent.setup();
  history.replaceState(null, "", "/#/network");
  let resolveForced!: (res: Response) => void;
  let aborted = 0;
  serve(["laptop"], (url, init) => {
    if (url === "/api/network?refresh=1") {
      init?.signal?.addEventListener("abort", () => {
        aborted += 1;
      });
      return new Promise<Response>((resolve) => {
        resolveForced = resolve;
      });
    }
    if (url === "/api/network") {
      return Response.json({
        hosts: [
          {
            id: "laptop",
            data: { latest: { timestamp: Date.now() / 1000, gateway: true } },
          },
        ],
      });
    }
    return undefined;
  });

  render(<App />);
  await waitFor(() => expect(requestedUrls).toContain("/api/network"));
  await user.click(
    screen.getByRole("button", { name: "Check for new results" }),
  );
  await waitFor(() =>
    expect(requestedUrls).toContain("/api/network?refresh=1"),
  );

  // Unrelated SSE fleet event arrives while ?refresh=1 is still in flight.
  act(() => {
    latestEventSource?.onmessage?.();
  });
  await settle();
  expect(aborted).toBe(0);
  expect(requestedUrls.filter((u) => u.startsWith("/api/network"))).toEqual([
    "/api/network",
    "/api/network?refresh=1",
  ]);

  resolveForced(
    Response.json({
      hosts: [
        {
          id: "laptop",
          data: { latest: { timestamp: Date.now() / 1000, gateway: true } },
        },
      ],
    }),
  );
  await waitFor(() =>
    expect(
      screen
        .getByRole("button", { name: "Check for new results" })
        .hasAttribute("disabled"),
    ).toBe(false),
  );
});

it("revalidates Decisions on deep link even when /api/decisions settles before /api/accounts", async () => {
  history.replaceState(null, "", "/#/decisions");
  let resolveAccounts!: (res: Response) => void;
  let decisionCalls = 0;
  serve(["laptop"], (url) => {
    const path = url.split("?")[0];
    if (path === "/api/accounts") {
      return new Promise<Response>((resolve) => {
        resolveAccounts = resolve;
      });
    }
    if (path === "/api/coordinators") {
      return Response.json({ hosts: [] });
    }
    if (path === "/api/decisions") {
      decisionCalls += 1;
      return Response.json(
        decisionCalls === 1
          ? {
              items: [],
              account_evidence: "unavailable",
              coordinator_evidence: "available",
            }
          : {
              items: [
                {
                  severity: "urgent",
                  source: "keel_account",
                  host: "laptop",
                  title: "codex: sign_in_required",
                },
              ],
              account_evidence: "available",
              coordinator_evidence: "available",
            },
      );
    }
    return undefined;
  });

  render(<App />);
  await waitFor(() => expect(decisionCalls).toBe(1));
  expect(screen.getAllByText("Checking decisions…").length).toBeGreaterThan(0);
  expect(screen.queryByText("Nothing needs you")).toBeNull();

  resolveAccounts(
    Response.json({
      summary: { signed_in: 0, total_checks: 1, needs_attention: 1 },
      hosts: [{ host: "laptop", reachable: true }],
      profiles: [{ id: "codex", host: "laptop", label: "codex" }],
    }),
  );
  expect(await screen.findByText("codex: Sign-in required")).toBeTruthy();
  expect(decisionCalls).toBe(2);
});

it("releases a 5th stored CLI lease directly from Workers even when 4 other leased panes are pinned", async () => {
  const user = userEvent.setup();
  const allWorkers = [1, 2, 3, 4, 5].map((n) => ({
    host: "laptop",
    pid: 40 + n,
    summary: `Job ${40 + n}`,
    harness: "codex",
    state: "working",
  }));
  localStorage.setItem("keel.pins", JSON.stringify(allWorkers));
  sessionStorage.setItem(
    "keel.cli_leases",
    JSON.stringify(
      Object.fromEntries(
        allWorkers.map((w, idx) => [
          `laptop:${w.pid}`,
          { milestone: `m1-${w.pid}`, reservedAt: 1000 - idx },
        ]),
      ),
    ),
  );
  const handbacks: { url: string; body: Record<string, string> }[] = [];
  serve(["laptop"], async (url, init) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      return Response.json({ workers: allWorkers });
    }
    if (path.endsWith("/handback") && init?.method === "POST") {
      handbacks.push({
        url: path,
        body: JSON.parse(String(init.body ?? "{}")),
      });
      return Response.json({
        write_enabled: false,
        mode: "watch",
        milestone: "m1-45",
      });
    }
    return undefined;
  });

  render(<App />);
  await user.click(rail().getByRole("button", { name: "Workers" }));
  const dock = within(
    screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  );
  for (const pid of [41, 42, 43, 44]) {
    expect(
      dock.getByRole("article", { name: new RegExp(`^Job ${pid} · `) }),
    ).toBeTruthy();
  }
  expect(dock.queryByRole("article", { name: /^Job 45 · / })).toBeNull();

  const row45 = () => within(screen.getByRole("row", { name: /Job 45/ }));
  await user.click(row45().getByRole("button", { name: /Hand back .* on / }));
  await waitFor(() => expect(handbacks).toHaveLength(1));
  expect(handbacks[0]).toEqual({
    url: "/api/workers/laptop%3A45/handback",
    body: {
      reason: "Operator handback",
      milestone: "m1-45",
      host: "laptop",
    },
  });
  await waitFor(() => expect(row45().getByText("Working")).toBeTruthy());
  for (const pid of [41, 42, 43, 44]) {
    expect(
      dock.getByRole("article", { name: new RegExp(`^Job ${pid} · `) }),
    ).toBeTruthy();
  }
  const savedLeases = JSON.parse(
    sessionStorage.getItem("keel.cli_leases") ?? "{}",
  );
  expect(savedLeases["laptop:45"]).toBeUndefined();
  expect(savedLeases["laptop:44"]).toBeTruthy();
});

it("never offers Clear saved control when /api/auth/session returns 404 during handback", async () => {
  const user = userEvent.setup();
  const worker = {
    host: "laptop",
    pid: 41,
    summary: "Job 41",
    harness: "codex",
    state: "working",
  };
  localStorage.setItem("keel.pins", JSON.stringify([worker]));
  sessionStorage.setItem(
    "keel.cli_leases",
    JSON.stringify({
      "laptop:41": { milestone: "m1-keep", reservedAt: 1000 },
    }),
  );
  let failAuthSession = false;
  let handbackPostCalls = 0;
  serve(["laptop"], (url, init) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      return Response.json({ workers: [worker] });
    }
    if (path === "/api/auth/session" && failAuthSession) {
      return new Response("Not Found", { status: 404 });
    }
    if (
      path === "/api/workers/laptop%3A41/handback" &&
      init?.method === "POST"
    ) {
      handbackPostCalls += 1;
      return Response.json({ write_enabled: false, mode: "watch" });
    }
    return undefined;
  });

  render(<App />);
  await user.click(await screen.findByRole("button", { name: /Job 41/ }));
  const dock = within(
    await screen.findByRole("region", { name: "Worker detail" }),
  );
  const releaseBtn = await dock.findByRole("button", {
    name: "Hand back",
  });
  failAuthSession = true;
  await user.click(releaseBtn);
  expect(
    await dock.findByText("Session check unavailable (HTTP 404)."),
  ).toBeTruthy();
  expect(handbackPostCalls).toBe(0);
  expect(
    dock.queryByRole("button", { name: "Clear saved control" }),
  ).toBeNull();
  const savedLeases = JSON.parse(
    sessionStorage.getItem("keel.cli_leases") ?? "{}",
  );
  expect(savedLeases["laptop:41"]?.milestone).toBe("m1-keep");
});

it("revalidates Decisions when batched Overview-to-Decisions settlements resolve in one flush", async () => {
  const user = userEvent.setup();
  let decisionCalls = 0;
  serve(["laptop"], (url) => {
    const path = url.split("?")[0];
    if (path === "/api/accounts") {
      return Response.json({
        summary: { signed_in: 0, total_checks: 1, needs_attention: 1 },
        hosts: [{ host: "laptop", reachable: true }],
        profiles: [{ id: "codex", host: "laptop", label: "codex" }],
      });
    }
    if (path === "/api/coordinators") {
      return Response.json({ hosts: [] });
    }
    if (path === "/api/decisions") {
      decisionCalls += 1;
      return Response.json(
        decisionCalls === 1
          ? {
              items: [],
              account_evidence: "available",
              coordinator_evidence: "available",
            }
          : {
              items: [
                {
                  severity: "urgent",
                  source: "keel_account",
                  host: "laptop",
                  title: "codex: sign_in_required",
                },
              ],
              account_evidence: "available",
              coordinator_evidence: "available",
            },
      );
    }
    return undefined;
  });

  render(<App />);
  await waitFor(() => expect(decisionCalls).toBe(1));
  openDecisions();
  expect(await screen.findByText("codex: Sign-in required")).toBeTruthy();
  expect(decisionCalls).toBe(2);
});

it("syncs WorkerPane lease state when a worker is pinned while direct Workers handback is in flight", async () => {
  const user = userEvent.setup();
  const allWorkers = [1, 2, 3, 4, 5].map((n) => ({
    host: "laptop",
    pid: 40 + n,
    summary: `Job ${40 + n}`,
    harness: "codex",
    state: "working",
  }));
  // 41..43 are leased & pinned, 44 is unleased & pinned (watch-only), 45 is unpinned & leased.
  localStorage.setItem("keel.pins", JSON.stringify(allWorkers.slice(0, 4)));
  sessionStorage.setItem(
    "keel.cli_leases",
    JSON.stringify({
      "laptop:41": { milestone: "m1-41", reservedAt: 1000 },
      "laptop:42": { milestone: "m1-42", reservedAt: 999 },
      "laptop:43": { milestone: "m1-43", reservedAt: 998 },
      "laptop:45": { milestone: "m1-45", reservedAt: 997 },
    }),
  );
  let resolveHandback!: (res: Response) => void;
  serve(["laptop"], (url, init) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      return Response.json({ workers: allWorkers });
    }
    if (
      path === "/api/workers/laptop%3A45/handback" &&
      init?.method === "POST"
    ) {
      return new Promise<Response>((resolve) => {
        resolveHandback = resolve;
      });
    }
    return undefined;
  });

  render(<App />);
  await user.click(rail().getByRole("button", { name: "Workers" }));
  const row45 = () => within(screen.getByRole("row", { name: /Job 45/ }));
  await user.click(row45().getByRole("button", { name: /Hand back .* on / }));
  await waitFor(() => expect(resolveHandback).toBeDefined());

  // Pin worker 45 (evicting watch-only 44) BEFORE the direct handback resolves.
  await pinRow(user, /Job 45/);
  const dock = within(
    screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  );
  const pane45 = () =>
    within(dock.getByRole("article", { name: /^Job 45 · / }));
  expect(pane45().getByText("Control restored")).toBeTruthy();
  expect(
    (
      pane45().getByRole("button", {
        name: "Hand back",
      }) as HTMLButtonElement
    ).disabled,
  ).toBe(true);

  resolveHandback(
    Response.json({ write_enabled: false, mode: "watch", milestone: "m1-45" }),
  );
  await waitFor(() =>
    expect(
      pane45().getByText("Agent driving", { selector: ".ctrl-pill" }),
    ).toBeTruthy(),
  );
  expect(pane45().getByRole("button", { name: "Take control" })).toBeTruthy();
  expect(row45().getByText("Working")).toBeTruthy();
});

it("clears stale Workers handback error across WorkerDock re-reservation and subsequent session 404", async () => {
  const user = userEvent.setup();
  const allWorkers = [1, 2, 3, 4, 5].map((n) => ({
    host: "laptop",
    pid: 40 + n,
    summary: `Job ${40 + n}`,
    harness: "codex",
    state: "working",
  }));
  localStorage.setItem("keel.pins", JSON.stringify(allWorkers.slice(0, 4)));
  sessionStorage.setItem(
    "keel.cli_leases",
    JSON.stringify({
      "laptop:41": { milestone: "m1-41", reservedAt: 1000 },
      "laptop:42": { milestone: "m1-42", reservedAt: 999 },
      "laptop:43": { milestone: "m1-43", reservedAt: 998 },
      "laptop:44": { milestone: "m1-44", reservedAt: 997 },
      "laptop:45": { milestone: "m1-old", reservedAt: 996 },
    }),
  );
  let failAuthSession = false;
  let handback45Calls = 0;
  serve(["laptop"], (url, init) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      return Response.json({ workers: allWorkers });
    }
    if (path === "/api/auth/session" && failAuthSession) {
      return new Response("Not Found", { status: 404 });
    }
    if (
      path === "/api/workers/laptop%3A45/handback" &&
      init?.method === "POST"
    ) {
      handback45Calls += 1;
      return new Response("Not Found", { status: 404 });
    }
    if (
      path === "/api/workers/laptop%3A44/handback" &&
      init?.method === "POST"
    ) {
      return Response.json({ write_enabled: false, mode: "watch" });
    }
    if (
      path === "/api/workers/laptop%3A45/takeover" &&
      init?.method === "POST"
    ) {
      return Response.json({
        write_enabled: false,
        terminal_transport: "cli_only",
        mode: "takeover",
        milestone: "m1-new",
        receipt: {},
      });
    }
    return undefined;
  });

  render(<App />);
  await user.click(rail().getByRole("button", { name: "Workers" }));
  const row45 = () => within(screen.getByRole("row", { name: /Job 45/ }));
  await user.click(row45().getByRole("button", { name: /Hand back .* on / }));
  await waitFor(() => expect(handback45Calls).toBe(1));
  const workersRegion = within(screen.getByRole("region", { name: "Workers" }));
  expect(
    await workersRegion.findByRole("button", { name: "Clear saved control" }),
  ).toBeTruthy();

  // Release + unpin 44 so 45 can be pinned and operated directly inside WorkerDock.
  const dock = within(
    screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  );
  const pane44 = within(dock.getByRole("article", { name: /^Job 44 · / }));
  await user.click(pane44.getByRole("button", { name: "Hand back" }));
  await waitFor(() =>
    expect(
      (
        pane44.getByRole("button", {
          name: /Unpin .* on .* \(PID 44\)/,
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(false),
  );
  await user.click(
    pane44.getByRole("button", { name: /Unpin .* on .* \(PID 44\)/ }),
  );

  // Pin 45 while leased, then clear local lease via Workers and verify WorkerDock syncs immediately.
  await pinRow(user, /Job 45/);
  const pane45 = () =>
    within(dock.getByRole("article", { name: /^Job 45 · / }));
  expect(pane45().getByText("Control restored")).toBeTruthy();

  await user.click(
    workersRegion.getByRole("button", { name: "Clear saved control" }),
  );
  expect(
    workersRegion.queryByRole("button", { name: "Clear saved control" }),
  ).toBeNull();
  await waitFor(() =>
    expect(pane45().getByRole("button", { name: "Take control" })).toBeTruthy(),
  );

  await user.click(pane45().getByRole("button", { name: "Take control" }));
  const dialog = within(screen.getByRole("dialog", { name: "Take control?" }));
  await user.click(dialog.getByText("Control details"));
  await user.clear(dialog.getByLabelText("Task ID"));
  await user.type(dialog.getByLabelText("Task ID"), "m1-new");
  await user.type(
    dialog.getByLabelText("Why are you taking over?"),
    "Fresh lease",
  );
  await user.click(dialog.getByRole("button", { name: "Take control" }));
  expect(
    await pane45().findByText("Continue in your own terminal"),
  ).toBeTruthy();

  // Later /api/auth/session 404 must NEVER surface Clear saved control in Workers or Dock.
  failAuthSession = true;
  await user.click(pane45().getByRole("button", { name: "Hand back" }));
  expect(
    await pane45().findByText("Session check unavailable (HTTP 404)."),
  ).toBeTruthy();
  expect(
    screen.queryByRole("button", { name: "Clear saved control" }),
  ).toBeNull();
  expect(workersRegion.queryByRole("alert")).toBeNull();
  const savedLeases = JSON.parse(
    sessionStorage.getItem("keel.cli_leases") ?? "{}",
  );
  expect(savedLeases["laptop:45"]?.milestone).toBe("m1-new");
});

it("preserves active CLI control when sessionStorage denies writes until real handback", async () => {
  const user = userEvent.setup();
  const worker = {
    host: "laptop",
    pid: 41,
    summary: "Job 41",
    harness: "codex",
    state: "working",
  };
  const origDesc = Object.getOwnPropertyDescriptor(window, "sessionStorage");
  const deniedStorage = {
    length: 0,
    clear: () => {},
    getItem: () => null,
    key: () => null,
    removeItem: () => {},
    setItem: () => {
      throw new DOMException("Storage disabled", "SecurityError");
    },
  };
  Object.defineProperty(window, "sessionStorage", {
    configurable: true,
    value: deniedStorage,
  });

  serve(["laptop"], (url, init) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      return Response.json({ workers: [worker] });
    }
    if (
      path === "/api/workers/laptop%3A41/takeover" &&
      init?.method === "POST"
    ) {
      return Response.json({
        write_enabled: false,
        terminal_transport: "cli_only",
        mode: "takeover",
        milestone: "m1-mem",
        receipt: {},
      });
    }
    if (
      path === "/api/workers/laptop%3A41/handback" &&
      init?.method === "POST"
    ) {
      return Response.json({
        write_enabled: false,
        mode: "watch",
        milestone: "m1-mem",
      });
    }
    return undefined;
  });

  try {
    render(<App />);
    await user.click(rail().getByRole("button", { name: "Workers" }));
    const row41 = () => within(screen.getByRole("row", { name: /Job 41/ }));
    await takeControl(user);
    const dialog = within(
      screen.getByRole("dialog", { name: "Take control?" }),
    );
    await user.click(dialog.getByText("Control details"));
    await user.clear(dialog.getByLabelText("Task ID"));
    await user.type(dialog.getByLabelText("Task ID"), "m1-mem");
    await user.type(
      dialog.getByLabelText("Why are you taking over?"),
      "Memory fallback",
    );
    await user.click(dialog.getByRole("button", { name: "Take control" }));

    const dock = within(
      screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
    );
    const pane41 = within(dock.getByRole("article", { name: /^Job 41 · / }));
    expect(
      await pane41.findByText("Continue in your own terminal"),
    ).toBeTruthy();
    await settle();
    expect(
      pane41.getByText("You're in control", { selector: ".ctrl-pill" }),
    ).toBeTruthy();
    expect(
      row41().getByRole("button", { name: /Hand back .* on / }),
    ).toBeTruthy();
    expect(window.sessionStorage.getItem("keel.cli_leases")).toBeNull();

    // Real handback cleanly clears both Workers and WorkerPane.
    await user.click(pane41.getByRole("button", { name: "Hand back" }));
    await waitFor(() =>
      expect(
        pane41.getByText("Agent driving", { selector: ".ctrl-pill" }),
      ).toBeTruthy(),
    );
    expect(row41().getByText("Working")).toBeTruthy();
  } finally {
    if (origDesc) Object.defineProperty(window, "sessionStorage", origDesc);
  }
});

it("keeps settled sidebar worker and decision badges stable when SSE reload returns unavailable or errored data", async () => {
  let degrade = false;
  serve(["laptop", "remote"], async (url) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      if (degrade) {
        return Response.json({
          status: "unavailable",
          workers: [],
        });
      }
      return Response.json({
        workers: [
          { host: "laptop", pid: 41, harness: "codex", state: "working" },
          { host: "remote", pid: 42, harness: "claude", state: "working" },
        ],
      });
    }
    if (path === "/api/decisions") {
      if (degrade) {
        return new Response(JSON.stringify({ error: "probe timeout" }), {
          status: 503,
        });
      }
      return Response.json({
        items: [
          {
            id: "d1",
            source: "keel_account",
            severity: "urgent",
            host: "remote",
            title: "claude: refresh_required",
            why: "Refresh token",
          },
        ],
        account_evidence: "available",
        coordinator_evidence: "available",
      });
    }
    return undefined;
  });

  render(<App />);
  const workersNav = await rail().findByRole("button", { name: /Workers/ });
  const decisionsNav = await rail().findByRole("button", { name: /Decisions/ });
  expect(within(workersNav).getByLabelText("2 active workers")).toBeTruthy();
  expect(within(decisionsNav).getByLabelText("Needs you · 1")).toBeTruthy();

  degrade = true;
  act(() => {
    latestEventSource?.onmessage?.();
  });
  await settle();

  expect(within(workersNav).getByLabelText("2 active workers")).toBeTruthy();
  expect(within(decisionsNav).getByLabelText("Needs you · 1")).toBeTruthy();
  expect(await screen.findByText(/1 unavailable/)).toBeTruthy();
  const summary = within(
    screen.getByRole("region", { name: "Control summary" }),
  );
  expect(
    summary.getByRole("button", { name: /^Workers/ }).textContent,
  ).toContain("stale roster");
  expect(
    summary.getByRole("button", { name: /^Needs you/ }).textContent,
  ).toContain("Stale decisions");
  degrade = false;
  act(() => latestEventSource?.onmessage?.());
  await waitFor(() =>
    expect(
      summary.getByRole("button", { name: /^Workers/ }).textContent,
    ).not.toContain("stale roster"),
  );
  expect(
    summary.getByRole("button", { name: /^Needs you/ }).textContent,
  ).not.toContain("Stale decisions");
});

it.each([
  [
    "an HTTP 503",
    () =>
      new Response(JSON.stringify({ error: "probe timeout" }), { status: 503 }),
  ],
  [
    "a network error",
    () => {
      throw new TypeError("Failed to fetch");
    },
  ],
  [
    "unavailable evidence",
    () => Response.json({ status: "unavailable", items: [] }),
  ],
])(
  "pauses decision actions after a refresh fails with %s and restores them once a refresh succeeds",
  async (_name, failure) => {
    let degrade = false;
    serve(["laptop"], async (url) => {
      if (url.split("?")[0] !== "/api/decisions") return undefined;
      if (degrade) return failure();
      return Response.json({
        items: [
          {
            id: "d1",
            source: "keel_account",
            severity: "urgent",
            host: "laptop",
            title: "claude: refresh_required",
            why: "Refresh token",
            action_id: "account.guided_auth",
            action_params: { provider: "claude", host: "laptop" },
          },
        ],
        account_evidence: "available",
        coordinator_evidence: "available",
      });
    });
    const user = userEvent.setup();
    render(<App />);
    const decisionsNav = await rail().findByRole("button", {
      name: /Decisions/,
    });
    await user.click(decisionsNav);
    const page = () =>
      within(screen.getByRole("region", { name: "Decisions" }));
    const action = () =>
      page().findByRole("button", { name: "Guided Sign-In" });
    expect(((await action()) as HTMLButtonElement).disabled).toBe(false);
    expect(page().queryByText(/may be out of date/)).toBeNull();

    degrade = true;
    act(() => {
      latestEventSource?.onmessage?.();
    });
    await settle();

    // The last known decision and its count stay on screen, without actions.
    expect(within(decisionsNav).getByLabelText("Needs you · 1")).toBeTruthy();
    expect(page().getByText(/may be out of date/)).toBeTruthy();
    expect(page().getByText(/Actions are paused/)).toBeTruthy();
    expect(((await action()) as HTMLButtonElement).disabled).toBe(true);

    degrade = false;
    act(() => {
      latestEventSource?.onmessage?.();
    });
    await settle();

    await waitFor(() =>
      expect(page().queryByText(/may be out of date/)).toBeNull(),
    );
    expect(((await action()) as HTMLButtonElement).disabled).toBe(false);
  },
);

it("does not re-hydrate a stale sessionStorage lease after 200 handback when sessionStorage throws on erase", async () => {
  const user = userEvent.setup();
  const workers = [
    {
      host: "laptop",
      pid: 41,
      summary: "Job 41",
      harness: "codex",
      state: "working",
    },
    {
      host: "laptop",
      pid: 42,
      summary: "Job 42",
      harness: "codex",
      state: "working",
    },
  ];
  const staleRaw = JSON.stringify({
    "laptop:41": { milestone: "m1-stale", reservedAt: 1000 },
  });
  localStorage.setItem("keel.pins", JSON.stringify(workers));
  sessionStorage.setItem("keel.cli_leases", staleRaw);

  const origDesc = Object.getOwnPropertyDescriptor(window, "sessionStorage");
  let blockErase = false;
  Object.defineProperty(window, "sessionStorage", {
    configurable: true,
    value: {
      length: 1,
      clear: () => {},
      key: () => "keel.cli_leases",
      getItem: (k: string) => (k === "keel.cli_leases" ? staleRaw : null),
      removeItem: () => {
        if (blockErase) throw new DOMException("Read-only", "SecurityError");
      },
      setItem: () => {
        if (blockErase) throw new DOMException("Read-only", "SecurityError");
      },
    },
  });

  serve(["laptop"], (url, init) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      return Response.json({ workers });
    }
    if (
      path === "/api/workers/laptop%3A41/handback" &&
      init?.method === "POST"
    ) {
      return Response.json({
        write_enabled: false,
        mode: "watch",
        milestone: "m1-stale",
      });
    }
    if (
      path === "/api/workers/laptop%3A42/takeover" &&
      init?.method === "POST"
    ) {
      return Response.json({
        write_enabled: false,
        terminal_transport: "cli_only",
        mode: "takeover",
        milestone: "m1-two",
        receipt: {},
      });
    }
    return undefined;
  });

  try {
    render(<App />);
    await user.click(rail().getByRole("button", { name: "Workers" }));
    const dock = within(
      screen.getByRole("complementary", { name: /^Watching \d+ agents?$/ }),
    );
    const pane41 = within(dock.getByRole("article", { name: /^Job 41 · / }));
    const row41 = () => within(screen.getByRole("row", { name: /Job 41/ }));
    expect(
      await pane41.findByText("You're in control", { selector: ".ctrl-pill" }),
    ).toBeTruthy();

    // Erase fails with SecurityError, leaving stale laptop:41 inside sessionStorage.
    blockErase = true;
    await user.click(pane41.getByRole("button", { name: "Hand back" }));
    await waitFor(() =>
      expect(
        pane41.getByText("Agent driving", { selector: ".ctrl-pill" }),
      ).toBeTruthy(),
    );
    await settle();
    expect(
      pane41.queryByText("You're in control", { selector: ".ctrl-pill" }),
    ).toBeNull();
    expect(pane41.getByRole("button", { name: "Take control" })).toBeTruthy();
    expect(row41().getByText("Working")).toBeTruthy();

    // Reserving worker 42 also must NOT re-hydrate stale laptop:41 from sessionStorage.
    const pane42 = within(dock.getByRole("article", { name: /^Job 42 · / }));
    await user.click(pane42.getByRole("button", { name: "Take control" }));
    const dialog = within(
      screen.getByRole("dialog", { name: "Take control?" }),
    );
    await user.click(dialog.getByText("Control details"));
    await user.clear(dialog.getByLabelText("Task ID"));
    await user.type(dialog.getByLabelText("Task ID"), "m1-two");
    await user.type(
      dialog.getByLabelText("Why are you taking over?"),
      "Second lease",
    );
    await user.click(dialog.getByRole("button", { name: "Take control" }));
    expect(
      await pane42.findByText("Continue in your own terminal"),
    ).toBeTruthy();
    expect(
      pane41.queryByText("You're in control", { selector: ".ctrl-pill" }),
    ).toBeNull();
    expect(row41().getByText("Working")).toBeTruthy();

    // Unpinning and re-watching worker 41 also must NOT re-read stale sessionStorage on remount.
    await user.click(
      pane41.getByRole("button", { name: /Unpin .* on .* \(PID 41\)/ }),
    );
    expect(dock.queryByRole("article", { name: /^Job 41 · / })).toBeNull();
    await pinRow(user, /Job 41/);
    const repinned41 = within(
      await dock.findByRole("article", { name: /^Job 41 · / }),
    );
    expect(
      repinned41.getByText("Agent driving", { selector: ".ctrl-pill" }),
    ).toBeTruthy();
    expect(
      repinned41.queryByText("You're in control", { selector: ".ctrl-pill" }),
    ).toBeNull();
    expect(
      repinned41.getByRole("button", { name: "Take control" }),
    ).toBeTruthy();
  } finally {
    if (origDesc) Object.defineProperty(window, "sessionStorage", origDesc);
  }
});

it("updates live worker PIDs, host outages, and decisions when refresh returns partial outage snapshots", async () => {
  const user = userEvent.setup();
  let outage = false;
  serve(["laptop", "remote-1"], async (url) => {
    const path = url.split("?")[0];
    if (path === "/api/workers") {
      if (outage) {
        return Response.json({
          workers: [
            {
              host: "laptop",
              pid: 99,
              summary: "Task 99",
              harness: "codex",
              state: "working",
            },
          ],
          hosts_unavailable: ["remote-1"],
        });
      }
      return Response.json({
        workers: [
          {
            host: "laptop",
            pid: 41,
            summary: "Task 41",
            harness: "codex",
            state: "working",
          },
          {
            host: "remote-1",
            pid: 42,
            summary: "Task 42",
            harness: "claude",
            state: "working",
          },
        ],
      });
    }
    if (path === "/api/decisions") {
      if (outage) {
        return Response.json({
          items: [
            {
              id: "d-outage",
              source: "keel_account",
              severity: "urgent",
              host: "remote-1",
              title: "remote-1 auth check degraded",
              why: "SSH probe timed out",
            },
          ],
          account_evidence: "partial",
          coordinator_evidence: "available",
        });
      }
      return Response.json({
        items: [],
        account_evidence: "available",
        coordinator_evidence: "available",
      });
    }
    return undefined;
  });

  render(<App />);
  await user.click(await rail().findByRole("button", { name: /Workers/ }));
  expect(await screen.findByText(/Task 41/)).toBeTruthy();
  expect(screen.getByText(/\b41\b/)).toBeTruthy();

  outage = true;
  act(() => {
    latestEventSource?.onmessage?.();
  });
  await settle();

  expect(await screen.findByText(/Task 99/)).toBeTruthy();
  expect(screen.getByText(/\b99\b/)).toBeTruthy();
  expect(screen.queryByText(/Task 41/)).toBeNull();
  expect(
    screen.getByRole("row", { name: /remote-1.*scan incomplete/ }),
  ).toBeTruthy();
  const decisionsNav = rail().getByRole("button", { name: /Decisions/ });
  expect(within(decisionsNav).getByLabelText("Needs you · 1")).toBeTruthy();
});

it("keeps --demo worker pins in memory and leaves live Studio pins untouched", async () => {
  const user = userEvent.setup();
  const saved = [
    {
      host: "laptop",
      pid: 7,
      summary: "Live job",
      harness: "codex",
      state: "working",
    },
  ];
  const demoWorker = {
    host: "demo-box",
    pid: 11,
    summary: "Demo job",
    harness: "claude",
    state: "working",
  };
  localStorage.setItem("keel.pins", JSON.stringify(saved));
  serve(["laptop"], (url) => {
    const path = url.split("?")[0];
    if (path === "/api/shell")
      return Response.json({
        meta: { version: "0.1.1", config_loaded: true, rung: 1, demo: true },
        hosts_meta: { laptop: { connection_kind: "local", resources: {} } },
        topology: {},
        adapters: [],
        schedules: [],
      });
    if (path === "/api/workers")
      return Response.json({ workers: [demoWorker] });
    return undefined;
  });
  location.hash = "#/workers";
  render(<App />);
  await settle();
  await settle();
  expect(
    screen.queryByRole("complementary", { name: /^Watching \d+ agents?$/ }),
  ).toBeNull();
  await pinRow(user, /Demo job/);
  expect(
    await screen.findByRole("complementary", { name: "Watching 1 agent" }),
  ).toBeTruthy();
  expect(JSON.parse(localStorage.getItem("keel.pins") ?? "[]")).toEqual(saved);
});

it("hides the dock on Workers while a detail is open and keeps it on other pages", async () => {
  const user = userEvent.setup();
  const workers = [41, 42].map((pid) => ({
    host: "laptop",
    pid,
    summary: `Job ${pid}`,
    harness: "codex",
    state: "working",
  }));
  localStorage.setItem("keel.pins", JSON.stringify([workers[0]]));
  serve(["laptop"], (url) =>
    url.split("?")[0] === "/api/workers"
      ? Response.json({ workers })
      : undefined,
  );
  render(<App />);
  await user.click(rail().getByRole("button", { name: "Workers" }));
  const dockName = { name: /^Watching \d+ agents?$/ };
  expect(await screen.findByRole("complementary", dockName)).toBeTruthy();

  // Opening a worker hides the dock; the pinned worker becomes a switcher chip.
  const row42 = await screen.findByRole("row", { name: /Job 42/ });
  await user.click(within(row42).getByRole("gridcell"));
  const detail = () =>
    within(screen.getByRole("region", { name: "Worker detail" }));
  expect(detail().getByRole("heading", { name: "Job 42" })).toBeTruthy();
  expect(row42.getAttribute("aria-selected")).toBe("true");
  expect(screen.queryByRole("complementary", dockName)).toBeNull();
  const pinned = within(detail().getByRole("group", { name: "Pinned · 1" }));
  // The same worker is never shown twice: switching to the pinned one
  // shows it in the detail, not in the hidden dock as well.
  await user.click(pinned.getByRole("button", { name: "Job 41" }));
  expect(detail().getByRole("heading", { name: "Job 41" })).toBeTruthy();
  expect(document.querySelectorAll(".worker-pane")).toHaveLength(1);

  // Other pages keep the pinned worker in the bottom dock.
  await user.click(rail().getByRole("button", { name: "Overview" }));
  const dock = within(await screen.findByRole("complementary", dockName));
  const chip = dock.getByRole("button", { name: /Job 41/ });
  expect(chip.querySelector(".state-glyph")).toBeTruthy();
  expect(chip.textContent).toContain(workers[0].host);
  expect(dock.queryByRole("article")).toBeNull();
  expect(screen.queryByRole("region", { name: "Worker detail" })).toBeNull();

  // Back on Workers the detail is still open; closing it returns focus to
  // the row it was opened from (42, not the switched-to 41) and brings the
  // dock back.
  await user.click(chip);
  expect(detail().getByRole("heading", { name: "Job 41" })).toBeTruthy();
  expect(screen.queryByRole("complementary", dockName)).toBeNull();
  await user.click(screen.getByRole("button", { name: "Close worker detail" }));
  await waitFor(() =>
    expect(document.activeElement).toBe(
      screen.getByRole("row", { name: /Job 42/ }),
    ),
  );
  expect(screen.getByRole("complementary", dockName)).toBeTruthy();
});
