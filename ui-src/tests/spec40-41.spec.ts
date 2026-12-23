import { expect, test } from "@playwright/test";
import { serve } from "./fixtures/wave2-e";

const PROPOSAL_DECISION_ID = "1".repeat(64);
const PROPOSAL_METHOD_ID = "2".repeat(64);
const PROPOSAL_EXTRA_ID = "3".repeat(64);

const LIFECYCLE_WORKERS = [
  {
    id: "studio:101",
    host: "studio",
    pid: 101,
    harness: "claude",
    project: "keel",
    state: "working",
    lifecycle: "starting",
    summary: "Booting worker",
    current_action: "Starting",
  },
  {
    id: "studio:102",
    host: "studio",
    pid: 102,
    harness: "codex",
    project: "keel",
    state: "working",
    lifecycle: "working",
    summary: "Editing tests",
    current_action: "Editing spec40-41",
  },
  {
    id: "builder:103",
    host: "builder",
    pid: 103,
    harness: "agy",
    project: "gateway",
    state: "idle",
    lifecycle: "waiting",
    summary: "Waiting on model response",
    current_action: "Waiting for tool I/O",
  },
  {
    id: "builder:104",
    host: "builder",
    pid: 104,
    harness: "codex",
    project: "keel",
    state: "working",
    lifecycle: "needs_captain",
    summary: "Retry budget exceeded",
    current_action: "Waiting for captain decision",
  },
  {
    id: "builder:105",
    host: "builder",
    pid: 105,
    harness: "kiro",
    project: "gateway",
    state: "idle",
    lifecycle: "recovering",
    summary: "Handback transition",
    current_action: "Recovering",
  },
  {
    id: "studio:106",
    host: "studio",
    pid: 106,
    harness: "claude",
    project: "keel",
    state: "idle",
    lifecycle: "stopping",
    summary: "Draining worker",
    current_action: "Stopping",
  },
  {
    id: "studio:107",
    host: "studio",
    pid: 107,
    harness: "claude",
    project: "keel",
    state: "idle",
    lifecycle: "stopped",
    summary: "Completed task",
    current_action: "Stopped",
  },
  {
    id: "builder:108",
    host: "builder",
    pid: 108,
    harness: "other",
    project: "gateway",
    state: "working",
    lifecycle: "unknown",
    summary: "Incomplete probe",
    current_action: "Probe timed out",
  },
];

test("Spec 40 — all 8 worker lifecycle states, fail-closed unknown, and project tags render and filter cleanly", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await serve(page, {
    "auth/session": {
      interactive: true,
      mode: "local_interactive",
      csrf_token: "test-token",
    },
    workers: {
      total_workers: 8,
      working: 1,
      idle: 7,
      lifecycle_counts: {
        starting: 1,
        working: 1,
        waiting: 1,
        needs_captain: 1,
        recovering: 1,
        stopping: 1,
        stopped: 1,
        unknown: 1,
      },
      workers: LIFECYCLE_WORKERS,
      hosts_unavailable: [],
    },
  });

  await page.goto("/#/workers");
  const workers = page.locator("#workers");
  await expect(workers).toBeVisible();
  await expect(
    workers.getByText("1 needs you · 2 need a look · 3 working · 2 idle"),
  ).toBeVisible();

  const needsRow = workers.getByRole("row", { name: /Retry budget exceeded/ });
  await expect(needsRow.getByText("Needs you")).toBeVisible();
  await expect(needsRow.getByText("keel", { exact: true })).toBeVisible();

  const unknownRow = workers.getByRole("row", { name: /Incomplete probe/ });
  await expect(unknownRow.getByText("Unknown")).toBeVisible();
  await expect(
    unknownRow.locator(".worker-status .square-bad.bad"),
  ).toBeVisible();

  const filterGroup = workers.getByRole("group", {
    name: "Filter workers",
  });
  await filterGroup.getByRole("button", { name: "Needs you · 1" }).click();
  await expect(workers.locator("tbody tr.worker-row")).toHaveCount(1);
  await expect(workers.locator("tbody")).toContainText("Retry budget exceeded");

  await filterGroup.getByRole("button", { name: "All · 8" }).click();
  await expect(workers.locator("tbody tr.worker-row")).toHaveCount(8);
});

