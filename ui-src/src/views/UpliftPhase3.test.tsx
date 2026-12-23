// Visual & UX uplift Phase 3 (P3-1, P3-2, P3-3, P3-5; P3-4 skipped per D5):
// the worker launch picker, the read-only worktrees view, System/Dark/Light
// theme mode with a contrast check, and live updates in Add machine.
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState, type ReactElement, type ReactNode } from "react";
import {
  afterAll,
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
} from "vitest";
import * as api from "../api";
import {
  AddMachineModal,
  onboardMode,
  onboardModeWords,
  onboardOutcome,
} from "../components/AddMachineModal";
import {
  LaunchPicker,
  LOCAL_MACHINE,
  MAX_PROMPT_BYTES,
  NO_REPO_IDENTITY_REASON,
  NO_TAGS_REASON,
  PLACEMENT_UNAVAILABLE_REASON,
  agentOptions,
  fleetTagCounts,
  hostTags,
  machineHealth,
  machineOptions,
  noTagMatchMessage,
  previewPlacementHost,
  projectRepoStateHint,
  promptBytes,
} from "../components/LaunchPicker";
import { StartWorker } from "../components/StartWorker";
import { HostLiveUpdates } from "../components/LiveUpdates";
import { TopBar } from "../components/Strip";
import { launchWords, openPlan, receiptStatus } from "../console/inspectors";
import type { Evidence } from "../console/model";
import { ConsoleProvider, type Console } from "../console/store";
import {
  LIVE_UPDATES_ENABLE,
  LIVE_UPDATES_REMOVE,
  NO_CAPABILITIES,
  UNAVAILABLE_CAPABILITIES,
  isolationValue,
  modelOptions,
  readCapabilities,
} from "../lib/capabilities";
import {
  THEME_KEY,
  readThemeMode,
  resolveTheme,
  systemTheme,
  useSystemTheme,
} from "../lib/theme";
import {
  OTHER_GROUP,
  checksFor,
  worktreeGroups,
  worktreeScan,
} from "../lib/worktrees";
import type { Worker } from "../model";
import { PROJECTS_TAB_KEY, ProjectsView, showWorktrees } from "./Projects";
import { MatrixView } from "./Matrix";
import { WorkersView } from "./Workers";
import { WORKTREES_TIP, WorktreesPanel, scanWords } from "./Worktrees";
import { themeInit } from "../../theme-init-plugin";

// One switchable media state: reduced motion on, and a colour-scheme answer.
const media = vi.hoisted(() => {
  const state = {
    light: false as boolean | null,
    listeners: new Set<() => void>(),
  };
  vi.stubGlobal("matchMedia", (query: string) => ({
    get matches() {
      if (query.includes("reduce")) return true;
      if (query.includes("prefers-color-scheme: light"))
        return state.light === true;
      return false;
    },
    media: query,
    addEventListener(_: string, fn: () => void) {
      state.listeners.add(fn);
    },
    removeEventListener(_: string, fn: () => void) {
      state.listeners.delete(fn);
    },
  }));
  // user-event's radio arrow keys select by name through CSS.escape.
  if (!globalThis.CSS?.escape)
    vi.stubGlobal("CSS", {
      escape: (value: string) => value.replace(/[^a-zA-Z0-9_-]/g, "\\$&"),
    });
  return state;
});
beforeEach(() => {
  media.light = false;
  media.listeners.clear();
  localStorage.clear();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});
afterAll(() => vi.unstubAllGlobals());

const FULL_CATALOG = [
  {
    action_id: "job.dispatch",
    schema: {
      type: "object",
      properties: {
        agent: { enum: ["codex", "claude"] },
        cwd: { type: "string" },
        prompt: { type: "string" },
        host: { type: "string" },
        isolation: { enum: ["worktree", "folder"] },
        model: { enum: ["gpt-5-codex", "o4"] },
        reasoning_effort: { enum: ["low", "medium", "high"] },
      },
    },
  },
  {
    action_id: "host.onboard",
    schema: {
      type: "object",
      properties: { id: {}, live_updates: { type: "boolean" } },
    },
  },
  { action_id: LIVE_UPDATES_ENABLE, schema: { type: "object" } },
  { action_id: LIVE_UPDATES_REMOVE, schema: { type: "object" } },
];
// The catalog the current backend serves: no host, isolation or model.
const TODAY_CATALOG = [
  {
    action_id: "job.dispatch",
    schema: {
      type: "object",
      properties: {
        agent: { enum: ["codex", "claude"] },
        cwd: { type: "string" },
        prompt: { type: "string" },
        profile_config_dir: { type: "string" },
      },
    },
  },
  {
    action_id: "host.onboard",
    schema: { type: "object", properties: { id: {}, profile: {} } },
  },
];

const tool = (studio: boolean | null, builder: boolean | null) => ({
  hosts: {
    ...(studio === null ? {} : { studio: { present: studio } }),
    ...(builder === null ? {} : { builder: { present: builder } }),
  },
});

// Every host reachable: v1 hides an offline host's connection mode and holds
// the roster on "scan incomplete", so tests about live hosts or an empty
// roster need a healthy fleet.
const HEALTHY_STATUS = {
  hosts: [
    { id: "studio", data: { os: "Linux" } },
    { id: "builder", data: { os: "Linux" } },
    { id: "edge", data: { os: "Linux" } },
  ],
};

const EVIDENCE = {
  shell: {
    meta: { config_loaded: true },
    hosts_meta: {
      studio: { connection_kind: "local" },
      builder: { connection_kind: "ssh" },
      edge: { connection_kind: "ssh", connection_mode: "live" },
    },
  },
  status: {
    hosts: [
      { id: "studio", data: { os: "Linux" } },
      { id: "builder", data: { os: "Linux" } },
      { id: "edge", error: "ssh_unreachable" },
    ],
  },
  toolMatrix: {
    codex: tool(true, false),
    claude: tool(true, true),
    agy: tool(true, true),
  },
};

function makeConsole(
  overrides: Partial<Console> = {},
  evidence: Record<string, unknown> = {},
): Console {
  return {
    view: "projects",
    factory: "",
    open: vi.fn(),
    close: vi.fn(),
    show: vi.fn(),
    plan: vi.fn(),
    pin: vi.fn(),
    refresh: vi.fn(),
    openPalette: vi.fn(),
    setFactory: vi.fn(),
    drawer: null,
    floor: null,
    revision: 0,
    connected: true,
    sessionsNote: "",
    unavailable: 0,
    stage: { current: null },
    theme: "dark",
    ...overrides,
    e: {
      factories: [],
      loops: [],
      decisions: { items: [] },
      workers: { workers: [] },
      session: { interactive: true, mode: "local_interactive" },
      ...EVIDENCE,
      ...evidence,
    },
  } as unknown as Console;
}
const checked = (el: HTMLElement) => (el as HTMLInputElement).checked;
const disabled = (el: HTMLElement) => (el as HTMLInputElement).disabled;
const mount = (view: ReactElement, c: Console) =>
  render(<ConsoleProvider value={c}>{view}</ConsoleProvider>);

const PROJECTS = [
  {
    name: "payments-api",
    path: "/work/payments-api",
    delivery: { branch: "main", dirty: true, worktree_count: 4 },
    stage_0: {
      instruction_file: "AGENTS.md",
      instruction_lines: 40,
      broken_doc_links: 0,
    },
  },
  {
    name: "docs-site",
    path: "/work/docs-site",
    delivery: { branch: "main", dirty: false, worktree_count: 1 },
    stage_0: {
      instruction_file: "AGENTS.md",
      instruction_lines: 40,
      broken_doc_links: 0,
    },
  },
  {
    name: "quiet-repo",
    path: "/work/quiet-repo",
    delivery: { branch: "main", dirty: false, worktree_count: 1 },
    stage_0: {
      instruction_file: "AGENTS.md",
      instruction_lines: 40,
      broken_doc_links: 0,
    },
  },
];

/** Serve the catalog and projects to the picker's two reads. */
function serveCatalog(catalog: unknown, projects: unknown[] = PROJECTS) {
  vi.spyOn(api, "getJsonValue").mockImplementation(async (path) => {
    if (path === "/api/actions") return catalog;
    throw new Error(`unexpected ${path}`);
  });
  vi.spyOn(api, "useResource").mockImplementation(() => ({
    data: { projects },
    error: "",
    loading: false,
  }));
}

// ---------------------------------------------------------------- P3-1 ---
describe("P3-1 capabilities come from the action catalog", () => {
  it("offers nothing optional on a missing, malformed or current catalog", () => {
    expect(NO_CAPABILITIES.loaded).toBe(false);
    expect(readCapabilities(null)).toEqual(UNAVAILABLE_CAPABILITIES);
    expect(readCapabilities({ items: [] })).toEqual(UNAVAILABLE_CAPABILITIES);
    const today = readCapabilities(TODAY_CATALOG);
    expect(today.loaded).toBe(true);
    expect(today.catalog).toBe("answered");
    expect(today.dispatch).toMatchObject({
      available: true,
      agents: ["codex", "claude"],
      remoteHost: false,
      isolation: null,
      models: [],
      efforts: [],
    });
    expect(today.onboardLiveUpdates).toBe(false);
    expect(today.liveUpdatesEnable).toBe(false);
    expect(today.liveUpdatesRemove).toBe(false);
  });

  it("reads host, isolation, model, effort and live-updates support", () => {
    const caps = readCapabilities(FULL_CATALOG);
    expect(caps.dispatch).toEqual({
      available: true,
      agents: ["codex", "claude"],
      remoteHost: true,
      placement: false,
      isolation: ["worktree", "folder"],
      models: ["gpt-5-codex", "o4"],
      efforts: ["low", "medium", "high"],
      byAgent: {},
      effortField: "reasoning_effort",
    });
    expect(caps.onboardLiveUpdates).toBe(true);
    expect(caps.liveUpdatesEnable).toBe(true);
    expect(caps.liveUpdatesRemove).toBe(true);
  });

  it("ignores malformed entries and non-string enum values", () => {
    const caps = readCapabilities([
      null,
      "job.dispatch",
      {
        action_id: "job.dispatch",
        schema: { properties: { agent: { enum: [1, "", "claude"] } } },
      },
    ]);
    expect(caps.dispatch.agents).toEqual(["claude"]);
  });
});

