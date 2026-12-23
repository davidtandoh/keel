// Spec 53: read-only on-demand context and context efficiency summary.
// Renders `/api/on-demand-context` directly without recomputing values.
import { useState } from "react";
import { onDemandContextPath, useResource } from "../api";
import { InfoTip, Pill } from "./kit";

type Metric = {
  numerator?: number | null;
  denominator?: number | null;
  value?: number | null;
  coverage?: string;
};

type ContextReport = {
  schema?: string;
  trace_id?: string;
  cache_read_share?: Metric;
  prefix_changes?: Metric;
  repeated_reads?: Metric;
  large_outputs?: Metric;
  discovery_turns?: Metric;
  opportunities?: string[];
};

type SummaryReport = {
  trace_id?: string;
  core_budget?: {
    total_lines: number;
    max_lines: number;
    total_bytes: number;
    max_bytes: number;
    estimated_tokens: number;
    passed: boolean;
    volatile_findings: number;
  };
  prefix?: {
    renderer_version?: string;
    prefix_bytes: number;
    variable_bytes: number;
    cacheable_prefix_ratio?: number | null;
    prefix_digest?: string;
    volatile_findings: number;
  };
  retrieval?: {
    answered: number;
    abstained: number;
    denied: number;
    receipt_mode?: string;
  };
  context_report?: ContextReport;
  evaluation?: {
    verdict: string;
    proposal_eligible: boolean;
    tasks_observed: number;
    min_tasks_required: number;
  };
};

type SummaryPayload = {
  schema?: string;
  status?: string;
  retrieval_contract?: string;
  reports?: SummaryReport[];
  limitations?: string[];
};

const EVAL_TONE: Record<string, "good" | "warn" | "bad" | ""> = {
  accepted: "good",
  rejected: "bad",
  cache_contaminated: "bad",
  insufficient_evidence: "warn",
};

const pct = (value?: number | null) =>
  typeof value === "number" ? `${(value * 100).toFixed(1)}%` : "unknown";

const list = <T,>(value: unknown): T[] =>
  Array.isArray(value) ? (value as T[]) : [];

/** Read-only Spec 53 context efficiency panel backed by Spec 56 pinned retrieval. */
export function OnDemandContextPanel({ active = true }: { active?: boolean }) {
  const [revision, setRevision] = useState(0);
  const state = useResource(active ? onDemandContextPath : null, revision);
  const payload = (state.data ?? {}) as SummaryPayload;
  const reports = list<SummaryReport>(payload.reports);
  const latest = reports[0];
  const limitations = list<string>(payload.limitations);

  return (
    <article
      className="sheet odc-panel"
      aria-labelledby="on-demand-context-title"
    >
      <header className="sheet-head">
        <span className="title-with-tip">
          <h2 id="on-demand-context-title">On-demand context efficiency</h2>
          <InfoTip
            label="About on-demand context"
            text="Spec 53 core budget, cacheable prefix ratio, bounded Spec 56-backed retrieval and paired evaluation status."
          />
        </span>
        <div className="odc-meta" role="status" aria-label="Context contract">
          <Pill>Spec 56 · 0o600 receipts</Pill>
          {payload.status === "no_data" && <Pill>No evidence yet</Pill>}
        </div>
        <button
          type="button"
          className="odc-refresh"
          onClick={() => setRevision((n) => n + 1)}
          disabled={state.loading}
        >
          Refresh
        </button>
      </header>
      <div className="odc-body">
        {state.error && (
          <p className="odc-alert" role="alert">
            Could not load /api/on-demand-context: {state.error}
          </p>
        )}
        {!latest ? (
          <p className="hint">
            {state.loading
              ? "Loading on-demand context summary…"
              : "No on-demand context reports found under KEEL_EVIDENCE_DIR."}
          </p>
        ) : (
          <div className="odc-grid">
            {latest.core_budget && (
              <section className="odc-card" aria-label="Core budget">
                <h3>Core budget (L0)</h3>
                <div className="odc-card-value">
                  {latest.core_budget.total_lines}/
                  {latest.core_budget.max_lines} lines ·{" "}
                  {latest.core_budget.total_bytes.toLocaleString()}/
                  {latest.core_budget.max_bytes.toLocaleString()} B
                </div>
                <div className="odc-meta">
                  <Pill tone={latest.core_budget.passed ? "good" : "bad"}>
                    {latest.core_budget.passed ? "Pass" : "Over budget"}
                  </Pill>
                  <span className="hint">
                    {latest.core_budget.estimated_tokens} est. tokens
                  </span>
                </div>
              </section>
            )}
            {latest.prefix && (
              <section className="odc-card" aria-label="Cacheable prefix">
                <h3>Cacheable prefix</h3>
                <div className="odc-card-value">
                  {pct(latest.prefix.cacheable_prefix_ratio)} stable
                </div>
                <div className="hint">
                  {latest.prefix.prefix_bytes} B prefix ·{" "}
                  {latest.prefix.variable_bytes} B variable ·{" "}
                  {latest.prefix.volatile_findings} volatile
                </div>
                {latest.prefix.prefix_digest && (
                  <div className="hint odc-mono">
                    digest {latest.prefix.prefix_digest}
                  </div>
                )}
              </section>
            )}
            {latest.retrieval && (
              <section className="odc-card" aria-label="Bounded retrieval">
                <h3>Bounded lookup</h3>
                <div className="odc-card-value">
                  {latest.retrieval.answered} answered ·{" "}
                  {latest.retrieval.abstained} abstained
                </div>
                <div className="hint">
                  {latest.retrieval.denied} denied · receipt mode{" "}
                  {latest.retrieval.receipt_mode ?? "0o600"}
                </div>
              </section>
            )}
            {latest.context_report && (
              <section className="odc-card" aria-label="Trace report metrics">
                <h3>Context report</h3>
                <div className="odc-card-value">
                  Cache read{" "}
                  {pct(latest.context_report.cache_read_share?.value)}
                </div>
                <div className="hint">
                  Repeated reads:{" "}
                  {latest.context_report.repeated_reads?.numerator ?? "null"} ·
                  Large outputs:{" "}
                  {latest.context_report.large_outputs?.numerator ?? "null"} ·
                  Discovery:{" "}
                  {latest.context_report.discovery_turns?.numerator ?? "null"}
                </div>
              </section>
            )}
            {latest.evaluation && (
              <section className="odc-card" aria-label="Paired evaluation">
                <h3>Paired evaluation</h3>
                <div className="odc-meta">
                  <Pill tone={EVAL_TONE[latest.evaluation.verdict] ?? ""}>
                    {latest.evaluation.verdict}
                  </Pill>
                </div>
                <div className="hint">
                  {latest.evaluation.tasks_observed}/
                  {latest.evaluation.min_tasks_required} tasks · proposal{" "}
                  {latest.evaluation.proposal_eligible ? "eligible" : "blocked"}
                </div>
              </section>
            )}
          </div>
        )}
        {latest?.context_report?.opportunities &&
          latest.context_report.opportunities.length > 0 && (
            <section aria-labelledby="odc-opps-heading">
              <h3 id="odc-opps-heading">Observed opportunities</h3>
              <ul className="odc-list">
                {latest.context_report.opportunities.map((item) => (
                  <li key={item}>{item}</li>
                ))}
              </ul>
            </section>
          )}
        {limitations.length > 0 && (
          <ul className="odc-list" aria-label="Measurement limitations">
            {limitations.map((item) => (
              <li key={item}>{item}</li>
            ))}
          </ul>
        )}
      </div>
    </article>
  );
}