test("Spec 40 & 41 — MCP proposal Approve/Dismiss and Method -> Experiments workflows", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const planned: { action_id: string; params: Record<string, unknown> }[] = [];

  await serve(page, {
    "auth/session": {
      interactive: true,
      mode: "local_interactive",
      csrf_token: "test-token",
    },
    decisions: {
      items: [
        {
          id: `mcp_proposal:${PROPOSAL_DECISION_ID}`,
          source: "keel_mcp_proposal",
          severity: "warning",
          category: "merge_infra",
          host: "builder",
          project: "keel",
          title: "Pin retry budget on builder worker pool",
          why: "Traces show 3 retries without new file reads.",
          action_id: "mcp.proposal_decide",
          action_params: {
            proposal_id: PROPOSAL_DECISION_ID,
            approve: true,
          },
        },
      ],
      mcp_proposals: [
        {
          proposal_id: PROPOSAL_DECISION_ID,
          digest: PROPOSAL_DECISION_ID,
          tool: "keel_propose_decision",
          queue: "decisions",
          status: "pending_review",
          auto_applied: false,
          title: "Pin retry budget on builder worker pool",
        },
        {
          proposal_id: PROPOSAL_METHOD_ID,
          digest: PROPOSAL_METHOD_ID,
          tool: "keel_propose_method_update",
          queue: "method_proposals",
          status: "pending_review",
          auto_applied: false,
          kind: "skill_retire",
          target: "test-repair",
          rationale: "Zero pass-rate lift while saving 12 L0 startup lines.",
          suite: "examples/benchmarks/suite.json",
        },
        {
          proposal_id: PROPOSAL_EXTRA_ID,
          digest: PROPOSAL_EXTRA_ID,
          tool: "keel_propose_decision",
          queue: "decisions",
          status: "pending_review",
          auto_applied: false,
          title: "Cap concurrent retries on builder",
        },
      ],
      stale: false,
      account_evidence: "available",
      coordinator_evidence: "available",
      pressure_coverage: [
        { host: "studio", status: "measured" },
        { host: "builder", status: "measured" },
      ],
    },
    method: {
      pak_configured: true,
      core: { lines: 32, bytes: 1480, headings: ["Project context"] },
      instructions: [],
      rules: [],
      hooks: [],
      skills: [],
      playbooks: [],
      packs: [],
      subagents: [],
      harness_profiles: [],
    },
    "method-evidence": {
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
          id: "incomplete",
          title: "Pending scorecard without paths",
          provenance: "ablation",
          sample_n: 5,
          arm_a: { label: "A", planned: 5, accepted: 2, rate: 0.4 },
          arm_b: { label: "B", planned: 5, accepted: 4, rate: 0.8 },
          comparison: "ablation",
          regressions: [],
          can_propose: true,
        },
      ],
      proposals: [],
      mcp_proposals: [
        {
          proposal_id: PROPOSAL_METHOD_ID,
          digest: PROPOSAL_METHOD_ID,
          tool: "keel_propose_method_update",
          queue: "method_proposals",
          status: "pending_review",
          auto_applied: false,
          kind: "skill_retire",
          target: "test-repair",
          rationale: "Zero pass-rate lift while saving 12 L0 startup lines.",
          suite: "examples/benchmarks/suite.json",
        },
        {
          proposal_id: PROPOSAL_EXTRA_ID,
          digest: PROPOSAL_EXTRA_ID,
          tool: "keel_propose_decision",
          queue: "decisions",
          status: "pending_review",
          auto_applied: false,
          title: "Cap concurrent retries on builder",
        },
      ],
      stale: false,
    },
  });

  await page.route("**/api/actions/plan", async (route) => {
    const body = route.request().postDataJSON() as {
      action_id: string;
      params: Record<string, unknown>;
    };
    planned.push(body);
    return route.fulfill({
      json: {
        plan_id: `plan-${planned.length}`,
        action_id: body.action_id,
        tier: body.action_id === "experiment.run" ? "confirm" : "preview",
        confirm_label:
          body.action_id === "experiment.run"
            ? "Run paired experiment"
            : body.action_id === "experiment.propose"
              ? "Propose skill update"
              : "Review MCP proposal",
        summary: `Planned ${body.action_id}`,
        command_preview: `keel ${body.action_id}`,
        blast_radius: "Bounded preview",
        affected_paths: [],
        expires_utc: "2026-12-17T12:05:00Z",
        requires_confirm: true,
        preview:
          body.action_id === "experiment.run"
            ? {
                kind: body.params.kind,
                path: body.params.path,
                plan_sha256: "abcdef1234567890",
                attempts: 6,
                max_microdollars: 6000,
              }
            : {
                approve: body.params.approve,
                auto_applied: false,
                proposal: {
                  target: "test-repair",
                  rationale: "Zero pass-rate lift while saving 12 L0 lines.",
                },
              },
      },
    });
  });

  await page.route("**/api/actions/confirm", async (route) =>
    route.fulfill({
      json: {
        receipt_id: "rcpt-1",
        plan_id: "plan-1",
        action_id: planned.at(-1)?.action_id ?? "mcp.proposal_decide",
        status: "succeeded",
        summary: "Recorded decision without auto-applying",
        output_preview: '{"status":"approved","auto_applied":false}',
        created_utc: "2026-12-17T12:00:00Z",
      },
    }),
  );

  // Overview Needs you count includes unlisted mcp_proposals (1 item + 2 extra = 3 waiting)
  await page.goto("/#/overview");
  const overview = page.locator("#overview");
  await expect(overview.getByText("Needs you · 3")).toBeVisible();
  await expect(
    overview.getByRole("button", { name: /Needs you/ }),
  ).toContainText("3 waiting");

  // Decisions queue: Approve and Dismiss MCP proposals
  await page.goto("/#/decisions");
  const decisions = page.locator("#decisions");
  await expect(
    decisions.getByText("Pin retry budget on builder worker pool"),
  ).toBeVisible();
  await decisions.getByRole("button", { name: "Approve" }).first().click();
  const drawer = page.locator("#drawer");
  await expect(drawer).toContainText("Approve (zero auto-apply)");
  await drawer.getByRole("button", { name: "Approve proposal" }).click();
  await expect(drawer).toContainText("Result");
  await drawer.getByRole("button", { name: "Close" }).click();

  // Method -> Experiments & Proposals
  await page.goto("/#/method");
  const method = page.locator("#method");
  await expect(
    method.getByText(/Pass delta: \+20 pts \(ON vs OFF\)/),
  ).toBeVisible();
  await expect(method.getByText(/Retry delta: −1\.0/)).toBeVisible();
  await expect(method.getByText("L0 saved: 12 lines")).toBeVisible();

  // Only the complete scorecard renders Propose retirement / Keep (1 each, not 2)
  await expect(
    method.getByRole("button", { name: "Propose retirement" }),
  ).toHaveCount(1);
  await expect(method.getByRole("button", { name: "Keep" })).toHaveCount(1);

  await expect(method.getByLabel("Experiment path")).toHaveValue(
    "docs/experiment-case.json",
  );
  await method.getByRole("button", { name: "Run experiment" }).click();
  await expect(drawer).toContainText("Experiment schedule");
  await drawer.getByRole("button", { name: "Cancel" }).click();

  await method.getByRole("button", { name: "Propose retirement" }).click();
  await expect(drawer).toContainText("Propose retirement");
  await drawer.getByRole("button", { name: "Cancel" }).click();

  await method.getByRole("button", { name: "Keep" }).click();
  await expect(drawer).toContainText("Propose keep");
  await drawer.getByRole("button", { name: "Cancel" }).click();

  await method.getByRole("button", { name: "Dismiss" }).first().click();
  await expect(drawer).toContainText("Dismiss proposal");

  expect(planned.map((entry) => entry.action_id)).toEqual([
    "mcp.proposal_decide",
    "experiment.run",
    "experiment.propose",
    "experiment.propose",
    "mcp.proposal_decide",
  ]);
  expect(planned[2]?.params).toMatchObject({
    decision: "retire",
    kind: "case",
    target_path: "docs/experiment-case.json",
    results_path: "~/.keel/experiments/checks-score.json",
  });
});
