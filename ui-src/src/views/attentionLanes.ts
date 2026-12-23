// Attention lanes: the Workers page's triage order. A pure selector, so the
// order is a function of the evidence alone and never of a probe's return order.
import { workerKey, workerState, type Worker } from "../model";
import { workerDecision } from "../console/inspectors";
import type { Api } from "../console/model";

export type LaneId = "needs-you" | "needs-look" | "working" | "idle";

/** One row in a lane: a worker, or a machine whose worker scan failed. */
export type LaneItem =
  | { kind: "worker"; key: string; worker: Worker; decision: Api | null }
  | { kind: "machine"; key: string; host: string };

export interface Lane {
  id: LaneId;
  title: string;
  items: LaneItem[];
}

export const LANE_TITLES: Record<LaneId, string> = {
  "needs-you": "Needs you",
  "needs-look": "Needs a look",
  working: "Working",
  idle: "Idle & done",
};
const LANE_ORDER: LaneId[] = ["needs-you", "needs-look", "working", "idle"];

/** Idle & done starts collapsed when it holds more than this many rows. */
export const IDLE_COLLAPSE_OVER = 3;

/**
 * Decision priority as a rank (p0 = 0). Items without `priority` take the rank
 * of the priority their severity maps to: urgent → p0, warning → p1 (the first
 * "Soon" priority), info → p3. A worker waiting on you with no matched
 * decision ranks with "Soon", the same tone as its Needs you pill.
 */
export function decisionRank(decision: Api | null): number {
  const priority = /^p([0-3])$/.exec(String(decision?.priority ?? ""));
  if (priority) return Number(priority[1]);
  if (decision?.severity === "urgent") return 0;
  if (decision?.severity === "info") return 3;
  return 1;
}

/** When the question was asked, in ms; unknown times sort after known ones. */
function askedAt(decision: Api | null): number {
  const at = Date.parse(String(decision?.asked_utc ?? ""));
  return Number.isFinite(at) ? at : Infinity;
}

/**
 * A process's age in seconds from `ps` etime (`[[dd-]hh:]mm:ss`) or a short
 * unit form such as `40m`. The probe reports no activity timestamp, so the
 * youngest process stands in for "most recently active". Unknown sorts last.
 */
export function elapsedSeconds(elapsed: unknown): number {
  const text = typeof elapsed === "string" ? elapsed.trim() : "";
  const units = /^(\d+)\s*([smhd])$/.exec(text);
  if (units)
    return (
      Number(units[1]) *
      { s: 1, m: 60, h: 3600, d: 86400 }[units[2] as "s" | "m" | "h" | "d"]
    );
  const clock = /^(?:(\d+)-)?(?:(\d+):)?(\d+):(\d+)$/.exec(text);
  if (!clock) return Infinity;
  const [, days = "0", hours = "0", minutes, seconds] = clock;
  return (
    Number(days) * 86400 +
    Number(hours) * 3600 +
    Number(minutes) * 60 +
    Number(seconds)
  );
}

const byKey = (a: LaneItem, b: LaneItem) =>
  a.key < b.key ? -1 : a.key > b.key ? 1 : 0;

/** Blocked or failed → Unknown (unscanned machines first) → Recovering. */
function lookRank(item: LaneItem): number {
  if (item.kind === "machine") return 1;
  const state = workerState(item.worker);
  if (state === "Blocked" || /fail/i.test(item.worker.state)) return 0;
  return state === "Recovering" ? 3 : 2;
}

function laneOf(worker: Worker, decision: Api | null): LaneId {
  // An open decision always puts the worker in front of you.
  if (decision) return "needs-you";
  const state = workerState(worker);
  if (state === "Blocked" || /fail/i.test(worker.state)) return "needs-look";
  if (state === "Needs you") return "needs-you";
  if (state === "Unknown" || state === "Recovering") return "needs-look";
  if (state === "Idle" || state === "Stopping" || state === "Stopped")
    return "idle";
  // Working, Starting, Waiting and a worker you are driving yourself.
  return "working";
}

