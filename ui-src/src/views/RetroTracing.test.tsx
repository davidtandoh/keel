// Specs 32 & 33: trace analytics, Pin to Eval, skill attribution, retro
// ledger, and the three-mode tracing backend picker.
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement, ReactNode } from "react";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import * as api from "../api";
import { SetupHubModal } from "../components/SetupHubModal";
import type { Evidence } from "../console/model";
import { ConsoleProvider, type Console } from "../console/store";
import { makeConsoleFixture } from "./consoleTestFixture";
import {
  authGuidance,
  FlowsView,
  loopTitle,
  pinReason,
  traceKpis,
} from "./Flows";
import { retroLedgerTotals } from "./MethodEvidence";
import { MethodView } from "./Method";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
  // jsdom draws no SVG geometry. Zero is what a hidden path reports.
  Object.assign(SVGElement.prototype, { getTotalLength: () => 0 });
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
  const value = makeConsoleFixture({ view: "flows", evidence, context });
  return {
    value,
    ...render(<ConsoleProvider value={value}>{view}</ConsoleProvider>),
  };
}

const traceRows = [
  {
    trace_id: "t-1",
    summary_title: "fix build",
    duration_ms: 1000,
    harness: "claude",
    project: "demo",
    arize_loop_warning: true,
  },
  { trace_id: "t-2", summary_title: "add docs", duration_ms: 3000 },
  { trace_id: "t-3", summary_title: "refactor", duration_ms: 2000 },
  { trace_id: "t-4", summary_title: "lint", duration_ms: 500 },
];

describe("trace analytics", () => {
  it("explains why canary delivery is unconfirmed", () => {
    mountView(<FlowsView />, {
      traces: {
        status: "ok",
        traces: [],
        canary: { state: "sent", unconfirmed: true, reason: "auth_required" },
      },
    });
    expect(
      screen.getByText("Canary sent · delivery unconfirmed (auth required)"),
    ).toBeTruthy();
  });

  it.each([
    ["configured", "ok", "Canary configured"],
    ["sent", "unavailable", "Canary sent · delivery unconfirmed"],
    ["observed", "ok", "Canary observed"],
  ])(
    "shows the %s canary independently of trace counts",
    (state, status, label) => {
      mountView(<FlowsView />, {
        traces: {
          status,
          traces: [],
          canary: { state, unconfirmed: state === "sent" },
        },
      });
      expect(screen.getByText(label)).toBeTruthy();
    },
  );

  it("renders the server analytics strip with source, loop rate and p50/p95", () => {
    mountView(<FlowsView />, {
      traces: {
        status: "ok",
        traces: traceRows,
        analytics: {
          source_backend: "keel-hub",
          total_traces: 12,
          loop_count: 3,
          loop_rate: 0.25,
          p50_duration_ms: 1200,
          p95_duration_ms: 4800,
          top_failing_tools: [{ tool: "cargo test", count: 3 }],
        },
      },
    });
    const strip = within(screen.getByLabelText("Trace analytics"));
    expect(strip.getByText("Keel Hub")).toBeTruthy();
    expect(strip.getByText("12")).toBeTruthy();
    expect(strip.getByText("25%")).toBeTruthy();
    expect(strip.getByText("1.2 s / 4.8 s")).toBeTruthy();
    expect(strip.getByText("cargo test")).toBeTruthy();
    // The count is its own element so a long tool name cannot clip it.
    expect(strip.getByText("cargo test").nextElementSibling?.textContent).toBe(
      "· 3",
    );
  });

  it("recomputes analytics from factory-scoped rows, never fleet-wide", () => {
    const scoped = [
      { trace_id: "a", duration_ms: 100 },
      {
        trace_id: "b",
        duration_ms: 300,
        failing_tools: { "npm test": 2 },
      },
    ];
    const fleet = {
      status: "ok",
      traces: scoped,
      analytics: {
        source_backend: "keel-hub",
        total_traces: 40,
        loop_count: 9,
        p50_duration_ms: 9000,
        p95_duration_ms: 9900,
        top_failing_tools: [{ tool: "cargo test", count: 7 }],
      },
    };
    expect(traceKpis(fleet, scoped, true)).toMatchObject({
      source: "keel-hub",
      total: 2,
      loops: 0,
      loopPct: 0,
      p50: 100,
      p95: 300,
      topTool: { tool: "npm test", count: 2 },
    });
    expect(traceKpis(fleet, scoped).total).toBe(40);
  });

  it("falls back to counts and percentiles from rows when analytics is absent", () => {
    const kpis = traceKpis({ status: "ok", traces: traceRows }, traceRows);
    expect(kpis).toMatchObject({
      source: null,
      total: 4,
      loops: 1,
      loopPct: 25,
      p50: 1000,
      p95: 3000,
      topTool: null,
    });
    mountView(<FlowsView />, { traces: { status: "ok", traces: traceRows } });
    const strip = within(screen.getByLabelText("Trace analytics"));
    expect(strip.getAllByText("—").length).toBe(2);
    expect(strip.getByText("1.0 s / 3.0 s")).toBeTruthy();
  });

  it("restricts the MLflow auth command to MLflow", () => {
    const mlflowHint =
      "keel tracing auth init --config <fleet.yaml> --provision --apply";
    expect(authGuidance("mlflow", mlflowHint).command).toBe(mlflowHint);
    for (const backend of ["langfuse", "phoenix", "otlp", "keel-hub"]) {
      const { command, note } = authGuidance(backend, mlflowHint);
      expect(command).not.toContain("auth init");
      expect(note).not.toContain("MLflow");
    }
    expect(authGuidance("langfuse").note).toContain("Langfuse");
  });

  it("shows backend-specific auth guidance for a Phoenix list", () => {
    mountView(<FlowsView />, {
      traces: {
        status: "auth_required",
        source_backend: "phoenix",
        traces: [],
        setup_hint:
          "keel tracing auth init --config <fleet.yaml> --provision --apply",
      },
    });
    expect(screen.queryByText(/keel tracing auth init/)).toBeNull();
    expect(screen.getByText(/Phoenix rejected the reader/)).toBeTruthy();
  });

  it("hides the strip while traces are unconfigured", () => {
    mountView(<FlowsView />, { traces: { status: "unconfigured" } });
    expect(screen.queryByLabelText("Trace analytics")).toBeNull();
  });
});