describe("P3-1 Where and Agent options are honest", () => {
  const caps = readCapabilities(FULL_CATALOG);
  const today = readCapabilities(TODAY_CATALOG);

  it("lists this machine first, then SSH hosts with health", () => {
    const options = machineOptions(makeConsole(), caps);
    expect(options.map((o) => [o.id, o.local, o.health])).toEqual([
      ["studio", true, "Online"],
      ["builder", false, "Online"],
      ["edge", false, "Offline"],
    ]);
    expect(options[1].reason).toBe("");
    expect(options[2].reason).toBe("edge is offline.");
  });

  it("explains why SSH hosts can't be picked on today's backend", () => {
    const options = machineOptions(makeConsole(), today);
    expect(options[0].reason).toBe("");
    expect(options[1].reason).toMatch(/starts workers on this machine only/);
  });

  it("falls back to one local machine without a fleet config", () => {
    const c = makeConsole({}, { shell: { hosts_meta: {} } });
    expect(machineOptions(c, today)).toEqual([
      { id: LOCAL_MACHINE, local: true, health: "Online", reason: "" },
    ]);
  });

  it("marks agents that are missing or not startable, with a reason", () => {
    const options = agentOptions(makeConsole(), caps, "builder");
    expect(options.map((o) => [o.id, o.reason])).toEqual([
      ["codex", "Codex isn't installed on builder."],
      ["claude", ""],
      ["agy", "Keel can't start Antigravity workers yet."],
    ]);
    // Not probed on a host: pickable, but marked as not checked.
    const c = makeConsole({}, { toolMatrix: {} });
    expect(agentOptions(c, caps, "studio")[0]).toMatchObject({
      id: "codex",
      installed: null,
      reason: "",
    });
  });
});

