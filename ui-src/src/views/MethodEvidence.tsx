import { useState } from "react";
import { BrandMark } from "../components/BrandMark";
import { ChipGroup } from "../components/ChipGroup";
import { DomainIcon } from "../components/icons";
import {
  Banner,
  Command,
  InfoTip,
  Pill,
  Tags,
  Values,
} from "../components/kit";
import { RunAction } from "../components/RunAction";
import { actionGateState, advertisedActions } from "../console/actions";
import {
  isMultiHostFleet,
  pendingMcpProposals,
  provenanceBadge,
  type Api,
  type ResourceState,
} from "../console/model";
import { useConsole, useOptionalConsole, type Console } from "../console/store";
import { MIB, plural, words } from "../format";
import type { Row } from "../model";
import { harnessName } from "../vocab";

const RISK_META: Record<string, [string, string]> = {
  safe: ["Safe", "good"],
  review: ["Review", "warn"],
  manual: ["Manual", "bad"],
};

const STATUS_META: Record<string, [string, string]> = {
  pending: ["Pending", "warn"],
  approved: ["Approved", ""],
  applied: ["Applied", "good"],
  rolled_back: ["Rolled back", ""],
  rejected: ["Rejected", "bad"],
};

const FILTER_STATES = [
  ["all", "All"],
  ["pending", "Pending"],
  ["approved", "Approved"],
  ["applied", "Applied"],
  ["rolled_back", "Rolled back"],
] as const;

function formatBytes(bytes: number | undefined): string {
  if (typeof bytes !== "number" || !Number.isFinite(bytes)) return "—";
  if (bytes >= 1024 * 1024) return `${(bytes / MIB).toFixed(1)} MiB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KiB`;
  return `${bytes} B`;
}

function formatMs(ms: number | null | undefined): string {
  if (typeof ms !== "number" || !Number.isFinite(ms)) return "—";
  return ms >= 1000 ? `${(ms / 1000).toFixed(2)}s` : `${Math.round(ms)}ms`;
}

function clipArm(raw: string): string {
  return raw.length > 26 ? `${raw.slice(0, 25)}…` : raw;
}

function ArmComparisonSvg({ exp }: { exp: Api }) {
  const a = exp.arm_a ?? {};
  const b = exp.arm_b ?? {};
  const hasRateA = typeof a.rate === "number";
  const hasRateB = typeof b.rate === "number";
  // Arm rates follow the 0–1 fraction contract (`experiment_runner.rs`,
  // `ui.rs`, `demo_seed.rs`), so they are always multiplied by 100.
  const rateA = hasRateA ? Math.max(0, Math.min(1, a.rate)) : 0;
  const rateB = hasRateB ? Math.max(0, Math.min(1, b.rate)) : 0;
  const pctA = Math.round(rateA * 100);
  const pctB = Math.round(rateB * 100);
  const labelA = clipArm(String(a.label ?? "Arm A"));
  const labelB = clipArm(String(b.label ?? "Arm B"));
  const statA =
    a.planned != null
      ? `${a.accepted ?? 0}/${a.planned} (${pctA}%)`
      : hasRateA
        ? `${pctA}%`
        : "n/a";
  const statB =
    b.planned != null
      ? `${b.accepted ?? 0}/${b.planned} (${pctB}%)`
      : hasRateB
        ? `${pctB}%`
        : "n/a";
  const barMax = 216;
  const wA = rateA > 0 ? Math.max(6, Math.round(barMax * rateA)) : 3;
  const wB = rateB > 0 ? Math.max(6, Math.round(barMax * rateB)) : 3;

  return (
    <svg
      className="exp-svg"
      viewBox="0 0 360 76"
      role="img"
      aria-label={`Paired comparison: Arm A ${labelA} ${statA} vs Arm B ${labelB} ${statB}`}
    >
      <text x="0" y="13" className="exp-svg-label">
        Arm A · {labelA}
      </text>
      <rect
        x="0"
        y="19"
        width={barMax}
        height="10"
        rx="4"
        className="exp-track"
      />
      <rect x="0" y="19" width={wA} height="10" rx="4" className="exp-fill-a" />
      <text x="228" y="28" className="exp-svg-stat">
        {statA}
      </text>

      <text x="0" y="49" className="exp-svg-label">
        Arm B · {labelB}
      </text>
      <rect
        x="0"
        y="55"
        width={barMax}
        height="10"
        rx="4"
        className="exp-track"
      />
      <rect x="0" y="55" width={wB} height="10" rx="4" className="exp-fill-b" />
      <text x="228" y="64" className="exp-svg-stat">
        {statB}
      </text>
    </svg>
  );
}