export interface LaneEvidence {
  /** The actionable Needs you queue (`needsYouQueue().items`). */
  decisions?: Api[];
  /** Machines whose worker scan failed (`hosts_unavailable`). */
  unavailable?: string[];
  /** Milestone loops, so a loop decision finds its worker. */
  loops?: Api[];
  /** The milestone a worker holds a lease for, when known. */
  milestoneOf?: (worker: Worker) => string | undefined;
}

/** The decision that belongs to a worker via the shared matcher. */
export function decisionFor(
  worker: Worker,
  { decisions = [], loops = [], milestoneOf }: LaneEvidence,
): Api | null {
  return workerDecision(decisions, worker, milestoneOf?.(worker), loops);
}

/**
 * Sort workers and unscanned machines into the four attention lanes, always
 * returned in priority order: Needs you, Needs a look, Working, Idle & done.
 * Every comparison ends on a stable key, so refreshes never reorder rows.
 */
export function attentionLanes(
  workers: Worker[],
  evidence: LaneEvidence = {},
): Lane[] {
  const lanes = new Map<LaneId, LaneItem[]>(LANE_ORDER.map((id) => [id, []]));
  for (const worker of workers) {
    const decision = decisionFor(worker, evidence);
    lanes.get(laneOf(worker, decision))!.push({
      kind: "worker",
      key: workerKey(worker),
      worker,
      decision,
    });
  }
  for (const host of new Set(evidence.unavailable ?? []))
    lanes
      .get("needs-look")!
      .push({ kind: "machine", key: `machine:${host}`, host });

  const decisionOf = (item: LaneItem) =>
    item.kind === "worker" ? item.decision : null;
  const age = (item: LaneItem) =>
    item.kind === "worker" ? elapsedSeconds(item.worker.elapsed) : Infinity;
  lanes
    .get("needs-you")!
    .sort(
      (a, b) =>
        decisionRank(decisionOf(a)) - decisionRank(decisionOf(b)) ||
        askedAt(decisionOf(a)) - askedAt(decisionOf(b)) ||
        byKey(a, b),
    );
  lanes
    .get("needs-look")!
    .sort((a, b) => lookRank(a) - lookRank(b) || byKey(a, b));
  for (const id of ["working", "idle"] as const)
    lanes.get(id)!.sort((a, b) => {
      const [x, y] = [age(a), age(b)];
      return (x === y ? 0 : x < y ? -1 : 1) || byKey(a, b);
    });
  return LANE_ORDER.map((id) => ({
    id,
    title: LANE_TITLES[id],
    items: lanes.get(id)!,
  }));
}

export interface MachineGroupOrder {
  host: string;
  /** True when the machine's worker scan failed. */
  unscanned: boolean;
  /** This machine's workers, in lane order. */
  items: Extract<LaneItem, { kind: "worker" }>[];
  /** Workers on this machine in the Needs you lane. */
  needsYou: number;
}

/** Machines ordered by their most urgent row, never alphabetically. */
export function machinesByUrgency(lanes: Lane[]): MachineGroupOrder[] {
  const byHost = new Map<string, MachineGroupOrder>();
  for (const lane of lanes)
    for (const item of lane.items) {
      const host = item.kind === "worker" ? item.worker.host : item.host;
      const group = byHost.get(host) ?? {
        host,
        unscanned: false,
        items: [],
        needsYou: 0,
      };
      byHost.set(host, group);
      if (item.kind === "machine") {
        group.unscanned = true;
        continue;
      }
      group.items.push(item);
      if (lane.id === "needs-you") group.needsYou += 1;
    }
  // Map insertion order is the order each machine's first row appeared.
  return [...byHost.values()];
}

const needWord = (n: number) => (n === 1 ? "needs" : "need");

/** The plain header line, in lane order: "3 need you · 1 needs a look · …". */
export function laneSummary(lanes: Lane[]): string {
  const count = (id: LaneId) =>
    lanes.find((lane) => lane.id === id)?.items.length ?? 0;
  const you = count("needs-you");
  const look = count("needs-look");
  return [
    `${you} ${needWord(you)} you`,
    `${look} ${needWord(look)} a look`,
    `${count("working")} working`,
    `${count("idle")} idle`,
  ].join(" · ");
}
