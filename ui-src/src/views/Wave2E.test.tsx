// Projects, Machines and Network: plain status words, buttons and empty states.
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement, ReactNode } from "react";
import { afterAll, afterEach, beforeEach, expect, it, vi } from "vitest";
import { projectHealth, type Evidence } from "../console/model";
import { ConsoleProvider, type Console } from "../console/store";
import { MatrixView } from "./Matrix";
import { NetworkView } from "./Network";
import { ProjectsView } from "./Projects";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
beforeEach(() => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => Response.json({ projects: [], hubs: 0 })),
  );
});
afterEach(cleanup);
afterAll(() => vi.unstubAllGlobals());

function mount(
  view: ReactElement,
  evidence: Partial<Evidence>,
  context: Partial<Omit<Console, "e">> = {},
) {
  const value = {
    view: "projects",
    factory: "",
    open: vi.fn(),
    plan: vi.fn(),
    refresh: vi.fn(),
    refreshNetwork: vi.fn(),
    openSetupHub: vi.fn(),
    ...context,
    e: { factories: [], loops: [], ...evidence },
  } as unknown as Console;
  render(<ConsoleProvider value={value}>{view}</ConsoleProvider>);
  return value;
}
/** Draw the last opened drawer with the same console. */
function drawer(value: Console) {
  const [, , draw] = vi.mocked(value.open).mock.calls.at(-1) as [
    string,
    string,
    (c: Console) => ReactNode,
  ];
  const { container } = render(
    <ConsoleProvider value={value}>{draw(value)}</ConsoleProvider>,
  );
  return within(container);
}

const project = (extra = {}) => ({
  name: "sample",
  path: "/workspace/sample",
  kind: "member_repo",
  health_score: 90,
  catalog: { system: "platform" },
  delivery: { branch: "main", worktree_count: 1, stack: [] },
  stage_0: { broken_doc_links: 0 },
  hub_audit: { missing_sections: [] },
  proposals: [],
  ...extra,
});

it.each([
  ["a healthy repo", {}, ["Healthy", "good"]],
  ["the healthy score limit", { health_score: 75 }, ["Healthy", "good"]],
  [
    "a score just below the limit",
    { health_score: 74, stage_0: { has_tests: false } },
    ["Needs tests", "warn"],
  ],
  [
    "broken links on a repo without a hub",
    { kind: "unlinked", health_score: 40, stage_0: { broken_doc_links: 3 } },
    ["3 broken doc links", "bad"],
  ],
  [
    "an unfinished hub",
    { kind: "context_hub", hub_audit: { missing_sections: ["Runbooks"] } },
    ["Context hub is missing 1 section", "warn"],
  ],
  [
    "broken links on a high score",
    { stage_0: { broken_doc_links: 2 } },
    ["2 broken doc links", "warn"],
  ],
  [
    "a low score without a known gap",
    { health_score: 30 },
    ["Needs project basics", "bad"],
  ],
])("gives one reason for %s", (_, extra, expected) => {
  expect(projectHealth(project(extra))).toEqual(expected);
});

it("keeps checks behind Details and hides filters that match nothing", async () => {
  const user = userEvent.setup();
  const value = mount(<ProjectsView />, {
    projects: { projects: [project()] },
  });
  expect(screen.getByText("Healthy")).toBeTruthy();
  expect(screen.queryByText("README or docs")).toBeNull();
  const filters = within(
    screen.getByRole("group", { name: "Filter projects" }),
  );
  expect(
    filters.getAllByRole("button").map((button) => button.textContent),
  ).toEqual(["All · 1", "Linked repos · 1"]);
  await user.click(screen.getByRole("button", { name: "Details for sample" }));
  expect(screen.getByText("README or docs")).toBeTruthy();
  expect(value.open).not.toHaveBeenCalled();
});

it("puts proposals in plain words and opens the catalog guide from the drawer", async () => {
  const user = userEvent.setup();
  const value = mount(<ProjectsView />, {
    projects: {
      projects: [
        project({
          kind: "unlinked",
          health_score: 40,
          catalog: undefined,
          proposals: [
            {
              priority: 2,
              kind: "stage_0",
              title: "Add repository basics",
              detail: "Review instructions",
              suggested_skill: "repo-basics",
            },
          ],
        }),
      ],
    },
  });
  await user.click(screen.getByRole("button", { name: "sample" }));
  const inspector = drawer(value);
  expect(inspector.getByText("Set up the project basics")).toBeTruthy();
  expect(inspector.queryByText(/repo-basics/)).toBeNull();
  await user.click(
    inspector.getByRole("button", { name: "About: Set up the project basics" }),
  );
  expect(inspector.getByText(/repo-basics/)).toBeTruthy();
  await user.click(
    inspector.getByRole("button", { name: "Create catalog entry" }),
  );
  expect(value.open).toHaveBeenLastCalledWith(
    "Catalog entry",
    "sample",
    expect.any(Function),
  );
  expect(value.plan).not.toHaveBeenCalled();
});

