// Spec 45 / ADR-0046 acceptance criteria tests (AC-3 through AC-10).
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import { TopBar } from "../components/Strip";
import {
  isMultiHostFleet,
  isPartialTelemetryCoverage,
  L0_BUDGET_BYTES,
  L0_BUDGET_LINES,
  provenanceBadge,
  resolveSkillCoverageStatus,
  type Evidence,
} from "../console/model";
import {
  classifyResource,
  ConsoleProvider,
  type Console,
} from "../console/store";
import { makeConsoleFixture } from "./consoleTestFixture";
import { MethodView } from "./Method";
import {
  ExperimentsSheet,
  ProposalsHousekeepSheet,
  RetroLedgerSheet,
} from "./MethodEvidence";
import { MethodHealth } from "./MethodHealth";
import { sessionCoverage } from "./MethodMemory";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
  Object.assign(SVGElement.prototype, { getTotalLength: () => 0 });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});
afterAll(() => vi.unstubAllGlobals());

function mount(
  node: ReactElement,
  evidence: Partial<Evidence> = {},
  context: Partial<Omit<Console, "e">> = {},
) {
  const value = makeConsoleFixture({
    evidence,
    context,
    evidenceDefaults: {
      session: { interactive: true, mode: "local_interactive" },
    },
  });
  return {
    value,
    ...render(<ConsoleProvider value={value}>{node}</ConsoleProvider>),
  };
}

function consoleWithResourceState(
  method: Record<string, unknown>,
  mates: Record<string, unknown>,
): Console {
  return makeConsoleFixture({
    hubOpeners: false,
    evidence: {
      resourceState: { method, mates },
    } as unknown as Partial<Evidence>,
  });
}

const ac10MethodEvidence = {
  experiments: [
    {
      id: "exp-1",
      title: "Exp 1",
      arm_a: { label: "Off", planned: 2, accepted: 1, rate: 0.5 },
      arm_b: { label: "On", planned: 2, accepted: 2, rate: 1 },
      can_propose: true,
      suite_path: "suite.json",
      results_path: "results.json",
    },
  ],
  mcp_proposals: [
    {
      proposal_id: "1".repeat(64),
      status: "pending_review",
      title: "Pending MCP",
    },
  ],
};

const multiHostShell = {
  hosts_meta: {
    hostA: { connection_kind: "local" },
    hostB: { connection_kind: "ssh" },
  },
  topology: { tracing: { engine: "local", primary_host: "hostA" } },
};

const singleHostShell = {
  hosts_meta: {
    hostA: { connection_kind: "local" },
  },
  topology: {},
};

describe("Spec 45 AC-3: scope labelling", () => {
  it("renders Local host pills on local-only sheets in multi-host fleets and omits them on single-host", () => {
    expect(isMultiHostFleet(multiHostShell)).toBe(true);
    expect(isMultiHostFleet(singleHostShell)).toBe(false);

    mount(<MethodView />, {
      shell: multiHostShell,
      method: {
        skills: [],
        instructions: [],
        hooks: [],
        telemetry_coverage: {
          hosts_sampled: 1,
          hosts_total: 2,
          hosts_missing: ["hostB"],
          stale_hosts: [],
          incomplete_hosts: [],
          is_partial: true,
          summary:
            "1/2 hosts sampled (missing: hostB); 4 sessions scanned (partial)",
        },
      },
      mates: {
        hosts: [
          {
            host: "hostA",
            role: "lead",
            reachable: true,
            checkout_present: true,
            agents_md_bytes: 2048,
            agents_md_lines: 40,
            oversized_agents_md: false,
            bloated_sessions: [],
          },
          {
            host: "hostB",
            role: "helper",
            reachable: false,
            checkout_present: false,
            agents_md_bytes: 0,
            agents_md_lines: 0,
            oversized_agents_md: false,
            bloated_sessions: [],
          },
        ],
        recommendations: [],
      },
    });

    const retroCard = screen.getByRole("article", {
      name: "Retro ratchet & eval ledger",
    });
    expect(within(retroCard).getByText("Local host")).toBeTruthy();

    const expCard = screen.getByRole("article", { name: "Experiments" });
    expect(within(expCard).getByText("Local host")).toBeTruthy();

    const propCard = screen.getByRole("article", {
      name: "Proposals & Housekeep",
    });
    expect(within(propCard).getByText("Local host")).toBeTruthy();

    const fanCard = screen.getByRole("article", {
      name: "Rule projection fan",
    });
    expect(within(fanCard).getByText("Local host")).toBeTruthy();

    const conveyorCard = screen.getByRole("article", {
      name: "Hook gate conveyor",
    });
    expect(within(conveyorCard).getByText("Local host")).toBeTruthy();

    expect(screen.getAllByText(/1\/2 hosts sampled/).length).toBeGreaterThan(0);

    cleanup();
    mount(<MethodView />, {
      shell: singleHostShell,
      method: { skills: [], instructions: [], hooks: [] },
    });
    expect(screen.queryByText("Local host")).toBeNull();
  });
});

