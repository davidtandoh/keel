// Worktree & changes model (P3-2, D7 read-only). One list grouped by
// project: worktree → branch → worker → host → state, plus checks where the
// CI report knows the branch. Sources, all read-only evidence:
//   - workers: every worker's worktree, branch and host;
//   - projects: each repo's own checkout (branch, uncommitted changes);
//   - inspect: Git worktrees the managed scan found prunable (stale) or
//     unreadable (broken) on each host;
//   - ci: recent runs by repo and branch.
// Nothing here merges, pushes or edits: rows only offer existing guarded
// actions (watch the worker, preview cleanup).
import type { Api, Evidence } from "../console/model";
import { isWorker, workerKey, type Worker } from "../model";

export type WorktreeState =
  "clean" | "changed" | "stale" | "broken" | "unknown";

/** The plain word and glyph state for each worktree state. */
export const WORKTREE_WORDS: Record<WorktreeState, string> = {
  clean: "Clean",
  changed: "Changed",
  stale: "Stale",
  broken: "Broken",
  unknown: "Not checked",
};

export interface WorktreeChecks {
  word: string;
  tone: "good" | "bad" | "warn" | "";
}

export interface WorktreeRow {
  key: string;
  /** The checkout's folder name. */
  worktree: string;
  path?: string;
  branch?: string;
  /** The first worker in this checkout; `workers` lists every one. */
  worker?: Worker;
  /** Every worker sharing this one checkout (existing-folder launches). */
  workers: Worker[];
  host: string;
  state: WorktreeState;
  /** One plain sentence: why this state. */
  reason: string;
  checks?: WorktreeChecks;
  /** The repo's own checkout, a worker's worktree, or a scan finding. */
  kind: "checkout" | "worker" | "finding";
}

export interface WorktreeGroup {
  project: string;
  rows: WorktreeRow[];
  /** Extra local worktrees the project report counts but no row accounts for. */
  untracked: number;
}

/** What the worktree scan covered, apart from the rows it can show. */
export interface WorktreeScan {
  groups: WorktreeGroup[];
  /** Distinct host + worktree identities shown. */
  total: number;
  /** Stale or broken worktrees known, including ones beyond the sample. */
  flagged: number;
  /** Stale or broken findings the scan counted but did not list by path. */
  unlisted: number;
  /** The managed scan reported at all. */
  scanned: boolean;
  /** Hosts the scan could not reach. */
  unavailableHosts: string[];
  /** Errors the scan reported while reading worktrees. */
  scanErrors: number;
  /** Scanned, every host answered and nothing failed. */
  complete: boolean;
}

export const OTHER_GROUP = "Other worktrees";
const FINDING_STATES: Record<string, WorktreeState> = {
  prunable_git_worktree: "stale",
  broken_git_worktree: "broken",
};
const FINDING_REASONS: Record<string, string> = {
  stale: "Git marks this worktree as prunable: its folder is gone.",
  broken: "Git could not read this worktree's metadata.",
};
/** Strongest first: a combined row keeps the worst state either side knew. */
const STATE_RANK: WorktreeState[] = [
  "broken",
  "stale",
  "changed",
  "clean",
  "unknown",
];
const stronger = (a: WorktreeState, b: WorktreeState): WorktreeState =>
  STATE_RANK.indexOf(a) <= STATE_RANK.indexOf(b) ? a : b;

/** One spelling per path: no duplicate or trailing slashes. */
const canonical = (path: string) =>
  path.replace(/\/+/g, "/").replace(/(.)\/$/, "$1");
const basename = (path: string) => canonical(path).split("/").pop() || path;
const list = (value: unknown): Api[] => (Array.isArray(value) ? value : []);

/** A worker's own worktree state, when the probe reports one. */
function reportedState(worker: Api): WorktreeState | null {
  const raw = String(worker.worktree_state ?? "").toLowerCase();
  if (raw === "clean") return "clean";
  if (raw === "dirty" || raw === "changed") return "changed";
  if (raw === "stale" || raw === "prunable") return "stale";
  if (raw === "broken" || raw === "missing") return "broken";
  if (worker.dirty === true) return "changed";
  if (worker.dirty === false) return "clean";
  return null;
}