/** Arm B (ON) pass rate against Arm A (OFF), preferring backend pass_rate_delta. */
function RateDelta({ exp }: { exp: Api }) {
  const delta =
    typeof exp.pass_rate_delta === "number" &&
    Number.isFinite(exp.pass_rate_delta)
      ? exp.pass_rate_delta
      : typeof exp.arm_a?.rate === "number" &&
          typeof exp.arm_b?.rate === "number"
        ? exp.arm_b.rate - exp.arm_a.rate
        : null;
  if (delta == null) return null;
  // `pass_rate_delta` and arm rates follow the 0–1 fraction contract
  // (`experiment_runner.rs`, `ui.rs`, `demo_seed.rs`), so multiply by 100.
  const points = Math.round(delta * 100);
  return (
    <span className="exp-delta">
      {points !== 0 && (
        <DomainIcon name={points > 0 ? "up" : "down"} className="inline-icon" />
      )}
      {points === 0
        ? "Pass delta: 0 pts (ON vs OFF)"
        : `Pass delta: ${points > 0 ? "+" : "−"}${Math.abs(points)} pts (ON vs OFF)`}
    </span>
  );
}

function experimentComponentId(exp: Api): string {
  if (
    typeof exp.component_id === "string" &&
    /^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$/.test(exp.component_id)
  ) {
    return exp.component_id;
  }
  const label = String(exp.arm_b?.label ?? "");
  const stripped = label.replace(/^With\s+/i, "").trim();
  const candidate = stripped || String(exp.id ?? "component");
  const sanitized = candidate
    .replace(/[^A-Za-z0-9_.-]+/g, "-")
    .replace(/^[^A-Za-z0-9]+/, "")
    .slice(0, 64);
  return sanitized || "component";
}

/** A command Studio can't run itself, kept out of the way until asked for. */
export const CommandDetails = ({
  label = "Show command",
  text,
}: {
  label?: string;
  text: string;
}) => (
  <details>
    <summary>{label}</summary>
    <Command text={text} />
  </details>
);

const BENCHMARK_PLAN =
  "keel benchmark plan --suite ~/.keel/benchmarks/suite.json --json";
const BENCHMARK_SCORE =
  "keel benchmark score --suite suite.json --results results.json --json";

/** Opens the guide for configuring and running frozen experiments or suites. */
function openBenchmarkGuide(c: Console) {
  c.open("Experiments", "Plan a benchmark", () => (
    <>
      <p>
        Run the same tasks two ways, then compare pass rates, retries, and
        startup lines saved. Start a run directly from Experiments or via the
        CLI.
      </p>
      <ol className="guided-steps">
        <li>
          Configure a frozen case in <code>docs/experiment-case.json</code> or a
          suite in <code>examples/benchmarks/suite.json</code>.
        </li>
        <li>
          Run both arms from the Experiments runner or CLI so scored results
          land in <code>~/.keel/benchmarks/</code> or{" "}
          <code>~/.keel/experiments/</code>.
        </li>
        <li>Check for results here.</li>
      </ol>
      <RunAction
        label="Check for results"
        source="methodEvidence"
        command={BENCHMARK_SCORE}
      />
    </>
  ));
}

/** Two bars, one ahead: what a paired comparison will look like. */
const ComparisonSketch = () => (
  <svg className="method-sketch" viewBox="0 0 220 64" aria-hidden="true">
    <rect className="sketch-card" x="1" y="1" width="218" height="62" rx="10" />
    <rect
      className="sketch-track"
      x="16"
      y="18"
      width="188"
      height="8"
      rx="4"
    />
    <rect className="sketch-fill" x="16" y="18" width="104" height="8" rx="4" />
    <rect
      className="sketch-track"
      x="16"
      y="38"
      width="188"
      height="8"
      rx="4"
    />
    <rect className="sketch-lead" x="16" y="38" width="158" height="8" rx="4" />
  </svg>
);

const DEFAULT_CASE_PATH = "docs/experiment-case.json";
const DEFAULT_SUITE_PATH = "examples/benchmarks/suite.json";