describe("Spec 45 AC-4: missing, stale, and unreachable host honesty", () => {
  it("treats absent, stale, or incomplete telemetry_coverage as partial and avoids Unused", () => {
    expect(isPartialTelemetryCoverage(null)).toBe(true);
    expect(isPartialTelemetryCoverage(undefined)).toBe(true);
    expect(isPartialTelemetryCoverage({})).toBe(true);
    expect(
      isPartialTelemetryCoverage({
        is_partial: false,
        stale_hosts: ["hostB"],
      }),
    ).toBe(true);
    expect(
      isPartialTelemetryCoverage({
        is_partial: false,
        incomplete_hosts: ["hostB"],
      }),
    ).toBe(true);
    expect(
      isPartialTelemetryCoverage({
        is_partial: false,
        hosts_sampled: 1,
        hosts_total: 2,
      }),
    ).toBe(true);
    expect(
      isPartialTelemetryCoverage({
        is_partial: false,
        hosts_sampled: 2,
        hosts_total: 2,
        hosts_missing: [],
        stale_hosts: [],
        incomplete_hosts: [],
      }),
    ).toBe(false);

    expect(
      resolveSkillCoverageStatus(
        { health_status: "dormant", invocations_total: 0 },
        true,
      ),
    ).toBe("not_seen_in_sample");
    expect(
      resolveSkillCoverageStatus(
        {
          health_status: "dormant",
          invocations_total: 0,
          coverage_status: "unused",
        },
        true,
      ),
    ).toBe("not_seen_in_sample");
    expect(
      resolveSkillCoverageStatus(
        { health_status: "dormant", invocations_total: 0 },
        false,
      ),
    ).toBe("unused");
  });

  it("hides zeroed AGENTS.md gauge and false-clean session text on unreachable coordinators", () => {
    mount(
      <MethodView />,
      {
        shell: multiHostShell,
        method: {
          skills: [
            {
              name: "quiet-skill",
              health_status: "dormant",
              invocations_7d: 0,
              invocations_30d: 0,
              invocations_total: 0,
              friction_count: 0,
            },
          ],
          instructions: [],
          hooks: [],
          // Absent telemetry_coverage must be treated as partial.
        },
        mates: {
          hosts: [
            {
              host: "hostB",
              role: "helper",
              reachable: false,
              checkout_present: false,
              agents_md_bytes: 0,
              agents_md_lines: 0,
              oversized_agents_md: false,
              bloated_sessions: [],
            },
          ],
          recommendations: [],
        },
      },
      { pane: "mates" },
    );

    expect(screen.getByText("Unreachable")).toBeTruthy();
    expect(screen.queryByText(/0 KiB \/ 12 KiB/)).toBeNull();
    expect(screen.queryByText("No session over 1 MiB.")).toBeNull();
    expect(screen.getByText("Not probed — host unreachable")).toBeTruthy();

    cleanup();
    mount(
      <MethodView />,
      {
        shell: multiHostShell,
        method: {
          skills: [
            {
              name: "quiet-skill",
              health_status: "dormant",
              invocations_7d: 0,
              invocations_30d: 0,
              invocations_total: 0,
              friction_count: 0,
            },
          ],
          instructions: [],
          hooks: [],
        },
        mates: {
          hosts: [
            {
              host: "hostB",
              role: "helper",
              reachable: false,
              checkout_present: false,
              agents_md_bytes: 0,
              agents_md_lines: 0,
              oversized_agents_md: false,
              bloated_sessions: [],
            },
          ],
          recommendations: [],
        },
      },
      { pane: "memory" },
    );

    const l1Section = screen.getByRole("region", { name: /L1 Skills/i });
    expect(
      within(l1Section).getByText("Coverage unknown · partial sample"),
    ).toBeTruthy();
    expect(screen.queryByText("No session is over 1 MiB.")).toBeNull();
    expect(
      screen.getByText(/Not probed — host unreachable \(hostB\)/),
    ).toBeTruthy();

    cleanup();
    mount(<MethodView />, {
      shell: multiHostShell,
      method: {
        skills: [
          {
            name: "quiet-skill",
            health_status: "dormant",
            invocations_7d: 0,
            invocations_30d: 0,
            invocations_total: 0,
            friction_count: 0,
          },
        ],
        instructions: [],
        hooks: [],
      },
    });
    const skillCard = screen.getByRole("article", { name: "Skill heatmap" });
    expect(within(skillCard).getByText("Not seen in sample")).toBeTruthy();
    expect(within(skillCard).queryByText("Unused")).toBeNull();
  });
});