describe("trace story loop fingerprint and Pin to Eval", () => {
  it("names alternating cycles vs consecutive retries", () => {
    expect(
      loopTitle({
        kind: "alternating_cycle",
        cycle_tools: ["edit", "cargo test"],
        repeated_count: 3,
      }),
    ).toBe("Alternating loop: edit ↔ cargo test (3×)");
    expect(
      loopTitle({
        kind: "consecutive_retry",
        cycle_tools: ["bash"],
        repeated_count: 6,
      }),
    ).toBe("Consecutive retry: bash (6×)");
  });

  it("shows the loop callout and pins the trace as a loop finding", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "getJson").mockResolvedValue({
      status: "ok",
      headline: "Build fixed after a loop",
      steps: [],
      loop_fingerprint: {
        detected: true,
        kind: "alternating_cycle",
        cycle_tools: ["edit", "cargo test"],
        repeated_count: 3,
        detail: "edit → cargo test repeated 3 times",
      },
    });
    const { value } = mountView(<FlowsView />, {
      traces: { status: "ok", traces: traceRows },
    });
    await user.click(screen.getByRole("button", { name: /fix build/ }));
    expect(
      await screen.findByText("Alternating loop: edit ↔ cargo test (3×)"),
    ).toBeTruthy();
    expect(screen.getByText("edit → cargo test repeated 3 times")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Pin to Eval" }));
    expect(value.plan).toHaveBeenCalledWith("retro.pin_trace", {
      trace_id: "t-1",
      reason: "trace_loop",
      harness: "claude",
      project: "demo",
    });
  });

  it("pins a healthy loop-free trace as an operator pin with its skill", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "getJson").mockResolvedValue({
      status: "ok",
      headline: "Docs added",
      skill: "release-notes",
      source_backend: "local",
      steps: [],
    });
    const { value } = mountView(<FlowsView />, {
      traces: { status: "ok", traces: traceRows },
    });
    await user.click(screen.getByRole("button", { name: /add docs/ }));
    await user.click(
      await screen.findByRole("button", { name: "Pin to Eval" }),
    );
    // retro.pin_trace denies unknown fields, so only schema fields are sent.
    expect(value.plan).toHaveBeenCalledWith("retro.pin_trace", {
      trace_id: "t-2",
      reason: "operator_pinned",
      skill: "release-notes",
    });
  });

  it("chooses honest pin reasons", () => {
    expect(pinReason({ arize_loop_warning: true }, {})).toBe("trace_loop");
    expect(pinReason({ steps: [{ kind: "tool", retry_count: 3 }] }, {})).toBe(
      "trace_retried",
    );
    expect(pinReason({ steps: [] }, { state: "ERROR" })).toBe("trace_failed");
    expect(pinReason({ steps: [{ kind: "error", status: "error" }] }, {})).toBe(
      "trace_failed",
    );
    expect(pinReason({ steps: [] }, { state: null })).toBe("operator_pinned");
    expect(pinReason({ steps: [] }, { state: "OK" })).toBe("operator_pinned");
  });

  it("selects the trace named by an Inspect in Tracing jump", async () => {
    const get = vi
      .spyOn(api, "getJson")
      .mockResolvedValue({ status: "ok", headline: "Unlisted", steps: [] });
    mountView(
      <FlowsView />,
      { traces: { status: "ok", traces: traceRows } },
      { traceFocus: { id: "t-9", seq: 1 } },
    );
    expect(await screen.findByText("Unlisted")).toBeTruthy();
    expect(get).toHaveBeenCalledWith("/api/traces/t-9", expect.anything());
  });
});

