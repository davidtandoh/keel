// Generic disk-reclaim breakdown for one `keel cleanup` report: truncation,
// approval-gated build outputs, and merge-aware Git worktree buckets.
import type { Api } from "../console/model";
import { plural, storage } from "../format";
import { CommandDisclosure, Pill, Tags, Values } from "./kit";

export const WORKTREE_BUCKETS: [key: string, label: string, tone: string][] = [
  ["merged_clean", "Merged & clean", "good"],
  ["unmerged_clean", "Unmerged & clean", "warn"],
  ["dirty_or_active", "Dirty or active", "bad"],
  ["prunable", "Prunable", ""],
];

const BUILD_STATUS: Record<string, string> = {
  idle: "Idle",
  recent: "Recently changed",
  active: "In use",
};
const BUILD_ROWS = 12;

const list = (value: unknown): Api[] => (Array.isArray(value) ? value : []);
const total = (rows: Api[]) =>
  rows.reduce((sum, row) => sum + (Number(row.bytes) || 0), 0);

export interface ReclaimSummary {
  truncated: boolean;
  scanMode: string;
  approvalBytes: number;
  builds: Api[];
  idleBuilds: Api[];
  buckets: {
    key: string;
    label: string;
    tone: string;
    count: number;
    bytes: number;
  }[];
}

/** Summarize the optional generic-reclaim fields; older reports yield null. */
export function reclaimSummary(report: Api | null): ReclaimSummary | null {
  if (!report || report.worktree_buckets == null) return null;
  const builds = [...list(report.build_outputs)].sort(
    (a, b) => (Number(b.bytes) || 0) - (Number(a.bytes) || 0),
  );
  return {
    truncated: report.truncated === true,
    scanMode: String(report.scan?.mode ?? "bounded"),
    approvalBytes: Number(report.approval_reclaimable_bytes) || 0,
    builds,
    idleBuilds: builds.filter((row) => row.tier === "tier1"),
    buckets: WORKTREE_BUCKETS.map(([key, label, tone]) => {
      const rows = list(report.worktree_buckets[key]);
      return { key, label, tone, count: rows.length, bytes: total(rows) };
    }),
  };
}

/** Approval commands for the non-empty buckets. They run on the host itself,
 * because remote `--host` cleanup forwards only the Tier 1 apply. */
export function approvalCommands(summary: ReclaimSummary): string[] {
  const base = "keel cleanup --apply --tier safe";
  const count = (key: string) =>
    summary.buckets.find((b) => b.key === key)?.count ?? 0;
  return [
    summary.idleBuilds.length > 0 && `${base} --approve-build-outputs`,
    count("merged_clean") > 0 && `${base} --approve-merged-worktrees`,
    count("unmerged_clean") > 0 && `${base} --approve-unmerged-worktrees`,
    summary.truncated && "keel cleanup --full --dry-run",
  ].filter((cmd): cmd is string => Boolean(cmd));
}

/** Every build output with its size and activity, so the operator can see what
 * the approval command removes (idle rows) and what it keeps. Read-only. */
function BuildOutputReview({ builds }: { builds: Api[] }) {
  if (!builds.length) return null;
  const hidden = builds.length - BUILD_ROWS;
  return (
    <details className="command-disclosure">
      <summary>{`Review ${plural(builds.length, "build output")}`}</summary>
      <span className="hint">
        Approval removes only the idle ones. Largest first.
      </span>
      <Values
        rows={builds.slice(0, BUILD_ROWS).map((row) => {
          const size = storage(Number(row.bytes) || 0);
          return [
            String(row.path),
            `${row.size_coverage === "complete" ? size : `At least ${size}`} · ${BUILD_STATUS[row.status] ?? "Activity unknown"}`,
          ];
        })}
      />
      {hidden > 0 && (
        <span className="hint">
          {`${hidden} more in keel cleanup --dry-run --json`}
        </span>
      )}
    </details>
  );
}

export function ReclaimBreakdown({ report }: { report: Api | null }) {
  const summary = reclaimSummary(report);
  if (!summary) return null;
  return (
    <>
      {summary.truncated && (
        <p className="hint" role="status">
          Scan stopped at its budget, so totals are partial. Run a full scan for
          exact totals.
        </p>
      )}
      <Values
        rows={[
          ["Scan", summary.scanMode],
          ["Needs approval", storage(summary.approvalBytes)],
          [
            "Idle build outputs",
            `${plural(summary.idleBuilds.length, "folder")} · ${storage(total(summary.idleBuilds))}`,
          ],
        ]}
      />
      <Tags>
        {summary.buckets.map((bucket) => (
          <Pill key={bucket.key} tone={bucket.count ? bucket.tone : ""}>
            {`${bucket.label} · ${bucket.count} · ${storage(bucket.bytes)}`}
          </Pill>
        ))}
      </Tags>
      <BuildOutputReview builds={summary.builds} />
      <CommandDisclosure
        label="Show approval commands (run on the host)"
        commands={approvalCommands(summary)}
      />
    </>
  );
}
