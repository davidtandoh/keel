// Spec 49 & 50 read-only Studio Method card: Harness effectiveness + Benchmark discovery.
import { DomainIcon } from "../components/icons";
import { InfoTip, Pill, Values } from "../components/kit";
import type { Api } from "../console/model";
import { plural } from "../format";

const REASON_LABELS: Record<string, string> = {
  attention_tracking_disabled: "Attention tracking off",
  missing_attention_coverage: "Missing attention coverage",
  unconfirmed_attention: "Unconfirmed attention",
  unresolved_attribution: "Unresolved attribution",
  zero_attention_hours: "Zero attention hours",
  partial_or_unavailable_coverage: "Partial coverage",
  insufficient_support: "Insufficient support",
  unresolved_confounder: "Unresolved confounder",
  narrow_verify: "Narrow verify",
  retry_loop: "Retry loop",
  inflated_or_mismatched_count: "Count mismatch",
  unknown_reference: "Unknown reference",
  sealed_reference: "Sealed holdout ref",
  executable_command: "Executable command",
  grant_request: "Grant request",
  live_advisor_validated: "Live advisor (verified)",
  deterministic_no_ai: "Deterministic (no AI)",
};

const humanize = (raw: string): string =>
  REASON_LABELS[raw] ?? raw.replaceAll("_", " ");

const VERDICT_META: Record<string, [string, string]> = {
  improvement: ["Improvement", "good"],
  regression: ["Regression", "bad"],
  trade_off: ["Trade-off", "warn"],
  confounded: ["Confounded", "warn"],
  insufficient_evidence: ["Insufficient evidence", ""],
};

function formatRate(value: unknown): string {
  if (typeof value !== "number" || !Number.isFinite(value)) return "Hidden";
  return `${value.toFixed(2)} / hr`;
}

function formatRatio(entry?: Api): string {
  if (!entry || typeof entry.denominator !== "number") return "—";
  const pct =
    typeof entry.rate === "number" ? ` (${Math.round(entry.rate * 100)}%)` : "";
  return `${entry.numerator ?? 0}/${entry.denominator}${pct}`;
}

function formatUsd(micro: unknown): string | null {
  if (typeof micro !== "number" || !Number.isFinite(micro)) return null;
  const roundedUp = Math.ceil(micro / 100) / 10_000;
  return `$${roundedUp.toFixed(4)}`;
}

function formatBudget(budget?: Api): string | null {
  if (!budget || typeof budget.max_cost_microdollars !== "number") return null;
  const cap = formatUsd(budget.max_cost_microdollars) ?? "—";
  const spend =
    typeof budget.observed_cost_microdollars === "number"
      ? `${formatUsd(budget.observed_cost_microdollars)} / ${cap}`
      : `est. ${formatUsd(budget.estimated_max_cost_microdollars) ?? "—"} / ${cap}`;
  const obsTok =
    typeof budget.observed_input_tokens === "number" &&
    typeof budget.observed_output_tokens === "number"
      ? `${budget.observed_input_tokens + budget.observed_output_tokens} / ${budget.max_tokens ?? "—"} tok`
      : `≤ ${budget.max_tokens ?? "—"} tok`;
  return `${budget.provider ?? "advisor"} · ${spend} · ${obsTok}`;
}