const methodEvidence: Partial<Evidence> = {
  method: {
    skills: [
      {
        name: "release-notes",
        health_status: "review_needed",
        coverage_status: "review_needed",
        invocations_7d: 2,
        invocations_30d: 9,
        invocations_total: 20,
        friction_count: 4,
      },
    ],
  },
};
// Shape of Rust `retro_overview`: eval totals, ratchet proposals only.
const retro = {
  status: "ok",
  ratchet: { proposals: [], projects_seen: 0, recent_session_count: 3 },
  eval: {
    total_cases: 5,
    verified_fixes: 4,
    open_findings: 1,
    by_category: { code_guard: 3, skill_edit: 2 },
    pass_rate_pct: 80,
  },
  findings_recent: [
    {
      id: "f-1",
      trace_id: "t-1",
      reason: "trace_loop",
      harness: "codex",
      suggested_remediation_tier: "code_guard",
    },
  ],
  skill_attributions: [
    {
      skill: "release-notes",
      status: "review_needed",
      friction_ratio: 2.1,
      top_loop_tools: ["cargo test"],
      attributed_trace_ids: ["t-1"],
      remediation_tier: "skill_edit",
    },
  ],
};

describe("skill attribution and retro ledger", () => {
  it("shows attributed traces in the skill drawer and jumps to Tracing", async () => {
    const user = userEvent.setup();
    const { value } = mountView(
      <MethodView />,
      { ...methodEvidence, retro },
      { view: "method" },
    );
    await user.click(screen.getByRole("button", { name: "release-notes" }));
    const [, , draw] = vi.mocked(value.open).mock.calls.at(-1) as [
      string,
      string,
      (c: Console) => ReactNode,
    ];
    cleanup();
    render(<>{draw(value as unknown as Console)}</>);
    expect(screen.getByText("2.1× cohort")).toBeTruthy();
    expect(screen.getByText("Skill edit")).toBeTruthy();
    expect(screen.getByText("cargo test")).toBeTruthy();
    await user.click(
      screen.getByRole("button", { name: "Inspect t-1 in Tracing" }),
    );
    expect(value.openTrace).toHaveBeenCalledWith("t-1");
  });

  it("renders the retro ratchet ledger and exports the eval dataset", async () => {
    const user = userEvent.setup();
    const { value } = mountView(
      <MethodView />,
      { ...methodEvidence, retro },
      { view: "method" },
    );
    const card = within(
      screen.getByRole("article", { name: "Retro ratchet & eval ledger" }),
    );
    expect(card.getByText("5 findings · 60% code guard")).toBeTruthy();
    expect(card.getByText("Code guard · 3")).toBeTruthy();
    expect(card.getByText("80%")).toBeTruthy();
    expect(card.getByText("trace loop")).toBeTruthy();
    await user.click(card.getByRole("button", { name: "f-1" }));
    expect(value.openTrace).toHaveBeenCalledWith("t-1");
    expect(
      card.getByText(/Exports frozen eval cases from the Retro ledger/),
    ).toBeTruthy();
    await user.click(card.getByRole("button", { name: "Export eval dataset" }));
    expect(value.plan).toHaveBeenCalledWith("retro.dataset");
  });

  it("never reports zero findings when eval has cases", () => {
    expect(
      retroLedgerTotals({
        ratchet: { proposals: [] },
        eval: { total_cases: 1, by_category: { skill_edit: 1 } },
      }),
    ).toEqual({ total: 1, tiers: [["skill_edit", 1]], codeGuardPct: 0 });
    // K12: `ratchet.code_guard_pct` is emitted on a 0–100 scale (`ratchet.rs`,
    // `demo_seed.rs`), never rescaled by magnitude.
    expect(
      retroLedgerTotals({
        ratchet: { total_findings: 4, code_guard_pct: 50 },
        eval: { total_cases: 4 },
      }),
    ).toMatchObject({ total: 4, codeGuardPct: 50 });
    expect(
      retroLedgerTotals({
        ratchet: { total_findings: 100, code_guard_pct: 1 },
        eval: { total_cases: 100 },
      }),
    ).toMatchObject({ total: 100, codeGuardPct: 1 });
    expect(retroLedgerTotals(null)).toMatchObject({
      total: 0,
      codeGuardPct: null,
    });
  });

  it("excludes digests missing from server resolvable_trace_ids", async () => {
    const user = userEvent.setup();
    const digest = "a".repeat(64);
    const { value } = mountView(
      <MethodView />,
      {
        ...methodEvidence,
        retro: {
          ...retro,
          skill_attributions: [
            {
              ...retro.skill_attributions[0],
              attributed_trace_ids: [digest, "t-1"],
              resolvable_trace_ids: ["t-1"],
            },
          ],
        },
      },
      { view: "method" },
    );
    await user.click(screen.getByRole("button", { name: "release-notes" }));
    const [, , draw] = vi.mocked(value.open).mock.calls.at(-1) as [
      string,
      string,
      (c: Console) => ReactNode,
    ];
    cleanup();
    render(<>{draw(value as unknown as Console)}</>);
    expect(
      screen.queryByRole("button", { name: `Inspect ${digest} in Tracing` }),
    ).toBeNull();
    expect(screen.getByText(/digest only/)).toBeTruthy();
    expect(screen.getByText(/raw trace ID is not retained/)).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Inspect t-1 in Tracing" }),
    ).toBeTruthy();
  });

  it("allows Inspect in Tracing for pinned SHA-256 digests when resolvable_trace_ids is omitted", async () => {
    const user = userEvent.setup();
    const digest = "b".repeat(64);
    const { value } = mountView(
      <MethodView />,
      {
        ...methodEvidence,
        retro: {
          ...retro,
          skill_attributions: [
            {
              ...retro.skill_attributions[0],
              attributed_trace_ids: [digest],
            },
          ],
        },
      },
      { view: "method" },
    );
    await user.click(screen.getByRole("button", { name: "release-notes" }));
    const [, , draw] = vi.mocked(value.open).mock.calls.at(-1) as [
      string,
      string,
      (c: Console) => ReactNode,
    ];
    cleanup();
    render(<>{draw(value as unknown as Console)}</>);
    await user.click(
      screen.getByRole("button", { name: `Inspect ${digest} in Tracing` }),
    );
    expect(value.openTrace).toHaveBeenCalledWith(digest);
  });

  it("degrades cleanly when /api/retro is absent", () => {
    mountView(<MethodView />, methodEvidence, { view: "method" });
    expect(
      screen.getByText(/This server does not report a retro ledger yet/),
    ).toBeTruthy();
  });
});