export function ExperimentsSheet({
  evidence,
  actionCatalog,
  multiHost,
}: {
  evidence: Api | null;
  actionCatalog?: Set<string> | null;
  multiHost?: boolean;
}) {
  const c = useConsole();
  const isDemo = c.e.shell?.meta?.demo === true;
  const interactive = c.e.session?.interactive !== false;
  const catalog =
    actionCatalog !== undefined
      ? actionCatalog
      : advertisedActions(c.e.actions);
  const runGate = actionGateState(interactive, catalog, "experiment.run");
  const proposeGate = actionGateState(
    interactive,
    catalog,
    "experiment.propose",
  );
  const showLocalScope = multiHost ?? isMultiHostFleet(c.e.shell);
  const sheetProvenance = provenanceBadge(evidence?.provenance, isDemo);
  const experiments: Api[] = Array.isArray(evidence?.experiments)
    ? evidence.experiments
    : [];
  const [runKind, setRunKind] = useState<"experiment" | "benchmark">(
    "experiment",
  );
  const [runPath, setRunPath] = useState(DEFAULT_CASE_PATH);

  const selectKind = (next: "experiment" | "benchmark") => {
    setRunKind(next);
    if (runPath === DEFAULT_CASE_PATH && next === "benchmark") {
      setRunPath(DEFAULT_SUITE_PATH);
    } else if (runPath === DEFAULT_SUITE_PATH && next === "experiment") {
      setRunPath(DEFAULT_CASE_PATH);
    }
  };

  return (
    <article className="sheet sheet-wide" aria-labelledby="experiments-title">
      <header className="sheet-head">
        <h2 id="experiments-title">
          <DomainIcon name="experiment" size={16} className="inline-icon" />
          Experiments
        </h2>
        {showLocalScope && (
          <Pill
            quiet
            title="Reads experiment receipts from the Studio host only"
          >
            Local host
          </Pill>
        )}
        {sheetProvenance && <Pill quiet>{sheetProvenance.label}</Pill>}
        <p className="hint">
          {experiments.length
            ? `${plural(experiments.length, "paired receipt")} · Arm A vs Arm B`
            : "No results yet"}
        </p>
      </header>
      <div
        className="exp-runner"
        role="group"
        aria-label="Run paired experiment"
      >
        <label className="exp-runner-field">
          <span className="eyebrow">Mode</span>
          <select
            aria-label="Experiment kind"
            value={runKind}
            onChange={(event) =>
              selectKind(
                event.target.value === "benchmark" ? "benchmark" : "experiment",
              )
            }
          >
            <option value="experiment">Paired ablation (case)</option>
            <option value="benchmark">Benchmark suite</option>
          </select>
        </label>
        <label className="exp-runner-field exp-runner-path">
          <span className="eyebrow">Case or suite path</span>
          <input
            type="text"
            aria-label="Experiment path"
            value={runPath}
            onChange={(event) => setRunPath(event.target.value)}
            placeholder={
              runKind === "benchmark" ? DEFAULT_SUITE_PATH : DEFAULT_CASE_PATH
            }
          />
        </label>
        <button
          type="button"
          className="primary"
          disabled={!runPath.trim() || !runGate.allowed}
          title={runGate.reason}
          onClick={() =>
            c.plan("experiment.run", {
              kind: runKind,
              path: runPath.trim(),
            })
          }
        >
          <DomainIcon name="experiment" />
          Run experiment
        </button>
      </div>
      <div className="exp-grid">
        {experiments.map((exp, index) => {
          const regressions: string[] = Array.isArray(exp.regressions)
            ? exp.regressions
            : [];
          const cases: Api[] = Array.isArray(exp.cases) ? exp.cases : [];
          const provenance = provenanceBadge(exp.provenance, isDemo);
          const nValue = exp.sample_n ?? exp.arm_a?.planned ?? null;
          const pilotBadge = [
            exp.pilot_label,
            nValue != null ? `N=${nValue}` : null,
          ]
            .filter(Boolean)
            .join(" · ");
          const retryDelta =
            typeof exp.retry_delta === "number" &&
            Number.isFinite(exp.retry_delta)
              ? exp.retry_delta
              : typeof exp.arm_a?.median_retries === "number" &&
                  typeof exp.arm_b?.median_retries === "number"
                ? exp.arm_b.median_retries - exp.arm_a.median_retries
                : null;
          const l0Saved =
            typeof exp.l0_lines_saved === "number" &&
            Number.isFinite(exp.l0_lines_saved)
              ? exp.l0_lines_saved
              : null;
          const canPropose = Boolean(
            exp.can_propose && exp.suite_path && exp.results_path,
          );
          const componentId = experimentComponentId(exp);
          const proposeKind = exp.comparison === "ablation" ? "case" : "suite";
          const targetPath = exp.suite_path ? String(exp.suite_path) : "";
          const resultsPath = exp.results_path ? String(exp.results_path) : "";
          return (
            <section key={exp.id ?? index} className="exp-card">
              <div className="exp-card-head">
                <div>
                  <h3>{exp.title ?? exp.id ?? "Experiment"}</h3>
                  <span className="hint mono">
                    {exp.receipt_file ?? exp.source_dir ?? "receipt"}
                    {exp.plan_sha256
                      ? ` · plan ${String(exp.plan_sha256).slice(0, 10)}`
                      : ""}
                  </span>
                </div>
                <Tags>
                  {pilotBadge && <Pill quiet>{pilotBadge}</Pill>}
                  {provenance && <Pill quiet>{provenance.label}</Pill>}
                  {exp.comparison && (
                    <Pill quiet>{words(String(exp.comparison))}</Pill>
                  )}
                  {l0Saved != null && (
                    <Pill quiet>L0 saved: {l0Saved} lines</Pill>
                  )}
                </Tags>
              </div>
              <ArmComparisonSvg exp={exp} />
              <div className="exp-meta hint mono">
                <RateDelta exp={exp} />
                <span>
                  Median: A {formatMs(exp.arm_a?.median_ms)} vs B{" "}
                  {formatMs(exp.arm_b?.median_ms)}
                </span>
                {retryDelta != null && (
                  <span>
                    Retry delta:{" "}
                    {retryDelta > 0
                      ? `+${retryDelta.toFixed(1)}`
                      : retryDelta < 0
                        ? `−${Math.abs(retryDelta).toFixed(1)}`
                        : "0.0"}
                  </span>
                )}
                {typeof exp.arm_a?.median_retries === "number" &&
                  typeof exp.arm_b?.median_retries === "number" && (
                    <span>
                      Retries: A {exp.arm_a.median_retries} vs B{" "}
                      {exp.arm_b.median_retries}
                    </span>
                  )}
                {l0Saved != null && <span>Startup L0 saved: {l0Saved}</span>}
                {regressions.length > 0 && (
                  <span className="bad">
                    Regressions: {regressions.join(", ")}
                  </span>
                )}
              </div>
              {cases.length > 0 && (
                <Tags>
                  {cases.slice(0, 6).map((row) => {
                    const reg = regressions.includes(row.id);
                    return (
                      <Pill key={row.id} quiet={!reg} tone={reg ? "bad" : ""}>
                        {row.id}: {row.arm_a_accepted}/{row.arm_a_planned} →{" "}
                        {row.arm_b_accepted}/{row.arm_b_planned}
                      </Pill>
                    );
                  })}
                </Tags>
              )}
              <div className="exp-actions">
                {canPropose && (
                  <Tags>
                    <button
                      type="button"
                      disabled={!proposeGate.allowed}
                      title={proposeGate.reason}
                      onClick={() =>
                        c.plan("experiment.propose", {
                          decision: "retire",
                          component_id: componentId,
                          kind: proposeKind,
                          target_path: targetPath,
                          results_path: resultsPath,
                          l0_lines_saved: l0Saved ?? 0,
                        })
                      }
                    >
                      Propose retirement
                    </button>
                    <button
                      type="button"
                      disabled={!proposeGate.allowed}
                      title={proposeGate.reason}
                      onClick={() =>
                        c.plan("experiment.propose", {
                          decision: "keep",
                          component_id: componentId,
                          kind: proposeKind,
                          target_path: targetPath,
                          results_path: resultsPath,
                          l0_lines_saved: l0Saved ?? 0,
                        })
                      }
                    >
                      <DomainIcon name="check" />
                      Keep
                    </button>
                  </Tags>
                )}
                <RunAction
                  label="Check for new results"
                  source="methodEvidence"
                  command={exp.cli_command ?? BENCHMARK_SCORE}
                />
              </div>
            </section>
          );
        })}
        {!experiments.length && (
          <div className="method-empty">
            <ComparisonSketch />
            <p>
              Compare two ways of working on the same tasks and see which one
              passes more often.
            </p>
            <RunAction
              label="Plan benchmark"
              icon="experiment"
              onOpen={() => openBenchmarkGuide(c)}
              command={BENCHMARK_PLAN}
            />
          </div>
        )}
      </div>
    </article>
  );
}