describe("P3-1 the launch picker", () => {
  function Picker({ c }: { c: Console }) {
    const [open, setOpen] = useState(true);
    return <LaunchPicker c={c} open={open} onOpenChange={setOpen} />;
  }

  it("starts on a chosen SSH host in a new worktree without typing a path", async () => {
    serveCatalog(FULL_CATALOG);
    const user = userEvent.setup();
    const c = makeConsole();
    mount(<Picker c={c} />, c);
    const dialog = within(await screen.findByRole("dialog"));
    await dialog.findByRole("radio", { name: /New worktree/ });
    await waitFor(() =>
      expect(checked(dialog.getByRole("radio", { name: /New worktree/ }))).toBe(
        true,
      ),
    );
    expect(dialog.queryByRole("textbox", { name: "Folder" })).toBeNull();
    await user.click(dialog.getByRole("radio", { name: /builder/ }));
    // Codex isn't installed on builder, so Claude is the agent.
    expect(disabled(dialog.getByRole("radio", { name: "Codex" }))).toBe(true);
    expect(dialog.getByText("Codex isn't installed on builder.")).toBeTruthy();
    expect(checked(dialog.getByRole("radio", { name: "Claude" }))).toBe(true);
    await user.click(dialog.getByRole("radio", { name: /payments-api/ }));
    await user.selectOptions(dialog.getByLabelText("Model"), "o4");
    await user.selectOptions(dialog.getByLabelText("Reasoning effort"), "high");
    const summary = within(
      dialog.getByRole("region", { name: "What will run" }),
    );
    expect(summary.getByText("builder")).toBeTruthy();
    expect(summary.getByText("payments-api")).toBeTruthy();
    expect(summary.getByText("New worktree")).toBeTruthy();
    expect(summary.getByText("o4")).toBeTruthy();
    await user.type(dialog.getByLabelText("Task"), "Add retries");
    await user.click(dialog.getByRole("button", { name: "Review plan" }));
    expect(c.plan).toHaveBeenCalledExactlyOnceWith(
      "job.dispatch",
      {
        agent: "claude",
        cwd: "/work/payments-api",
        prompt: "Add retries",
        host: "builder",
        isolation: "worktree",
        model: "o4",
        reasoning_effort: "high",
      },
      {
        host: "builder",
        local: false,
        agent: "claude",
        project: "payments-api",
        folder: "/work/payments-api",
        isolation: "worktree",
        model: "o4",
        effort: "high",
      },
    );
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("offers a quiet Enable live updates link for SSH polling hosts only", async () => {
    serveCatalog(FULL_CATALOG);
    const user = userEvent.setup();
    const c = makeConsole();
    mount(<Picker c={c} />, c);
    const dialog = within(await screen.findByRole("dialog"));
    const links = await dialog.findAllByRole("button", {
      name: "Enable live updates",
    });
    // builder polls over SSH; edge is Live; studio is local.
    expect(links).toHaveLength(1);
    await user.click(links[0]);
    expect(c.plan).toHaveBeenCalledWith(LIVE_UPDATES_ENABLE, {
      host: "builder",
    });
  });

  it("never fabricates model, host or worktree choices on today's backend", async () => {
    serveCatalog(TODAY_CATALOG);
    const user = userEvent.setup();
    const c = makeConsole();
    mount(<Picker c={c} />, c);
    const dialog = within(await screen.findByRole("dialog"));
    await waitFor(() =>
      expect(
        dialog.getAllByText(/starts workers on this machine only/),
      ).toHaveLength(2),
    );
    expect(dialog.queryByLabelText("Model")).toBeNull();
    expect(dialog.queryByLabelText("Reasoning effort")).toBeNull();
    expect(
      dialog.getByText(/uses its own model and reasoning settings/),
    ).toBeTruthy();
    expect(disabled(dialog.getByRole("radio", { name: /builder/ }))).toBe(true);
    expect(disabled(dialog.getByRole("radio", { name: /New worktree/ }))).toBe(
      true,
    );
    expect(
      checked(dialog.getByRole("radio", { name: /Existing folder/ })),
    ).toBe(true);
    expect(
      dialog.queryByRole("button", { name: "Enable live updates" }),
    ).toBeNull();
    await user.click(dialog.getByRole("radio", { name: /docs-site/ }));
    await user.type(dialog.getByLabelText("Task"), "Fix links");
    // Ctrl+Enter in the task reviews the plan.
    await user.keyboard("{Control>}{Enter}{/Control}");
    expect(c.plan).toHaveBeenCalledExactlyOnceWith(
      "job.dispatch",
      { agent: "codex", cwd: "/work/docs-site", prompt: "Fix links" },
      expect.objectContaining({
        host: "studio",
        local: true,
        isolation: "folder",
      }),
    );
  });

  it("shows host tags and keeps Anywhere and With a tag disabled without server placement support", async () => {
    serveCatalog(TODAY_CATALOG);
    const tagged = makeConsole(
      {},
      {
        shell: {
          meta: { config_loaded: true },
          hosts_meta: {
            studio: { connection_kind: "local", tags: ["macos"] },
            builder: { connection_kind: "ssh", tags: ["linux", "gpu"] },
            edge: { connection_kind: "ssh", tags: ["linux"] },
          },
        },
      },
    );
    expect(hostTags(tagged, "builder")).toEqual(["linux", "gpu"]);
    expect(fleetTagCounts(tagged)).toEqual([
      { tag: "gpu", count: 1 },
      { tag: "linux", count: 2 },
      { tag: "macos", count: 1 },
    ]);
    mount(<Picker c={tagged} />, tagged);
    const dialog = within(await screen.findByRole("dialog"));
    const anywhere = await dialog.findByRole("radio", { name: /Anywhere/ });
    const withTag = dialog.getByRole("radio", { name: /With a tag/ });
    expect(disabled(anywhere)).toBe(true);
    expect(disabled(withTag)).toBe(true);
    expect(checked(anywhere)).toBe(false);
    expect(checked(withTag)).toBe(false);
    const anywhereReasonId = anywhere.getAttribute("aria-describedby") ?? "";
    expect(document.getElementById(anywhereReasonId)?.textContent).toBe(
      PLACEMENT_UNAVAILABLE_REASON,
    );
    const tagReasonId = withTag.getAttribute("aria-describedby") ?? "";
    expect(document.getElementById(tagReasonId)?.textContent).toBe(
      PLACEMENT_UNAVAILABLE_REASON,
    );
    expect(dialog.getByText("linux (2)")).toBeTruthy();
    expect(dialog.getByText("gpu (1)")).toBeTruthy();
    expect(dialog.getByText("macos (1)")).toBeTruthy();
    expect(dialog.getByRole("radio", { name: /studio/ })).toHaveProperty(
      "checked",
      true,
    );
  });

  it("explains how to add tags when no host declares tags", async () => {
    serveCatalog([
      {
        action_id: "job.dispatch",
        schema: {
          properties: {
            agent: { enum: ["codex", "claude"] },
            placement: { type: "object" },
          },
        },
      },
    ]);
    const untagged = makeConsole();
    mount(<Picker c={untagged} />, untagged);
    const dialog = within(await screen.findByRole("dialog"));
    const withTag = await dialog.findByRole("radio", { name: /With a tag/ });
    expect(disabled(withTag)).toBe(true);
    await waitFor(() => {
      const reasonId = withTag.getAttribute("aria-describedby") ?? "";
      expect(document.getElementById(reasonId)?.textContent).toBe(
        NO_TAGS_REASON,
      );
    });
  });

  it("enables Anywhere and With a tag when server advertises placement and dispatches placement params", async () => {
    serveCatalog(
      [
        {
          action_id: "job.dispatch",
          schema: {
            properties: {
              agent: { enum: ["codex", "claude"] },
              host: { type: "string" },
              repo: { type: "string" },
              placement: { type: "object" },
            },
          },
        },
      ],
      [
        {
          name: "gateway",
          path: "~/workspace/gateway",
          repo_identity: "git.example.com/acme/gateway",
          remote_url: "https://git.example.com/acme/gateway.git",
          host_repo_states: {
            "linux-box": {
              state: "absent",
              clone_path: "/srv/projects/gateway",
              root: "/srv/projects",
            },
            "mac-mini": {
              state: "not_checked",
              reason: "scan reached limit",
            },
          },
        },
      ],
    );
    const fleet = makeConsole(
      {},
      {
        shell: {
          meta: { config_loaded: true },
          hosts_meta: {
            studio: { connection_kind: "local", tags: ["macos"] },
            "linux-box": { connection_kind: "ssh", tags: ["linux", "gpu"] },
            "mac-mini": { connection_kind: "ssh", tags: ["macos", "ci"] },
          },
        },
        status: {
          hosts: [
            { id: "studio", status: "available", health: "green", data: {} },
            { id: "linux-box", status: "available", health: "green", data: {} },
            { id: "mac-mini", status: "available", health: "green", data: {} },
          ],
        },
      },
    );
    expect(noTagMatchMessage(["linux", "gpu"])).toBe(
      "No machine has both linux and gpu.",
    );
    expect(
      projectRepoStateHint(
        {
          name: "gateway",
          host_repo_states: {
            "linux-box": {
              state: "absent",
              clone_path: "/srv/projects/gateway",
            },
            "mac-mini": { state: "not_checked", reason: "timeout" },
          },
        },
        "linux-box",
      ),
    ).toEqual({
      state: "absent",
      text: "Clones gateway there first",
      clonePath: "/srv/projects/gateway",
    });
    expect(
      projectRepoStateHint(
        {
          name: "gateway",
          host_repo_states: {
            "mac-mini": { state: "not_checked", reason: "timeout" },
          },
        },
        "mac-mini",
      ).text,
    ).toBe("Not checked: timeout");

    const user = userEvent.setup();
    mount(<Picker c={fleet} />, fleet);
    const dialog = within(await screen.findByRole("dialog"));
    const withTag = await dialog.findByRole("radio", { name: /With a tag/ });
    const anywhere = dialog.getByRole("radio", { name: /Anywhere/ });
    await waitFor(() => expect(disabled(anywhere)).toBe(false));
    expect(disabled(withTag)).toBe(false);

    await user.click(withTag);
    const tagsGroup = await dialog.findByRole("group", { name: "Tags" });
    await user.click(
      within(tagsGroup).getByRole("checkbox", { name: /linux/ }),
    );
    await user.click(within(tagsGroup).getByRole("checkbox", { name: /gpu/ }));

    // Live preview region announces linux-box and clone hint for gateway.
    await user.click(dialog.getByRole("radio", { name: /gateway/ }));
    const live = await dialog.findByText(/Now: linux-box/);
    expect(live.getAttribute("aria-live")).toBe("polite");
    expect(live.textContent).toContain("Clones gateway there first");
    expect(live.textContent).toContain("/srv/projects/gateway");

    // Review plan sends placement + repo without client-supplied host or clone path.
    await user.type(dialog.getByLabelText("Task"), "Fix retry bug");
    await user.click(dialog.getByRole("button", { name: "Review plan" }));
    expect(fleet.plan).toHaveBeenCalledWith(
      "job.dispatch",
      {
        agent: "codex",
        prompt: "Fix retry bug",
        repo: "https://git.example.com/acme/gateway.git",
        placement: { strategy: "auto", tags: ["gpu", "linux"] },
      },
      expect.objectContaining({
        host: "linux-box",
        project: "gateway",
      }),
    );

    // Pure helper rejects empty tag match honestly.
    expect(
      previewPlacementHost(
        fleet,
        [
          { id: "studio", local: true, health: "Online", reason: "" },
          { id: "mac-mini", local: false, health: "Online", reason: "" },
        ],
        ["linux", "gpu"],
      ),
    ).toEqual({
      host: null,
      reason: "No machine has both linux and gpu.",
    });
    expect(NO_REPO_IDENTITY_REASON.length).toBeGreaterThan(0);
  });

  it("reads placement capability only when job.dispatch advertises placement", () => {
    expect(readCapabilities(TODAY_CATALOG).dispatch.placement).toBe(false);
    expect(
      readCapabilities([
        {
          action_id: "job.dispatch",
          schema: { properties: { placement: { type: "object" } } },
        },
      ]).dispatch.placement,
    ).toBe(true);
  });

  it("only shows a typed folder when there are no projects", async () => {
    serveCatalog(TODAY_CATALOG, []);
    const user = userEvent.setup();
    const c = makeConsole();
    mount(<Picker c={c} />, c);
    const dialog = within(await screen.findByRole("dialog"));
    expect(
      dialog.getByText("No projects found. Enter a folder instead."),
    ).toBeTruthy();
    await user.type(dialog.getByLabelText("Task"), "Go");
    await user.click(dialog.getByRole("button", { name: "Review plan" }));
    expect(dialog.getByRole("alert").textContent).toMatch(/full folder path/);
    expect(document.activeElement).toBe(dialog.getByLabelText("Folder"));
    await user.type(dialog.getByLabelText("Folder"), "/srv/app");
    await user.click(dialog.getByRole("button", { name: "Review plan" }));
    expect(c.plan).toHaveBeenCalledWith(
      "job.dispatch",
      { agent: "codex", cwd: "/srv/app", prompt: "Go" },
      expect.objectContaining({ project: "", folder: "/srv/app" }),
    );
  });

  it("is keyboard-first: focus starts on Where, arrows move, Escape closes", async () => {
    serveCatalog(FULL_CATALOG);
    const user = userEvent.setup();
    const c = makeConsole();
    mount(<Picker c={c} />, c);
    const dialog = within(await screen.findByRole("dialog"));
    await waitFor(() =>
      expect(document.activeElement).toBe(
        dialog.getByRole("radio", { name: /studio/ }),
      ),
    );
    await user.keyboard("{ArrowDown}");
    expect(checked(dialog.getByRole("radio", { name: /builder/ }))).toBe(true);
    expect(document.activeElement).toBe(
      dialog.getByRole("radio", { name: /builder/ }),
    );
    // Tab leaves the Where group for the next control.
    await user.tab();
    expect(document.activeElement).not.toBe(
      dialog.getByRole("radio", { name: /edge/ }),
    );
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(c.plan).not.toHaveBeenCalled();
  });
});

describe("P3-1 the plan names host, agent, project and isolation", () => {
  const launch = {
    host: "builder",
    local: false,
    agent: "claude",
    project: "payments-api",
    folder: "/work/payments-api",
    isolation: "worktree" as const,
  };

  it("words the launch plainly", () => {
    expect(launchWords(launch)).toBe(
      "on builder in payments-api, in a new worktree",
    );
    expect(
      launchWords({ ...launch, local: true, isolation: "folder", project: "" }),
    ).toBe("on this machine in /work/payments-api, in the existing folder");
  });

  it("titles the guarded plan and keeps Confirm behind it", async () => {
    let body: ((c: Console) => ReactNode) | null = null;
    const open = vi.fn((_e: string, _t: string, render) => (body = render));
    const c = makeConsole({ open });
    vi.spyOn(api, "postJson").mockResolvedValue({
      plan_id: "p1",
      action_id: "job.dispatch",
      summary: "Dispatch headless worker",
      blast_radius: "Worker may edit the selected workspace directory",
    });
    openPlan(c, "job.dispatch", { agent: "claude" }, launch);
    expect(open).toHaveBeenCalledWith(
      "Start a worker",
      "Ready to start: Claude on builder in payments-api, in a new worktree",
      expect.any(Function),
    );
    mount(<>{body!(c)}</>, c);
    const summary = within(
      await screen.findByRole("region", { name: "Launch summary" }),
    );
    expect(
      summary.getByText(
        "Claude will start on builder in payments-api, in a new worktree.",
      ),
    ).toBeTruthy();
    expect(
      summary.getByText("New worktree, your checkout stays untouched"),
    ).toBeTruthy();
    expect(
      await screen.findByRole("button", { name: "Start Claude" }),
    ).toBeTruthy();
  });
});

// ---------------------------------------------------------------- P3-2 ---
const worker = (over: Partial<Worker>): Worker => ({
  host: "studio",
  pid: 1,
  harness: "codex",
  state: "running",
  lifecycle: "working",
  ...over,
});

const WT_EVIDENCE = {
  projects: { projects: PROJECTS },
  workers: {
    workers: [
      worker({
        pid: 11,
        worktree: "payments-api-retry",
        branch: "feat/retry",
        host: "builder",
      }),
      worker({
        pid: 12,
        worktree: "payments-api-old",
        branch: "old",
        lifecycle: "stopped",
      }),
      worker({
        pid: 13,
        worktree: "docs-site",
        branch: "main",
        harness: "claude",
      }),
      worker({
        pid: 14,
        worktree: "scratch",
        host: "builder",
        worktree_state: "dirty",
      } as Partial<Worker>),
      worker({ pid: 15, host: "builder" }),
    ],
  },
  inspect: {
    hosts: [
      {
        id: "studio",
        finding_groups: {
          prunable_git_worktree: {
            count: 1,
            sample_paths: ["/home/u/.treehouse/payments-api-old"],
          },
          broken_git_worktree: {
            count: 1,
            sample_paths: ["/home/u/.treehouse/orphan-x"],
          },
        },
      },
    ],
  },
  ci: {
    recent_runs: [
      { repo: "payments-api", branch: "feat/retry", conclusion: "failure" },
      { repo: "docs-site", branch: "main", conclusion: "success" },
    ],
  },
};

describe("P3-2 worktree model", () => {
  const e = { ...EVIDENCE, ...WT_EVIDENCE } as unknown as Evidence;

  it("groups by project and shows every worker's worktree with host and state", () => {
    const groups = worktreeGroups(e);
    expect(groups.map((g) => g.project)).toEqual([
      "docs-site",
      "payments-api",
      OTHER_GROUP,
    ]);
    const rows = groups.flatMap((g) =>
      g.rows.map((r) => [
        g.project,
        r.worktree,
        r.branch,
        r.worker?.pid,
        r.host,
        r.state,
      ]),
    );
    expect(rows).toEqual([
      // The docs worker runs in the repo's own checkout, so it shares its row.
      ["docs-site", "docs-site", "main", 13, "studio", "clean"],
      ["payments-api", "payments-api", "main", undefined, "studio", "changed"],
      ["payments-api", "payments-api-old", "old", 12, "studio", "stale"],
      [
        "payments-api",
        "payments-api-retry",
        "feat/retry",
        11,
        "builder",
        "unknown",
      ],
      [OTHER_GROUP, "orphan-x", undefined, undefined, "studio", "broken"],
      [OTHER_GROUP, "scratch", undefined, 14, "builder", "changed"],
      [
        OTHER_GROUP,
        "Worktree not reported",
        undefined,
        15,
        "builder",
        "unknown",
      ],
    ]);
    // Every worker is visible exactly once.
    const pids = groups
      .flatMap((g) => g.rows.map((r) => r.worker?.pid))
      .filter(Boolean);
    expect(pids.sort()).toEqual([11, 12, 13, 14, 15]);
    // payments-api counts 4 local worktrees: its checkout plus one local
    // worker row. The builder worker is remote, so Git's local count can't
    // include it.
    expect(groups[1].untracked).toBe(2);
    // A quiet, clean project with no worker stays off the list.
    expect(groups.some((g) => g.project === "quiet-repo")).toBe(false);
  });

  it("reports checks only where CI names the repo and branch", () => {
    expect(checksFor(e, "payments-api", "feat/retry")).toEqual({
      word: "Checks failing",
      tone: "bad",
    });
    expect(checksFor(e, "docs-site", "main")).toEqual({
      word: "Checks passed",
      tone: "good",
    });
    expect(checksFor(e, "docs-site", "other")).toBeUndefined();
    expect(checksFor(e, "docs-site", undefined)).toBeUndefined();
  });

  it("is empty with no evidence", () => {
    expect(worktreeGroups({} as Evidence)).toEqual([]);
  });
});

describe("P3-2 worktrees view", () => {
  it("flags stale and broken by shape and word, with read-only actions only", async () => {
    const user = userEvent.setup();
    const c = makeConsole({}, WT_EVIDENCE);
    mount(<WorktreesPanel c={c} />, c);
    expect(screen.getByRole("status").textContent).toBe(
      "7 worktrees · 2 need a look",
    );
    const stale = screen.getByRole("listitem", {
      name: "payments-api-old, Stale",
    });
    expect(stale.querySelector("svg[data-shape='dashed-ring']")).toBeTruthy();
    const broken = screen.getByRole("listitem", { name: "orphan-x, Broken" });
    expect(broken.querySelector("svg[data-shape='square-bad']")).toBeTruthy();
    expect(within(broken).getByText("Broken")).toBeTruthy();
    const retry = screen.getByRole("listitem", {
      name: "payments-api-retry, Not checked",
    });
    expect(within(retry).getByText("Checks failing")).toBeTruthy();
    expect(within(retry).getByText("SSH polling")).toBeTruthy();
    // No merge, push or delete — only guarded, existing actions.
    for (const button of screen.getAllByRole("button"))
      expect(button.textContent).not.toMatch(/merge|push|delete|rebase/i);
    await user.click(
      within(broken).getByRole("button", { name: "Preview cleanup" }),
    );
    expect(c.plan).toHaveBeenCalledWith("inspect.clean_preview", {
      host: "studio",
    });
    await user.click(
      within(retry).getByRole("button", { name: "Watch worker" }),
    );
    expect(c.pin).toHaveBeenCalledWith(expect.objectContaining({ pid: 11 }));
    expect(
      screen.getByText(
        "2 more worktrees on this machine with no worker reported.",
      ),
    ).toBeTruthy();
  });

  it("is a Projects tab, reachable from a worker's details", async () => {
    const user = userEvent.setup();
    const c = makeConsole({}, WT_EVIDENCE);
    mount(<ProjectsView />, c);
    const tabs = screen.getByRole("tablist", { name: "Projects view" });
    const repos = within(tabs).getByRole("tab", { name: /Repos/ });
    expect(repos.getAttribute("aria-selected")).toBe("true");
    repos.focus();
    await user.keyboard("{ArrowRight}");
    const worktrees = within(tabs).getByRole("tab", { name: "Worktrees · 7" });
    expect(worktrees.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(worktrees);
    expect(screen.getByRole("tabpanel", { name: /Worktrees/ })).toBeTruthy();
    expect(localStorage.getItem(PROJECTS_TAB_KEY)).toBe("worktrees");
    await user.keyboard("{ArrowLeft}");
    expect(repos.getAttribute("aria-selected")).toBe("true");
    act(() => showWorktrees(c));
    expect(worktrees.getAttribute("aria-selected")).toBe("true");
    expect(c.show).toHaveBeenCalledWith("projects");
  });
});

// ---------------------------------------------------------------- P3-3 ---
describe("P3-3 theme mode", () => {
  it("defaults to System, which follows the OS and falls back to dark", () => {
    expect(readThemeMode()).toBe("system");
    expect(systemTheme()).toBe("dark");
    media.light = true;
    expect(systemTheme()).toBe("light");
    expect(resolveTheme("system", "light")).toBe("light");
    // A saved choice wins over the system.
    localStorage.setItem(THEME_KEY, "dark");
    expect(readThemeMode()).toBe("dark");
    expect(resolveTheme("dark", "light")).toBe("dark");
    localStorage.setItem(THEME_KEY, "sakura");
    expect(readThemeMode()).toBe("system");
  });

  it("follows a live OS change while in System mode", () => {
    const { result } = renderHook(() => useSystemTheme());
    expect(result.current).toBe("dark");
    act(() => {
      media.light = true;
      for (const listener of media.listeners) listener();
    });
    expect(result.current).toBe("light");
  });

  it("falls back to dark when matchMedia is unavailable", () => {
    const saved = window.matchMedia;
    // @ts-expect-error simulate an old browser
    delete window.matchMedia;
    try {
      expect(systemTheme()).toBe("dark");
    } finally {
      window.matchMedia = saved;
    }
  });

  const script = readFileSync(resolve(__dirname, "../theme-init.js"), "utf8");
  const runInit = () => {
    delete document.documentElement.dataset.theme;
    new Function(script)();
    return document.documentElement.dataset.theme;
  };

  it("pre-paints the same theme the app resolves", () => {
    for (const saved of [null, "system", "dark", "light", "bogus"])
      for (const light of [false, true]) {
        localStorage.clear();
        if (saved) localStorage.setItem(THEME_KEY, saved);
        media.light = light;
        expect(runInit(), `${saved} / ${light}`).toBe(
          resolveTheme(readThemeMode(), systemTheme()),
        );
      }
  });

  it("ships the pre-paint script as a hashed, blocking head script", () => {
    const html = readFileSync(resolve(__dirname, "../../index.html"), "utf8");
    const config = readFileSync(
      resolve(__dirname, "../../vite.config.ts"),
      "utf8",
    );
    const plugin = readFileSync(
      resolve(__dirname, "../../theme-init-plugin.ts"),
      "utf8",
    );
    // No inline code (CSP); the plugin injects the file at the top of <head>.
    expect(html).not.toContain("<script>");
    expect(config).toContain("themeInit(), react()");
    expect(plugin).toContain('injectTo: "head-prepend"');
    expect(plugin).toMatch(/assets\/theme-init-\$\{hash\}\.js/);
  });

  it("offers System, Dark and Light in the top bar", async () => {
    const user = userEvent.setup();
    const onThemeMode = vi.fn();
    const c = makeConsole({ view: "overview" });
    mount(
      <TopBar
        themeMode="system"
        onThemeMode={onThemeMode}
        onToggleRail={() => {}}
        railOpen={false}
        busy={false}
      />,
      c,
    );
    const select = screen.getByRole("combobox", { name: "Theme" });
    expect(
      within(select)
        .getAllByRole("option")
        .map((o) => o.textContent),
    ).toEqual(["System", "Dark", "Light"]);
    await user.selectOptions(select, "light");
    expect(onThemeMode).toHaveBeenCalledWith("light");
  });

  describe("WCAG contrast of the dark and light tokens", () => {
    const tokens = readFileSync(
      resolve(__dirname, "../styles/tokens.css"),
      "utf8",
    );
    const split = tokens.indexOf(':root[data-theme="dark"]');
    const themes = {
      light: tokens.slice(0, split),
      dark: tokens.slice(split, tokens.indexOf("/* Scoped aliases")),
    };
    type Rgba = [number, number, number, number];
    /** A token as RGBA: `#rrggbb` or `rgba(r, g, b, a)`. */
    const read = (block: string, name: string): Rgba => {
      const value = block.match(new RegExp(`--${name}: ([^;]+);`))?.[1]?.trim();
      expect(value, `--${name}`).toBeTruthy();
      const hex = value!.match(/^#([0-9a-f]{6})$/i)?.[1];
      if (hex)
        return [0, 2, 4]
          .map((i) => parseInt(hex.slice(i, i + 2), 16))
          .concat(1) as Rgba;
      const rgba = value!.match(
        /^rgba?\(\s*(\d+),\s*(\d+),\s*(\d+)(?:,\s*([\d.]+))?\s*\)$/,
      );
      expect(rgba, `--${name}: ${value}`).toBeTruthy();
      return [
        Number(rgba![1]),
        Number(rgba![2]),
        Number(rgba![3]),
        rgba![4] === undefined ? 1 : Number(rgba![4]),
      ];
    };
    /** Paint `top` over an opaque `bottom`, as the browser composites it. */
    const over = (top: Rgba, bottom: Rgba): Rgba => [
      ...([0, 1, 2].map((i) => top[i] * top[3] + bottom[i] * (1 - top[3])) as [
        number,
        number,
        number,
      ]),
      1,
    ];
    const lum = ([r, g, b]: Rgba) => {
      const [x, y, z] = [r, g, b].map((channel) => {
        const v = channel / 255;
        return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * x + 0.7152 * y + 0.0722 * z;
    };
    /** WCAG ratio of a (possibly translucent) colour on an opaque surface. */
    const ratio = (fg: Rgba, bg: Rgba) => {
      const [x, y] = [lum(over(fg, bg)), lum(bg)].sort((p, q) => q - p);
      return (x + 0.05) / (y + 0.05);
    };
    const SURFACES = ["paper", "card", "raised", "rail"];

    it("composites alpha and computes real WCAG ratios", () => {
      const white: Rgba = [255, 255, 255, 1];
      const black: Rgba = [0, 0, 0, 1];
      expect(ratio(black, white)).toBeCloseTo(21, 5);
      expect(over([0, 0, 0, 0.5], white).slice(0, 3)).toEqual([
        127.5, 127.5, 127.5,
      ]);
      // The pre-fix dark "Checks failing" label: about 4.18:1, a fail.
      const card: Rgba = [0x18, 0x1a, 0x17, 1];
      const oldBad: Rgba = [0xf0, 0x54, 0x38, 1];
      const tint = over([240, 84, 56, 0.16], card);
      expect(ratio(oldBad, tint)).toBeLessThan(4.5);
      expect(ratio(oldBad, tint)).toBeCloseTo(4.18, 1);
    });

    for (const [name, block] of Object.entries(themes)) {
      it(`${name}: primary and secondary text reach 4.5:1 on every surface`, () => {
        for (const text of ["ink", "ink-soft", "ink-muted"])
          for (const surface of SURFACES)
            expect(
              ratio(read(block, text), read(block, surface)),
              `${text} on ${surface}`,
            ).toBeGreaterThanOrEqual(4.5);
        expect(
          ratio(read(block, "on-accent"), read(block, "accent")),
        ).toBeGreaterThanOrEqual(4.5);
      });

      it(`${name}: status labels reach 4.5:1 on their tint over every surface`, () => {
        for (const status of ["good", "warn", "bad"])
          for (const surface of SURFACES) {
            const ground = read(block, surface);
            const text = read(block, `status-${status}`);
            // Plain status words on the surface (worktree state pills).
            expect(
              ratio(text, ground),
              `status-${status} on ${surface}`,
            ).toBeGreaterThanOrEqual(4.5);
            // Tinted pills: the tint composited over the real surface.
            const pill = over(read(block, `${status}-tint`), ground);
            expect(
              ratio(text, pill),
              `status-${status} on ${status}-tint over ${surface}`,
            ).toBeGreaterThanOrEqual(4.5);
          }
      });

      it(`${name}: controls, field edges and accents reach 3:1`, () => {
        for (const mark of [
          "accent",
          "control-edge",
          "status-good",
          "status-warn",
          "status-bad",
        ])
          for (const surface of SURFACES)
            expect(
              ratio(read(block, mark), read(block, surface)),
              `${mark} on ${surface}`,
            ).toBeGreaterThanOrEqual(3);
      });
    }

    it("adds no palette presets (D2)", () => {
      expect(tokens).not.toMatch(/data-palette/);
      expect(tokens.match(/:root\[data-theme=/g)).toHaveLength(1);
    });
  });
});

// ---------------------------------------------------------------- P3-5 ---
describe("P3-5 onboarding mode words", () => {
  it("picks the helper only when wanted and installable", () => {
    expect(onboardMode(true, true)).toBe("live");
    expect(onboardMode(false, true)).toBe("plain");
    expect(onboardMode(true, false)).toBe("fallback");
    expect(onboardMode(false, false)).toBe("plain");
    expect(onboardModeWords("live", "box")).toMatch(
      /will install the live-updates helper on box/,
    );
    expect(onboardModeWords("plain", "box")).toMatch(/plain SSH only/);
    expect(onboardModeWords("fallback", "box")).toMatch(
      /can't install the live-updates helper yet/,
    );
  });

  it("claims Live only on explicit live transport evidence", () => {
    expect(onboardOutcome({ connection_mode: "live" }, "live").mode).toBe(
      "live",
    );
    expect(
      onboardOutcome(
        { live_updates: { status: "installed", connection_mode: "live" } },
        "live",
      ).mode,
    ).toBe("live");
    for (const receipt of [
      {},
      { live_updates: "enabled" },
      { live_updates: true },
      { live_updates: { status: "installed" } },
      { live_updates: "failed" },
      { live_updates: false },
      { live_updates: { status: "error" } },
    ])
      expect(onboardOutcome(receipt, "live").mode).toBe("polling");
    expect(onboardOutcome({}, "live").note).toMatch(/hasn't confirmed/);
    expect(onboardOutcome({ live_updates: "failed" }, "live").note).toMatch(
      /couldn't be set up/,
    );
    // Plain SSH by choice never becomes Live, whatever the receipt says.
    expect(onboardOutcome({ live_updates: "enabled" }, "plain").mode).toBe(
      "polling",
    );
  });
});

function jsonResponse(body: unknown) {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "Content-Type": "application/json" },
  });
}

describe("P3-5 Add machine", () => {
  function serveOnboard(catalog: unknown, receipt: Record<string, unknown>) {
    const posts: { url: string; body: unknown }[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (init?.body)
          posts.push({ url, body: JSON.parse(String(init.body)) });
        if (url === "/api/actions") return jsonResponse(catalog);
        if (url === "/api/hosts/discover")
          return jsonResponse({ candidates: [] });
        if (url === "/api/auth/session")
          return jsonResponse({ interactive: true, csrf_token: "t" });
        if (url === "/api/hosts/probe")
          return jsonResponse({
            probe: { status: "ok", summary: "ok", diagnostic: "" },
            id: "box",
            profile: "linux-worker",
            identity: "me@box",
            host: "box",
            config_path: "/home/me/.config/keel/fleet.yaml",
            yaml_preview: "hosts: {}",
            already_in_fleet: false,
          });
        if (url === "/api/actions/plan")
          return jsonResponse({
            plan_id: "p",
            summary: "Add box",
            command_preview: "keel host add",
            affected_paths: [],
            expires_utc: "2026-12-18T20:00:00Z",
          });
        if (url === "/api/actions/confirm")
          return jsonResponse({
            status: "succeeded",
            summary: "Added",
            ...receipt,
          });
        throw new Error(`unexpected ${url}`);
      }),
    );
    return posts;
  }
  afterEach(() => vi.unstubAllGlobals());

  async function onboard(user: ReturnType<typeof userEvent.setup>) {
    await user.type(
      screen.getByLabelText("SSH destination (user@host or alias)"),
      "me@box",
    );
    await user.click(screen.getByRole("button", { name: "Test & preview" }));
    await user.click(
      await screen.findByRole("button", { name: "Review & add machine" }),
    );
    await screen.findByRole("button", { name: "Confirm & add machine" });
  }

  const modal = (
    <AddMachineModal
      open
      onOpenChange={() => {}}
      interactive
      onAdded={() => {}}
    />
  );

  it("defaults to live updates, shows what is installed, and installs the helper", async () => {
    const posts = serveOnboard(FULL_CATALOG, {
      live_updates: { status: "installed" },
      connection_mode: "live",
    });
    const user = userEvent.setup();
    render(modal);
    const live = screen.getByRole("radio", {
      name: /Enable live updates \(recommended\)/,
    });
    expect(checked(live)).toBe(true);
    expect(
      screen.getByText(
        "Keel sets up a small helper on this machine over SSH. You can remove it later.",
      ),
    ).toBeTruthy();
    expect(
      checked(screen.getByRole("radio", { name: /Use plain SSH only/ })),
    ).toBe(false);
    expect(screen.getByText("Details: what gets installed")).toBeTruthy();
    expect(screen.getByText(/No new ports are opened/)).toBeTruthy();
    await onboard(user);
    expect(
      screen.getByText("Live updates helper: will be installed"),
    ).toBeTruthy();
    expect(
      posts.find((p) => p.url === "/api/actions/plan")?.body,
    ).toMatchObject({
      action_id: "host.onboard",
      params: { id: "box", live_updates: true },
    });
    await user.click(
      screen.getByRole("button", { name: "Confirm & add machine" }),
    );
    expect(await screen.findByText("Machine added")).toBeTruthy();
    expect(
      screen.getByText("Live updates are on for this machine."),
    ).toBeTruthy();
    expect(
      document
        .querySelector(".onboard-outcome .conn-cue")
        ?.getAttribute("data-mode"),
    ).toBe("live");
  });

  it("finishes on plain SSH when the helper fails, never claiming Live", async () => {
    serveOnboard(FULL_CATALOG, { live_updates: "failed" });
    const user = userEvent.setup();
    render(modal);
    await onboard(user);
    await user.click(
      screen.getByRole("button", { name: "Confirm & add machine" }),
    );
    expect(await screen.findByText("Machine added")).toBeTruthy();
    expect(screen.getByText("SSH polling")).toBeTruthy();
    expect(screen.queryByText("Live")).toBeNull();
    expect(screen.getByText(/couldn't be set up/)).toBeTruthy();
  });

  it("honours the plain SSH opt-out", async () => {
    const posts = serveOnboard(FULL_CATALOG, {});
    const user = userEvent.setup();
    render(modal);
    await user.click(screen.getByRole("radio", { name: /Use plain SSH only/ }));
    await onboard(user);
    expect(
      screen.getByText("Plain SSH only: nothing is installed"),
    ).toBeTruthy();
    expect(
      posts.find((p) => p.url === "/api/actions/plan")?.body,
    ).toMatchObject({
      params: { live_updates: false },
    });
  });

  it("falls back to plain SSH on a server that can't install the helper", async () => {
    const posts = serveOnboard(TODAY_CATALOG, {});
    const user = userEvent.setup();
    render(modal);
    expect(
      await screen.findByText(
        /can't install the helper yet, so the machine is added on plain SSH/,
      ),
    ).toBeTruthy();
    await onboard(user);
    expect(
      screen.getByText("Plain SSH only: nothing is installed"),
    ).toBeTruthy();
    const params = (
      posts.find((p) => p.url === "/api/actions/plan")?.body as {
        params: Record<string, unknown>;
      }
    ).params;
    // The current schema rejects unknown fields, so none is sent.
    expect(params).not.toHaveProperty("live_updates");
    await user.click(
      screen.getByRole("button", { name: "Confirm & add machine" }),
    );
    expect(await screen.findByText("Machine added")).toBeTruthy();
    expect(screen.getByText("SSH polling")).toBeTruthy();
  });
});

describe("P3-5 host details", () => {
  it("offers a guarded retry on SSH polling and removal when Live", async () => {
    serveCatalog(FULL_CATALOG);
    const user = userEvent.setup();
    const c = makeConsole();
    mount(<HostLiveUpdates c={c} host="builder" />, c);
    await user.click(
      await screen.findByRole("button", { name: "Enable live updates" }),
    );
    expect(c.plan).toHaveBeenCalledWith(LIVE_UPDATES_ENABLE, {
      host: "builder",
    });
    cleanup();
    const live = makeConsole({}, { status: HEALTHY_STATUS });
    mount(<HostLiveUpdates c={live} host="edge" />, live);
    await user.click(
      await screen.findByRole("button", { name: "Remove live updates helper" }),
    );
    expect(live.plan).toHaveBeenCalledWith(LIVE_UPDATES_REMOVE, {
      host: "edge",
    });
    cleanup();
    const { container } = mount(<HostLiveUpdates c={c} host="studio" />, c);
    expect(container.textContent).toBe("");
  });

  it("says plainly when this server can't do either", async () => {
    serveCatalog(TODAY_CATALOG);
    const c = makeConsole();
    mount(<HostLiveUpdates c={c} host="builder" />, c);
    expect(
      await screen.findByText(/aren't available from this Keel server yet/),
    ).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });
});

// ------------------------------------------------- cross-review fixes ---
// One regression test (or more) per Codex cross-review finding, numbered as
// in the review. Findings #1, #2 and #10 need backend work and stay gated.

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => (resolve = done));
  return { promise, resolve };
}

const PROBE_OK = {
  probe: { status: "ok", summary: "ok", diagnostic: "" },
  id: "box",
  profile: "linux-worker",
  identity: "me@box",
  host: "box",
  config_path: "/home/me/.config/keel/fleet.yaml",
  yaml_preview: "hosts: {}",
  already_in_fleet: false,
};
const PROBE_NEW_KEY = {
  ...PROBE_OK,
  probe: {
    status: "unknown_host_key",
    summary: "New host key",
    diagnostic: "",
    host_key: {
      host: "box",
      fingerprint: "SHA256:abc",
      key_line: "box ssh-ed25519 AAAA",
      verify_command: "ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub",
    },
  },
};
const planReply = (id: string) => ({
  plan_id: id,
  summary: `Add box (${id})`,
  command_preview: "keel host add",
  affected_paths: [],
  expires_utc: "2026-12-18T20:00:00Z",
});

/** A fetch stub whose routes can change mid-test; it records every POST. */
function stubOnboardFetch(routes: Record<string, () => unknown>) {
  const posts: { url: string; body: Record<string, unknown> }[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.body) posts.push({ url, body: JSON.parse(String(init.body)) });
      const route = routes[url];
      if (route) return jsonResponse(await route());
      if (url === "/api/hosts/discover")
        return jsonResponse({ candidates: [] });
      if (url === "/api/auth/session")
        return jsonResponse({ interactive: true, csrf_token: "t" });
      throw new Error(`unexpected ${url}`);
    }),
  );
  return posts;
}

describe("Cross-review #3–#5: Add machine binds the plan it shows", () => {
  afterEach(() => vi.unstubAllGlobals());
  const modal = (open: boolean) => (
    <AddMachineModal
      open={open}
      onOpenChange={() => {}}
      interactive
      onAdded={() => {}}
    />
  );
  async function probe(user: ReturnType<typeof userEvent.setup>) {
    await user.type(
      screen.getByLabelText("SSH destination (user@host or alias)"),
      "me@box",
    );
    await user.click(screen.getByRole("button", { name: "Test & preview" }));
  }

  it("#3 locks plan inputs while preparing and drops a superseded plan", async () => {
    const first = deferred<unknown>();
    let plans = 0;
    const posts = stubOnboardFetch({
      "/api/actions": () => FULL_CATALOG,
      "/api/hosts/probe": () => PROBE_OK,
      "/api/actions/plan": () =>
        ++plans === 1 ? first.promise : planReply("p2"),
      "/api/actions/confirm": () => ({ status: "succeeded", summary: "ok" }),
    });
    const user = userEvent.setup();
    const view = render(modal(true));
    await probe(user);
    await user.click(
      await screen.findByRole("button", { name: "Review & add machine" }),
    );
    // While the plan is prepared, the opt-out and target can't change.
    const plain = screen.getByRole("radio", { name: /Use plain SSH only/ });
    expect(disabled(plain)).toBe(true);
    expect(
      disabled(screen.getByRole("radio", { name: /Enable live updates/ })),
    ).toBe(true);
    expect(
      disabled(screen.getByLabelText("SSH destination (user@host or alias)")),
    ).toBe(true);
    expect(
      screen.getByRole("button", { name: "Preparing plan…" }),
    ).toBeTruthy();
    // Closing supersedes the request; a fresh plan is prepared on reopen.
    view.rerender(modal(false));
    view.rerender(modal(true));
    await probe(user);
    await user.click(
      await screen.findByRole("button", { name: "Review & add machine" }),
    );
    await screen.findByText("Add box (p2)");
    // The stale reply lands late and is ignored.
    await act(async () => first.resolve(planReply("p1")));
    expect(screen.queryByText("Add box (p1)")).toBeNull();
    await user.click(
      screen.getByRole("button", { name: "Confirm & add machine" }),
    );
    expect(
      posts.find((post) => post.url === "/api/actions/confirm")?.body,
    ).toEqual({ plan_id: "p2" });
  });

  it("#3 discards a shown plan when its reviewed key consent changes", async () => {
    stubOnboardFetch({
      "/api/actions": () => FULL_CATALOG,
      "/api/hosts/probe": () => PROBE_NEW_KEY,
      "/api/actions/plan": () => planReply("p1"),
    });
    const user = userEvent.setup();
    render(modal(true));
    await probe(user);
    const consent = await screen.findByRole("checkbox", {
      name: /I verified this fingerprint/,
    });
    await user.click(consent);
    await user.click(
      screen.getByRole("button", { name: "Review & add machine" }),
    );
    await screen.findByRole("button", { name: "Confirm & add machine" });
    await user.click(consent);
    // The reviewed target changed, so the plan is gone, not confirmable.
    expect(
      screen.queryByRole("button", { name: "Confirm & add machine" }),
    ).toBeNull();
    expect(screen.queryByText("Add box (p1)")).toBeNull();
  });

  it("#4 waits for capability discovery and refreshes it on reopen", async () => {
    let catalog = deferred<unknown>();
    const posts = stubOnboardFetch({
      "/api/actions": () => catalog.promise,
      "/api/hosts/probe": () => PROBE_OK,
      "/api/actions/plan": () => planReply("p1"),
    });
    const user = userEvent.setup();
    const view = render(modal(true));
    await probe(user);
    const review = await screen.findByRole("button", {
      name: "Review & add machine",
    });
    expect(disabled(review)).toBe(true);
    expect(
      screen.getByText("Checking what this Keel server supports…"),
    ).toBeTruthy();
    await act(async () => catalog.resolve(FULL_CATALOG));
    await waitFor(() => expect(disabled(review)).toBe(false));
    await user.click(review);
    await screen.findByText("Live updates helper: will be installed");
    expect(
      posts.find((post) => post.url === "/api/actions/plan")?.body,
    ).toMatchObject({ params: { live_updates: true } });
    // Reopening starts from "checking" again, never from the old answer.
    catalog = deferred<unknown>();
    view.rerender(modal(false));
    view.rerender(modal(true));
    await probe(user);
    expect(
      disabled(
        await screen.findByRole("button", { name: "Review & add machine" }),
      ),
    ).toBe(true);
    expect(
      screen.getByText("Checking what this Keel server supports…"),
    ).toBeTruthy();
  });

  it("#5 never reads an installed helper on polling transport as Live", () => {
    const polling = onboardOutcome(
      { live_updates: { status: "installed" }, connection_mode: "polling" },
      "live",
    );
    expect(polling.mode).toBe("polling");
    const installed = onboardOutcome(
      { live_updates: { status: "installed" } },
      "live",
    );
    expect(installed.mode).toBe("polling");
    expect(installed.note).toMatch(/hasn't confirmed a live connection/);
    expect(
      onboardOutcome(
        { live_updates: { status: "installed", transport_mode: "ssh" } },
        "live",
      ).mode,
    ).toBe("polling");
    expect(
      onboardOutcome({ connection_mode: "reconnecting" }, "live").mode,
    ).toBe("reconnecting");
    expect(onboardOutcome({ transport_mode: "live" }, "live").mode).toBe(
      "live",
    );
  });
});

describe("Cross-review #6 and #22: one stable picker, focus returns", () => {
  it("#6 keeps an open draft while the roster refreshes or fills", async () => {
    serveCatalog(TODAY_CATALOG);
    const user = userEvent.setup();
    const evidence = {
      workers: { workers: [] },
      jobs: [],
      status: HEALTHY_STATUS,
    };
    const c = makeConsole({ view: "workers" }, evidence);
    const view = mount(<WorkersView host="" onHost={vi.fn()} />, c);
    await user.click(screen.getByRole("button", { name: "Start a worker" }));
    const dialog = within(await screen.findByRole("dialog"));
    await user.type(dialog.getByLabelText("Task"), "Keep me");
    const refresh = (extra: Record<string, unknown>) => {
      const next = makeConsole({ view: "workers" }, { ...evidence, ...extra });
      view.rerender(
        <ConsoleProvider value={next}>
          <WorkersView host="" onHost={vi.fn()} />
        </ConsoleProvider>,
      );
    };
    refresh({ workersChecking: true });
    refresh({ workers: { workers: [worker({ pid: 7 })] } });
    const still = within(screen.getByRole("dialog"));
    expect((still.getByLabelText("Task") as HTMLTextAreaElement).value).toBe(
      "Keep me",
    );
  });

  it("#22 returns focus to the invoking button on Escape and Cancel only", async () => {
    serveCatalog(TODAY_CATALOG);
    const user = userEvent.setup();
    const c = makeConsole();
    mount(<StartWorker compact />, c);
    const button = screen.getByRole("button", { name: "Start a worker" });
    await user.click(button);
    await screen.findByRole("dialog");
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.activeElement).toBe(button);
    await user.click(button);
    const dialog = within(await screen.findByRole("dialog"));
    await user.click(dialog.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.activeElement).toBe(button);
    // A reviewed plan hands focus on to the plan drawer instead.
    await user.click(button);
    const again = within(await screen.findByRole("dialog"));
    await user.click(again.getByRole("radio", { name: /docs-site/ }));
    await user.type(again.getByLabelText("Task"), "Fix links");
    await user.click(again.getByRole("button", { name: "Review plan" }));
    expect(c.plan).toHaveBeenCalledOnce();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.activeElement).not.toBe(button);
  });
});