const setupState = {
  config_path: "/tmp/fleet.yaml",
  config_exists: true,
  config_digest: "abc",
  hosts: [
    { id: "local", profile: "laptop", connection_kind: "local" },
    { id: "station", profile: "station", connection_kind: "ssh" },
  ],
  tracing: {
    configured: false,
    export_from: [],
    availability: {
      collectors_on_path: [],
      harness_hints: [],
      default_loopback_endpoint: "http://127.0.0.1:4318",
    },
  },
  schedules: { count: 0, presets_configured: [], items: [] },
  method: { configured: false, skill_roots: [], detected_kits: [] },
};

describe("three-mode tracing backend picker", () => {
  it("falls back to static modes and plans the chosen add-on engine", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "getJson").mockResolvedValue(setupState);
    const post = vi.spyOn(api, "postJson").mockResolvedValue({
      plan_id: "p",
      action_id: "setup.tracing",
      summary: "Configure phoenix",
      command_preview: "keel tracing setup",
      affected_paths: [],
      expires_utc: "2026-12-16T00:00:00Z",
    });
    render(
      <SetupHubModal
        open
        onOpenChange={vi.fn()}
        interactive
        onApplied={vi.fn()}
      />,
    );
    const dialog = within(await screen.findByRole("dialog"));
    for (const mode of ["Local", "Keel Hub", "External add-on"])
      expect(dialog.getByRole("radiogroup", { name: mode })).toBeTruthy();
    expect(
      (dialog.getByRole("radio", { name: "Local" }) as HTMLInputElement)
        .checked,
    ).toBe(true);
    expect(dialog.queryByText(/keel tracing bootstrap/)).toBeNull();
    await user.click(dialog.getByRole("radio", { name: "Phoenix" }));
    expect(dialog.getByText("docker or uv or python3")).toBeTruthy();
    expect(
      dialog.getByText(
        "keel tracing bootstrap --backend phoenix --host local --config /tmp/fleet.yaml --dry-run",
      ),
    ).toBeTruthy();
    await user.click(
      dialog.getByRole("button", { name: "Preview Tracing Plan" }),
    );
    expect(post).toHaveBeenCalledWith(
      "/api/actions/plan",
      expect.objectContaining({
        action_id: "setup.tracing",
        params: expect.objectContaining({ engine: "phoenix" }),
      }),
    );
  });

  it("uses advertised backends, passes unknown ids through and marks prerequisites", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "getJson").mockResolvedValue({
      ...setupState,
      tracing: {
        ...setupState.tracing,
        primary_host: "station",
        engine: "keel-hub",
        available_backends: [
          {
            id: "local",
            tier: "local",
            requires: [],
            missing_prerequisites: [],
            prerequisites_met: true,
          },
          {
            id: "keel-hub",
            tier: "hub",
            requires: [],
            missing_prerequisites: [],
            prerequisites_met: true,
          },
          {
            id: "tempo",
            label: "Tempo",
            tier: "external",
            requires: ["docker", "uv|python3"],
            missing_prerequisites: ["docker"],
            prerequisites_met: false,
          },
        ],
      },
    });
    render(
      <SetupHubModal
        open
        onOpenChange={vi.fn()}
        interactive
        onApplied={vi.fn()}
      />,
    );
    const dialog = within(await screen.findByRole("dialog"));
    expect(
      (dialog.getByRole("radio", { name: "Keel Hub" }) as HTMLInputElement)
        .checked,
    ).toBe(true);
    expect(dialog.getByText("tailnet-only")).toBeTruthy();
    expect(dialog.queryByRole("radio", { name: "Phoenix" })).toBeNull();
    await user.click(dialog.getByRole("radio", { name: "Tempo" }));
    expect(dialog.getByText("docker").className).toContain("warn");
    expect(dialog.getByText("uv or python3").className).toContain("good");
    expect(
      dialog.getByText(
        "keel tracing bootstrap --backend tempo --host station --config /tmp/fleet.yaml --dry-run",
      ),
    ).toBeTruthy();
  });
});