describe("Spec 45 AC-5: demo, synthetic, and fixture provenance honesty", () => {
  it("shows Demo · Simulated data in TopBar when shell.meta.demo is true", () => {
    mount(
      <TopBar
        busy={false}
        railOpen={false}
        onToggleRail={vi.fn()}
        onThemeMode={vi.fn()}
      />,
      { shell: { meta: { demo: true } } },
    );
    expect(screen.getByText("Demo · Simulated data")).toBeTruthy();
    expect(screen.queryByText("Live")).toBeNull();
  });

  it("qualifies provenance badges in demo mode and preserves synthetic/operator badges", () => {
    expect(provenanceBadge("ablation", true)).toEqual({
      label: "Demo · Simulated (ablation)",
      tone: "warn",
    });
    expect(provenanceBadge("demo_simulated", false)).toEqual({
      label: "Demo · Simulated",
      tone: "warn",
    });
    expect(provenanceBadge("synthetic", false)).toEqual({
      label: "Synthetic fixture",
      tone: "warn",
    });
    expect(provenanceBadge("operator_supplied", false)).toEqual({
      label: "operator supplied",
      tone: "good",
    });

    mount(
      <ExperimentsSheet
        evidence={{
          provenance: "demo_simulated",
          experiments: [
            {
              id: "exp-demo",
              title: "Simulated check",
              provenance: "ablation",
              arm_a: { label: "Off", planned: 2, accepted: 1, rate: 0.5 },
              arm_b: { label: "On", planned: 2, accepted: 2, rate: 1 },
            },
          ],
        }}
      />,
      { shell: { meta: { demo: true } } },
    );
    expect(screen.getByText("Demo · Simulated (ablation)")).toBeTruthy();
    expect(screen.getByText("Demo · Simulated")).toBeTruthy();
  });
});

describe("Spec 45 AC-6: non-silent error states", () => {
  it("surfaces mcp_proposals_error instead of Nothing to review", () => {
    mount(
      <ProposalsHousekeepSheet
        evidence={{ mcp_proposals_error: "MCP queue unreadable" }}
        housekeep={null}
      />,
    );
    expect(screen.getByText("MCP proposal queue unavailable")).toBeTruthy();
    expect(screen.getByText("MCP queue unreadable")).toBeTruthy();
    expect(screen.queryByText(/Nothing to review/)).toBeNull();
  });

  it("distinguishes /api/retro 404 unconfigured from 5xx errors", () => {
    expect(
      classifyResource(
        true,
        {
          loading: false,
          error: "Request failed (404)",
          errorStatus: 404,
          data: {},
        },
        null,
        true,
      ).status,
    ).toBe("unconfigured");
    expect(
      classifyResource(
        true,
        {
          loading: false,
          error: "Request failed (500)",
          errorStatus: 500,
          data: {},
        },
        null,
        true,
      ).status,
    ).toBe("error");

    const { rerender } = render(
      <RetroLedgerSheet
        retro={null}
        state={{ status: "error", httpStatus: 500, error: "HTTP 500" }}
      />,
    );
    expect(
      screen.getAllByText("Retro ledger unavailable").length,
    ).toBeGreaterThan(0);
    expect(screen.getByText("HTTP 500")).toBeTruthy();

    rerender(
      <RetroLedgerSheet
        retro={null}
        state={{ status: "unconfigured", httpStatus: 404 }}
      />,
    );
    expect(
      screen.getByText(/This server does not report a retro ledger yet/),
    ).toBeTruthy();
  });

  it("distinguishes loading, error, and unconfigured for /api/method and /api/coordinators", () => {
    const { rerender } = render(
      <ConsoleProvider
        value={consoleWithResourceState(
          { status: "error", error: "method boom" },
          { status: "error", error: "mates boom" },
        )}
      >
        <MethodView />
      </ConsoleProvider>,
    );
    expect(screen.getByText("method boom")).toBeTruthy();
    expect(screen.getByText("mates boom")).toBeTruthy();

    rerender(
      <ConsoleProvider
        value={consoleWithResourceState(
          { status: "unconfigured" },
          { status: "unconfigured" },
        )}
      >
        <MethodView />
      </ConsoleProvider>,
    );
    expect(screen.getByText("Method kit not configured.")).toBeTruthy();
    expect(
      screen.getAllByText("Coordinator probe not configured.").length,
    ).toBeGreaterThan(0);
  });

  it("renders MethodHealth unavailable state cleanly on error", () => {
    render(
      <MethodHealth
        slo={null}
        state={{ status: "error", error: "SLO offline" }}
        multiHost
      />,
    );
    expect(
      screen.getByRole("button", { name: "Health · Unavailable" }),
    ).toBeTruthy();
  });
});

