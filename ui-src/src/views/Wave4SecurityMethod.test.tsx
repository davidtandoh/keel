// Specs 35 & 36: the Security workspace, the composable Method Pack
// configurator and the cross-view Studio polish.
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement, ReactNode } from "react";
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
import { packBudget, SetupHubModal } from "../components/SetupHubModal";
import type { Evidence } from "../console/model";
import { ConsoleProvider, type Console } from "../console/store";
import { PlanPreviewDetails } from "../console/inspectors";
import { MethodView } from "./Method";
import { openProject } from "./Projects";
import { SecurityView } from "./Security";
import { WorkersView } from "./Workers";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});
afterAll(() => vi.unstubAllGlobals());

function mount(
  view: ReactElement,
  evidence: Partial<Evidence> = {},
  context: Partial<Omit<Console, "e">> = {},
) {
  const value = {
    view: "security",
    factory: "",
    pane: "skills",
    open: vi.fn(),
    close: vi.fn(),
    show: vi.fn(),
    plan: vi.fn(),
    pin: vi.fn(),
    takeover: vi.fn(),
    handback: vi.fn(),
    refresh: vi.fn(),
    ...context,
    e: {
      factories: [],
      loops: [],
      session: { interactive: true },
      ...evidence,
    },
  };
  return {
    value,
    ...render(
      <ConsoleProvider value={value as unknown as Console}>
        {view}
      </ConsoleProvider>,
    ),
  };
}

const sensors = [
  {
    id: "osquery",
    label: "osquery",
    role: "SQL system state & persistence queries",
    installed: false,
    requires: ["osqueryi|brew"],
    missing_prerequisites: [],
    prerequisites_met: true,
    bootstrap_command: "keel security bootstrap --sensor osquery --dry-run",
  },
  {
    id: "falco",
    label: "Falco",
    role: "Runtime syscall anomalies",
    installed: false,
    requires: ["linux"],
    missing_prerequisites: ["linux"],
    prerequisites_met: false,
    bootstrap_command: "keel security bootstrap --sensor falco --dry-run",
  },
];
const security = (findings: unknown[] = [], installed = false) => ({
  status: "ok",
  posture: {
    // Rust `security.rs` emits `warning`, never `warn`.
    grade: findings.length ? "warning" : "clean",
    hostnames_leaked: 0,
    paths_leaked: findings.length,
    secrets_leaked: 0,
    open_findings: findings.length,
    high_count: 0,
    medium_count: findings.length,
    low_count: 0,
    scanned_utc: "2026-12-16T09:00:00Z",
  },
  findings,
  watchdog: {
    installed,
    platform: "launchd",
    interval_seconds: 900,
    unit_path: "~/Library/LaunchAgents/dev.keel.security.plist",
    last_run_utc: null,
  },
  sensors,
});