describe("reader-only tracing backends", () => {
  // Rust `tracing::status` for local / keel-hub / langfuse / phoenix.
  for (const engine of ["local", "keel-hub", "langfuse", "phoenix"]) {
    it(`renders Tracing without a collector for ${engine}`, () => {
      mountView(<FlowsView />, {
        shell: { topology: {} },
        tracing: {
          topology: { engine, primary_host: "local", port: 4318 },
          reader_status: "ok",
          healthy: true,
          warnings: [],
        },
        traces: { status: "ok", traces: [], source_backend: engine },
      });
      const label = {
        local: "Local",
        "keel-hub": "Keel Hub",
        langfuse: "Langfuse",
        phoenix: "Phoenix",
      }[engine];
      const conduit = within(
        screen.getByRole("group", { name: "Trace pipeline" }),
      );
      expect(
        conduit.getByRole("button", { name: "Trace reader. Healthy" }),
      ).toBeTruthy();
      expect(conduit.getByText(label!)).toBeTruthy();
      expect(screen.getByText("Working")).toBeTruthy();
    });
  }

  it("reports a degraded reader without crashing", () => {
    mountView(<FlowsView />, {
      shell: { topology: {} },
      tracing: {
        topology: { engine: "langfuse", primary_host: "local" },
        reader_status: "auth_required",
        healthy: false,
        warnings: [],
      },
    });
    expect(
      screen.getByRole("button", { name: "Trace reader. Signed out" }),
    ).toBeTruthy();
    expect(screen.getByText("1 part needs attention")).toBeTruthy();
  });
});