describe("Spec 45 AC-8: unified L0 budget", () => {
  it("standardizes on 100 lines and 12 KiB across constants and coordinator cards", () => {
    expect(L0_BUDGET_LINES).toBe(100);
    expect(L0_BUDGET_BYTES).toBe(12_288);

    mount(
      <MethodView />,
      {
        mates: {
          hosts: [
            {
              host: "hostA",
              role: "lead",
              reachable: true,
              checkout_present: true,
              agents_md_bytes: 12_288,
              agents_md_lines: 101,
              oversized_agents_md: true,
              bloated_sessions: [],
            },
          ],
          recommendations: [],
        },
      },
      { pane: "mates" },
    );
    expect(screen.getByText(/101 \/ 100 ln/)).toBeTruthy();
    expect(screen.getByText("Over 12 KiB or 100 line budget.")).toBeTruthy();
  });
});

describe("Spec 45 AC-9: open-set L2 harnesses", () => {
  it("renders every harness key reported by sessions.by_harness", () => {
    const coverage = sessionCoverage({
      by_harness: {
        claude: { count: 3, newest_utc: "2026-12-20T00:00:00Z" },
        kiro: { count: 2, newest_utc: "2026-12-19T00:00:00Z" },
        cursor: { count: 4, newest_utc: "2026-12-18T00:00:00Z" },
        "custom-agent": { count: 1, newest_utc: "2026-12-17T00:00:00Z" },
      },
    });
    expect(coverage.map((c) => c.name)).toEqual([
      "claude",
      "cursor",
      "custom-agent",
      "kiro",
    ]);

    mount(
      <MethodView />,
      {
        method: { skills: [], instructions: [], hooks: [] },
        sessions: {
          total_sessions: 10,
          recent: [],
          by_harness: {
            claude: { count: 3 },
            kiro: { count: 2 },
            cursor: { count: 4 },
            "custom-agent": { count: 1 },
          },
        },
      },
      { pane: "memory" },
    );
    expect(screen.getByText("Kiro")).toBeTruthy();
    expect(screen.getByText("Cursor")).toBeTruthy();
    expect(screen.getByText("custom-agent")).toBeTruthy();
  });
});

describe("Spec 45 AC-10: triage strip, Method Pack entry, urgent badge, and action gating", () => {
  it("renders triage strip, Edit Method Pack, urgent badge, and gates mutating actions", async () => {
    const user = userEvent.setup();
    const { value } = mount(<MethodView />, {
      shell: multiHostShell,
      session: { interactive: true },
      actions: [],
      method: {
        pak_configured: true,
        skills: [],
        instructions: [],
        hooks: [],
      },
      mates: {
        hosts: [],
        recommendations: [
          { severity: "urgent", host: "hostA", kind: "k", title: "t" },
        ],
      },
      methodEvidence: ac10MethodEvidence,
    });

    const summary = screen.getByLabelText("Method summary");
    expect(within(summary).getByText("1 pending proposal")).toBeTruthy();
    expect(within(summary).getByText("1 urgent")).toBeTruthy();

    const methodViews = screen.getByRole("group", { name: "Method views" });
    const coordTab = within(methodViews).getByRole("button", {
      name: /Coordinator/,
    });
    expect(within(coordTab).getByText("1")).toBeTruthy();

    await user.click(screen.getByRole("button", { name: "Edit Method Pack" }));
    expect(value.openSetupHub).toHaveBeenCalledWith("method");

    // Gate mutating controls when absent from advertised /api/actions catalog.
    cleanup();
    mount(<MethodView />, {
      shell: multiHostShell,
      session: { interactive: true },
      actions: [{ action_id: "security.scan" }],
      method: { pak_configured: true, skills: [], instructions: [], hooks: [] },
      methodEvidence: ac10MethodEvidence,
    });

    expect(
      (
        screen.getByRole("button", {
          name: "Send test trace",
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(true);
    expect(
      (
        screen.getByRole("button", {
          name: "Verify Component Pins",
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(true);
    expect(
      (
        screen.getByRole("button", {
          name: "Run experiment",
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(true);
    expect(
      (
        screen.getByRole("button", {
          name: "Propose retirement",
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(true);
    expect(
      (
        screen.getByRole("button", {
          name: "Export eval dataset",
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(true);
    expect(
      (screen.getByRole("button", { name: "Approve" }) as HTMLButtonElement)
        .disabled,
    ).toBe(true);

    // Gate mutating controls when session is non-interactive.
    cleanup();
    mount(
      <MethodView />,
      {
        shell: multiHostShell,
        session: { interactive: false },
        method: {
          pak_configured: true,
          skills: [],
          instructions: [],
          hooks: [],
        },
      },
      { pane: "memory" },
    );
    expect(
      (
        screen.getByRole("button", {
          name: "Run Retro analysis",
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(true);
  });
});