describe("Cross-review #7, #8, #13–#15: the launch picker", () => {
  function Picker({ c }: { c: Console }) {
    const [open, setOpen] = useState(true);
    return <LaunchPicker c={c} open={open} onOpenChange={setOpen} />;
  }
  const remount = (view: ReturnType<typeof mount>, c: Console) =>
    view.rerender(
      <ConsoleProvider value={c}>
        <Picker c={c} />
      </ConsoleProvider>,
    );
  const reviewButton = (dialog: ReturnType<typeof within>) =>
    dialog.getByRole("button", { name: "Review plan" }) as HTMLButtonElement;

  it("#7 keeps an explicit SSH host that goes offline and blocks review", async () => {
    serveCatalog(FULL_CATALOG);
    const user = userEvent.setup();
    const c = makeConsole();
    const view = mount(<Picker c={c} />, c);
    const dialog = within(await screen.findByRole("dialog"));
    await user.click(await dialog.findByRole("radio", { name: /builder/ }));
    await user.click(dialog.getByRole("radio", { name: "Claude" }));
    await user.click(dialog.getByRole("radio", { name: /payments-api/ }));
    await user.type(dialog.getByLabelText("Task"), "Add retries");
    const offline = makeConsole(
      { plan: c.plan },
      {
        status: {
          hosts: [
            { id: "studio", data: { os: "Linux" } },
            { id: "builder", error: "ssh_unreachable" },
            { id: "edge", error: "ssh_unreachable" },
          ],
        },
      },
    );
    remount(view, offline);
    // Still builder, never silently this machine.
    expect(checked(dialog.getByRole("radio", { name: /builder/ }))).toBe(true);
    expect(checked(dialog.getByRole("radio", { name: /studio/ }))).toBe(false);
    expect(reviewButton(dialog).disabled).toBe(true);
    expect(
      dialog.getByText("builder is offline. Pick another machine."),
    ).toBeTruthy();
    await user.click(dialog.getByLabelText("Task"));
    await user.keyboard("{Control>}{Enter}{/Control}");
    expect(c.plan).not.toHaveBeenCalled();
    // A deliberate replacement unblocks it.
    await user.click(dialog.getByRole("radio", { name: /studio/ }));
    expect(reviewButton(dialog).disabled).toBe(false);
    await user.click(reviewButton(dialog));
    expect(c.plan).toHaveBeenCalledWith(
      "job.dispatch",
      expect.not.objectContaining({ host: expect.anything() }),
      expect.objectContaining({ host: "studio", agent: "claude" }),
    );
  });

  const BY_AGENT_CATALOG = [
    {
      action_id: "job.dispatch",
      schema: {
        type: "object",
        properties: {
          agent: { enum: ["codex", "claude"] },
          cwd: { type: "string" },
          prompt: { type: "string" },
          host: { type: "string" },
          model: { type: "string" },
          effort: { type: "string" },
        },
        allOf: [
          {
            if: { properties: { agent: { const: "codex" } } },
            then: {
              properties: {
                model: { enum: ["gpt-5-codex", "o4"] },
                effort: { enum: ["low", "high"] },
              },
            },
          },
          {
            if: { properties: { agent: { const: "claude" } } },
            then: { properties: { model: { enum: ["opus", "sonnet"] } } },
          },
        ],
      },
    },
  ];

  it("#8 reads model and effort per adapter", () => {
    const { dispatch } = readCapabilities(BY_AGENT_CATALOG);
    expect(modelOptions(dispatch, "codex")).toEqual({
      models: ["gpt-5-codex", "o4"],
      efforts: ["low", "high"],
    });
    expect(modelOptions(dispatch, "claude")).toEqual({
      models: ["opus", "sonnet"],
      efforts: [],
    });
    expect(modelOptions(dispatch, undefined)).toEqual({
      models: [],
      efforts: [],
    });
  });

  it("#8 clears model and effort when the agent or host changes", async () => {
    serveCatalog(BY_AGENT_CATALOG);
    const user = userEvent.setup();
    const c = makeConsole();
    mount(<Picker c={c} />, c);
    const dialog = within(await screen.findByRole("dialog"));
    const model = () => dialog.getByLabelText("Model") as HTMLSelectElement;
    await user.selectOptions(await dialog.findByLabelText("Model"), "o4");
    await user.click(dialog.getByRole("radio", { name: "Claude" }));
    expect(model().value).toBe("");
    expect([...model().options].map((option) => option.value)).toEqual([
      "",
      "opus",
      "sonnet",
    ]);
    expect(dialog.queryByLabelText("Reasoning effort")).toBeNull();
    await user.selectOptions(model(), "opus");
    await user.click(dialog.getByRole("radio", { name: /builder/ }));
    expect(model().value).toBe("");
    await user.click(dialog.getByRole("radio", { name: /payments-api/ }));
    await user.type(dialog.getByLabelText("Task"), "Go");
    await user.click(reviewButton(dialog));
    expect(c.plan).toHaveBeenCalledWith(
      "job.dispatch",
      {
        agent: "claude",
        cwd: "/work/payments-api",
        prompt: "Go",
        host: "builder",
      },
      expect.objectContaining({ model: undefined, effort: undefined }),
    );
  });

  it("#13 offers no agent when an answered catalog lacks job.dispatch", async () => {
    const answered = readCapabilities([
      { action_id: "host.onboard", schema: { properties: {} } },
    ]);
    expect(answered.dispatch).toMatchObject({ available: false, agents: [] });
    // An unreachable catalog keeps the older server's defaults.
    expect(UNAVAILABLE_CAPABILITIES.dispatch.agents).toEqual([
      "codex",
      "claude",
    ]);
    serveCatalog([{ action_id: "host.onboard", schema: { properties: {} } }]);
    const c = makeConsole();
    mount(<Picker c={c} />, c);
    const dialog = within(await screen.findByRole("dialog"));
    await waitFor(() =>
      expect(
        dialog.getAllByText("This Keel server doesn't offer starting workers.")
          .length,
      ).toBeGreaterThan(0),
    );
    expect(
      dialog.queryByRole("radio", { name: "Codex", checked: true }),
    ).toBeNull();
    expect(reviewButton(dialog).disabled).toBe(true);
  });

  it("#13 enables only isolation values the schema supports", async () => {
    const only = (values: string[]) =>
      readCapabilities([
        {
          action_id: "job.dispatch",
          schema: {
            properties: {
              agent: { enum: ["codex"] },
              isolation: { enum: values },
            },
          },
        },
      ]).dispatch;
    expect(isolationValue(only(["worktree"]), "worktree")).toBe("worktree");
    expect(isolationValue(only(["worktree"]), "folder")).toBeUndefined();
    expect(isolationValue(only(["sandbox"]), "worktree")).toBeUndefined();
    expect(isolationValue(only(["sandbox"]), "folder")).toBeUndefined();
    // No isolation field: the folder is used as is, with nothing sent.
    expect(
      isolationValue(readCapabilities(TODAY_CATALOG).dispatch, "folder"),
    ).toBe("");

    serveCatalog([
      {
        action_id: "job.dispatch",
        schema: {
          properties: {
            agent: { enum: ["codex"] },
            isolation: { enum: ["worktree"] },
          },
        },
      },
    ]);
    const user = userEvent.setup();
    const c = makeConsole();
    const view = mount(<Picker c={c} />, c);
    let dialog = within(await screen.findByRole("dialog"));
    await waitFor(() =>
      expect(
        disabled(dialog.getByRole("radio", { name: /Existing folder/ })),
      ).toBe(true),
    );
    expect(checked(dialog.getByRole("radio", { name: /New worktree/ }))).toBe(
      true,
    );
    await user.click(dialog.getByRole("radio", { name: /docs-site/ }));
    await user.type(dialog.getByLabelText("Task"), "Go");
    await user.click(reviewButton(dialog));
    expect(c.plan).toHaveBeenCalledWith(
      "job.dispatch",
      expect.objectContaining({ isolation: "worktree" }),
      expect.objectContaining({ isolation: "worktree" }),
    );
    view.unmount();

    serveCatalog([
      {
        action_id: "job.dispatch",
        schema: {
          properties: {
            agent: { enum: ["codex"] },
            isolation: { enum: ["sandbox"] },
          },
        },
      },
    ]);
    const c2 = makeConsole();
    mount(<Picker c={c2} />, c2);
    dialog = within(await screen.findByRole("dialog"));
    await waitFor(() =>
      expect(
        dialog.getByText(
          "This Keel server offers no isolation Keel recognises.",
        ),
      ).toBeTruthy(),
    );
    expect(reviewButton(dialog).disabled).toBe(true);
  });

  it("#14 needs positive evidence before calling a machine Online", () => {
    const pending = makeConsole(
      {
        floor: {
          hosts: [{ id: "builder", tone: "pending", offline: false }],
        } as unknown as Console["floor"],
      },
      { status: { hosts: [{ id: "builder" }] } },
    );
    expect(machineHealth(pending, "builder")).toBe("Checking");
    const noData = makeConsole({}, { status: { hosts: [{ id: "builder" }] } });
    expect(machineHealth(noData, "builder")).toBe("Checking");
    expect(machineHealth(makeConsole({}, { status: {} }), "builder")).toBe(
      "Checking",
    );
    expect(machineHealth(makeConsole(), "builder")).toBe("Online");
    expect(machineHealth(makeConsole(), "edge")).toBe("Offline");
  });

  it("#15 checks the trimmed UTF-8 size before closing and keeps the draft", async () => {
    expect(promptBytes("  é  ")).toBe(2);
    expect(promptBytes("€")).toBe(3);
    serveCatalog(TODAY_CATALOG);
    const user = userEvent.setup();
    const c = makeConsole();
    mount(<Picker c={c} />, c);
    const dialog = within(await screen.findByRole("dialog"));
    await user.click(await dialog.findByRole("radio", { name: /docs-site/ }));
    const task = dialog.getByLabelText("Task") as HTMLTextAreaElement;
    // 1,500 characters, 4,500 bytes: under the old UTF-16 limit, over the
    // backend's byte limit.
    fireEvent.change(task, { target: { value: "€".repeat(1500) } });
    expect(dialog.getByText(/4,500 of 4,000 bytes/)).toBeTruthy();
    await user.click(reviewButton(dialog));
    expect(dialog.getByRole("alert").textContent).toMatch(
      /too long: 4,500 of 4,000 bytes/,
    );
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(task.value).toBe("€".repeat(1500));
    expect(c.plan).not.toHaveBeenCalled();
    // Exactly at the limit (surrounding spaces trimmed) goes through.
    fireEvent.change(task, {
      target: { value: `  ${"a".repeat(MAX_PROMPT_BYTES)}  ` },
    });
    await user.click(reviewButton(dialog));
    expect(c.plan).toHaveBeenCalledOnce();
  });
});