interface UnifiedProposalItem {
  key: string;
  title: string;
  origin: string;
  riskTier: "safe" | "review" | "manual";
  status: "pending" | "approved" | "applied" | "rolled_back" | "rejected";
  hash: string;
  summary: string;
  affected: string[];
  history: Api[];
  primaryCmd: string;
  secondaryCmd?: string;
  /** The evidence that "Check status" reads again. */
  source: "methodEvidence" | "housekeep";
  /** The guarded cleanup opens a plan instead. */
  reclaim?: boolean;
  /** Pending MCP proposal ID for Spec 40 Approve / Dismiss actions. */
  mcpProposalId?: string;
}

export function ProposalsHousekeepSheet({
  evidence,
  housekeep,
  actionCatalog,
  multiHost,
}: {
  evidence: Api | null;
  housekeep: Api | null;
  actionCatalog?: Set<string> | null;
  multiHost?: boolean;
}) {
  const c = useConsole();
  const [filter, setFilter] = useState<string>("all");
  const isDemo = c.e.shell?.meta?.demo === true;
  const interactive = c.e.session?.interactive !== false;
  const catalog =
    actionCatalog !== undefined
      ? actionCatalog
      : advertisedActions(c.e.actions);
  const decideGate = actionGateState(
    interactive,
    catalog,
    "mcp.proposal_decide",
  );
  const reclaimGate = actionGateState(
    interactive,
    catalog,
    "housekeep.safe_reclaim",
  );
  const showLocalScope = multiHost ?? isMultiHostFleet(c.e.shell);
  const sheetProvenance = provenanceBadge(
    evidence?.provenance ?? housekeep?.provenance,
    isDemo,
  );
  const mcpError =
    typeof evidence?.mcp_proposals_error === "string" &&
    evidence.mcp_proposals_error.trim()
      ? evidence.mcp_proposals_error.trim()
      : null;
  const evidenceState = c.e.resourceState?.methodEvidence;
  const evidenceFailed = evidenceState?.status === "error" && !evidence;
  const rawProposals: Api[] = Array.isArray(evidence?.proposals)
    ? evidence.proposals
    : [];
  const rawMcpProposals: Api[] = pendingMcpProposals(evidence);
  const rawTier2: Api[] = Array.isArray(housekeep?.tier2_proposals)
    ? housekeep.tier2_proposals
    : [];
  const rawCandidates: Api[] = Array.isArray(housekeep?.candidates)
    ? housekeep.candidates
    : [];

  const items: UnifiedProposalItem[] = [
    ...rawMcpProposals.map((p) => {
      const proposalId = String(p.proposal_id ?? "");
      const isMethod = p.tool === "keel_propose_method_update";
      return {
        key: `mcp-${proposalId}`,
        source: "methodEvidence" as const,
        mcpProposalId: proposalId,
        title: String(
          p.title ??
            (p.target
              ? `${words(String(p.kind ?? "method_update"))} · ${p.target}`
              : "MCP proposal"),
        ),
        origin: isMethod ? "MCP · Method" : "MCP · Decisions",
        riskTier: "review" as const,
        status: (p.status === "approved"
          ? "approved"
          : p.status === "dismissed" || p.status === "rejected"
            ? "rejected"
            : "pending") as
          "pending" | "approved" | "applied" | "rolled_back" | "rejected",
        hash: String(p.digest ?? proposalId),
        summary: String(
          p.rationale ??
            p.summary ??
            "Pending MCP proposal awaiting operator approval",
        ),
        affected: [
          p.target,
          p.suite,
          p.project,
          p.host,
          ...(Array.isArray(p.evidence_refs) ? p.evidence_refs : []),
        ]
          .filter(Boolean)
          .map(String)
          .slice(0, 6),
        history: [],
        primaryCmd:
          typeof p.action_hint === "string" && p.action_hint
            ? p.action_hint
            : "",
      };
    }),
    ...rawProposals.map((p, idx) => ({
      key: `prop-${p.id ?? idx}`,
      source: "methodEvidence" as const,
      title: p.case ? `Proposal · ${p.case}` : `Proposal ${idx + 1}`,
      origin: words(String(p.origin ?? "benchmark")),
      riskTier: (["safe", "review", "manual"].includes(p.risk_tier)
        ? p.risk_tier
        : "review") as "safe" | "review" | "manual",
      status: (p.status in STATUS_META ? p.status : "pending") as
        "pending" | "approved" | "applied" | "rolled_back" | "rejected",
      hash: String(p.proposal_hash ?? p.id ?? ""),
      summary: String(p.summary ?? "Bounded configuration proposal"),
      affected: Array.isArray(p.affected_items)
        ? p.affected_items.map(String).slice(0, 4)
        : [],
      history: Array.isArray(p.decision_history) ? p.decision_history : [],
      primaryCmd:
        p.cli_commands?.status ??
        `keel proposals status --store ~/.keel/proposals --config config.json --id ${p.id ?? "id"}`,
      secondaryCmd:
        p.status === "applied" || p.status === "approved"
          ? (p.cli_commands?.rollback ??
            "keel proposals rollback --store ~/.keel/proposals --config config.json --grant grant.json --apply")
          : p.cli_commands?.approve,
    })),
    ...rawTier2.map((t, idx) => ({
      key: `hk-t2-${t.proposal_id ?? idx}`,
      source: "housekeep" as const,
      title: `Housekeep · ${words(String(t.category ?? "tier2"))}`,
      origin: "Housekeep",
      riskTier: "manual" as const,
      status: "pending" as const,
      hash: String(t.prior_state_sha256 ?? t.proposal_id ?? ""),
      summary: `${String(t.summary ?? "Owner approval required")} (${formatBytes(t.estimated_bytes)})`,
      affected: [String(t.proposal_id ?? t.category ?? "state")],
      history: [],
      primaryCmd: "keel housekeep --dry-run --json",
    })),
    ...(rawCandidates.length > 0
      ? [
          {
            key: "hk-tier1-safe",
            source: "housekeep" as const,
            reclaim: true,
            title: "Housekeep · Safe auto-reclaim candidates",
            origin: "Housekeep",
            riskTier: "safe" as const,
            status: (rawCandidates.some((c) => c.reclaimed)
              ? "applied"
              : "pending") as "applied" | "pending",
            hash: "",
            summary: `${plural(rawCandidates.length, "reclaimable target")} (${formatBytes(housekeep?.estimated_reclaimable_bytes)} est.)`,
            affected: rawCandidates
              .slice(0, 4)
              .map((c) => String(c.path ?? c.category)),
            history: [],
            primaryCmd: "keel housekeep --tier safe --apply --json",
          },
        ]
      : []),
  ];

  const shown =
    filter === "all" ? items : items.filter((item) => item.status === filter);

  return (
    <article className="sheet sheet-wide" aria-labelledby="proposals-hk-title">
      <header className="sheet-head">
        <h2 id="proposals-hk-title">
          <DomainIcon name="preview" size={16} className="inline-icon" />
          Proposals &amp; Housekeep
        </h2>
        {showLocalScope && (
          <Pill
            quiet
            title="Reads proposals and housekeeping candidates from the Studio host only"
          >
            Local host
          </Pill>
        )}
        {sheetProvenance && <Pill quiet>{sheetProvenance.label}</Pill>}
        <ChipGroup role="group" aria-label="Filter proposals by state">
          {FILTER_STATES.map(([key, label]) => (
            <button
              key={key}
              type="button"
              aria-pressed={filter === key}
              onClick={() => setFilter(key)}
            >
              {label}
            </button>
          ))}
        </ChipGroup>
        {housekeep && housekeep.status !== "unavailable" ? (
          <span
            className="hint"
            title={`Housekeep ${housekeep.mode ?? "dry_run"} · ${housekeep.coverage ?? "complete"}`}
          >
            {formatBytes(housekeep.estimated_reclaimable_bytes)} can be cleaned
            up
          </span>
        ) : (
          <span className="hint">Cleanup not checked yet</span>
        )}
      </header>
      <div className="ph-list">
        {mcpError && (
          <Banner tone="warn" title="MCP proposal queue unavailable">
            {mcpError}
          </Banner>
        )}
        {evidenceFailed && (
          <Banner tone="warn" title="Method evidence unavailable">
            {evidenceState?.error ||
              "Could not load /api/method-evidence from the Studio host."}
          </Banner>
        )}
        {shown.map((item) => {
          const [riskLabel, riskTone] = RISK_META[item.riskTier];
          const [statusLabel, statusTone] = STATUS_META[item.status];
          return (
            <section key={item.key} className="ph-card">
              <div className="ph-card-head">
                <div>
                  <h3>{item.title}</h3>
                  {item.hash && (
                    <span className="hint mono">
                      hash {item.hash.slice(0, 12)}
                    </span>
                  )}
                </div>
                <Tags>
                  <Pill
                    icon={
                      <DomainIcon
                        name={
                          item.source === "housekeep" ? "cleanup" : "experiment"
                        }
                      />
                    }
                  >
                    {item.origin}
                  </Pill>
                  <Pill tone={riskTone}>{riskLabel}</Pill>
                  <Pill tone={statusTone}>{statusLabel}</Pill>
                </Tags>
              </div>
              <p className="hint">{item.summary}</p>
              {item.affected.length > 0 && (
                <div className="ph-affected">
                  <span className="eyebrow">Affected items</span>
                  <Tags>
                    {item.affected.map((entry) => (
                      <Pill key={entry}>{entry}</Pill>
                    ))}
                  </Tags>
                </div>
              )}
              {item.history.length > 0 && (
                <div className="ph-history hint mono">
                  History:{" "}
                  {item.history
                    .map(
                      (ev) =>
                        `${ev.action}${ev.owner ? ` by ${ev.owner}` : ""}${ev.decision != null ? ` #${ev.decision}` : ""}`,
                    )
                    .join(" → ")}
                </div>
              )}
              {item.mcpProposalId ? (
                <Tags>
                  <button
                    type="button"
                    className="primary"
                    disabled={!decideGate.allowed}
                    title={decideGate.reason}
                    onClick={() =>
                      c.plan("mcp.proposal_decide", {
                        proposal_id: item.mcpProposalId,
                        approve: true,
                      })
                    }
                  >
                    <DomainIcon name="check" />
                    Approve
                  </button>
                  <button
                    type="button"
                    disabled={!decideGate.allowed}
                    title={decideGate.reason}
                    onClick={() =>
                      c.plan("mcp.proposal_decide", {
                        proposal_id: item.mcpProposalId,
                        approve: false,
                      })
                    }
                  >
                    Dismiss
                  </button>
                </Tags>
              ) : item.reclaim ? (
                <RunAction
                  label="Preview cleanup"
                  action="housekeep.safe_reclaim"
                  params={{}}
                  disabled={!reclaimGate.allowed}
                  disabledReason={reclaimGate.reason}
                  command={item.primaryCmd}
                />
              ) : (
                <RunAction
                  label="Check status"
                  source={item.source}
                  command={item.primaryCmd}
                />
              )}
              {item.secondaryCmd && (
                <CommandDetails
                  label={
                    ["applied", "approved"].includes(item.status)
                      ? "Show undo command"
                      : "Show approve command"
                  }
                  text={item.secondaryCmd}
                />
              )}
            </section>
          );
        })}
        {!shown.length && !mcpError && !evidenceFailed && (
          <p className="hint">
            {items.length
              ? "Nothing matches this filter."
              : "Nothing to review. Suggested improvements and cleanups will appear here."}
          </p>
        )}
        {!shown.some((item) => item.reclaim) && (
          <RunAction
            label="Preview cleanup"
            action="housekeep.safe_reclaim"
            params={{}}
            disabled={!reclaimGate.allowed}
            disabledReason={reclaimGate.reason}
            command="keel housekeep --dry-run --json"
          />
        )}
      </div>
    </article>
  );
}