const reportedReason = (state: WorktreeState | null) =>
  state === "changed"
    ? "The worker has uncommitted changes."
    : state === "clean"
      ? "No uncommitted changes."
      : state
        ? FINDING_REASONS[state]
        : "This worker's probe does not report its changes.";

const FAILING = new Set([
  "failure",
  "failed",
  "timed_out",
  "cancelled",
  "action_required",
  "startup_failure",
]);
const RUNNING = new Set([
  "",
  "in_progress",
  "queued",
  "pending",
  "running",
  "waiting",
  "requested",
]);
const PASSED = new Set(["success", "skipped", "neutral"]);

/**
 * CI state for a repo and branch, only when recent runs name both. Takes the
 * latest run of each workflow and reports the worst: failing, then running,
 * then anything unrecognised, then passed. One green workflow never hides
 * another's failure.
 */
export function checksFor(
  e: Evidence,
  project: string,
  branch?: string,
): WorktreeChecks | undefined {
  if (!branch) return undefined;
  const runs = list(e.ci?.recent_runs)
    .filter(
      (entry) =>
        entry.branch === branch &&
        (entry.repo === project ||
          basename(String(entry.repo ?? "")) === project),
    )
    .sort((a, b) =>
      String(b.created_at ?? "").localeCompare(String(a.created_at ?? "")),
    );
  if (!runs.length) return undefined;
  const latest = new Map<string, Api>();
  for (const run of runs) {
    const workflow = String(run.name ?? run.workflow ?? "");
    if (!latest.has(workflow)) latest.set(workflow, run);
  }
  const words = [...latest.values()].map((run) =>
    String(run.conclusion ?? run.status ?? "").toLowerCase(),
  );
  if (words.some((word) => FAILING.has(word)))
    return { word: "Checks failing", tone: "bad" };
  if (words.some((word) => RUNNING.has(word)))
    return { word: "Checks running", tone: "" };
  const odd = words.find((word) => !PASSED.has(word));
  if (odd) return { word: `Checks ${odd.replace(/_/g, " ")}`, tone: "warn" };
  return { word: "Checks passed", tone: "good" };
}

/** The host that scanned the workspace: the local machine. */
function localHost(e: Evidence): string {
  const meta = e.shell?.hosts_meta ?? {};
  return (
    Object.keys(meta).find((id) => meta[id]?.connection_kind === "local") ??
    "This machine"
  );
}

/**
 * Which project a path or worktree name belongs to, if any. An exact path
 * wins over everything; then a path inside the project; only then names.
 */
function projectOf(projects: Api[], path: string, hint?: string): string {
  if (hint && projects.some((project) => project.name === hint)) return hint;
  const full = path.startsWith("/") ? canonical(path) : "";
  const pathOf = (project: Api) => canonical(String(project.path ?? ""));
  if (full) {
    const exact = projects.find((project) => pathOf(project) === full);
    if (exact) return String(exact.name);
    const under = projects
      .filter(
        (project) => pathOf(project) && full.startsWith(`${pathOf(project)}/`),
      )
      .sort((a, b) => pathOf(b).length - pathOf(a).length)[0];
    if (under) return String(under.name);
  }
  const name = basename(path);
  const named = projects.find(
    (project) => basename(String(project.path ?? "")) === name,
  );
  if (named) return String(named.name);
  const prefixed = projects
    .filter((project) => name.startsWith(`${project.name}-`))
    .sort((a, b) => String(b.name).length - String(a.name).length)[0];
  return prefixed ? String(prefixed.name) : (hint ?? OTHER_GROUP);
}

/** Every worktree Keel can see, grouped by project. */
export const worktreeGroups = (e: Evidence): WorktreeGroup[] =>
  worktreeScan(e).groups;

/**
 * Every worktree Keel can see, grouped by project, with what the scan
 * covered. `scope` limits the groups to those projects (the factory filter).
 */
