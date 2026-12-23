import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import * as api from "../api";
import {
  PlanPreviewDetails,
  actionConfirmLabel,
  actionTier,
  openPlan,
} from "../console/inspectors";
import { ConsoleProvider, type Console } from "../console/store";
import {
  LIFECYCLE_LABELS,
  LIFECYCLE_STATES,
  workerLifecycle,
  workerState,
} from "../model";
import { DecisionsView } from "./Decisions";
import { ExperimentsSheet, ProposalsSheet } from "./MethodEvidence";
import { OverviewView } from "./Overview";
import { WorkersView } from "./Workers";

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
  return {
    view: "workers",
    factory: "",
    pane: "skills",
    open: vi.fn(),
    close: vi.fn(),
    show: vi.fn(),
    showPane: vi.fn(),
    plan: vi.fn(),
    pin: vi.fn(),
    unpin: vi.fn(),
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
    ...overrides,
    e: {
      shell: { meta: { config_loaded: true }, hosts_meta: {} },
      status: { hosts: [] },
      governor: { state: "GREEN", allow_background_spawns: true, reasons: [] },
      control: { paused: false, block_new: false, revoke_l3: false },
      decisions: { items: [] },
      workers: { workers: [] },
      factories: [],
      loops: [],
      session: { interactive: true, mode: "local_interactive" },
      ...eOverrides,
    },
  } as unknown as Console;
}