describe("Cross-review #9, #11, #18, #19: the worktree model", () => {
  const app = {
    name: "app",
    path: "/workspace/app",
    delivery: { branch: "main", dirty: false, worktree_count: 1 },
  };

  it("#9 never lets a basename match erase a broken finding elsewhere", () => {
    const e = {
      ...EVIDENCE,
      projects: { projects: [app] },
      workers: {
        workers: [
          worker({
            pid: 1,
            worktree: "app",
            branch: "main",
            dirty: false,
          } as Partial<Worker>),
        ],
      },
      inspect: {
        hosts: [
          {
            id: "studio",
            finding_groups: {
              broken_git_worktree: { count: 1, sample_paths: ["/scratch/app"] },
            },
          },
        ],
      },
    } as unknown as Evidence;
    const rows = worktreeGroups(e).flatMap((group) => group.rows);
    expect(rows.map((row) => [row.kind, row.path, row.state])).toEqual([
      ["checkout", "/workspace/app", "clean"],
      ["finding", "/scratch/app", "broken"],
    ]);
    expect(rows[0].worker?.pid).toBe(1);
  });

  it("#9 keeps ambiguous findings apart and the exact path wins", () => {
    const e = {
      ...EVIDENCE,
      projects: {
        projects: [
          { name: "one", path: "/one/app", delivery: { dirty: false } },
          { name: "two", path: "/two/app", delivery: { dirty: true } },
        ],
      },
      workers: { workers: [worker({ pid: 2, worktree: "x" })] },
      inspect: {
        hosts: [
          {
            id: "studio",
            finding_groups: {
              prunable_git_worktree: {
                count: 2,
                sample_paths: ["/a/x", "/b/x"],
              },
              broken_git_worktree: { count: 1, sample_paths: ["/two/app/"] },
            },
          },
        ],
      },
    } as unknown as Evidence;
    const groups = worktreeGroups(e);
    // The finding at /two/app belongs to "two", not the earlier basename
    // match "one", and keeps the stronger state: broken beats changed.
    const two = groups.find((group) => group.project === "two")!;
    expect(two.rows[0]).toMatchObject({ kind: "checkout", state: "broken" });
    expect(groups.some((group) => group.project === "one")).toBe(false);
    // Worker "x" could be either /a/x or /b/x: both stay as findings.
    const other = groups.find((group) => group.project === OTHER_GROUP)!;
    expect(
      other.rows.map((row) => [row.kind, row.path ?? row.worktree, row.state]),
    ).toEqual([
      ["finding", "/a/x", "stale"],
      ["finding", "/b/x", "stale"],
      ["worker", "x", "unknown"],
    ]);
  });

  it("#11 never claims a clean scan when hosts or reads failed", () => {
    const base = { ...EVIDENCE, projects: { projects: [app] } };
    const failed = worktreeScan({
      ...base,
      inspect: {
        hosts: [
          { id: "builder", unavailable: true },
          { id: "studio", error_count: 2, finding_groups: {} },
        ],
      },
    } as unknown as Evidence);
    expect(failed).toMatchObject({
      complete: false,
      unavailableHosts: ["builder"],
      scanErrors: 2,
      flagged: 0,
    });
    expect(scanWords(failed)).toBe(
      "No worktrees yet · scan incomplete · 1 host not scanned · 2 scan errors",
    );
    expect(scanWords(failed)).not.toMatch(/none stale or broken/);
    const unscanned = worktreeScan(base as unknown as Evidence);
    expect(unscanned.complete).toBe(false);
    expect(scanWords(unscanned)).toMatch(/not scanned yet/);
  });

  it("#11 reports true totals beyond the sampled paths", () => {
    const samples = Array.from({ length: 8 }, (_, i) => `/wt/old-${i}`);
    const scan = worktreeScan({
      ...EVIDENCE,
      inspect: {
        hosts: [
          {
            id: "studio",
            finding_groups: {
              prunable_git_worktree: { count: 12, sample_paths: samples },
            },
          },
        ],
      },
    } as unknown as Evidence);
    expect(scan.total).toBe(8);
    expect(scan.unlisted).toBe(4);
    expect(scan.flagged).toBe(12);
    expect(scanWords(scan)).toBe("8 worktrees · 12 need a look · 4 not listed");
  });

  it("#18 counts one row per host and worktree, not per worker", async () => {
    const e = {
      ...EVIDENCE,
      projects: {
        projects: [
          {
            name: "payments-api",
            path: "/work/payments-api",
            delivery: { branch: "main", dirty: false, worktree_count: 3 },
          },
        ],
      },
      workers: {
        workers: [
          worker({ pid: 21, worktree: "shared-wt", host: "builder" }),
          worker({
            pid: 22,
            worktree: "shared-wt",
            host: "builder",
            harness: "claude",
          }),
        ],
      },
      inspect: {
        hosts: [
          {
            id: "studio",
            finding_groups: {
              prunable_git_worktree: {
                count: 1,
                sample_paths: ["/home/u/.treehouse/payments-api-gone"],
              },
            },
          },
        ],
      },
    } as unknown as Evidence;
    const scan = worktreeScan(e);
    const shared = scan.groups
      .flatMap((group) => group.rows)
      .filter((row) => row.worktree === "shared-wt");
    expect(shared).toHaveLength(1);
    expect(shared[0].workers.map((w) => w.pid)).toEqual([21, 22]);
    // Git's local count reconciles only with local rows: the local finding
    // counts, the remote workers don't.
    const payments = scan.groups.find((g) => g.project === "payments-api")!;
    expect(payments.untracked).toBe(1);
    expect(scan.total).toBe(3);
    const c = makeConsole({}, e as unknown as Record<string, unknown>);
    mount(<WorktreesPanel c={c} />, c);
    const row = screen.getByRole("listitem", {
      name: "shared-wt, Not checked",
    });
    expect(
      within(row).getByRole("button", { name: "Watch Codex worker 21" }),
    ).toBeTruthy();
    expect(
      within(row).getByRole("button", { name: "Watch Claude worker 22" }),
    ).toBeTruthy();
  });

  it("#19 aggregates the latest run of each workflow, worst first", () => {
    const runs = (...list: Record<string, string>[]) =>
      ({
        ci: {
          recent_runs: list.map((run) => ({
            repo: "app",
            branch: "main",
            ...run,
          })),
        },
      }) as unknown as Evidence;
    expect(
      checksFor(
        runs(
          {
            name: "lint",
            conclusion: "success",
            created_at: "2026-12-18T10:00Z",
          },
          {
            name: "tests",
            conclusion: "failure",
            created_at: "2026-12-18T09:00Z",
          },
        ),
        "app",
        "main",
      ),
    ).toEqual({ word: "Checks failing", tone: "bad" });
    expect(
      checksFor(
        runs(
          {
            name: "lint",
            conclusion: "success",
            created_at: "2026-12-18T10:00Z",
          },
          {
            name: "tests",
            conclusion: "in_progress",
            created_at: "2026-12-18T09:00Z",
          },
        ),
        "app",
        "main",
      )?.word,
    ).toBe("Checks running");
    // A newer green run of the same workflow supersedes its old failure.
    expect(
      checksFor(
        runs(
          {
            name: "tests",
            conclusion: "failure",
            created_at: "2026-12-18T08:00Z",
          },
          {
            name: "tests",
            conclusion: "success",
            created_at: "2026-12-18T09:00Z",
          },
          {
            name: "lint",
            conclusion: "success",
            created_at: "2026-12-18T09:30Z",
          },
        ),
        "app",
        "main",
      ),
    ).toEqual({ word: "Checks passed", tone: "good" });
  });
});