describe("SecurityView", () => {
  // An older server with no action catalog: interactive mode alone gates.
  beforeEach(() => {
    vi.spyOn(api, "getJson").mockResolvedValue([] as never);
  });

  it("shows a clean posture with a green check card and plans a scan", async () => {
    const user = userEvent.setup();
    const { value } = mount(<SecurityView />, { security: security() });
    const posture = screen.getAllByRole("article", {
      name: "Security posture",
    })[0];
    expect(within(posture).getByText("Clean")).toBeTruthy();
    expect(posture.querySelector(".sec-grade .status-icon.good")).toBeTruthy();
    expect(within(posture).getByText("hostnames leaked")).toBeTruthy();
    expect(within(posture).getByText("secrets leaked")).toBeTruthy();
    expect(screen.getByText("All local hygiene checks clean.")).toBeTruthy();
    expect(screen.queryByRole("table")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Run security scan" }));
    expect(value.plan).toHaveBeenCalledWith("security.scan", undefined);
  });

  it("lists findings with severity, category, target and remediation", () => {
    mount(<SecurityView />, {
      security: security([
        {
          id: "f-1",
          source: "tier1",
          severity: "medium",
          category: "mcp_unpinned",
          title: "Unpinned MCP server",
          detail: "npx without a version",
          target: "~/.claude.json",
          remediation: "Pin the package version.",
        },
      ]),
    });
    expect(screen.queryByText("All local hygiene checks clean.")).toBeNull();
    const table = within(screen.getByRole("table"));
    expect(
      table.getAllByRole("columnheader").map((h) => h.textContent),
    ).toEqual(["Severity", "Category", "Finding", "Target", "Remediation"]);
    expect(table.getByText("medium").className).toContain("warn");
    const posture = screen.getAllByRole("article", {
      name: "Security posture",
    })[0];
    expect(within(posture).getByText("Needs review")).toBeTruthy();
    expect(posture.querySelector(".sec-grade .status-icon.warn")).toBeTruthy();
    expect(table.getByText("mcp_unpinned")).toBeTruthy();
    expect(table.getByText("~/.claude.json")).toBeTruthy();
    expect(table.getByText("Pin the package version.")).toBeTruthy();
  });

  it("toggles the watchdog through Plan → Confirm with a 900s interval", async () => {
    const user = userEvent.setup();
    const { value } = mount(<SecurityView />, { security: security() });
    expect(screen.getByText("launchd")).toBeTruthy();
    expect(screen.getByText("15 min")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Enable watchdog…" }));
    expect(value.plan).toHaveBeenCalledWith("security.watchdog", {
      enable: true,
      interval_seconds: 900,
    });
    cleanup();
    const next = mount(<SecurityView />, { security: security([], true) });
    await user.click(screen.getByRole("button", { name: "Disable watchdog…" }));
    expect(next.value.plan).toHaveBeenCalledWith("security.watchdog", {
      enable: false,
      interval_seconds: 900,
    });
  });

  it("verifies sensor prerequisites and marks missing ones", async () => {
    const user = userEvent.setup();
    const { value } = mount(<SecurityView />, { security: security() });
    const falco = within(screen.getByRole("article", { name: "Falco sensor" }));
    expect(falco.getByText("linux").className).toContain("warn");
    const osquery = within(
      screen.getByRole("article", { name: "osquery sensor" }),
    );
    expect(osquery.getByText("osqueryi or brew").className).toContain("good");
    expect(
      osquery.getByText("keel security bootstrap --sensor osquery --dry-run"),
    ).toBeTruthy();
    expect(screen.queryByText(/Preview Bootstrap/)).toBeNull();
    await user.click(
      falco.getByRole("button", { name: "Verify prerequisites for Falco" }),
    );
    expect(value.plan).toHaveBeenCalledWith("security.bootstrap", {
      sensor: "falco",
    });
  });

  it("disables actions the server's catalog does not advertise", async () => {
    vi.spyOn(api, "getJson").mockResolvedValue([
      { action_id: "security.scan" },
      { action_id: "setup.tracing" },
    ] as never);
    mount(<SecurityView />, { security: security() });
    const watchdog = screen.getByRole("button", { name: "Enable watchdog…" });
    await vi.waitFor(() => expect(watchdog).toHaveProperty("disabled", true));
    expect(
      screen.getByRole("button", { name: "Verify prerequisites for Falco" }),
    ).toHaveProperty("disabled", true);
    expect(
      screen.getByRole("button", { name: "Run security scan" }),
    ).toHaveProperty("disabled", false);
  });

  it("never calls an ungraded posture clean", () => {
    mount(<SecurityView />, {
      security: { ...security(), posture: { scanned_utc: "" } },
    });
    expect(screen.getAllByText("Not scanned").length).toBeGreaterThan(0);
    expect(screen.queryByText("All local hygiene checks clean.")).toBeNull();
    expect(
      screen.getByText("No findings yet. Run a security scan to check."),
    ).toBeTruthy();
  });

  it("degrades to a quiet note when an older server has no /api/security", () => {
    mount(<SecurityView />, { security: null });
    expect(
      screen.getByRole("heading", {
        name: "Security scan unavailable on this server",
      }),
    ).toBeTruthy();
  });
});

// Serialized like Rust `method_pack.rs`: IDs match `valid_id` (no slashes)
// and tokens are 13 per line.
const pack = {
  l0_line_budget: 100,
  estimated_l0_lines: 60,
  estimated_l0_tokens: 780,
  categories: [
    {
      id: "rules",
      label: "Rules",
      assets: [
        {
          id: "rules-core",
          name: "Core rules",
          summary: "Engineering defaults",
          l0_lines: 40,
          selected: true,
          installed: true,
        },
      ],
    },
    {
      id: "skills",
      label: "Skills",
      assets: [
        {
          id: "skill-review",
          name: "Review",
          l0_lines: 20,
          selected: true,
          installed: false,
        },
      ],
    },
    {
      id: "design-pack",
      label: "Design pack",
      assets: [
        {
          id: "design-pack-quiet-craft",
          name: "Quiet Craft",
          l0_lines: 50,
          selected: false,
          installed: false,
        },
      ],
    },
    { id: "hooks", label: "Hooks", assets: [] },
  ],
};
const setupState = {
  config_path: "/tmp/keel-home/.config/keel/fleet.yaml",
  display_config_path: "~/.config/keel/fleet.yaml",
  config_exists: true,
  config_digest: "abc",
  hosts: [
    { id: "local", profile: "laptop", connection_kind: "local" },
    { id: "loopback", profile: "laptop", connection_kind: "local" },
    { id: "station", profile: "station", connection_kind: "ssh" },
  ],
  tracing: {
    configured: false,
    primary_host: "station",
    engine: "keel-hub",
    endpoint: null,
    export_from: [],
    experiment_id: null,
    availability: {
      collectors_on_path: [],
      harness_hints: [
        { agent: "kiro", config_present: true, configured: false },
      ],
      default_loopback_endpoint: "http://127.0.0.1:4318",
    },
  },
  schedules: { count: 0, presets_configured: [], items: [] },
  method: {
    configured: true,
    kit_root: "~/workspace/method-kit",
    skill_roots: [],
    detected_kits: [],
    pack,
  },
};
const planReply = {
  plan_id: "p-1",
  action_id: "setup.method_pack",
  summary: "Compose Method Pack",
  command_preview: "keel setup method-pack --dry-run",
  affected_paths: [],
  expires_utc: "2026-12-16T00:00:00Z",
};

async function openHub(
  initialTab: "tracing" | "method" = "tracing",
  state: unknown = setupState,
) {
  vi.spyOn(api, "getJson").mockResolvedValue(state as never);
  const post = vi.spyOn(api, "postJson").mockResolvedValue(planReply);
  render(
    <SetupHubModal
      open
      initialTab={initialTab}
      onOpenChange={vi.fn()}
      interactive
      onApplied={vi.fn()}
    />,
  );
  const dialog = await screen.findByRole("dialog", {
    name: "Configure Keel Studio",
  });
  await within(dialog).findByRole("contentinfo", {
    name: "Setup Hub actions",
  });
  return { dialog: within(dialog), root: dialog, post };
}

describe("Setup Hub Method Pack and polish", () => {
  it("computes the L0 budget from the selected assets", () => {
    expect(packBudget(pack, new Set(["rules-core", "skill-review"]))).toEqual({
      budget: 100,
      lines: 60,
      tokens: 780,
      over: false,
    });
    expect(
      packBudget(pack, new Set(["rules-core", "design-pack-quiet-craft", "x"])),
    ).toMatchObject({ lines: 90, over: false });
    expect(
      packBudget(
        { ...pack, l0_line_budget: undefined },
        new Set(["rules-core", "skill-review", "design-pack-quiet-craft"]),
      ),
    ).toMatchObject({ budget: 100, lines: 110, tokens: 1430, over: true });
    // No server estimate: the fallback ratio matches Rust's 13 tokens/line.
    expect(
      packBudget(
        { ...pack, estimated_l0_lines: 0, estimated_l0_tokens: 0 },
        new Set(["rules-core"]),
      ),
    ).toMatchObject({ lines: 40, tokens: 520 });
  });

  it("live-updates the L0 meter and previews the composed Method Pack", async () => {
    const user = userEvent.setup();
    const { dialog, post } = await openHub("method");
    const status = dialog.getByRole("status", { name: "L0 context budget" });
    expect(status.textContent).toBe("60 / 100 lines · ~780 tokens");
    expect(status.className).toContain("good");
    // Quiet Craft has exactly one control: its asset checkbox.
    expect(
      dialog.getAllByRole("checkbox", { name: /Quiet Craft/ }).length,
    ).toBe(1);
    await user.click(dialog.getByRole("checkbox", { name: /^Quiet Craft/ }));
    expect(status.textContent).toBe("110 / 100 lines · ~1430 tokens");
    expect(status.className).toContain("warn");
    const meter = dialog.getByRole("meter", { name: "L0 lines used" });
    expect(meter.getAttribute("aria-valuenow")).toBe("100");
    expect(meter.getAttribute("aria-valuetext")).toBe(
      "110 of 100 lines, 10 over budget",
    );
    await user.click(dialog.getByRole("checkbox", { name: /Review/ }));
    expect(status.textContent).toBe("90 / 100 lines · ~1170 tokens");
    expect(meter.getAttribute("aria-valuenow")).toBe("90");
    await user.click(
      dialog.getByRole("button", { name: "Preview Method Pack" }),
    );
    expect(post).toHaveBeenCalledWith("/api/actions/plan", {
      action_id: "setup.method_pack",
      params: {
        kit_root: "~/workspace/method-kit",
        selected_assets: ["rules-core", "design-pack-quiet-craft"],
        enable_quiet_craft: true,
      },
    });
  });

  it("derives enable_quiet_craft from the asset so meter and plan agree", async () => {
    const user = userEvent.setup();
    const selectedQuiet = structuredClone(setupState);
    selectedQuiet.method.pack.categories[2].assets[0].selected = true;
    const { dialog, post } = await openHub("method", selectedQuiet);
    const status = dialog.getByRole("status", { name: "L0 context budget" });
    expect(status.textContent).toMatch(/^110 \/ 100/);
    await user.click(dialog.getByRole("checkbox", { name: /^Quiet Craft/ }));
    expect(status.textContent).toMatch(/^60 \/ 100/);
    await user.click(
      dialog.getByRole("button", { name: "Preview Method Pack" }),
    );
    expect(post).toHaveBeenCalledWith("/api/actions/plan", {
      action_id: "setup.method_pack",
      params: {
        kit_root: "~/workspace/method-kit",
        selected_assets: ["rules-core", "skill-review"],
        enable_quiet_craft: false,
      },
    });
  });

  it("shows the scanned kit root and blocks a pack preview against an unscanned root", async () => {
    const user = userEvent.setup();
    const effective = structuredClone(setupState) as typeof setupState & {
      method: { effective_kit_root?: string };
    };
    effective.method.effective_kit_root = "~/workspace/pack-kit";
    const { dialog, post } = await openHub("method", effective);
    const root = dialog.getByRole("textbox", { name: /Method kit root/ });
    expect((root as HTMLInputElement).value).toBe("~/workspace/pack-kit");
    expect(dialog.getByText("~/workspace/pack-kit")).toBeTruthy();
    expect(
      dialog.getByRole("button", { name: "Preview Method Pack" }),
    ).toBeTruthy();
    await user.clear(root);
    await user.type(root, "~/other-kit");
    expect(dialog.getByText(/Preview and apply the root/)).toBeTruthy();
    expect(
      dialog.queryByRole("button", { name: "Preview Method Pack" }),
    ).toBeNull();
    await user.click(
      dialog.getByRole("button", { name: "Preview Method Plan" }),
    );
    expect(post).toHaveBeenCalledWith(
      "/api/actions/plan",
      expect.objectContaining({ action_id: "setup.method_root" }),
    );
  });

  it("keeps a saved exporter that the remote-host list hides", async () => {
    const user = userEvent.setup();
    const saved = structuredClone(setupState);
    saved.tracing.export_from = ["loopback"] as never[];
    const { dialog, post } = await openHub("tracing", saved);
    await user.click(
      dialog.getByRole("button", { name: "Preview Tracing Plan" }),
    );
    expect(post).toHaveBeenCalledWith(
      "/api/actions/plan",
      expect.objectContaining({
        action_id: "setup.tracing",
        params: expect.objectContaining({ export_from: ["loopback"] }),
      }),
    );
  });

  it("titles a Method Pack plan as its manifest, not fleet.yaml", async () => {
    const user = userEvent.setup();
    const { dialog, post } = await openHub("method");
    post.mockResolvedValue({
      ...planReply,
      preview: { rendered_yaml: "selected_assets: []\n" },
    } as never);
    await user.click(
      dialog.getByRole("button", { name: "Preview Method Pack" }),
    );
    expect(
      await dialog.findByText("Method pack manifest preview"),
    ).toBeTruthy();
    expect(dialog.queryByText("Rendered fleet.yaml preview")).toBeNull();
  });

  it("shows the tilde config path and never lists local hosts as remote exports", async () => {
    const { dialog, root } = await openHub();
    expect(dialog.getAllByText("~/.config/keel/fleet.yaml").length).toBe(1);
    expect(root.textContent).not.toContain("/tmp/keel-home");
    expect(root.textContent).not.toMatch(/\bcleanly\b/);
    // The saved primary is remote, so the only candidates are other remotes.
    const user = userEvent.setup();
    await user.selectOptions(
      dialog.getByRole("combobox", { name: /Primary collector host/ }),
      "local",
    );
    const exportGroup = dialog
      .getByText("Export from remote hosts")
      .closest(".setup-checks") as HTMLElement;
    const names = within(exportGroup)
      .getAllByRole("checkbox")
      .map((box) => box.closest("label")?.textContent);
    expect(names).toEqual(["station"]);
  });

  it("puts Close and the primary preview in one footer row with a top dismiss", async () => {
    const { dialog } = await openHub();
    const footer = dialog.getByRole("contentinfo", {
      name: "Setup Hub actions",
    });
    const buttons = within(footer).getAllByRole("button");
    expect(buttons.map((b) => b.textContent)).toEqual([
      "Close",
      "Preview Tracing Plan",
    ]);
    expect(buttons[0].className).toContain("ghost");
    expect(buttons[1].className).toContain("primary");
    expect(footer.className).toBe("modal-footer");
    expect(
      dialog.getByRole("button", { name: "Dismiss Setup Hub" }),
    ).toBeTruthy();
    // Experiment ID pairs with Endpoint URL; the host select spans its row.
    const fields = dialog
      .getByRole("textbox", { name: /Endpoint URL/ })
      .closest(".onboard-fields") as HTMLElement;
    expect(
      within(fields).getByRole("textbox", { name: /Experiment ID/ }),
    ).toBeTruthy();
    expect(
      dialog
        .getByRole("combobox", { name: /Primary collector host/ })
        .closest("label")?.className,
    ).toContain("field-wide");
  });

  it("turns unconfigured tracing and Kiro into direct actions", async () => {
    const user = userEvent.setup();
    const { dialog, post } = await openHub();
    await user.click(
      dialog.getByRole("button", { name: "Tracing unconfigured" }),
    );
    expect(document.activeElement).toBe(
      dialog.getByRole("radio", { name: "Keel Hub" }),
    );
    await user.click(dialog.getByRole("button", { name: "Configure Kiro" }));
    expect(post).toHaveBeenCalledWith(
      "/api/actions/plan",
      expect.objectContaining({
        action_id: "setup.tracing",
        params: expect.objectContaining({
          enabled_agents: expect.arrayContaining(["kiro"]),
        }),
      }),
    );
  });
});

const worker = {
  host: "alpha",
  harness: "codex",
  pid: 41,
  state: "working",
  summary: "Run checks",
  branch: "fix",
};

describe("Workers and Method polish", () => {
  it("opens a worker from anywhere on its row, by click or keyboard", async () => {
    const user = userEvent.setup();
    const select = vi.fn();
    const { value } = mount(
      <WorkersView host="" onHost={vi.fn()} />,
      { workers: { workers: [worker] } },
      { view: "workers", select },
    );
    const row = screen.getByRole("row", { name: /Run checks/ });
    await user.click(within(row).getByText("Working"));
    expect(select).toHaveBeenCalledTimes(1);
    // Working is an accent arc, never green (P2-1).
    expect(
      row.querySelector(".worker-status .state-glyph.arc.info"),
    ).toBeTruthy();
    expect(row.querySelector(".worker-status .good")).toBeNull();
    row.focus();
    await user.keyboard("{Enter}");
    await user.keyboard(" ");
    expect(select).toHaveBeenCalledTimes(3);
    await user.click(within(row).getByText("Run checks"));
    expect(value.open).not.toHaveBeenCalled();
    expect(select).toHaveBeenCalledTimes(4);
    // Selecting no longer pins the worker to the dock.
    expect(value.pin).not.toHaveBeenCalled();
  });

  it("marks the selected row apart from a pinned one", () => {
    mount(
      <WorkersView host="" onHost={vi.fn()} />,
      { workers: { workers: [worker, { ...worker, pid: 42 }] } },
      {
        view: "workers",
        watching: { "alpha:42": true },
        detail: worker,
        select: vi.fn(),
      },
    );
    const selected = screen.getByRole("row", { selected: true });
    expect(selected.dataset.workerKey).toBe("alpha:41");
    expect(selected.className).toContain("is-selected");
    const pinned = document.querySelector<HTMLElement>(
      '[data-worker-key="alpha:42"]',
    )!;
    expect(pinned.className).toContain("watching");
    expect(pinned.getAttribute("aria-selected")).toBe("false");
  });

  it("groups skill attribution chips by Metric, Tier and Loop tools", async () => {
    const user = userEvent.setup();
    const { value } = mount(
      <MethodView />,
      {
        method: {
          skills: [
            {
              name: "release-notes",
              health_status: "review_needed",
              invocations_7d: 1,
              invocations_30d: 2,
              invocations_total: 3,
            },
          ],
        },
        retro: {
          status: "ok",
          skill_attributions: [
            {
              skill: "release-notes",
              friction_ratio: 2.1,
              top_loop_tools: ["cargo test", "rg"],
              attributed_trace_ids: [],
              remediation_tier: "skill_edit",
            },
          ],
        },
      },
      { view: "method", showPane: vi.fn() },
    );
    await user.click(screen.getByRole("button", { name: "release-notes" }));
    const [, , draw] = vi.mocked(value.open).mock.calls.at(-1) as [
      string,
      string,
      (c: Console) => ReactNode,
    ];
    cleanup();
    render(<>{draw(value as unknown as Console)}</>);
    const group = (name: string) => within(screen.getByRole("group", { name }));
    expect(group("Metric").getByText("2.1× cohort")).toBeTruthy();
    expect(group("Tier").getByText("Skill edit")).toBeTruthy();
    expect(group("Loop tools").getByText("cargo test")).toBeTruthy();
    expect(group("Loop tools").getByText("rg")).toBeTruthy();
    expect(group("Loop tools").queryByText("Skill edit")).toBeNull();
  });
});

describe("Inspector resilience and structured previews", () => {
  it("opens a context hub whose hub_audit omits sections (demo method-hub)", () => {
    const { value } = mount(<></>, {}, { view: "projects" });
    // Shape served by `demo_seed.rs` for method-hub.
    openProject(value as unknown as Console, {
      name: "method-hub",
      path: "~/workspace/method-hub",
      kind: "context_hub",
      health_score: 99,
      delivery: {
        branch: "main",
        stack: ["Markdown"],
        worktree_count: 1,
        dirty: false,
        recent_ci: { conclusion: "success", name: "Checks" },
      },
      hub_audit: { missing_sections: ["Runbooks"] },
      catalog: { kind: "hub", system: "platform", lifecycle: "production" },
      stage_0: {
        instruction_file: "AGENTS.md",
        instruction_lines: 64,
        under_100_lines: true,
        has_docs: true,
        has_tests: true,
        has_build: true,
        has_lockfile: true,
        has_gitignore: true,
        broken_doc_links: 0,
      },
    });
    const [, , draw] = vi.mocked(value.open).mock.calls.at(-1) as [
      string,
      string,
      (c: Console) => ReactNode,
    ];
    cleanup();
    render(
      <ConsoleProvider value={value as unknown as Console}>
        {draw(value as unknown as Console)}
      </ConsoleProvider>,
    );
    expect(screen.getByText(/Context hub checklist · 0 sections/)).toBeTruthy();
    expect(screen.getByText("Missing: Runbooks")).toBeTruthy();
  });

  it("draws bootstrap prerequisite checks before confirm", () => {
    render(
      <PlanPreviewDetails
        preview={{
          sensor: "falco",
          recipe: { requires: ["linux"], missing_prerequisites: ["linux"] },
          commands: ["command -v linux"],
        }}
      />,
    );
    expect(screen.getByText("Prerequisites checked")).toBeTruthy();
    expect(screen.getByText("command -v linux")).toBeTruthy();
    expect(screen.getByText(/linux · missing/)).toBeTruthy();
    expect(screen.getByText(/install nothing/)).toBeTruthy();
  });

  it("draws scan posture, findings and watchdog units", () => {
    render(
      <PlanPreviewDetails
        preview={{
          posture: { grade: "warning", open_findings: 1 },
          findings: [
            { id: "f-1", severity: "medium", title: "Unpinned MCP server" },
          ],
          platform: "launchd",
          units: [
            { path: "~/Library/LaunchAgents/k.plist", content: "<plist/>" },
          ],
        }}
      />,
    );
    expect(screen.getByText("warning")).toBeTruthy();
    expect(screen.getByText(/Unpinned MCP server/)).toBeTruthy();
    expect(screen.getByText("~/Library/LaunchAgents/k.plist")).toBeTruthy();
    expect(screen.getByText("<plist/>")).toBeTruthy();
  });
});