describe("Spec 40 — Worker Lifecycle Enum, Fail-Closed Unknown & Project Tags", () => {
  it("maps all 8 LifecycleState values, fails closed on unknown/unrecognized, and preserves legacy rows", () => {
    const expected: Record<(typeof LIFECYCLE_STATES)[number], string> = {
      starting: "Starting",
      working: "Working",
      waiting: "Waiting",
      needs_captain: "Needs you",
      recovering: "Recovering",
      stopping: "Stopping",
      stopped: "Stopped",
      unknown: "Unknown",
    };

    for (const lc of LIFECYCLE_STATES) {
      const worker = {
        host: "mac-mini",
        pid: 100,
        harness: "codex",
        state: "working",
        lifecycle: lc,
      };
      expect(workerLifecycle(worker)).toBe(lc);
      expect(workerState(worker)).toBe(expected[lc]);
      expect(LIFECYCLE_LABELS[lc]).toBe(expected[lc]);
    }

    // Fail-closed on unrecognized or empty lifecycle even if legacy state/action looks active.
    for (const bad of ["mystery", "", "ACTIVE"]) {
      const worker = {
        host: "mac-mini",
        pid: 101,
        harness: "codex",
        state: "working",
        current_action: "Thinking",
        lifecycle: bad,
      };
      expect(workerLifecycle(worker)).toBe("unknown");
      expect(workerState(worker)).toBe("Unknown");
    }

    // Legacy rows without lifecycle keep backward compatibility.
    expect(
      workerState({ host: "a", pid: 1, harness: "codex", state: "working" }),
    ).toBe("Working");
    expect(
      workerState({ host: "a", pid: 2, harness: "codex", state: "idle" }),
    ).toBe("Idle");
  });

  it("renders all 8 lifecycle pills, project tags, and filters in WorkersView", async () => {
    const user = userEvent.setup();
    const workers = LIFECYCLE_STATES.map((lc, index) => ({
      host: index % 2 === 0 ? "macbook-pro" : "linux-box",
      pid: 1000 + index,
      harness: "codex",
      state: lc === "working" ? "working" : "idle",
      lifecycle: lc,
      project: lc === "needs_captain" ? "keel" : "gateway",
      summary: `Task ${lc}`,
    }));
    const lifecycle_counts = Object.fromEntries(
      LIFECYCLE_STATES.map((lc) => [lc, 1]),
    );
    const c = makeConsole(
      { view: "workers" },
      { workers: { workers, lifecycle_counts, hosts_unavailable: [] } },
    );

    render(
      <ConsoleProvider value={c}>
        <WorkersView host="" onHost={() => {}} />
      </ConsoleProvider>,
    );

    expect(
      screen.getByText("1 needs you · 2 need a look · 3 working · 2 idle"),
    ).toBeTruthy();

    // Waiting vs Needs you distinction and fail-closed Unknown pill tone.
    const needsRow = screen.getByRole("row", { name: /Task needs_captain/ });
    expect(within(needsRow).getByText("Needs you").className).toContain("warn");
    expect(within(needsRow).getByText("keel")).toBeTruthy();

    const waitingRow = screen.getByRole("row", { name: /Task waiting/ });
    const waitingPill = within(waitingRow).getByText("Waiting");
    expect(waitingPill.className).not.toContain("good");
    expect(waitingPill.getAttribute("title")).toContain("tool, model");

    const unknownRow = screen.getByRole("row", { name: /Task unknown/ });
    const unknownPill = within(unknownRow).getByText("Unknown");
    expect(unknownPill.className).toContain("bad");
    expect(
      unknownRow.querySelector(".worker-status .state-glyph.square-bad.bad"),
    ).toBeTruthy();

    const filterGroup = screen.getByRole("group", {
      name: "Filter workers",
    });
    await user.click(
      within(filterGroup).getByRole("button", { name: "Needs you · 1" }),
    );
    expect(document.querySelectorAll(".worker-row")).toHaveLength(1);
    expect(
      screen.getByRole("row", { name: /Task needs_captain/ }),
    ).toBeTruthy();
  });

  it("fails closed on unknown workers in OverviewView and distinguishes needs_captain", () => {
    const c = makeConsole(
      { view: "overview" },
      {
        shell: {
          meta: { config_loaded: true },
          hosts_meta: {
            alpha: {
              connection_kind: "local",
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
          hosts: [
            {
              id: "alpha",
              data: {
                metrics: {
                  ram_used_bytes: 8 * 1024 ** 3,
                  ram_total_bytes: 32 * 1024 ** 3,
                  swap_used_bytes: 0,
                  free_disk_bytes: 100 * 1024 ** 3,
                  active_memory_pressure: false,
                },
              },
            },
          ],
        },
        workers: {
          workers: [
            {
              host: "alpha",
              pid: 51,
              harness: "claude",
              state: "working",
              lifecycle: "unknown",
            },
          ],
          lifecycle_counts: { unknown: 1 },
        },
      },
    );
    render(
      <ConsoleProvider value={c}>
        <OverviewView />
      </ConsoleProvider>,
    );
    const workersCell = screen.getByRole("button", { name: /Workers/ });
    expect(within(workersCell).getByText("Unknown").className).toContain("bad");
    expect(within(workersCell).getByText(/1 unknown/)).toBeTruthy();
    expect(within(workersCell).queryByText(/working/)).toBeNull();
  });

  it("includes extra pending mcp_proposals in OverviewView Needs you count", () => {
    const decisionId = "a".repeat(64);
    const extraOne = "b".repeat(64);
    const extraTwo = "c".repeat(64);
    const c = makeConsole(
      { view: "overview" },
      {
        decisions: {
          items: [
            {
              id: `mcp_proposal:${decisionId}`,
              source: "keel_mcp_proposal",
              severity: "warning",
              category: "merge_infra",
              host: "alpha",
              title: "Approve retry cap",
              why: "Repeated retries",
              action_id: "mcp.proposal_decide",
              action_params: { proposal_id: decisionId, approve: true },
            },
          ],
          mcp_proposals: [
            {
              proposal_id: decisionId,
              queue: "decisions",
              status: "pending_review",
              title: "Approve retry cap",
            },
            {
              proposal_id: extraOne,
              queue: "method_proposals",
              status: "pending_review",
              kind: "skill_retire",
              target: "unused-skill",
            },
            {
              proposal_id: extraTwo,
              queue: "decisions",
              status: "pending",
              title: "Confirm worker cap",
            },
          ],
          stale: false,
        },
      },
    );
    render(
      <ConsoleProvider value={c}>
        <OverviewView />
      </ConsoleProvider>,
    );
    const needsCard = screen.getByRole("button", { name: /Needs you/ });
    expect(within(needsCard).getByText(/3 waiting/)).toBeTruthy();
    expect(screen.getByText(/Needs you · 3/)).toBeTruthy();
  });
});

describe("Spec 40 — Pending MCP Proposals Queue in Decisions & Method", () => {
  const decisionProposalId = "1".repeat(64);
  const methodProposalId = "2".repeat(64);

  it("renders Approve and Dismiss buttons in DecisionsView for both keel_mcp_proposal and mcp_proposals", async () => {
    const user = userEvent.setup();
    const c = makeConsole(
      { view: "decisions" },
      {
        accounts: { profiles: [] },
        mates: { hosts: [] },
        decisions: {
          items: [
            {
              id: `mcp_proposal:${decisionProposalId}`,
              source: "keel_mcp_proposal",
              severity: "warning",
              category: "merge_infra",
              host: "linux-box",
              project: "keel",
              title: "Pin retry budget on linux-box worker pool",
              why: "Recent traces show 3 retries without new file reads.",
              action_id: "mcp.proposal_decide",
              action_params: { proposal_id: decisionProposalId, approve: true },
            },
          ],
          mcp_proposals: [
            {
              proposal_id: decisionProposalId,
              tool: "keel_propose_decision",
              queue: "decisions",
              status: "pending_review",
              auto_applied: false,
              title: "Pin retry budget on linux-box worker pool",
            },
            {
              proposal_id: methodProposalId,
              tool: "keel_propose_method_update",
              queue: "method_proposals",
              status: "pending_review",
              auto_applied: false,
              kind: "skill_retire",
              target: "test-repair",
              rationale:
                "Zero pass-rate lift while saving 12 L0 startup lines.",
            },
          ],
          account_evidence: "available",
          coordinator_evidence: "available",
          pressure_coverage: [{ host: "linux-box", status: "measured" }],
        },
      },
    );

    render(
      <ConsoleProvider value={c}>
        <DecisionsView />
      </ConsoleProvider>,
    );

    expect(
      screen.getByText("Pin retry budget on linux-box worker pool"),
    ).toBeTruthy();
    expect(screen.getByText("Pending MCP proposals")).toBeTruthy();
    expect(screen.getByText(/test-repair/)).toBeTruthy();

    // P2-2: Approve and Dismiss are option rows; Approve is recommended and
    // the single primary action runs the chosen option.
    const approveRows = screen.getAllByRole("radio", { name: /^Approve/ });
    const dismissRows = screen.getAllByRole("radio", { name: /^Dismiss/ });
    expect(approveRows).toHaveLength(2);
    expect(dismissRows).toHaveLength(2);
    expect(approveRows[0].getAttribute("aria-checked")).toBe("true");

    const approveBtns = screen.getAllByRole("button", { name: "Approve" });
    expect(approveBtns).toHaveLength(2);
    await user.click(approveBtns[0]);
    expect(c.plan).toHaveBeenNthCalledWith(1, "mcp.proposal_decide", {
      proposal_id: decisionProposalId,
      approve: true,
    });
    await user.click(dismissRows[1]);
    await user.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(c.plan).toHaveBeenNthCalledWith(2, "mcp.proposal_decide", {
      proposal_id: methodProposalId,
      approve: false,
    });
  });

  it("renders mcp_proposals in Method ProposalsSheet and classifies Spec 39 tiers cleanly", async () => {
    const user = userEvent.setup();
    expect(actionTier("mcp.proposal_decide")).toBe("preview");
    expect(actionTier("experiment.propose")).toBe("preview");
    expect(actionTier("experiment.run")).toBe("confirm");
    expect(actionConfirmLabel("mcp.proposal_decide", { approve: true })).toBe(
      "Approve proposal",
    );
    expect(actionConfirmLabel("mcp.proposal_decide", { approve: false })).toBe(
      "Dismiss proposal",
    );

    const c = makeConsole({ view: "method" });
    render(
      <ConsoleProvider value={c}>
        <ProposalsSheet
          evidence={{
            proposals: [],
            mcp_proposals: [
              {
                proposal_id: methodProposalId,
                digest: methodProposalId,
                tool: "keel_propose_method_update",
                queue: "method_proposals",
                status: "pending_review",
                auto_applied: false,
                kind: "skill_retire",
                target: "test-repair",
                rationale: "Saves 12 L0 startup lines with zero regression.",
                suite: "examples/benchmarks/suite.json",
              },
            ],
          }}
          housekeep={null}
        />
      </ConsoleProvider>,
    );

    expect(screen.getByText("MCP · Method")).toBeTruthy();
    expect(screen.getByText(/Saves 12 L0 startup lines/)).toBeTruthy();

    await user.click(screen.getByRole("button", { name: "Approve" }));
    expect(c.plan).toHaveBeenCalledWith("mcp.proposal_decide", {
      proposal_id: methodProposalId,
      approve: true,
    });

    await user.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(c.plan).toHaveBeenCalledWith("mcp.proposal_decide", {
      proposal_id: methodProposalId,
      approve: false,
    });
  });
});

describe("Spec 41 — Method -> Experiments Interactive Runner & Proposals", () => {
  it("switches default paths across experiment/benchmark modes, infers kind, and passes exact suite_path/results_path", async () => {
    const user = userEvent.setup();
    const c = makeConsole({ view: "method" });

    render(
      <ConsoleProvider value={c}>
        <ExperimentsSheet
          evidence={{
            experiments: [
              {
                id: "checks",
                title: "Focused checks before retries",
                provenance: "ablation",
                sample_n: 20,
                arm_a: {
                  label: "Without test-repair",
                  planned: 20,
                  accepted: 14,
                  rate: 0.7,
                  median_ms: 9200,
                  median_retries: 2.0,
                },
                arm_b: {
                  label: "With test-repair",
                  planned: 20,
                  accepted: 18,
                  rate: 0.9,
                  median_ms: 6400,
                  median_retries: 1.0,
                },
                comparison: "ablation",
                regressions: [],
                l0_lines_saved: 12,
                pass_rate_delta: 0.2,
                retry_delta: -1.0,
                suite_path: "docs/experiment-case.json",
                results_path: "~/.keel/experiments/checks-score.json",
                can_propose: true,
              },
              {
                id: "bench",
                title: "Suite comparison",
                provenance: "benchmark",
                sample_n: 10,
                arm_a: { label: "A", planned: 10, accepted: 5, rate: 0.5 },
                arm_b: { label: "B", planned: 10, accepted: 8, rate: 0.8 },
                comparison: "improved",
                regressions: [],
                suite_path: "examples/benchmarks/suite.json",
                results_path: "~/.keel/experiments/suite-score.json",
                can_propose: true,
              },
            ],
          }}
        />
      </ConsoleProvider>,
    );

    expect(screen.getByText(/Pass delta: \+20 pts \(ON vs OFF\)/)).toBeTruthy();
    expect(screen.getByText(/Retry delta: −1\.0/)).toBeTruthy();
    expect(screen.getByText(/Retries: A 2 vs B 1/)).toBeTruthy();
    expect(screen.getByText("L0 saved: 12 lines")).toBeTruthy();
    expect(screen.getByText("Startup L0 saved: 12")).toBeTruthy();

    // Default path switches cleanly when toggling Mode while unmodified
    const modeSelect = screen.getByLabelText("Experiment kind");
    const pathInput = screen.getByLabelText("Experiment path");
    expect((pathInput as HTMLInputElement).value).toBe(
      "docs/experiment-case.json",
    );
    await user.selectOptions(modeSelect, "benchmark");
    expect((pathInput as HTMLInputElement).value).toBe(
      "examples/benchmarks/suite.json",
    );
    await user.selectOptions(modeSelect, "experiment");
    expect((pathInput as HTMLInputElement).value).toBe(
      "docs/experiment-case.json",
    );

    // Run experiment (confirm tier)
    await user.clear(pathInput);
    await user.type(pathInput, "docs/custom-case.json");
    await user.click(screen.getByRole("button", { name: "Run experiment" }));
    expect(c.plan).toHaveBeenNthCalledWith(1, "experiment.run", {
      kind: "experiment",
      path: "docs/custom-case.json",
    });

    // Propose retirement on ablation card -> kind: "case", exact paths
    const proposeRetireBtns = screen.getAllByRole("button", {
      name: "Propose retirement",
    });
    const keepBtns = screen.getAllByRole("button", { name: "Keep" });

    await user.click(proposeRetireBtns[0]);
    expect(c.plan).toHaveBeenNthCalledWith(2, "experiment.propose", {
      decision: "retire",
      component_id: "test-repair",
      kind: "case",
      target_path: "docs/experiment-case.json",
      results_path: "~/.keel/experiments/checks-score.json",
      l0_lines_saved: 12,
    });

    // Keep on suite card (comparison !== "ablation") -> kind: "suite"
    await user.click(keepBtns[1]);
    expect(c.plan).toHaveBeenNthCalledWith(3, "experiment.propose", {
      decision: "keep",
      component_id: "B",
      kind: "suite",
      target_path: "examples/benchmarks/suite.json",
      results_path: "~/.keel/experiments/suite-score.json",
      l0_lines_saved: 0,
    });
  });

  it("hides Propose retirement and Keep when can_propose, suite_path, or results_path is missing", () => {
    const c = makeConsole({ view: "method" });
    render(
      <ConsoleProvider value={c}>
        <ExperimentsSheet
          evidence={{
            experiments: [
              {
                id: "missing-paths",
                title: "Incomplete scorecard",
                sample_n: 5,
                arm_a: { label: "A", planned: 5, accepted: 3, rate: 0.6 },
                arm_b: { label: "B", planned: 5, accepted: 4, rate: 0.8 },
                can_propose: true,
              },
              {
                id: "not-proposable",
                title: "Dry run only",
                sample_n: 5,
                arm_a: { label: "A", planned: 5, accepted: 3, rate: 0.6 },
                arm_b: { label: "B", planned: 5, accepted: 4, rate: 0.8 },
                suite_path: "docs/experiment-case.json",
                results_path: "~/.keel/experiments/score.json",
                can_propose: false,
              },
            ],
          }}
        />
      </ConsoleProvider>,
    );

    expect(
      screen.queryByRole("button", { name: "Propose retirement" }),
    ).toBeNull();
    expect(screen.queryByRole("button", { name: "Keep" })).toBeNull();
  });

  it("opens Spec 39 preview sheet for mcp.proposal_decide without auto-applying", async () => {
    vi.spyOn(api, "postJson").mockResolvedValue({
      plan_id: "plan-mcp-1",
      action_id: "mcp.proposal_decide",
      tier: "preview",
      confirm_label: "Review MCP proposal",
      summary: "Approve MCP proposal 222222222222",
      command_preview: "# approve MCP proposal without auto-applying",
      blast_radius: "Transitions status without auto-applying changes",
      affected_paths: ["~/.keel/mcp-proposals/2222.json"],
      expires_utc: "2026-12-17T12:05:00Z",
      requires_confirm: true,
      preview: {
        approve: true,
        auto_applied: false,
        proposal: {
          tool: "keel_propose_method_update",
          queue: "method_proposals",
          target: "test-repair",
          rationale: "Saves 12 L0 lines",
        },
      },
    });
    const c = makeConsole();
    openPlan(c, "mcp.proposal_decide", {
      proposal_id: "2".repeat(64),
      approve: true,
    });
    const renderBody = vi.mocked(c.open).mock.calls[0][2];
    render(<ConsoleProvider value={c}>{renderBody(c)}</ConsoleProvider>);

    expect(await screen.findByText("Proposal summary")).toBeTruthy();
    expect(screen.getByText("Approve (zero auto-apply)")).toBeTruthy();
    expect(screen.getByText("test-repair")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Approve proposal" }),
    ).toBeTruthy();

    // Also verifies PlanPreviewDetails for experiment.run schedule.
    render(
      <PlanPreviewDetails
        preview={{
          kind: "experiment",
          path: "docs/experiment-case.json",
          plan_sha256: "abcdef1234567890",
          attempts: 6,
          max_microdollars: 6000,
        }}
      />,
    );
    expect(screen.getByText("Experiment schedule")).toBeTruthy();
    expect(screen.getByText("6000 µ$")).toBeTruthy();
  });
});