describe("Cross-review #20, #21, #23: the Worktrees tab", () => {
  it("#20 scopes the tab and its count to the selected factory", async () => {
    const user = userEvent.setup();
    const c = makeConsole(
      { factory: "docs" },
      {
        ...WT_EVIDENCE,
        factories: [{ id: "docs", repos: ["/work/docs-site"] }],
      },
    );
    mount(<ProjectsView />, c);
    const tab = screen.getByRole("tab", { name: "Worktrees · 1" });
    await user.click(tab);
    const panel = screen.getByRole("tabpanel", { name: /Worktrees/ });
    expect(
      within(panel).getByRole("region", { name: "docs-site worktrees" }),
    ).toBeTruthy();
    expect(
      within(panel).queryByRole("region", { name: "payments-api worktrees" }),
    ).toBeNull();
    expect(within(panel).queryByText(OTHER_GROUP)).toBeNull();
  });

  it("#21 describes both isolation modes without promising exclusivity", () => {
    expect(WORKTREES_TIP).toMatch(/new worktree/);
    expect(WORKTREES_TIP).toMatch(/existing folder/);
    expect(WORKTREES_TIP).toMatch(/may share/);
    expect(WORKTREES_TIP).not.toMatch(/never edit the same files/);
  });

  it("#23 opens Worktrees from a worker even when storage is denied", async () => {
    const user = userEvent.setup();
    const c = makeConsole({}, WT_EVIDENCE);
    mount(<ProjectsView />, c);
    await user.click(screen.getByRole("tab", { name: /Repos/ }));
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("denied");
    });
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("denied");
    });
    act(() => showWorktrees(c));
    expect(
      screen
        .getByRole("tab", { name: /Worktrees/ })
        .getAttribute("aria-selected"),
    ).toBe("true");
  });
});

