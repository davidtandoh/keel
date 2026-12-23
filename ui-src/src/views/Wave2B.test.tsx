import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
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
import { WorkerDock } from "../components/WorkerDock";
import type { Evidence } from "../console/model";
import { openHostRecovery } from "../console/inspectors";
import { ConsoleProvider, type Console } from "../console/store";
import { GIB, MIB } from "../format";
import { DecisionsView } from "./Decisions";
import { FlowsView } from "./Flows";
import { MatrixView } from "./Matrix";
import { MethodView } from "./Method";
import { OverviewView } from "./Overview";
import { ProjectsView } from "./Projects";
import { WorkersView } from "./Workers";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
  const items = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => void items.set(key, value),
    removeItem: (key: string) => void items.delete(key),
    clear: () => items.clear(),
  });
});

beforeEach(() => {
  sessionStorage.clear();
  localStorage.clear();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

afterAll(() => vi.unstubAllGlobals());

function mountView(
  view: ReactElement,
  evidence: Partial<Evidence> = {},
  context: Partial<Omit<Console, "e">> = {},
) {
  const value = {
    view: "overview",
    factory: "",
    pane: "skills",
    open: vi.fn(),
    close: vi.fn(),
    show: vi.fn(),
    showPane: vi.fn(),
    plan: vi.fn(),
    pin: vi.fn(),
    takeover: vi.fn(),
    handback: vi.fn(),
    refresh: vi.fn(),
    openPalette: vi.fn(),
    openSetupHub: vi.fn(),
    setFactory: vi.fn(),
    drawer: null,
    floor: null,
    revision: 0,
    connected: true,
    sessionsNote: "",
    unavailable: 0,
    stage: { current: null },
    theme: "dark",
    ...context,
    e: { factories: [], loops: [], ...evidence },
  };
  return {
    value,
    ...render(
      <ConsoleProvider value={value as Console}>{view}</ConsoleProvider>,
    ),
  };
}

describe("Wave 2B Studio UI overhaul", () => {
  it("evaluates Overview Setup steps independently, keeps Step 3 checked when RED, and formats Capacity/MTU cleanly", async () => {
    const user = userEvent.setup();
    const now = Date.UTC(2026, 11, 15, 12, 0, 0) / 1000;
    vi.spyOn(Date, "now").mockReturnValue(now * 1000);
    const open = vi.fn();
    const resources = {
      min_free_disk_gb: 20,
      red_free_disk_gb: 10,
      max_ram_used_percent: 85,
      red_ram_used_percent: 95,
      max_swap_mb: 1024,
    };
    const evidence: Partial<Evidence> = {
      shell: {
        meta: { config_loaded: true },
        hosts_meta: {
          local: { connection_kind: "local", profile: "laptop", resources },
          remote: { connection_kind: "ssh", profile: "station", resources },
        },
      },
      status: {
        hosts: [
          {
            id: "local",
            data: {
              metrics: {
                ram_used_bytes: 31 * GIB,
                ram_total_bytes: 32 * GIB,
                swap_used_bytes: 5 * GIB,
                free_disk_bytes: 80 * GIB,
              },
            },
          },
          { id: "remote", error: "ssh timeout" },
        ],
      },
      governor: { state: "RED", reasons: ["RAM RED on local"] },
      network: {
        hosts: [
          {
            id: "local",
            data: {
              latest: {
                timestamp: now,
                direct: 1,
                relay: 0,
                gateway_mtu: true,
              },
            },
          },
          { id: "remote", data: {} },
        ],
      },
      workers: {
        workers: [
          { host: "local", pid: 77, harness: "codex", state: "working" },
        ],
      },
      decisions: { items: [] },
    };

    localStorage.setItem("keel.overview.setup", "show");
    const { rerender } = mountView(<OverviewView />, evidence, { open });

    const guide = within(
      screen.getByRole("region", { name: "First-run onboarding" }),
    );
    expect(guide.getByText("Setup · 2/3 complete")).toBeTruthy();
    const items = guide.getAllByRole("listitem");
    expect(items[0].textContent).toContain("Complete");
    expect(items[1].getAttribute("aria-current")).toBe("step");
    expect(items[2].textContent).toContain("Complete");
    expect(
      guide.getByText(/RAM is critical on local\. Select Free up memory/),
    ).toBeTruthy();
    expect(guide.getByText(/1 remote host offline/)).toBeTruthy();

    expect(guide.getByRole("button", { name: "Run doctor" })).toBeTruthy();
    await user.click(guide.getByRole("button", { name: "Details" }));
    await user.click(guide.getByRole("button", { name: "Free up memory" }));
    expect(open).toHaveBeenCalledWith(
      "Readiness check",
      "Fleet doctor",
      expect.any(Function),
    );
    expect(open).toHaveBeenCalledWith(
      "Recover / Get Healthy",
      "local",
      expect.any(Function),
    );

    await user.click(guide.getByRole("button", { name: "Hide setup" }));
    rerender(
      <ConsoleProvider
        value={
          {
            view: "overview",
            factory: "",
            open,
            show: vi.fn(),
            connected: true,
            e: { factories: [], loops: [], ...evidence },
          } as unknown as Console
        }
      >
        <OverviewView />
      </ConsoleProvider>,
    );

    const summary = within(
      screen.getByRole("region", { name: "Control summary" }),
    );
    expect(summary.getByText("1 can't take work · 1 offline")).toBeTruthy();
    expect(summary.getByText(/Packet size OK/)).toBeTruthy();
  });

  it("renders HostRecoveryBody with swap holders, Safe Cleanup, and Tune Pressure Thresholds", async () => {
    const user = userEvent.setup();
    const plan = vi.fn();
    vi.spyOn(api, "getJson").mockResolvedValue({
      mode: "observe",
      estimated_reclaimable_bytes: 2 * GIB,
      pressure_cause: "cold_swap",
      candidates: [
        {
          category: "regenerable_caches",
          path: "~/.cache/uv",
          estimated_bytes: 2 * GIB,
          action: "tier1_safe_reclaim",
          reclaimed: false,
        },
      ],
    });
    const open = vi.fn();
    const consoleMock = {
      revision: 0,
      plan,
      open,
      e: {
        shell: {
          hosts_meta: {
            local: {
              connection_kind: "local",
              resources: {
                cold_swap_ceiling_mb: 4096,
                yellow_max_background_workers: 1,
              },
            },
          },
        },
        status: {
          hosts: [
            {
              id: "local",
              data: {
                metrics: {
                  swap_used_bytes: 3 * GIB,
                  swap_attribution: {
                    cause: "cold_swap",
                    top_processes: [
                      { pid: 9012, command: "python worker", bytes: 1.5 * GIB },
                    ],
                  },
                },
              },
            },
          ],
        },
        inspect: {
          hosts: [
            {
              id: "local",
              estimated_reclaimable_bytes: 512 * MIB,
              finding_groups: { dev_cache: { count: 1 } },
            },
          ],
        },
      },
    } as unknown as Console;

    openHostRecovery(consoleMock, "local");
    render(open.mock.calls[0][2](consoleMock));

    expect(await screen.findByText(/PID 9012 · python worker/)).toBeTruthy();
    await user.click(
      screen.getByRole("button", { name: "Delete reclaimable files" }),
    );
    await user.click(
      screen.getByRole("button", {
        name: "Clean managed findings",
      }),
    );
    await user.click(
      screen.getByRole("button", {
        name: "Save pressure thresholds",
      }),
    );

    expect(plan).toHaveBeenNthCalledWith(1, "housekeep.safe_reclaim", {
      host: "local",
    });
    expect(plan).toHaveBeenNthCalledWith(2, "inspect.clean", { host: "local" });
    expect(plan).toHaveBeenNthCalledWith(3, "host.tune_resources", {
      host: "local",
      cold_swap_ceiling_mb: 4096,
      yellow_max_background_workers: 1,
    });
  });

  it("disables Run Safe Cleanup when 0 safe targets and 0 B reclaimable", async () => {
    vi.spyOn(api, "getJson").mockResolvedValue({
      mode: "observe",
      estimated_reclaimable_bytes: 0,
      pressure_cause: "cold_process_swap",
      candidates: [],
    });
    const open = vi.fn();
    const consoleMock = {
      revision: 0,
      plan: vi.fn(),
      open,
      e: {
        shell: {
          hosts_meta: { local: { connection_kind: "local", resources: {} } },
        },
        status: {
          hosts: [
            {
              id: "local",
              data: { metrics: { swap_used_bytes: 2 * GIB } },
            },
          ],
        },
        inspect: { hosts: [] },
        housekeep: { estimated_reclaimable_bytes: 0 },
      },
    } as unknown as Console;

    openHostRecovery(consoleMock, "local");
    render(open.mock.calls[0][2](consoleMock));

    expect(
      await screen.findByText("0 safe targets · 0 B reclaimable"),
    ).toBeTruthy();
    const cleanupBtn = screen.getByRole("button", {
      name: "Delete reclaimable files",
    }) as HTMLButtonElement;
    expect(cleanupBtn.disabled).toBe(true);
  });

  it("renders 1-click Decisions actions, Guided Sign-In, and cleans backticks from prose", async () => {
    const user = userEvent.setup();
    const { value } = mountView(
      <DecisionsView />,
      {
        accounts: { profiles: [] },
        mates: { hosts: [] },
        decisions: {
          items: [
            {
              id: "acct:station:claude",
              source: "keel_account",
              severity: "urgent",
              host: "station",
              title: "claude: refresh_required",
              why: "Run `keel accounts` on `station` to refresh credentials.",
              action_id: "account.refresh_token",
              action_params: { host: "station", provider: "claude" },
              command_hint: "usage-probe --provider claude --json",
            },
            {
              id: "acct:local:codex",
              source: "keel_account",
              severity: "warning",
              host: "local",
              title: "codex: sign_in_required",
              why: "Sign in on `local`.",
              action_id: "account.guided_auth",
              action_params: {
                host: "local",
                profile_id: "default",
                provider: "codex",
                auth_state: "sign_in_required",
              },
            },
          ],
        },
      },
      { view: "decisions" },
    );

    // Backticks are cleaned and the embedded command becomes a plain step.
    expect(
      screen.getByText(
        "Refresh provider quota on station to refresh credentials.",
      ),
    ).toBeTruthy();
    expect(
      screen.queryByText(
        "Run keel accounts on station to refresh credentials.",
      ),
    ).toBeNull();
    expect(screen.getByText(/Target · station/)).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Refresh token" }));
    expect(value.plan).toHaveBeenCalledWith("account.refresh_token", {
      host: "station",
      provider: "claude",
    });

    await user.click(screen.getByRole("button", { name: "Guided Sign-In" }));
    expect(value.open).toHaveBeenCalledWith(
      "Guided Sign-In",
      "codex: Sign-in required",
      expect.any(Function),
    );
  });

  it("auto-expands WorkerDock on Watch, renders rich activity cards, frictionless takeover, and glass handoff", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "useResource").mockReturnValue({
      data: {
        events: [
          {
            kind: "user",
            timestamp: "10:00",
            label: "User",
            preview: "Investigate flaky build",
          },
          {
            kind: "thought",
            timestamp: "10:01",
            label: "Thinking",
            preview: "Checking Cargo lockfile",
          },
          {
            kind: "output",
            timestamp: "10:02",
            label: "Assistant",
            preview: "Fixed the lockfile mismatch.",
          },
          {
            kind: "tool",
            timestamp: "10:03",
            label: "Read",
            preview: "Cargo.toml",
          },
        ],
      },
      loading: false,
      error: "",
    });
    const post = vi.spyOn(api, "postJson").mockResolvedValue({
      write_enabled: false,
      mode: "takeover",
      milestone: "worker-alpha-91",
      receipt: {},
    });

    const adhocWorker = {
      host: "alpha",
      pid: 91,
      harness: "codex",
      state: "working",
      glass_kind: "rex" as const,
      glass_url: "https://rex.example.org/s/91",
      has_loop_lease: false,
    };

    const { rerender } = render(
      <WorkerDock
        workers={[adhocWorker]}
        onWorkers={vi.fn()}
        revision={0}
        wakeSeq={1}
        session={{ interactive: true, mode: "local_interactive" }}
      />,
    );

    const dock = within(
      screen.getByRole("complementary", { name: "Watching 1 agent" }),
    );
    expect(dock.getByText("Watching 1 agent")).toBeTruthy();
    expect(dock.getByRole("link", { name: "Open in Rex" })).toBeTruthy();
    expect(dock.getByText("Investigate flaky build")).toBeTruthy();
    expect(dock.getByText("Fixed the lockfile mismatch.")).toBeTruthy();
    expect(dock.getByText("Assistant")).toBeTruthy();

    // Filter to Conversation -> hides tool event
    await user.click(dock.getByRole("button", { name: "Conversation" }));
    expect(dock.queryByText("Cargo.toml")).toBeNull();
    expect(dock.getByText("Investigate flaky build")).toBeTruthy();

    // Minimize, then increment wakeSeq -> automatically restores
    await user.click(dock.getByRole("button", { name: "Minimize" }));
    expect(dock.getByRole("button", { name: "Restore dock" })).toBeTruthy();
    rerender(
      <WorkerDock
        workers={[adhocWorker]}
        onWorkers={vi.fn()}
        revision={0}
        wakeSeq={2}
        session={{ interactive: true, mode: "local_interactive" }}
      />,
    );
    expect(dock.getByRole("button", { name: "Minimize" })).toBeTruthy();

    // Frictionless takeover for !has_loop_lease (enabled immediately without typing)
    await user.click(dock.getByRole("button", { name: "Take control" }));
    const dialog = within(
      screen.getByRole("dialog", { name: "Take control?" }),
    );
    const confirm = dialog.getByRole("button", {
      name: "Take control",
    }) as HTMLButtonElement;
    expect(confirm.disabled).toBe(false);
    await user.click(confirm);

    await waitFor(() =>
      expect(post).toHaveBeenCalledWith("/api/workers/alpha%3A91/takeover", {
        reason: "",
        milestone: "worker-alpha-91",
        host: "alpha",
      }),
    );
  });

  it("wires Workers glass links and pluralizes unavailable host counts", () => {
    mountView(
      <WorkersView host="" onHost={vi.fn()} />,
      {
        workers: {
          hosts_unavailable: ["remote-1"],
          workers: [
            {
              host: "local",
              pid: 55,
              harness: "claude",
              state: "working",
              glass_kind: "omnigent",
              glass_url: "https://omnigent.example.org/w/55",
            },
          ],
        },
        session: { interactive: true, mode: "local_interactive" },
      },
      { view: "workers" },
    );
    expect(
      screen.getByText("0 need you · 1 needs a look · 1 working · 0 idle"),
    ).toBeTruthy();
    const scan = screen.getByRole("row", { name: /remote-1/ });
    expect(within(scan).getByText("· scan incomplete")).toBeTruthy();
    const link = screen.getByRole("link", { name: "Open in Omnigent" });
    expect(link.getAttribute("href")).toBe("https://omnigent.example.org/w/55");
  });

  it("hides PAK-only chrome when !pak_configured, shows coverage summary, filters scope/origin, and triggers housekeep", async () => {
    const user = userEvent.setup();
    const manyNotSeen = Array.from({ length: 24 }, (_, idx) => ({
      name: `very-long-skill-name-for-domain-${idx + 1}`,
      coverage_status: "not_seen_in_sample",
      health_status: "unobserved",
      invocations_7d: 0,
      invocations_30d: 0,
      invocations_total: 0,
      scope: idx % 2 === 0 ? "project" : "global",
      origin: idx % 2 === 0 ? "custom" : "plugin",
      project: idx % 2 === 0 ? "demo-repo" : undefined,
      harnesses: [],
    }));
    const { value } = mountView(
      <MethodView />,
      {
        shell: { topology: {} },
        tracing: { status: "unconfigured" },
        housekeep: {
          mode: "dry_run",
          coverage: "complete",
          estimated_reclaimable_bytes: 1024 * 1024,
          candidates: [
            {
              category: "regenerable_caches",
              path: "~/.cache/uv",
              estimated_bytes: 1024 * 1024,
              action: "tier1_safe_reclaim",
              reclaimed: false,
            },
          ],
        },
        method: {
          pak_configured: false,
          core: null,
          instructions: [],
          hooks: [],
          rules: [],
          playbooks: [],
          packs: [],
          subagents: [],
          harness_profiles: [],
          telemetry_coverage: {
            hosts_sampled: 1,
            hosts_total: 2,
            hosts_missing: ["remote"],
            sessions_scanned: 48,
            antigravity_limit: 64,
            is_partial: true,
            summary: "1/2 hosts sampled · 48 sessions scanned",
          },
          skills: [
            {
              name: "active-skill",
              coverage_status: "active",
              health_status: "active",
              invocations_7d: 5,
              invocations_30d: 12,
              invocations_total: 12,
              scope: "global",
              origin: "custom",
              harnesses: ["claude"],
            },
            ...manyNotSeen,
          ],
        },
      },
      { view: "method", pane: "skills" },
    );

    expect(screen.queryByText(/Playbooks · 0/)).toBeNull();
    expect(screen.queryByText(/PAK proposals/)).toBeNull();
    expect(
      screen.queryByRole("button", { name: "Send test trace" }),
    ).toBeNull();
    expect(screen.getByRole("button", { name: "Setup Tracing" })).toBeTruthy();
    expect(
      within(screen.getByRole("article", { name: "Skill heatmap" })).getByText(
        "1/2 hosts sampled · 48 sessions scanned",
      ),
    ).toBeTruthy();
    expect(
      screen.getAllByRole("button", { name: "Connect Method Kit" }).length,
    ).toBeGreaterThan(0);

    // Collapsible > 20 items in Not seen in sample shelf
    const notSeenShelf = screen
      .getByRole("heading", { name: /Not seen in sample/ })
      .closest("section")!;
    expect(
      within(notSeenShelf).getByRole("button", { name: /Show all 24/ }),
    ).toBeTruthy();
    await user.click(
      within(notSeenShelf).getByRole("button", { name: /Show all 24/ }),
    );
    expect(
      within(notSeenShelf).getByRole("button", {
        name: "very-long-skill-name-for-domain-24",
      }),
    ).toBeTruthy();

    await user.click(
      screen.getByRole("button", {
        name: "Preview cleanup",
      }),
    );
    expect(value.plan).toHaveBeenCalledWith("housekeep.safe_reclaim", {});
  });

  const tracingAndMemory = {
    shell: { topology: {}, hosts_meta: { local: { resources: {} } } },
    tracing: { status: "unconfigured" },
    traces: { status: "unconfigured" },
    sessions: { by_harness: {}, recent: [], total_sessions: 3 },
    mates: {
      hosts: [
        {
          host: "local",
          bloated_sessions: [
            {
              project_slug: "-Users-sample-project",
              size_bytes: 3 * MIB,
              bloat_level: "red",
            },
          ],
        },
      ],
    },
    method: {
      instructions: [],
      skills: [
        {
          name: "s1",
          coverage_status: "dormant",
          health_status: "dormant",
          invocations_total: 0,
          friction_count: 0,
        },
      ],
    },
    advise: {
      backpass_hygiene: {
        oversized_instructions: 1,
        l0_candidates: 94,
        high_friction_skills: 2,
        dormant_skills: 1,
      },
    },
  };

  it("renders the Tracing Antigravity conduit node and one setup button", async () => {
    const user = userEvent.setup();
    const { value } = mountView(<FlowsView />, tracingAndMemory, {
      view: "flows",
    });

    const conduit = within(
      screen.getByRole("group", { name: "Trace pipeline" }),
    );
    expect(conduit.getByRole("button", { name: /Antigravity/ })).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Set up tracing" }));
    expect(value.openSetupHub).toHaveBeenCalledWith("tracing");
  });

  it("renders the Retro Run button on Method Memory and omits L0 candidates jargon", async () => {
    const user = userEvent.setup();
    const { value } = mountView(<MethodView />, tracingAndMemory, {
      view: "method",
      pane: "memory",
    });

    expect(screen.queryByText(/94 L0 candidate/)).toBeNull();
    expect(screen.getByText(/2 L1 skills needing review/)).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Rotate / Clean" }));
    expect(value.open).toHaveBeenCalledWith(
      "Session bloat",
      "project",
      expect.any(Function),
    );
    await user.click(
      screen.getByRole("button", { name: "Run Retro analysis" }),
    );
    expect(value.plan).toHaveBeenCalledWith("retro.run", { dry_run: true });
  });

  it("renders Matrix live adapter health, hides Trace unaligned when unconfigured, and offers Deploy Keel", async () => {
    const user = userEvent.setup();
    const { value } = mountView(
      <MatrixView />,
      {
        shell: {
          meta: { config_loaded: true, rung: 2 },
          topology: {},
          schedules: [],
          adapters: [
            {
              slot: "glass",
              layer: "delivery",
              choice: "rex",
              status: "configured",
              live_status: "ready",
              detail: "REx online",
            },
            {
              slot: "secrets",
              layer: "guardrails",
              choice: "vault",
              status: "contract-only",
              live_status: "missing_prereq",
              detail: "Binary missing",
            },
          ],
          hosts_meta: {
            local: { connection_kind: "local", resources: {} },
            "remote-node": { connection_kind: "ssh", resources: {} },
          },
        },
        tracing: { status: "unconfigured" },
        accounts: {
          summary: { signed_in: 1, total_checks: 2, needs_attention: 1 },
          hosts: [
            { host: "local", reachable: true },
            { host: "remote-node", reachable: true },
          ],
          profiles: [
            {
              host: "local",
              id: "claude-default",
              harness: "claude",
              label: "default",
              auth_state: "signed_in",
              trace_aligned: false,
              pak_drifted: true,
              needs_attention: false,
            },
            {
              host: "remote-node",
              id: "claude-default",
              harness: "claude",
              label: "default",
              auth_state: "refresh_required",
              trace_aligned: false,
              needs_attention: true,
              remediation: {
                action_id: "account.refresh_token",
                label: "Refresh Token",
                run_host: "remote-node",
                interactive: false,
                command_hint: "usage-probe --provider claude --json",
                action_params: { host: "remote-node", provider: "claude" },
              },
            },
          ],
        },
        inspect: {
          estimated_reclaimable_bytes: 0,
          hosts: [
            { id: "local", finding_groups: {}, estimated_reclaimable_bytes: 0 },
            {
              id: "remote-node",
              unavailable: true,
              unavailable_reason: "keel_not_installed",
            },
          ],
        },
      },
      { view: "machines" },
    );

    expect(screen.queryByText(/Not sending traces/)).toBeNull();
    expect(screen.queryByText("PAK drift")).toBeNull();
    expect(screen.getByText(/Method kit out of date/)).toBeTruthy();
    expect(screen.getByText("remote-node · Keel not installed")).toBeTruthy();

    await user.click(
      screen.getByRole("button", {
        name: "Fix sign-in for claude-default on remote-node",
      }),
    );
    expect(value.plan).toHaveBeenCalledWith("account.refresh_token", {
      host: "remote-node",
      provider: "claude",
    });

    await user.click(
      screen.getByRole("button", { name: "Deploy Keel (remote-node)" }),
    );
    expect(value.plan).toHaveBeenCalledWith("fleet.deploy_self_release", {
      host: "remote-node",
    });

    await user.click(
      screen.getAllByRole("button", { name: "Configure schedules" })[0],
    );
    expect(value.openSetupHub).toHaveBeenCalledWith("schedules");
  });

  it("deduplicates worktree pills on Projects cards and filters scratch worktrees", async () => {
    const user = userEvent.setup();
    mountView(
      <ProjectsView />,
      {
        projects: {
          projects: [
            {
              name: "keel",
              path: "/workspace/keel",
              kind: "member_repo",
              health_score: 90,
              delivery: {
                branch: "main",
                worktree_count: 2,
                stack: ["rust", "2 worktrees"],
              },
              stage_0: { broken_doc_links: 0 },
              hub_audit: { missing_sections: [] },
            },
            {
              name: "keel-feature",
              path: "/workspace/keel-feature",
              kind: "linked_worktree",
              is_linked_worktree: true,
            },
            {
              name: "wt-tools",
              path: "/workspace/wt-tools",
              kind: "unlinked",
              is_linked_worktree: false,
              health_score: 50,
              delivery: { branch: "main", worktree_count: 1, stack: [] },
              stage_0: { broken_doc_links: 0 },
              hub_audit: { missing_sections: [] },
            },
          ],
        },
      },
      { view: "projects" },
    );

    expect(screen.queryByText("2 worktrees")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Details for keel" }));
    expect(screen.getAllByText("2 worktrees")).toHaveLength(1);
    expect(screen.queryByText("keel-feature")).toBeNull();
    expect(
      screen.getByRole("button", { name: "Details for wt-tools" }),
    ).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Create catalog entry for keel" }),
    ).toBeTruthy();
    expect(screen.queryByText(/keel catalog init/)).toBeNull();
  });

  it("displays Deploy Keel for keel_installed=false fallback hosts and renders redacted unavailable errors", async () => {
    const user = userEvent.setup();
    const { value } = mountView(
      <MatrixView />,
      {
        inspect: {
          estimated_reclaimable_bytes: 1024,
          hosts: [
            {
              id: "fallback-node",
              findings: { dev_cache: 1 },
              finding_groups: {
                dev_cache: {
                  count: 1,
                  estimated_reclaimable_bytes: 1024,
                  sample_paths: ["/tmp/cache"],
                },
              },
              error_count: 0,
              estimated_reclaimable_bytes: 1024,
              keel_installed: false,
              source: "ssh_python_fallback",
            },
            {
              id: "offline-node",
              unavailable: true,
              unavailable_reason: "ssh_unreachable",
              error: "ssh connect to [REDACTED] timed out",
            },
          ],
        },
      },
      { view: "machines" },
    );

    expect(screen.getByText("fallback-node · Keel not installed")).toBeTruthy();
    expect(screen.getByText("offline-node · SSH unreachable")).toBeTruthy();
    expect(
      screen.getByText(/ssh connect to \[REDACTED\] timed out/),
    ).toBeTruthy();

    await user.click(
      screen.getByRole("button", { name: "Deploy Keel (fallback-node)" }),
    );
    expect(value.plan).toHaveBeenCalledWith("fleet.deploy_self_release", {
      host: "fallback-node",
    });
  });

  it("shows valid keel catalog init --repo --dry-run and --apply commands in Catalog guide", async () => {
    const user = userEvent.setup();
    const open = vi.fn();
    const { value } = mountView(
      <ProjectsView />,
      {
        projects: {
          projects: [
            {
              name: "my app",
              path: "/workspace/my app",
              kind: "unlinked",
              health_score: 60,
              delivery: { branch: "main", worktree_count: 1, stack: [] },
              stage_0: { broken_doc_links: 0 },
              hub_audit: { missing_sections: [] },
            },
          ],
        },
      },
      { view: "projects", open },
    );

    await user.click(
      screen.getByRole("button", { name: "Create catalog entry for my app" }),
    );
    expect(open).toHaveBeenCalledTimes(1);
    const [, , renderDrawer] = open.mock.calls[0];
    const drawer = within(
      render(
        <ConsoleProvider value={value as unknown as Console}>
          {renderDrawer(value)}
        </ConsoleProvider>,
      ).container,
    );
    expect(
      drawer.getByText(
        "keel catalog init --repo '/workspace/my app' --dry-run",
      ),
    ).toBeTruthy();
    expect(
      drawer.getByText("keel catalog init --repo '/workspace/my app' --apply"),
    ).toBeTruthy();
    expect(drawer.queryByText(/--path/)).toBeNull();
  });

  it("shows passive Tailscale peer health on Machines drift rows and tolerates its absence", async () => {
    const user = userEvent.setup();
    mountView(
      <MatrixView />,
      {
        toolMatrix: { git: { hosts: {}, drift: false } },
        shell: {
          meta: { config_loaded: true, rung: 3 },
          topology: {},
          schedules: [],
          adapters: [],
          hosts_meta: {
            local: { connection_kind: "local", resources: {} },
            "edge-node": {
              connection_kind: "ssh",
              resources: {},
              tailscale_health: {
                online: true,
                last_seen: null,
                key_expiry: "2026-12-20T00:00:00Z",
                key_expiring_soon: true,
                path_kind: "derp",
              },
            },
            "relay-node": { connection_kind: "ssh", resources: {} },
            "quiet-node": {
              connection_kind: "ssh",
              resources: {},
              tailscale_health: { path_kind: "future_path_kind" },
            },
          },
        },
        // Network receipts are the fallback source for hosts without metadata.
        network: {
          hosts: [
            {
              id: "relay-node",
              tailscale_health: { online: true, path_kind: "peer_relay" },
            },
          ],
        },
      },
      { view: "machines" },
    );
    await user.click(screen.getByRole("button", { name: "Show full grid" }));
    const table = within(
      screen.getByRole("table", { name: "Tool versions by host" }),
    );
    const row = (host: string) =>
      within(table.getByRole("rowheader", { name: new RegExp(host) }));
    const edge = row("edge-node");
    expect(edge.getByText("Key expires <7d").className).toContain("warn");
    expect(edge.getByText("DERP").className).toContain("warn");
    expect(row("relay-node").getByText("Peer Relay")).toBeTruthy();
    for (const quiet of ["local", "quiet-node"])
      expect(row(quiet).queryByLabelText("Tailscale peer health")).toBeNull();
  });
});