describe("Setup Hub backend switching", () => {
  const configured = {
    ...setupState,
    tracing: {
      ...setupState.tracing,
      configured: true,
      primary_host: "station",
      engine: "mlflow",
      endpoint: "https://traces.example.test",
      experiment_id: "fleet-exp",
      export_from: ["local"],
    },
  };
  const planResponse = {
    plan_id: "p",
    action_id: "setup.tracing",
    summary: "Configure",
    command_preview: "keel tracing setup",
    affected_paths: [],
    expires_utc: "2026-12-16T00:00:00Z",
  };
  const mount = async () => {
    render(
      <SetupHubModal
        open
        onOpenChange={vi.fn()}
        interactive
        onApplied={vi.fn()}
      />,
    );
    return within(await screen.findByRole("dialog"));
  };
  const sentParams = (post: { mock: { calls: unknown[][] } }) =>
    (post.mock.calls.at(-1)?.[1] as { params: Record<string, unknown> }).params;

  it("does not resend an unchanged endpoint that would clobber split routes", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "getJson").mockResolvedValue(configured);
    const post = vi.spyOn(api, "postJson").mockResolvedValue(planResponse);
    const dialog = await mount();
    await user.click(
      dialog.getByRole("button", { name: "Preview Tracing Plan" }),
    );
    const params = sentParams(post);
    expect(params).not.toHaveProperty("endpoint");
    expect(params).toMatchObject({
      engine: "mlflow",
      primary_host: "station",
      experiment_id: "fleet-exp",
    });
  });

  it("clears the previous backend's endpoint and experiment on switch", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "getJson").mockResolvedValue(configured);
    const post = vi.spyOn(api, "postJson").mockResolvedValue(planResponse);
    const dialog = await mount();
    await user.click(dialog.getByRole("radio", { name: "Phoenix" }));
    expect(
      (dialog.getByLabelText(/Endpoint URL/) as HTMLInputElement).value,
    ).toBe("");
    await user.click(
      dialog.getByRole("button", { name: "Preview Tracing Plan" }),
    );
    const params = sentParams(post);
    expect(params.engine).toBe("phoenix");
    expect(params).not.toHaveProperty("endpoint");
    expect(params).not.toHaveProperty("experiment_id");
  });

  it("keeps an endpoint the operator typed for the new backend", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "getJson").mockResolvedValue(configured);
    const post = vi.spyOn(api, "postJson").mockResolvedValue(planResponse);
    const dialog = await mount();
    await user.click(dialog.getByRole("radio", { name: "Phoenix" }));
    await user.type(
      dialog.getByLabelText(/Endpoint URL/),
      "http://127.0.0.1:6006",
    );
    await user.click(
      dialog.getByRole("button", { name: "Preview Tracing Plan" }),
    );
    expect(sentParams(post).endpoint).toBe("http://127.0.0.1:6006");
  });

  it("moves Local to a local host with no exporters", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "getJson").mockResolvedValue(configured);
    const post = vi.spyOn(api, "postJson").mockResolvedValue(planResponse);
    const dialog = await mount();
    await user.click(dialog.getByRole("radio", { name: "Local" }));
    expect(dialog.queryByText("Export from remote hosts")).toBeNull();
    expect(dialog.queryByRole("option", { name: /station/ })).toBeNull();
    await user.click(
      dialog.getByRole("button", { name: "Preview Tracing Plan" }),
    );
    const params = sentParams(post);
    expect(params).toMatchObject({
      engine: "local",
      primary_host: "local",
      export_from: [],
    });
    expect(params).not.toHaveProperty("endpoint");
  });

  it("re-enables Preview after a backend switch during a pending preview", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "getJson").mockResolvedValue(setupState);
    let resolveFirst: () => void = () => {};
    const post = vi
      .spyOn(api, "postJson")
      .mockImplementationOnce(
        () =>
          new Promise<Awaited<ReturnType<typeof api.postJson>>>((resolve) => {
            resolveFirst = () => resolve(planResponse);
          }),
      )
      .mockResolvedValue(planResponse);
    const dialog = await mount();
    const preview = dialog.getByRole("button", {
      name: "Preview Tracing Plan",
    }) as HTMLButtonElement;
    await user.click(preview);
    expect(preview.disabled).toBe(true);
    await user.click(dialog.getByRole("radio", { name: "Phoenix" }));
    expect(preview.disabled).toBe(false);
    // The stale response must neither show a plan nor re-lock the button.
    resolveFirst();
    await Promise.resolve();
    expect(preview.disabled).toBe(false);
    await user.click(preview);
    expect(post).toHaveBeenCalledTimes(2);
    expect(sentParams(post).engine).toBe("phoenix");
  });
});