export const ProposalsSheet = ProposalsHousekeepSheet;

const TIER_LABELS: Record<string, string> = {
  code_guard: "Code guard",
  skill_edit: "Skill edit",
};
/** Remediation tier label; unknown tiers pass through as words. */
export const tierLabel = (tier: unknown) =>
  TIER_LABELS[String(tier)] ?? words(String(tier ?? "—"));

const scalar = (value: unknown): value is string | number | boolean =>
  ["string", "number", "boolean"].includes(typeof value);

// Explicit numeric unit contracts verified against Rust/JSON producers (K12):
// - 0–100 percent scale (`*_pct`, `*_percent` — never rescaled):
//   - `ratchet.code_guard_pct`, `ratchet.skill_edit_pct`, `eval.pass_rate_pct`
//     (`keel/src/ratchet.rs:267,616-621`, `keel/src/demo_seed.rs:1400-1402`)
//   - `floor_min_percent` (`keel/src/coordinators.rs:133`)
// - 0–1 fraction scale (`rate`, `*_rate`, `pass_rate_delta` — always ×100):
//   - `arm_a.rate`, `arm_b.rate`, `pass_rate_delta`
//     (`keel/src/experiment_runner.rs:1346,1379`, `keel/src/ui.rs:1077-1189`,
//     `keel/src/demo_seed.rs:744-747,1545-1551`)
//   - `gate_pass_rate`, `skill_coverage_rate` (`keel/src/report.rs:68,225,589`)
//   - SLO `rate`, `policy_compliance` (`keel/src/slo.rs:63,128-144`)