it("teaches where projects come from and looks again without an action", async () => {
  const user = userEvent.setup();
  const value = mount(<ProjectsView />, {
    projects: { projects: [], workspace_root: "/home/sample/workspace" },
  });
  expect(
    screen.getByRole("heading", { name: "No projects found in ~/workspace" }),
  ).toBeTruthy();
  expect(screen.queryByRole("group", { name: "Filter projects" })).toBeNull();
  await user.click(screen.getByRole("button", { name: "Look again" }));
  expect(await screen.findByText("Updated.")).toBeTruthy();
  // The Context Hub panel also reads its own state; order is not the contract.
  expect(vi.mocked(fetch).mock.calls.map((call) => call[0])).toContain(
    "/api/projects?refresh=1",
  );
  expect(value.refresh).toHaveBeenCalled();
  expect(value.plan).not.toHaveBeenCalled();
});

it("names an unreadable workspace folder and a loading one differently", () => {
  mount(<ProjectsView />, { projects: null });
  expect(screen.getByText(/could not read that folder/)).toBeTruthy();
  cleanup();
  mount(<ProjectsView />, { projects: null, overviewChecking: true });
  expect(screen.getByText("Looking for projects…")).toBeTruthy();
});

const hosts_meta = {
  studio: { connection_kind: "local" },
  builder: { connection_kind: "ssh" },
};
const present = (version: string) => ({ present: true, version });
const machines = (extra: Partial<Evidence> = {}): Partial<Evidence> => ({
  shell: {
    meta: { config_loaded: true },
    hosts_meta,
    schedules: [],
    topology: {},
    adapters: [],
  },
  ...extra,
});

it("lists tool problems first and shows the grid on demand", async () => {
  const user = userEvent.setup();
  const value = mount(
    <MatrixView />,
    machines({
      toolMatrix: {
        git: {
          drift: false,
          hosts: { studio: present("2.51"), builder: { present: false } },
        },
        codex: {
          drift: true,
          hosts: { studio: present("0.60"), builder: present("0.58") },
        },
        uv: {
          drift: false,
          hosts: { studio: present("0.9"), builder: present("0.9") },
        },
      },
    }),
    { view: "machines" },
  );
  const list = within(screen.getByRole("list", { name: "Tool problems" }));
  expect(list.getAllByRole("listitem").map((item) => item.textContent)).toEqual(
    [
      "git: missing on builder",
      "codex: versions differ (studio 0.60, builder 0.58)",
    ],
  );
  expect(screen.queryByRole("table", { name: /Tool versions/ })).toBeNull();
  await user.click(list.getByRole("button", { name: /git/ }));
  await user.click(
    drawer(value).getByRole("button", { name: "Preview fleet sync" }),
  );
  expect(value.plan).toHaveBeenCalledWith("fleet.sync_preview");
  await user.click(screen.getByRole("button", { name: "Show full grid" }));
  expect(screen.getByRole("table", { name: /Tool versions/ })).toBeTruthy();
});

it("never reports matching tools for a machine that did not answer", () => {
  mount(
    <MatrixView />,
    machines({
      toolMatrix: {
        git: { drift: false, hosts: { studio: present("2.51") } },
      },
    }),
    { view: "machines" },
  );
  expect(
    screen.getByText("builder did not answer, so its tools are not checked."),
  ).toBeTruthy();
  expect(
    screen.getByText("No problems with 1 tool on this machine."),
  ).toBeTruthy();
});

it("uses sign-in words, a guided fix and no copy button for accounts", async () => {
  const user = userEvent.setup();
  const params = { host: "studio", provider: "codex" };
  const value = mount(
    <MatrixView />,
    machines({
      accounts: {
        summary: { signed_in: 0, total_checks: 2 },
        hosts: [{ host: "studio", reachable: true }],
        profiles: [
          {
            host: "studio",
            id: "codex",
            label: "codex",
            harness: "codex",
            auth_state: "sign_in_required",
            needs_attention: true,
            remediation: {
              action_id: "account.guided_auth",
              label: "Sign in via provider CLI",
              run_host: "studio",
              command_hint: "codex login",
              action_params: params,
            },
          },
          {
            host: "studio",
            id: "other",
            label: "other",
            harness: "claude",
            auth_state: "future_state",
            recovery_command: "quota check",
          },
        ],
      },
    }),
    { view: "machines" },
  );
  expect(screen.getByText("Not signed in").title).toBe("sign_in_required");
  expect(screen.getByText("Could not check").title).toBe("future_state");
  expect(screen.queryByRole("button", { name: /^Copy/ })).toBeNull();
  await user.click(
    screen.getByRole("button", { name: "Fix sign-in for codex on studio" }),
  );
  expect(value.open).toHaveBeenLastCalledWith(
    "Guided Sign-In",
    expect.any(String),
    expect.any(Function),
  );
  expect(
    screen.queryByRole("button", { name: /Fix sign-in for other/ }),
  ).toBeNull();
  await user.click(
    screen.getByRole("button", { name: "Details for other on studio" }),
  );
  expect(drawer(value).getByText("quota check").closest("details")?.open).toBe(
    false,
  );
});

