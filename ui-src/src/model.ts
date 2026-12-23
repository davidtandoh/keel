import { harnessName } from "./vocab";

export type Row = Record<string, unknown>;
export const object = (value: unknown): Row =>
  value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Row)
    : {};
export const rows = (value: unknown): Row[] =>
  Array.isArray(value) ? value.slice(0, 2000).map(object) : [];
export const label = (value: unknown, fallback = "—"): string =>
  typeof value === "string" || typeof value === "number"
    ? String(value)
    : fallback;
export const LIFECYCLE_STATES = [
  "starting",
  "working",
  "waiting",
  "needs_captain",
  "recovering",
  "stopping",
  "stopped",
  "unknown",
] as const;
export type LifecycleState = (typeof LIFECYCLE_STATES)[number];

const LIFECYCLE_SET = new Set<string>(LIFECYCLE_STATES);

export interface Worker {
  host: string;
  pid: number;
  harness: string;
  state: string;
  lifecycle?: LifecycleState | string;
  project?: string;
  id?: string;
  worktree?: string;
  branch?: string;
  current_action?: string;
  summary?: string;
  cpu_percent?: number;
  rss_mb?: number;
  last_tool?: string;
  elapsed?: string;
  /** Optional backend-supplied command that resumes this session in a terminal. */
  resume_command?: string;
  attach_command?: string;
  /** Context-aware glass handoff metadata and loop lease marker. */
  glass_kind?: string;
  glass_url?: string;
  glass_session?: string;
  has_loop_lease?: boolean;
}
export function isWorker(value: unknown): value is Worker {
  const w = object(value);
  return (
    typeof w.host === "string" &&
    Number.isInteger(w.pid) &&
    Number(w.pid) > 0 &&
    typeof w.harness === "string" &&
    typeof w.state === "string"
  );
}
export const MAX_PINNED_WORKERS = 4;
export const MAX_PINS = MAX_PINNED_WORKERS;
export const workerKey = (w: Worker) => w.id ?? `${w.host}:${w.pid}`;

/** Context-aware external handoff URL for any session adapter when safe HTTP(S). */
export function glassHandoff(
  worker: Worker,
): { label: string; url: string } | null {
  const url =
    typeof worker.glass_url === "string" ? worker.glass_url.trim() : "";
  if (!/^https?:\/\//i.test(url)) return null;
  const kind = (worker.glass_kind ?? "").toLowerCase();
  // "cli" is a plain terminal, so there is no session manager to name.
  const label =
    kind && kind !== "cli"
      ? `Open in ${kind[0].toUpperCase()}${kind.slice(1).replace(/-/g, " ")}`
      : "Open session";
  return { label, url };
}
export function pinWorker(
  pins: Worker[],
  worker: Worker,
  isProtected?: (w: Worker) => boolean,
): Worker[] {
  if (pins.some((w) => workerKey(w) === workerKey(worker))) return pins;
  if (pins.length < MAX_PINNED_WORKERS) return [...pins, worker];
  const protectedPin = (w: Worker) =>
    Boolean(isProtected?.(w)) ||
    workerState(w) === "Human Driving" ||
    Boolean(readCliLease(workerKey(w)));
  const evictIndex = pins.findIndex((w) => !protectedPin(w));
  if (evictIndex >= 0) {
    return [
      ...pins.slice(0, evictIndex),
      ...pins.slice(evictIndex + 1),
      worker,
    ];
  }
  // All pinned panes are protected (active lease or busy operation): refuse 5th pane.
  return pins;
}
export function readPins(value: string | null): Worker[] {
  try {
    const parsed: unknown = JSON.parse(value ?? "[]");
    if (!Array.isArray(parsed)) return [];
    const valid = parsed.filter(isWorker);
    if (valid.length <= MAX_PINNED_WORKERS) return valid;
    const leases = readCliLeases();
    const isActive = (w: Worker) =>
      workerState(w) === "Human Driving" || Boolean(leases[workerKey(w)]);
    const protectedPins = valid.filter(isActive);
    const unprotectedPins = valid.filter((w) => !isActive(w));
    return [...protectedPins, ...unprotectedPins].slice(0, MAX_PINNED_WORKERS);
  } catch {
    return [];
  }
}
export function fuzzyMatch(text: string, query: string): boolean {
  let at = 0;
  const haystack = text.toLocaleLowerCase();
  for (const char of query.toLocaleLowerCase().trim()) {
    at = haystack.indexOf(char, at);
    if (at < 0) return false;
    at++;
  }
  return true;
}
export function parseDiff(
  diff: string,
): { kind: "header" | "add" | "remove" | "context"; text: string }[] {
  return diff
    .slice(0, 256 * 1024)
    .split("\n")
    .slice(0, 2000)
    .map((text) => ({
      text,
      kind: /^(\+\+\+|---|@@|diff )/.test(text)
        ? "header"
        : text.startsWith("+")
          ? "add"
          : text.startsWith("-")
            ? "remove"
            : "context",
    }));
}
export function stored(key: string, fallback: string): string {
  try {
    return localStorage.getItem(key) ?? fallback;
  } catch {
    return fallback;
  }
}
export function persist(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* Private browsing may disable storage. The current view still works. */
  }
}