export function worktreeScan(e: Evidence, scope?: Api[]): WorktreeScan {
  const projects = list(e.projects?.projects).filter(
    (project) => project.is_linked_worktree !== true,
  );
  const workers = list(e.workers?.workers).filter(isWorker) as Worker[];
  const local = localHost(e);
  const identity = (host: string, path: string) => `${host}\u0000${path}`;

  // Scan findings, by exact host + canonical path.
  const findings = new Map<string, WorktreeRow>();
  const unavailableHosts: string[] = [];
  let scanErrors = 0;
  let counted = 0;
  let listed = 0;
  for (const host of list(e.inspect?.hosts)) {
    const hostId = String(host.id ?? local);
    if (host.unavailable === true) {
      unavailableHosts.push(hostId);
      continue;
    }
    scanErrors += Number(host.error_count) || 0;
    const groups = host.finding_groups ?? {};
    for (const [kind, state] of Object.entries(FINDING_STATES)) {
      const paths = list(groups[kind]?.sample_paths)
        .map(String)
        .filter(Boolean);
      counted += Math.max(Number(groups[kind]?.count) || 0, paths.length);
      for (const raw of paths) {
        const path = canonical(raw);
        const key = identity(hostId, path);
        if (findings.has(key)) continue;
        listed += 1;
        findings.set(key, {
          key: `finding:${key}`,
          worktree: basename(path),
          path,
          host: hostId,
          state,
          reason: FINDING_REASONS[state],
          workers: [],
          kind: "finding",
        });
      }
    }
  }

  const groups = new Map<string, WorktreeGroup>();
  const group = (name: string) => {
    let entry = groups.get(name);
    if (!entry)
      groups.set(name, (entry = { project: name, rows: [], untracked: 0 }));
    return entry;
  };

  // The repos' own checkouts, by exact host + path.
  const checkoutRows = new Map<string, WorktreeRow>();
  const byIdentity = new Map<string, WorktreeRow>();
  for (const project of projects) {
    const delivery = project.delivery ?? {};
    const name = String(project.name);
    const path = canonical(String(project.path ?? ""));
    const row: WorktreeRow = {
      key: `checkout:${path || name}`,
      worktree: basename(path || name),
      path,
      branch: delivery.branch || undefined,
      host: local,
      state:
        delivery.dirty === true
          ? "changed"
          : delivery.dirty === false
            ? "clean"
            : "unknown",
      reason:
        delivery.dirty === true
          ? "Uncommitted changes in the repo's own checkout."
          : delivery.dirty === false
            ? "No uncommitted changes."
            : "The project report did not say.",
      checks: checksFor(e, name, delivery.branch),
      workers: [],
      kind: "checkout",
    };
    checkoutRows.set(name, row);
    if (path) {
      const key = identity(local, path);
      byIdentity.set(key, row);
      // A finding at the checkout's own path folds into it, worst state kept.
      const found = findings.get(key);
      if (found) {
        findings.delete(key);
        row.state = stronger(row.state, found.state);
        if (row.state === found.state) row.reason = found.reason;
      }
    }
  }

  const join = (row: WorktreeRow, worker: Worker) => {
    row.workers.push(worker);
    row.worker ??= worker;
    const reported = reportedState(worker as unknown as Api);
    if (reported && stronger(row.state, reported) !== row.state) {
      row.state = reported;
      row.reason = reportedReason(reported);
    }
  };

  for (const worker of workers) {
    const raw = worker.worktree ?? "";
    const full = raw.startsWith("/") ? canonical(raw) : "";
    const name = raw ? basename(raw) : "";
    const project = projectOf(projects, raw, worker.project);
    const checkout = checkoutRows.get(project);
    const reported = reportedState(worker as unknown as Api);

    // 1. An exact host + path: the same checkout, a shared row or a finding.
    if (full) {
      const key = identity(worker.host, full);
      const known = byIdentity.get(key);
      if (known) {
        join(known, worker);
        continue;
      }
      const found = findings.get(key);
      if (found) findings.delete(key);
      const row: WorktreeRow = {
        key: `worker:${key}`,
        worktree: name,
        path: full,
        branch: worker.branch || undefined,
        host: worker.host,
        state: found ? found.state : "unknown",
        reason: found ? found.reason : reportedReason(null),
        checks:
          project === OTHER_GROUP
            ? undefined
            : checksFor(e, project, worker.branch),
        workers: [],
        kind: "worker",
      };
      join(row, worker);
      byIdentity.set(key, row);
      group(project).rows.push(row);
      continue;
    }

    // 2. A name only: the repo's own checkout when everything agrees.
    if (
      checkout &&
      worker.host === checkout.host &&
      (!name || name === checkout.worktree) &&
      (!worker.branch || !checkout.branch || worker.branch === checkout.branch)
    ) {
      join(checkout, worker);
      continue;
    }

    // 3. Another worker already in this named checkout shares its row.
    const nameKey = identity(worker.host, `name:${project}:${name}`);
    const shared = name ? byIdentity.get(nameKey) : undefined;
    if (shared) {
      join(shared, worker);
      continue;
    }

    // 4. A finding by name only when exactly one on that host could match;
    // an ambiguous name leaves every candidate as its own row.
    const candidates = name
      ? [...findings.entries()].filter(
          ([, row]) => row.host === worker.host && row.worktree === name,
        )
      : [];
    const found = candidates.length === 1 ? candidates[0] : undefined;
    if (found) findings.delete(found[0]);
    const row: WorktreeRow = {
      key: `worker:${workerKey(worker)}`,
      worktree: name || "Worktree not reported",
      path: found?.[1].path,
      branch: worker.branch || undefined,
      host: worker.host,
      state: found ? found[1].state : "unknown",
      reason: found ? found[1].reason : reportedReason(reported),
      checks:
        project === OTHER_GROUP
          ? undefined
          : checksFor(e, project, worker.branch),
      workers: [],
      kind: "worker",
    };
    join(row, worker);
    if (name) byIdentity.set(nameKey, row);
    group(project).rows.push(row);
  }

  for (const row of findings.values())
    group(projectOf(projects, row.path ?? row.worktree)).rows.push(row);

  for (const project of projects) {
    const name = String(project.name);
    const checkout = checkoutRows.get(name)!;
    const rows = groups.get(name)?.rows ?? [];
    const count = Number(project.delivery?.worktree_count) || 0;
    const busy =
      rows.length > 0 ||
      checkout.workers.length > 0 ||
      ["changed", "stale", "broken"].includes(checkout.state) ||
      count > 1;
    if (!busy) continue;
    const entry = group(name);
    entry.rows.unshift(checkout);
    // Git counts this repo's local worktrees, its own checkout included, so
    // only rows verified on this machine reconcile against it.
    const localRows = entry.rows.filter(
      (row) => row.kind !== "checkout" && row.host === local,
    ).length;
    entry.untracked = Math.max(0, count - 1 - localRows);
  }

  const inScope = scope
    ? new Set(scope.map((project) => String(project.name)))
    : null;
  const rank = (state: WorktreeState) =>
    ["broken", "stale", "changed", "unknown", "clean"].indexOf(state);
  const shown = [...groups.values()]
    .filter((entry) => !inScope || inScope.has(entry.project))
    .map((entry) => ({
      ...entry,
      rows: [
        ...entry.rows.filter((row) => row.kind === "checkout"),
        ...entry.rows
          .filter((row) => row.kind !== "checkout")
          .sort(
            (a, b) =>
              rank(a.state) - rank(b.state) ||
              a.worktree.localeCompare(b.worktree),
          ),
      ],
    }))
    .sort(
      (a, b) =>
        Number(a.project === OTHER_GROUP) - Number(b.project === OTHER_GROUP) ||
        a.project.localeCompare(b.project),
    );
  const unlisted = Math.max(0, counted - listed);
  const scanned = Array.isArray(e.inspect?.hosts);
  return {
    groups: shown,
    total: shown.reduce((sum, entry) => sum + entry.rows.length, 0),
    flagged: flaggedRows(shown).length + unlisted,
    unlisted,
    scanned,
    unavailableHosts,
    scanErrors,
    complete: scanned && !unavailableHosts.length && !scanErrors,
  };
}

/** Rows that need a human look: stale or broken worktrees. */
export const flaggedRows = (groups: WorktreeGroup[]) =>
  groups.flatMap((group) =>
    group.rows.filter((row) => row.state === "stale" || row.state === "broken"),
  );
