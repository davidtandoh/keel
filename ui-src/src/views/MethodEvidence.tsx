import { useState } from "react";
import { Command, Pill, Tags } from "../components/kit";
import type { Api } from "../console/model";
import { MIB, plural, words } from "../format";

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

export function ExperimentsSheet({ evidence }: { evidence: Api | null }) {
  const experiments: Api[] = Array.isArray(evidence?.experiments)
    ? evidence.experiments
    : [];
  return (
    <article className="sheet sheet-wide" aria-labelledby="experiments-title">
      <header className="sheet-head">
        <h2 id="experiments-title">Experiments</h2>
        <p className="hint mono">
          {experiments.length
            ? `${plural(experiments.length, "paired receipt")} · Arm A vs Arm B`
            : "No benchmark or pilot receipts loaded"}
        </p>
      </header>
      <div className="exp-grid">
        {experiments.map((exp, index) => {
          const regressions: string[] = Array.isArray(exp.regressions)
            ? exp.regressions
            : [];
          const cases: Api[] = Array.isArray(exp.cases) ? exp.cases : [];
          const provenance = exp.provenance
            ? words(String(exp.provenance))
            : null;
          const nValue = exp.sample_n ?? exp.arm_a?.planned ?? null;
          const pilotBadge = [
            exp.pilot_label,
            nValue != null ? `N=${nValue}` : null,
          ]
            .filter(Boolean)
            .join(" · ");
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
                  {pilotBadge && <Pill>{pilotBadge}</Pill>}
                  {provenance && (
                    <Pill
                      tone={
                        exp.provenance === "synthetic"
                          ? "warn"
                          : exp.provenance === "operator_supplied"
                            ? "good"
                            : ""
                      }
                    >
                      {provenance}
                    </Pill>
                  )}
                  {exp.comparison && (
                    <Pill>{words(String(exp.comparison))}</Pill>
                  )}
                </Tags>
              </div>
              <ArmComparisonSvg exp={exp} />
              <div className="exp-meta hint mono">
                <span>
                  Median: A {formatMs(exp.arm_a?.median_ms)} vs B{" "}
                  {formatMs(exp.arm_b?.median_ms)}
                </span>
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
                      <Pill key={row.id} tone={reg ? "bad" : ""}>
                        {row.id}: {row.arm_a_accepted}/{row.arm_a_planned} →{" "}
                        {row.arm_b_accepted}/{row.arm_b_planned}
                      </Pill>
                    );
                  })}
                </Tags>
              )}
              <Command
                text={
                  exp.cli_command ??
                  "keel benchmark score --suite suite.json --results results.json --json"
                }
              />
            </section>
          );
        })}
        {!experiments.length && (
          <div className="exp-empty">
            <p className="hint">
              Record a paired Spec 14 comparison or drop pilot receipts into{" "}
              <code>~/.keel/benchmarks/</code> or{" "}
              <code>~/.keel/experiments/</code>.
            </p>
            <Command text="keel benchmark plan --suite examples/benchmarks/suite.json --json" />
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
}

export function ProposalsHousekeepSheet({
  evidence,
  housekeep,
}: {
  evidence: Api | null;
  housekeep: Api | null;
}) {
  const [filter, setFilter] = useState<string>("all");
  const rawProposals: Api[] = Array.isArray(evidence?.proposals)
    ? evidence.proposals
    : [];
  const rawTier2: Api[] = Array.isArray(housekeep?.tier2_proposals)
    ? housekeep.tier2_proposals
    : [];
  const rawCandidates: Api[] = Array.isArray(housekeep?.candidates)
    ? housekeep.candidates
    : [];

  const items: UnifiedProposalItem[] = [
    ...rawProposals.map((p, idx) => ({
      key: `prop-${p.id ?? idx}`,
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
            primaryCmd: "keel housekeep --dry-run --json",
            secondaryCmd: "keel housekeep --tier safe --apply --json",
          },
        ]
      : []),
  ];

  const shown =
    filter === "all" ? items : items.filter((item) => item.status === filter);

  return (
    <article className="sheet sheet-wide" aria-labelledby="proposals-hk-title">
      <header className="sheet-head">
        <h2 id="proposals-hk-title">Proposals &amp; Housekeep</h2>
        <div
          className="chips"
          role="group"
          aria-label="Filter proposals by state"
        >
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
        </div>
        <span className="hint mono">
          {housekeep && housekeep.status !== "unavailable"
            ? `Housekeep ${housekeep.mode ?? "dry_run"} · ${housekeep.coverage ?? "complete"} · ${formatBytes(housekeep.estimated_reclaimable_bytes)} reclaimable`
            : "Housekeep dry-run awaiting snapshot"}
        </span>
      </header>
      <div className="ph-list">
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
                  <Pill>{item.origin}</Pill>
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
              <div className="ph-commands">
                <Command text={item.primaryCmd} />
                {item.secondaryCmd && <Command text={item.secondaryCmd} />}
              </div>
            </section>
          );
        })}
        {!shown.length && (
          <div className="exp-empty">
            <p className="hint">
              {items.length
                ? "No proposals or housekeeping items match this lifecycle filter."
                : "No Spec 19 proposals or housekeeping candidates queued."}
            </p>
            <Command text="keel housekeep --dry-run --json" />
          </div>
        )}
      </div>
    </article>
  );
}