/** Fail-closed parser for Spec 40 worker lifecycle states. */
export function parseLifecycleState(raw: unknown): LifecycleState | null {
  if (typeof raw !== "string") return null;
  return LIFECYCLE_SET.has(raw) ? (raw as LifecycleState) : "unknown";
}

export const LIFECYCLE_LABELS: Record<LifecycleState, string> = {
  starting: "Starting",
  working: "Working",
  waiting: "Waiting",
  needs_captain: "Needs you",
  recovering: "Recovering",
  stopping: "Stopping",
  stopped: "Stopped",
  unknown: "Unknown",
};

/** Resolve canonical lifecycle state, falling back cleanly for legacy fixtures. */
export function workerLifecycle(worker: Worker): LifecycleState {
  const parsed = parseLifecycleState(worker.lifecycle);
  if (parsed !== null) return parsed;
  const legacy = workerState(worker);
  if (legacy === "Human Driving" || legacy === "Blocked")
    return "needs_captain";
  if (legacy === "Working") return "working";
  if (legacy === "Idle") return "waiting";
  return "unknown";
}

/** Activity evidence survives quiet CPU samples; ownership and blocks take precedence. */
export function workerState(worker: Worker): string {
  const state = worker.state.toLowerCase().replaceAll("_", " ");
  if (state.includes("human") || state === "taken over") return "Human Driving";
  if (state.includes("block")) return "Blocked";
  const parsedLifecycle = parseLifecycleState(worker.lifecycle);
  if (parsedLifecycle !== null) return LIFECYCLE_LABELS[parsedLifecycle];
  const action = worker.current_action ?? "";
  if (/^(thinking|running|editing|reporting error)\b/i.test(action))
    return "Working";
  if (
    /^producing output\b/i.test(action) &&
    (state === "working" ||
      state === "running" ||
      (typeof worker.cpu_percent === "number" && worker.cpu_percent >= 1))
  )
    return "Working";
  if (/^(idle|waiting for user)\b/i.test(action)) return "Idle";
  return state === "working" || state === "running" ? "Working" : "Idle";
}

/**
 * The one status word a worker row and its detail pane show: an open
 * decision wins, then operator control, then the probe's state.
 */
export function workerStatus(
  worker: Worker,
  hasDecision: boolean,
  controlled: boolean,
): string {
  const state = workerState(worker);
  const failed = /fail/i.test(worker.state);
  if (hasDecision || (state === "Needs you" && !failed)) return "Needs you";
  if (controlled) return "You're in control";
  if (state === "Human Driving") return "Handed back";
  return failed ? "Failed" : state;
}

/** What the worker is doing in a few words, or its harness when unknown. */
export const workerSummary = (worker: Worker): string =>
  (typeof worker.summary === "string" && worker.summary.trim()) ||
  harnessName(worker.harness);

/** Who controls a worker. Studio only reserves a CLI lease; it never types. */
export const controllerLabel = (human: boolean) =>
  human ? "You're in control" : "Agent driving";

export interface ServerMode {
  label: string;
  tone: string;
  /** Null while `/api/auth/session` has not answered. */
  interactive: boolean | null;
  detail: string;
}
/** The console's write mode from `/api/auth/session`. */
export function serverMode(session: unknown): ServerMode {
  const value = object(session);
  if (!Object.keys(value).length)
    return {
      label: "Checking mode…",
      tone: "",
      interactive: null,
      detail: "Reading the console session.",
    };
  return value.interactive === true
    ? {
        label: "Local interactive",
        tone: "good",
        interactive: true,
        detail: "Confirm before taking control or making changes.",
      }
    : {
        label: "Read-only",
        tone: "",
        interactive: false,
        detail:
          "This console cannot reserve CLI control. Open keel ui on the host's loopback address.",
      };
}

/** Mirrors `keel::ui::sanitize_milestone_key` and `TakeoverGate::at_home`. */
export function sanitizeMilestoneKey(raw: string): string | null {
  const key = raw
    .split("")
    .map((ch) => (/^[a-z0-9_-]$/i.test(ch) ? ch.toLowerCase() : "-"))
    .join("")
    .replace(/^-+|-+$/g, "");
  return /^[a-z0-9][a-z0-9_-]{1,63}$/.test(key) ? key : null;
}

export const CLI_LEASES_KEY = "keel.cli_leases";
const MAX_CLI_LEASES = 16;

export interface CliLeaseRecord {
  milestone: string;
  reservedAt: number;
  resumeCommand?: string;
  reason?: string;
}