describe("Cross-review #16: a pending dispatch settles with its job", () => {
  it("stops the spinner once the job reaches a terminal state", async () => {
    expect(
      receiptStatus([{ job_id: "j", status: "failed" }], {
        job_id: "j",
        status: "running",
      }),
    ).toBe("failed");
    expect(receiptStatus(null, { status: "running" })).toBe("running");
    let body: ((c: Console) => ReactNode) | null = null;
    const open = vi.fn((_e: string, _t: string, draw) => (body = draw));
    const running = makeConsole(
      { open },
      { jobs: [{ job_id: "j1", status: "running" }] },
    );
    vi.spyOn(api, "postJson").mockImplementation(async (path) =>
      path === "/api/actions/plan"
        ? { plan_id: "p1", action_id: "job.dispatch", summary: "Dispatch" }
        : { status: "running", job_id: "j1" },
    );
    const user = userEvent.setup();
    openPlan(
      running,
      "job.dispatch",
      { agent: "claude" },
      {
        host: "studio",
        local: true,
        agent: "claude",
        project: "docs-site",
        folder: "/work/docs-site",
        isolation: "folder",
      },
    );
    const view = mount(<>{body!(running)}</>, running);
    const start = await screen.findByRole("button", { name: "Start Claude" });
    await user.click(start);
    await waitFor(() => expect(start.className).toMatch(/is-pending/));
    expect(start.querySelector(".keel-spinner")).toBeTruthy();
    const done = makeConsole(
      { open },
      { jobs: [{ job_id: "j1", status: "succeeded" }] },
    );
    view.rerender(
      <ConsoleProvider value={done}>{body!(done)}</ConsoleProvider>,
    );
    expect(start.className).toMatch(/is-done/);
    expect(start.querySelector(".keel-spinner")).toBeNull();
    expect(screen.getByRole("status").textContent).toMatch(/Done/);
    const failed = makeConsole(
      { open },
      { jobs: [{ job_id: "j1", status: "failed" }] },
    );
    view.rerender(
      <ConsoleProvider value={failed}>{body!(failed)}</ConsoleProvider>,
    );
    expect(start.className).toMatch(/is-bad/);
    expect(start.querySelector(".keel-spinner")).toBeNull();
  });
});

