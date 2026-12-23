// Worktrees & changes (P3-2, D7): which worker is in which worktree, on which
// branch and host, and whether it is clean. Strictly read-only — rows offer
// only existing guarded actions (watch a worker, preview cleanup), never a
// merge, push or delete.
import { plural } from "../format";
import { harnessName } from "../vocab";
import { BrandMark } from "../components/BrandMark";
import { DomainIcon } from "../components/icons";
import { InfoTip, Pill, StateGlyph } from "../components/kit";
import {
  HostConnectionCue,
  HostMark,
  connectionMode,
  hostOs,
} from "../components/PeerHealth";
import type { Api } from "../console/model";
import type { Console } from "../console/store";
import {
  WORKTREE_WORDS,
  worktreeScan,
  type WorktreeRow,
  type WorktreeScan,
} from "../lib/worktrees";
import { workerState } from "../model";

/** The glyph state for each worktree state (shape first, colour second). */
const GLYPH_STATE: Record<WorktreeRow["state"], string> = {
  clean: "Clean",
  changed: "Changed",
  stale: "Stale",
  broken: "Broken",
  unknown: "Not checked",
};

function WorktreeLine({ c, row }: { c: Console; row: WorktreeRow }) {
  const word = WORKTREE_WORDS[row.state];
  const flagged = row.state === "stale" || row.state === "broken";
  const workers = row.workers;
  return (
    <li
      className={`wt-row is-${row.state}`}
      data-state={row.state}
      aria-label={`${row.worktree}, ${word}`}
    >
      <span className="wt-cell wt-name" title={row.path ?? row.worktree}>
        <DomainIcon
          name={row.kind === "checkout" ? "repo" : "worktree"}
          className="inline-icon"
        />
        <span className="wt-text">{row.worktree}</span>
        {row.kind === "checkout" && <span className="hint">repo checkout</span>}
      </span>
      <span className="wt-cell wt-branch">
        <span className="sr-only">Branch: </span>
        <DomainIcon name="branch" className="inline-icon" />
        <span className="wt-text">{row.branch ?? "Branch not reported"}</span>
      </span>
      <span className="wt-cell wt-worker">
        <span className="sr-only">
          {workers.length > 1 ? "Workers: " : "Worker: "}
        </span>
        {workers.length ? (
          workers.map((worker) => (
            <span
              key={`${worker.host}:${worker.pid}`}
              className="wt-worker-one"
            >
              <BrandMark id={worker.harness} size={14} />
              <span className="wt-text">
                {harnessName(worker.harness)} · {workerState(worker)}
              </span>
            </span>
          ))
        ) : (
          <span className="hint">No worker</span>
        )}
      </span>
      <span className="wt-cell wt-host">
        <span className="sr-only">Host: </span>
        <HostMark os={hostOs(c.e, row.host)} className="inline-icon" />
        <span className="wt-text">{row.host}</span>
        <HostConnectionCue mode={connectionMode(c.e, row.host)} />
      </span>
      <span className="wt-cell wt-state" title={row.reason}>
        <span className={`wt-pill is-${row.state}`}>
          <StateGlyph state={GLYPH_STATE[row.state]} decorative />
          {word}
        </span>
        {row.checks && <Pill tone={row.checks.tone}>{row.checks.word}</Pill>}
        <span className="sr-only">. {row.reason}</span>
      </span>
      <span className="wt-cell wt-actions">
        {workers.map((worker) => (
          <button
            key={`${worker.host}:${worker.pid}`}
            type="button"
            className="link-button"
            aria-label={
              workers.length > 1
                ? `Watch ${harnessName(worker.harness)} worker ${worker.pid}`
                : undefined
            }
            onClick={() => c.pin(worker)}
          >
            Watch worker
          </button>
        ))}
        {flagged && (
          <button
            type="button"
            className="link-button"
            onClick={() => c.plan("inspect.clean_preview", { host: row.host })}
          >
            Preview cleanup
          </button>
        )}
      </span>
    </li>
  );
}

/** The headline: totals, what needs a look, and what the scan missed. */
export function scanWords(scan: WorktreeScan): string {
  const coverage = [
    scan.unavailableHosts.length
      ? `${plural(scan.unavailableHosts.length, "host")} not scanned`
      : "",
    scan.scanErrors ? plural(scan.scanErrors, "scan error") : "",
    scan.unlisted ? `${scan.unlisted} not listed` : "",
  ];
  const verdict = scan.flagged
    ? `${scan.flagged} need a look`
    : scan.complete
      ? "none stale or broken"
      : scan.scanned
        ? "scan incomplete"
        : "not scanned yet";
  return [
    scan.total ? plural(scan.total, "worktree") : "No worktrees yet",
    scan.total || scan.flagged || !scan.complete ? verdict : "",
    ...coverage,
  ]
    .filter(Boolean)
    .join(" · ");
}

export const WORKTREES_TIP =
  "A worker started in a new worktree gets its own Git checkout, so it doesn't touch yours. A worker started in an existing folder works in that checkout, which other workers and you may share. This list is read-only: merging stays with your agents and GitHub.";

/** `scope` limits the list to the selected factory's projects. */
export function WorktreesPanel({ c, scope }: { c: Console; scope?: Api[] }) {
  const scan = worktreeScan(c.e, scope);
  const { groups, total } = scan;
  return (
    <div className="worktrees" aria-labelledby="worktrees-title">
      <header className="wt-head">
        <span className="title-with-tip">
          <h3 id="worktrees-title">Worktrees &amp; changes</h3>
          <InfoTip label="About worktrees" text={WORKTREES_TIP} />
        </span>
        <span className="hint" role="status">
          {scanWords(scan)}
        </span>
      </header>
      {!total && (
        <p className="empty">
          {c.e.workersChecking
            ? "Looking for worktrees…"
            : "When a worker starts in a project, its worktree, branch and host show up here."}
        </p>
      )}
      {groups.map((group) => (
        <section
          key={group.project}
          className="wt-group"
          aria-label={`${group.project} worktrees`}
        >
          <h4 className="wt-group-name">
            <DomainIcon name="repo" className="inline-icon" />
            {group.project}
            <span className="hint">
              {plural(group.rows.length, "worktree")}
            </span>
          </h4>
          <ul className="wt-rows">
            {group.rows.map((row) => (
              <WorktreeLine key={row.key} c={c} row={row} />
            ))}
          </ul>
          {group.untracked > 0 && (
            <p className="hint wt-untracked">
              {plural(group.untracked, "more worktree")} on this machine with no
              worker reported.
            </p>
          )}
        </section>
      ))}
    </div>
  );
}
