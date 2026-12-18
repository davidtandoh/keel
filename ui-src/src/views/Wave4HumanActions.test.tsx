import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import * as api from "../api";
import {
  actionConfirmLabel,
  actionTier,
  openDoctor,
  openPlan,
} from "../console/inspectors";
import { ConsoleProvider, type Console } from "../console/store";
import { FlowsView } from "./Flows";
import { OverviewView } from "./Overview";
import { ProjectsView } from "./Projects";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
afterAll(() => vi.unstubAllGlobals());

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  window.localStorage?.removeItem("keel.overview.setup");
});

function makeConsole(
  overrides: Partial<Console> = {},
  eOverrides: Record<string, unknown> = {},
): Console {
  const open = vi.fn();
  const plan = vi.fn();
  const close = vi.fn();
  const refresh = vi.fn();
  const openSetupHub = vi.fn();
  return {
    e: {
      shell: { meta: { config_loaded: false }, hosts_meta: {} },
      status: { hosts: [{ id: "local", data: { metrics: {} } }] },
      governor: { state: "GREEN", reasons: [] },
      toolMatrix: null,
      inspect: null,
      probing: false,
      quota: null,
      tracing: null,
      advise: null,
      method: null,
      methodEvidence: null,
      housekeep: null,
      accounts: null,
      mates: null,
      decisions: { items: [] },
      traces: null,
      projects: null,
      sessions: null,
      workers: { working: 0, idle: 0, workers: [] },
      ci: null,
      control: { paused: false, block_new: false, revoke_l3: false },
      slo: null,
      factories: [],
      loops: [],
      frontDoor: null,
      jobs: [],
      session: { interactive: true, mode: "local_interactive" },
      network: null,
      ...eOverrides,
    },
    floor: null,
    view: "overview",
    show: vi.fn(),
    pane: "skills",
    showPane: vi.fn(),
    factory: "",
    setFactory: vi.fn(),
    drawer: null,
    open,
    close,
    plan,
    refresh,
    revision: 0,
    openSetupHub,
    stage: { current: null },
    theme: "dark",
    sessionsNote: "",
    unavailable: 0,
    ...overrides,
  } as unknown as Console;
}

