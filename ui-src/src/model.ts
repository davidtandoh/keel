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
export interface Worker {
  host: string;
  pid: number;
  harness: string;
  state: string;
  id?: string;
  worktree?: string;
  branch?: string;
  current_action?: string;
  summary?: string;
  cpu_percent?: number;
  rss_mb?: number;
  last_tool?: string;
  elapsed?: string;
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
export const MAX_PINS = 4;
export const workerKey = (w: Worker) => w.id ?? `${w.host}:${w.pid}`;
export function pinWorker(pins: Worker[], worker: Worker): Worker[] {
  if (pins.some((w) => workerKey(w) === workerKey(worker))) return pins;
  return pins.length < MAX_PINS
    ? [...pins, worker]
    : [...pins.slice(1), worker];
}
export function readPins(value: string | null): Worker[] {
  try {
    const parsed: unknown = JSON.parse(value ?? "[]");
    return Array.isArray(parsed)
      ? parsed.filter(isWorker).slice(0, MAX_PINS)
      : [];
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

/** Activity evidence survives quiet CPU samples; ownership and blocks take precedence. */
export function workerState(worker: Worker): string {
  const state = worker.state.toLowerCase().replaceAll("_", " ");
  if (state.includes("human") || state === "taken over") return "Human Driving";
  if (state.includes("block")) return "Blocked";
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