/** Format a value already expressed on a 0–100 percent scale (`*_pct`, `*_percent`). Never rescaled. */
export function formatPercent(value: unknown): string {
  if (typeof value !== "number" || !Number.isFinite(value)) return "—";
  return `${Math.round(value)}%`;
}

/** Format a 0–1 fractional rate (`rate`, `*_rate`, `pass_rate_delta`) as a rounded percentage. Always multiplied by 100. */
export function formatFractionPercent(value: unknown): string {
  if (typeof value !== "number" || !Number.isFinite(value)) return "—";
  return `${Math.round(value * 100)}%`;
}

const count = (value: unknown): number | null =>
  typeof value === "number" && Number.isFinite(value) ? value : null;

export interface RetroLedgerTotals {
  total: number;
  tiers: [string, number][];
  codeGuardPct: number | null;
}

/**
 * Ledger headline from the real `/api/retro` payload. The eval block
 * (`total_cases`, `by_category`) is authoritative; optional ratchet fields
 * (`total_findings`, `tiers`, `code_guard_pct`) are read when a server sends them.
 */
export function retroLedgerTotals(retro: Api | null): RetroLedgerTotals {
  const ratchet: Api = retro?.ratchet ?? {};
  const evalBlock: Api = retro?.eval ?? {};
  const source =
    ratchet.tiers && typeof ratchet.tiers === "object"
      ? ratchet.tiers
      : evalBlock.by_category && typeof evalBlock.by_category === "object"
        ? evalBlock.by_category
        : {};
  const tiers = Object.entries<unknown>(source)
    .map(([tier, value]): [string, number] => [tier, count(value) ?? 0])
    .filter(([, value]) => value > 0);
  const tierSum = tiers.reduce((sum, [, value]) => sum + value, 0);
  const total = Math.max(
    count(ratchet.total_findings) ?? 0,
    count(evalBlock.total_cases) ?? 0,
    tierSum,
  );
  const guard = tiers.find(([tier]) => tier === "code_guard")?.[1] ?? 0;
  // Backend emits `ratchet.code_guard_pct` on a 0–100 scale (`ratchet.rs`,
  // `demo_seed.rs`). Never rescale by magnitude.
  const explicit = count(ratchet.code_guard_pct);
  const codeGuardPct =
    explicit != null ? explicit : total > 0 ? (guard / total) * 100 : null;
  return { total, tiers, codeGuardPct };
}