const commandText = (value: unknown): string | null =>
  typeof value === "string" &&
  value.trim() &&
  value.length <= 400 &&
  !/[\r\n\0]/.test(value)
    ? value.trim()
    : null;

function sessionGet(key: string): string | null {
  try {
    return window.sessionStorage.getItem(key);
  } catch {
    return null;
  }
}

function sessionSet(key: string, value: string | null) {
  try {
    if (value === null) window.sessionStorage.removeItem(key);
    else window.sessionStorage.setItem(key, value);
  } catch {
    /* Private browsing may disable storage. */
  }
}

export function readCliLeases(): Record<string, CliLeaseRecord> {
  const raw = sessionGet(CLI_LEASES_KEY);
  if (!raw) return {};
  try {
    const parsed = object(JSON.parse(raw));
    const entries: [string, CliLeaseRecord][] = [];
    for (const [key, val] of Object.entries(parsed)) {
      if (!key || key.length > 96) continue;
      const row = object(val);
      const milestone =
        typeof row.milestone === "string"
          ? sanitizeMilestoneKey(row.milestone)
          : null;
      const reservedAt =
        typeof row.reservedAt === "number" && Number.isFinite(row.reservedAt)
          ? row.reservedAt
          : 0;
      if (!milestone || !reservedAt) continue;
      const resumeCommand = commandText(row.resumeCommand) ?? undefined;
      const reason =
        typeof row.reason === "string" && row.reason.trim()
          ? row.reason.trim().slice(0, 240)
          : undefined;
      entries.push([
        key,
        {
          milestone,
          reservedAt,
          ...(resumeCommand ? { resumeCommand } : {}),
          ...(reason ? { reason } : {}),
        },
      ]);
    }
    entries.sort((a, b) => b[1].reservedAt - a[1].reservedAt);
    return Object.fromEntries(entries.slice(0, MAX_CLI_LEASES));
  } catch {
    return {};
  }
}

export function readCliLease(key: string): CliLeaseRecord | null {
  return readCliLeases()[key] ?? null;
}

export function writeCliLease(key: string, record: CliLeaseRecord): void {
  const milestone = sanitizeMilestoneKey(record.milestone);
  if (!key || key.length > 96 || !milestone) return;
  const current = readCliLeases();
  const resumeCommand = commandText(record.resumeCommand) ?? undefined;
  const reason =
    typeof record.reason === "string" && record.reason.trim()
      ? record.reason.trim().slice(0, 240)
      : undefined;
  current[key] = {
    milestone,
    reservedAt: Number.isFinite(record.reservedAt)
      ? record.reservedAt
      : Date.now(),
    ...(resumeCommand ? { resumeCommand } : {}),
    ...(reason ? { reason } : {}),
  };
  const bounded = Object.entries(current)
    .sort((a, b) => b[1].reservedAt - a[1].reservedAt)
    .slice(0, MAX_CLI_LEASES);
  sessionSet(CLI_LEASES_KEY, JSON.stringify(Object.fromEntries(bounded)));
}

export function clearCliLease(key: string): void {
  const current = readCliLeases();
  if (!(key in current)) return;
  delete current[key];
  const entries = Object.entries(current);
  sessionSet(
    CLI_LEASES_KEY,
    entries.length ? JSON.stringify(Object.fromEntries(entries)) : null,
  );
}

// Harness commands that reopen a recent session interactively in its worktree.
const RESUME: Record<string, string> = {
  claude: "claude --continue",
  codex: "codex resume --last",
  "kiro-cli": "kiro-cli chat --resume",
};

export interface AttachPreview {
  command: string;
  source: "backend" | "generated";
  note: string;
}
/**
 * The command an operator runs in their own terminal after Studio reserves a
 * CLI lease. A backend-supplied resume command wins; otherwise the preview is
 * generated from the harness and labelled as a session-reopening convenience command.
 */
export function attachPreview(worker: Worker, receipt?: Row): AttachPreview {
  const supplied = [
    receipt?.resume_command,
    receipt?.attach_command,
    worker.resume_command,
    worker.attach_command,
  ]
    .map(commandText)
    .find(Boolean);
  if (supplied)
    return {
      command: supplied,
      source: "backend",
      note: `Reported by the session backend. Run it on ${worker.host}.`,
    };
  const where = worker.worktree
    ? `in the ${worker.worktree} worktree on ${worker.host}`
    : `in the worker's worktree on ${worker.host}`;
  const resume = RESUME[worker.harness];
  if (resume)
    return {
      command: resume,
      source: "generated",
      note: `Session-reopen command for ${harnessName(worker.harness)} (generated). Targets a recent session ${where} and cannot guarantee attaching to exact worker process PID ${worker.pid} unless the backend supplies resume_command.`,
    };
  return {
    command: "",
    source: "generated",
    note: `${harnessName(worker.harness)} reports no resume command. Find PID ${worker.pid} ${where} and switch to its terminal.`,
  };
}