it("shrinks Scheduled jobs to one line when there are none", () => {
  mount(<MatrixView />, machines(), { view: "machines" });
  const sheet = screen.getByRole("article", { name: "Scheduled jobs" });
  expect(within(sheet).getByText(/None yet/)).toBeTruthy();
  expect(within(sheet).queryByRole("group")).toBeNull();
  expect(screen.queryByText("Schedule escapement")).toBeNull();
});

const network = (hosts: unknown[]) => ({ network: { hosts } });
const sample = (extra = {}) => ({
  timestamp: Date.now() / 1000,
  gateway: true,
  gateway_mtu: true,
  ipv4: true,
  ipv6: false,
  dns: true,
  https4: true,
  udp: true,
  tailnet_running: true,
  ...extra,
});
const REASON =
  "network receipt unavailable (sampler not installed or host unreachable)";

it("says in plain words that network checks have not run", async () => {
  const user = userEvent.setup();
  const value = mount(
    <NetworkView />,
    network([{ id: "studio", error: REASON }]),
    { view: "network" },
  );
  expect(
    screen.getByRole("heading", {
      name: "Network checks haven't run on studio yet",
    }),
  ).toBeTruthy();
  expect(screen.getAllByRole("status")[0].textContent).toBe(
    "No checks have run yet",
  );
  expect(
    screen.getByText(new RegExp("sampler not installed")).closest("details")
      ?.open,
  ).toBe(false);
  await user.click(
    screen.getByRole("button", { name: "Check for new results" }),
  );
  expect(value.refreshNetwork).toHaveBeenCalledTimes(1);
});

it("explains the sampler once, however many machines lack results", () => {
  mount(
    <NetworkView />,
    network([
      { id: "studio", error: REASON },
      { id: "builder", error: REASON },
      { id: "edge", data: { latest: sample({ direct: 1, relay: 0 }) } },
      { id: "relay", data: { latest: sample({ direct: 0, relay: 2 }) } },
    ]),
    { view: "network" },
  );
  for (const id of ["studio", "builder"])
    expect(
      screen.getByRole("heading", {
        name: `Network checks haven't run on ${id} yet`,
      }),
    ).toBeTruthy();
  expect(screen.getByText(/in 24 hours · Direct$/)).toBeTruthy();
  expect(screen.getByText(/in 24 hours · Relayed only$/)).toBeTruthy();
  expect(screen.getAllByText(/cannot start the sampler/)).toHaveLength(1);
  expect(screen.getAllByText(/once it is back/)).toHaveLength(1);
});

it.each([
  ["healthy", {}, "Healthy", "All core checks healthy"],
  [
    "failing",
    { dns: false },
    "1 check failing",
    "1 machine with failing checks",
  ],
  [
    "old",
    { timestamp: Date.now() / 1000 - 3600 },
    "Out of date",
    "1 machine with old results",
  ],
  [
    "unknown",
    {
      gateway: null,
      gateway_mtu: null,
      ipv4: null,
      dns: null,
      https4: null,
      udp: null,
    },
    "Not known",
    "Results are incomplete",
  ],
])("summarises a %s machine", (_, extra, word, summary) => {
  mount(
    <NetworkView />,
    network([{ id: "studio", data: { latest: sample(extra), recent: [] } }]),
    { view: "network" },
  );
  expect(screen.getByText(word)).toBeTruthy();
  expect(screen.getByRole("status").textContent).toBe(summary);
});

it("marks optional IPv6 probes as Off rather than Failed on a healthy machine", () => {
  mount(
    <NetworkView />,
    network([
      {
        id: "studio",
        data: {
          latest: sample({ ipv6: false, https6: false, stun_ipv6: false }),
          recent: [sample({ ipv6: false, https6: false })],
        },
      },
    ]),
    { view: "network" },
  );
  expect(screen.getByText("Healthy")).toBeTruthy();
  expect(screen.queryByText("Failed")).toBeNull();
  expect(screen.getAllByText("Off").length).toBeGreaterThanOrEqual(3);
});