/**
 * Whether Tracing can open this trace ID. A server that lists
 * `resolvable_trace_ids` is authoritative; otherwise `/api/traces/{id}`
 * resolves both raw trace IDs and retained SHA-256 digests directly.
 */
export function traceResolvable(id: string, resolvable?: unknown): boolean {
  if (Array.isArray(resolvable)) return resolvable.map(String).includes(id);
  return Boolean(id.trim());
}
export const DIGEST_ONLY_HINT =
  "Pinned as a SHA-256 digest. The raw trace ID is not retained, so Tracing cannot open it.";

/** Guarded action label: `retro.dataset` exports frozen eval cases. */
export const DATASET_ACTION_LABEL = "Export eval dataset";
export const DATASET_ACTION_HINT =
  "Exports frozen eval cases from the Retro ledger with a SHA-256 digest. Review the plan before confirming.";

/**
 * Retro ratchet ledger: frozen findings by remediation tier, the eval
 * summary and the most recent pinned findings from `/api/retro`.
 */
export function RetroLedgerSheet({
  retro,
  onPlan,
  onInspect,
  state,
  multiHost,
  actionCatalog,
}: {
  retro: Api | null;
  onPlan?: (actionId: string, params?: Row) => void;
  onInspect?: (traceId: string) => void;
  state?: ResourceState;
  multiHost?: boolean;
  actionCatalog?: Set<string> | null;
}) {
  const c = useOptionalConsole();
  const isDemo = c?.e.shell?.meta?.demo === true;
  const interactive = c?.e.session?.interactive !== false;
  const catalog =
    actionCatalog !== undefined
      ? actionCatalog
      : advertisedActions(c?.e.actions);
  const datasetGate = actionGateState(interactive, catalog, [
    "retro.dataset",
    "backpass.dataset",
  ]);
  const showLocalScope = multiHost ?? isMultiHostFleet(c?.e.shell);
  const resolvedState = state ?? c?.e.resourceState?.retro;
  const provenance = provenanceBadge(retro?.provenance, isDemo);
  const { total, tiers, codeGuardPct } = retroLedgerTotals(retro);
  const evalSummary: [string, unknown][] =
    retro?.eval && typeof retro.eval === "object"
      ? Object.entries(retro.eval).filter(([, v]) => scalar(v))
      : [];
  const recent: Api[] = Array.isArray(retro?.findings_recent)
    ? retro.findings_recent.slice(0, 6)
    : [];
  const statusText = retro
    ? `${plural(total, "finding")} · ${formatPercent(codeGuardPct)} code guard`
    : resolvedState?.status === "loading"
      ? "Loading retro ledger…"
      : resolvedState?.status === "error"
        ? "Retro ledger unavailable"
        : "Retro ledger not reported";
  return (
    <article className="sheet sheet-wide" aria-labelledby="retro-ledger-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <DomainIcon name="eval" size={16} />
          <h2 id="retro-ledger-title">Retro ratchet &amp; eval ledger</h2>
          <InfoTip
            label="Retro ratchet"
            text="Pinned traces become frozen findings. Each one should end as a code guard (test, lint, hook) or a skill edit, and replays as an eval case."
          />
        </span>
        {showLocalScope && (
          <Pill quiet title="Reads findings from the Studio host only">
            Local host
          </Pill>
        )}
        {provenance && <Pill quiet>{provenance.label}</Pill>}
        <span className="hint mono" role="status">
          {statusText}
        </span>
        {onPlan && (
          <button
            type="button"
            disabled={!datasetGate.allowed}
            title={datasetGate.reason ?? DATASET_ACTION_HINT}
            onClick={() => onPlan("retro.dataset")}
          >
            <DomainIcon name="eval" />
            {DATASET_ACTION_LABEL}
          </button>
        )}
      </header>
      <div className="retro-ledger">
        {onPlan && <p className="hint">{DATASET_ACTION_HINT}</p>}
        {retro ? (
          <>
            <Tags>
              {tiers.map(([tier, value]) => (
                <Pill quiet key={tier}>
                  {tierLabel(tier)} · {String(value)}
                </Pill>
              ))}
            </Tags>
            {evalSummary.length > 0 && (
              <Values
                className="stat-strip"
                rows={evalSummary.map(([key, value]) => [
                  words(key),
                  key.endsWith("_pct") || key.endsWith("_percent")
                    ? formatPercent(value)
                    : key.endsWith("rate") && typeof value === "number"
                      ? formatFractionPercent(value)
                      : String(value),
                ])}
              />
            )}
            {recent.length > 0 ? (
              <table className="retro-findings">
                <thead>
                  <tr>
                    <th scope="col">Finding</th>
                    <th scope="col">Reason</th>
                    <th scope="col">Harness</th>
                    <th scope="col">Tier</th>
                  </tr>
                </thead>
                <tbody>
                  {recent.map((row, index) => (
                    <tr key={String(row.id ?? index)}>
                      <td className="mono">
                        {row.trace_id &&
                        onInspect &&
                        traceResolvable(
                          String(row.trace_id),
                          retro?.resolvable_trace_ids,
                        ) ? (
                          <button
                            type="button"
                            className="link"
                            onClick={() => onInspect(String(row.trace_id))}
                          >
                            {String(row.id ?? row.trace_id).slice(0, 12)}
                          </button>
                        ) : (
                          String(row.id ?? "—").slice(0, 12)
                        )}
                      </td>
                      <td>{words(String(row.reason ?? "—"))}</td>
                      <td>
                        {row.harness ? (
                          <>
                            <BrandMark
                              id={String(row.harness)}
                              size={14}
                              className="inline-icon"
                            />
                            {harnessName(String(row.harness))}
                          </>
                        ) : (
                          "—"
                        )}
                      </td>
                      <td>{tierLabel(row.suggested_remediation_tier)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <p className="hint">
                No findings pinned yet. Pin a trace from Tracing.
              </p>
            )}
          </>
        ) : resolvedState?.status === "loading" ? (
          <p className="hint" role="status">
            Loading retro ledger…
          </p>
        ) : resolvedState?.status === "error" ? (
          <Banner tone="warn" title="Retro ledger unavailable">
            {resolvedState.error ||
              "Could not load /api/retro from the Studio host."}
          </Banner>
        ) : (
          <p className="hint">
            This server does not report a retro ledger yet. Pin a trace from
            Tracing to start one.
          </p>
        )}
      </div>
    </article>
  );
}