export function EffectivenessDiscoverySheet({
  evidence,
  multiHost = false,
}: {
  evidence?: Api | null;
  multiHost?: boolean;
}) {
  const eff: Api | undefined = evidence?.effectiveness;
  const disc: Api | undefined = evidence?.benchmark_discovery;
  const effReports: Api[] = Array.isArray(eff?.reports) ? eff.reports : [];
  const discReports: Api[] = Array.isArray(disc?.reports) ? disc.reports : [];

  return (
    <article className="sheet" aria-labelledby="effectiveness-discovery-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <DomainIcon name="check" size={16} />
          <h2 id="effectiveness-discovery-title">
            Effectiveness &amp; discovery
          </h2>
          <InfoTip
            label="Effectiveness and benchmark discovery"
            text="Spec 49 keeps manual human attention off by default and hides the headline rate when coverage is missing. Spec 50 partitions sealed holdouts by task family and emits advisory-only comparisons."
          />
        </span>
        {multiHost && (
          <Pill
            quiet
            title="Reads local Spec 49/50 evidence JSON on the Studio host only"
          >
            Local host
          </Pill>
        )}
        <span className="hint" role="status">
          Attention default: {eff?.attention_tracking_default ?? "off"} · Min
          arm floor: {eff?.min_tasks_per_arm ?? 5} · Mode:{" "}
          {humanize(String(disc?.advisor_mode ?? "deterministic_no_ai"))}
        </span>
      </header>

      <div className="exp-grid">
        <section className="exp-card" aria-label="Harness effectiveness">
          <div className="exp-card-head">
            <h3>Harness effectiveness (Spec 49)</h3>
            <Pill quiet tone={effReports.length ? "good" : ""}>
              {effReports.length
                ? plural(effReports.length, "cohort")
                : "No cohort data"}
            </Pill>
          </div>
          {effReports.length === 0 ? (
            <p className="hint">
              No local Spec 49 event logs loaded yet. Attention tracking stays
              off by default and is never inferred from wall time or clicks.
            </p>
          ) : (
            effReports.slice(0, 4).map((report, idx) => {
              const base: Api = report.baseline ?? {};
              const cov: Api = base.attention_coverage ?? {};
              const comp: Api | undefined = report.comparison;
              const verdictMeta = comp?.verdict
                ? (VERDICT_META[comp.verdict] ?? [String(comp.verdict), ""])
                : null;
              const suppressed: string[] = Array.isArray(
                base.headline_suppressed_reasons,
              )
                ? base.headline_suppressed_reasons
                : [];
              return (
                <div key={base.cohort_id ?? idx} className="ph-card">
                  <div className="ph-card-head">
                    <h3>{base.cohort_id ?? "Cohort"}</h3>
                    {verdictMeta ? (
                      <Pill tone={verdictMeta[1]}>{verdictMeta[0]}</Pill>
                    ) : (
                      <Pill quiet>
                        {report.recommendations_enabled
                          ? "Recommendation active"
                          : "Collect more evidence"}
                      </Pill>
                    )}
                  </div>
                  <Values
                    rows={[
                      [
                        "Verified outcomes",
                        `${base.verified_outcomes ?? 0}/${base.tasks_total ?? 0}`,
                      ],
                      [
                        "Outcomes / human hr",
                        base.verified_outcomes_per_human_hour == null
                          ? `Hidden (${suppressed.map(humanize).join(", ") || "no coverage"})`
                          : formatRate(base.verified_outcomes_per_human_hour),
                      ],
                      [
                        "Attention coverage",
                        cov.enabled
                          ? `${cov.tasks_covered ?? 0}/${cov.tasks_total ?? 0} manual`
                          : "Off (default)",
                      ],
                      [
                        "Rework / defects",
                        `${base.total_rework ?? 0} / ${formatRatio(base.defect_rate)}`,
                      ],
                    ]}
                  />
                </div>
              );
            })
          )}
        </section>

        <section className="exp-card" aria-label="Benchmark discovery">
          <div className="exp-card-head">
            <h3>Benchmark discovery (Spec 50)</h3>
            <Pill quiet tone={discReports.length ? "" : ""}>
              {discReports.length
                ? plural(discReports.length, "window")
                : "No snapshots"}
            </Pill>
          </div>
          {discReports.length === 0 ? (
            <p className="hint">
              No local Spec 50 discovery snapshots loaded yet. Works offline
              without AI; sealed holdouts stay separated by task family.
            </p>
          ) : (
            discReports.slice(0, 4).map((report, idx) => {
              const ab: Api | undefined = report.abstention;
              const plan: Api | undefined = report.proposed_comparison;
              const val: Api | undefined = report.advisor_validation;
              const budgetText = formatBudget(report.advisor_budget);
              const manifest: Api = report.split_manifest ?? {};
              const sealedCount = Array.isArray(manifest.sealed_holdout_ids)
                ? manifest.sealed_holdout_ids.length
                : 0;
              const retiredCount = Array.isArray(
                manifest.retired_holdout_families,
              )
                ? manifest.retired_holdout_families.length
                : 0;
              const rows: [string, string][] = [
                ["Coverage", String(report.coverage?.state ?? "unknown")],
                [
                  "Sealed / retired",
                  `${plural(sealedCount, "case")} · ${retiredCount === 1 ? "1 retired family" : `${retiredCount} retired families`}`,
                ],
                [
                  "Status",
                  ab
                    ? humanize(String(ab.reason ?? "abstained"))
                    : plan
                      ? `${humanize(String(plan.pattern_key ?? "candidate"))} (jobs started: ${plan.jobs_started ?? 0})`
                      : "none",
                ],
              ];
              if (val) {
                const reasons: string[] = Array.isArray(val.rejected_reasons)
                  ? val.rejected_reasons
                  : [];
                rows.push([
                  "Advisor check",
                  val.accepted
                    ? `Verified (count: ${val.recomputed_affected_count ?? "—"})`
                    : `Rejected (${reasons.map(humanize).join(", ") || "policy"})`,
                ]);
              }
              if (budgetText) {
                rows.push(["Budget", budgetText]);
              }
              return (
                <div key={report.window_id ?? idx} className="ph-card">
                  <div className="ph-card-head">
                    <h3>{report.window_id ?? "Window"}</h3>
                    {val && !val.accepted ? (
                      <Pill tone="bad">Advisor rejected</Pill>
                    ) : val?.accepted ? (
                      <Pill tone="good">Advisor verified</Pill>
                    ) : ab ? (
                      <Pill tone="warn">Abstained</Pill>
                    ) : plan ? (
                      <Pill quiet>Advisory only</Pill>
                    ) : (
                      <Pill quiet>No candidate</Pill>
                    )}
                  </div>
                  <Values rows={rows} />
                </div>
              );
            })
          )}
        </section>
      </div>
    </article>
  );
}