describe("Wave 4 — Three-tier Human Action Model and Tier A actions", () => {
  it("classifies actions into immediate, preview, and confirm tiers with human verbs", () => {
    expect(actionTier("fleet.init")).toBe("preview");
    expect(actionTier("catalog.init")).toBe("preview");
    expect(actionTier("tracing.auth_init")).toBe("preview");
    expect(actionTier("security.scan")).toBe("immediate");
    expect(actionTier("housekeep.safe_reclaim")).toBe("confirm");
    expect(actionTier("job.dispatch")).toBe("confirm");

    expect(actionConfirmLabel("fleet.init", {})).toBe("Create fleet config");
    expect(actionConfirmLabel("catalog.init", { project: "keel" })).toBe(
      "Create catalog entry",
    );
    expect(actionConfirmLabel("tracing.auth_init", {})).toBe(
      "Set up trace sign-in",
    );
    expect(actionConfirmLabel("job.dispatch", { agent: "codex" })).toBe(
      "Start Codex",
    );
    expect(actionConfirmLabel("security.watchdog", { enable: true })).toBe(
      "Turn on watchdog",
    );
    expect(actionConfirmLabel("security.watchdog", { enable: false })).toBe(
      "Turn off watchdog",
    );
  });

  it("renders a calm Tier 2 preview sheet for fleet.init without Plan → Confirm jargon", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "postJson").mockResolvedValue({
      plan_id: "plan-init-1",
      action_id: "fleet.init",
      tier: "preview",
      confirm_label: "Create fleet config",
      summary: "Create user fleet config (laptop, up to 4 workers)",
      command_preview: "keel init --profile laptop --write",
      blast_radius:
        "Creates one new 0600 fleet.yaml in your user config directory",
      affected_paths: ["/home/demo/.config/keel/fleet.yaml"],
      expires_utc: "2026-12-17T07:05:00Z",
      requires_confirm: true,
      preview: {
        profile: "laptop",
        rendered_yaml: "schema_version: '2'\nrung: 1\n",
      },
    });
    const c = makeConsole();
    openPlan(c, "fleet.init", { profile: "laptop" });
    expect(c.open).toHaveBeenCalledWith(
      "Review change",
      "Create fleet config",
      expect.any(Function),
    );
    const renderBody = vi.mocked(c.open).mock.calls[0][2];
    const { container } = render(
      <ConsoleProvider value={c}>{renderBody(c)}</ConsoleProvider>,
    );

    expect(await screen.findByText("What this creates")).toBeTruthy();
    expect(screen.getByText("Generated fleet.yaml")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Create fleet config" }),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "Cancel" })).toBeTruthy();

    // No robotic Terraform jargon on the primary surface.
    expect(screen.queryByRole("button", { name: "Confirm & Run" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Discard plan" })).toBeNull();
    expect(container.textContent).not.toContain("Plan → Confirm");

    // Protocol details live inside collapsed Details.
    const details = container.querySelector("details:not([open])");
    expect(details).toBeTruthy();
    await user.click(within(details as HTMLElement).getByText("Details"));
    expect(screen.getByText("fleet.init")).toBeTruthy();
    expect(screen.getByText("keel init --profile laptop --write")).toBeTruthy();
  });

  it("renders real GET /api/doctor checks inside Fleet doctor without Plan → Confirm", async () => {
    vi.spyOn(api, "getJson").mockResolvedValue({
      host: "local",
      outcome: "warn",
      checks: [
        {
          id: "git",
          outcome: "pass",
          detail: "available on PATH",
          fix_hint: null,
        },
        {
          id: "tailscale",
          outcome: "warn",
          detail: "backend: Stopped",
          fix_hint: "Run `tailscale status` if this host needs a tailnet.",
        },
      ],
      host_checks: [],
    });
    const c = makeConsole();
    openDoctor(c);
    const renderBody = vi.mocked(c.open).mock.calls[0][2];
    const { container } = render(
      <ConsoleProvider value={c}>{renderBody(c)}</ConsoleProvider>,
    );

    expect(await screen.findByText("Local checks")).toBeTruthy();
    expect(screen.getByText("available on PATH")).toBeTruthy();
    expect(screen.getByText("backend: Stopped")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Run doctor again" }),
    ).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Check component pins" }),
    ).toBeTruthy();
    expect(container.textContent).not.toContain("Plan → Confirm");
  });

  it("wires Overview Day-0 Create fleet config to fleet.init when interactive", async () => {
    const user = userEvent.setup();
    const c = makeConsole(
      {},
      { shell: { meta: { config_loaded: false }, hosts_meta: {} } },
    );
    render(
      <ConsoleProvider value={c}>
        <OverviewView />
      </ConsoleProvider>,
    );
    await user.click(
      screen.getByRole("button", { name: "Create fleet config" }),
    );
    expect(c.plan).toHaveBeenCalledWith("fleet.init", { profile: "laptop" });
  });

  it("wires Projects Create catalog entry to catalog.init for interactive valid slugs", async () => {
    const user = userEvent.setup();
    const c = makeConsole(
      { view: "projects" },
      {
        projects: {
          projects: [
            {
              name: "keel",
              path: "/workspace/keel",
              kind: "unlinked",
              health_score: 72,
              delivery: { branch: "main", worktree_count: 1, stack: ["rust"] },
              stage_0: { broken_doc_links: 0 },
              hub_audit: { missing_sections: [] },
            },
          ],
        },
      },
    );
    render(
      <ConsoleProvider value={c}>
        <ProjectsView />
      </ConsoleProvider>,
    );
    await user.click(
      screen.getByRole("button", { name: "Create catalog entry for keel" }),
    );
    expect(c.plan).toHaveBeenCalledWith("catalog.init", { project: "keel" });
  });

  it("wires Tracing auth_required to tracing.auth_init when interactive and backend is MLflow", async () => {
    const user = userEvent.setup();
    const c = makeConsole(
      { view: "flows" },
      {
        tracing: {
          status: "auth_required",
          backend: "mlflow",
          topology: { engine: "mlflow" },
        },
        traces: {
          status: "auth_required",
          source_backend: "mlflow",
          traces: [],
        },
      },
    );
    render(
      <ConsoleProvider value={c}>
        <FlowsView />
      </ConsoleProvider>,
    );
    await user.click(
      screen.getByRole("button", { name: "Set up trace sign-in" }),
    );
    expect(c.plan).toHaveBeenCalledWith("tracing.auth_init", {
      username: "keel-reader",
      provision: true,
    });
  });
});