describe("Cross-review #17: healthy machines open their details", () => {
  it("makes every machine name a button to the shared host inspector", async () => {
    const user = userEvent.setup();
    const open = vi.fn();
    const present = { present: true, version: "1.0" };
    const c = makeConsole(
      { open, view: "machines" },
      {
        shell: {
          ...EVIDENCE.shell,
          schedules: [],
          topology: {},
          adapters: [],
        },
        toolMatrix: {
          git: { drift: false, hosts: { studio: present, builder: present } },
        },
      },
    );
    mount(<MatrixView />, c);
    await user.click(screen.getByRole("button", { name: "Show full grid" }));
    await user.click(screen.getByRole("button", { name: "builder details" }));
    expect(open).toHaveBeenCalledWith(
      "Host engine bay",
      "builder",
      expect.any(Function),
    );
  });
});

describe("Cross-review #24: the dev theme script never goes stale", () => {
  it("rehashes and serves the current bytes after an edit", () => {
    const dir = mkdtempSync(join(tmpdir(), "theme-init-"));
    const file = join(dir, "theme-init.js");
    try {
      writeFileSync(file, "/* one */");
      const plugin = themeInit(file);
      const html = () =>
        (
          plugin.transformIndexHtml as unknown as () => {
            attrs: { src: string };
          }[]
        )()[0].attrs.src;
      let middleware!: (
        req: { url: string },
        res: { setHeader: () => void; end: (body: string) => void },
        next: () => void,
      ) => void;
      let onChange!: (path: string) => void;
      const send = vi.fn();
      (plugin.configureServer as unknown as (server: unknown) => void)({
        watcher: {
          add: vi.fn(),
          on: (_event: string, fn: (path: string) => void) => (onChange = fn),
        },
        ws: { send },
        middlewares: { use: (fn: typeof middleware) => (middleware = fn) },
      });
      const serve = (url: string) => {
        const end = vi.fn();
        const next = vi.fn();
        middleware({ url }, { setHeader: vi.fn(), end }, next);
        return { end, next };
      };
      const before = html();
      expect(serve(before).end).toHaveBeenCalledWith("/* one */");
      writeFileSync(file, "/* two */");
      onChange(file);
      expect(send).toHaveBeenCalledWith({ type: "full-reload" });
      const after = html();
      expect(after).not.toBe(before);
      expect(serve(after).end).toHaveBeenCalledWith("/* two */");
      expect(serve(before).next).toHaveBeenCalled();
      expect(serve("/src/main.tsx").next).toHaveBeenCalled();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
