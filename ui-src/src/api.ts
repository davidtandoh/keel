import { useEffect, useState } from "react";
import { object, type Row } from "./model";
const MAX_RESPONSE = 2 * 1024 * 1024;
// Four in-flight requests reserve server capacity for events and terminal traffic.
let active = 0;
const waiting: (() => void)[] = [];
async function acquire(signal?: AbortSignal | null) {
  if (signal?.aborted) throw new DOMException("Aborted", "AbortError");
  if (active < 4) {
    active++;
    return;
  }
  if (waiting.length >= 48)
    throw new Error(
      "Console request queue is full. Refresh after current probes finish.",
    );
  await new Promise<void>((resolve, reject) => {
    const wake = () => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    };
    const onAbort = () => {
      const idx = waiting.indexOf(wake);
      if (idx !== -1) waiting.splice(idx, 1);
      reject(new DOMException("Aborted", "AbortError"));
    };
    signal?.addEventListener("abort", onAbort, { once: true });
    waiting.push(wake);
  });
}
function release() {
  const next = waiting.shift();
  if (next) next();
  else active--;
}
export async function getJson(path: string, init?: RequestInit): Promise<Row> {
  return object(await getJsonValue(path, init));
}
/** Like getJson, but keeps a non-object root (the action catalog is a list). */
export async function getJsonValue(
  path: string,
  init?: RequestInit,
): Promise<unknown> {
  await acquire(init?.signal);
  try {
    return await readJson(path, init);
  } finally {
    release();
  }
}
export class ApiError extends Error {
  readonly path: string;
  readonly status: number;
  constructor(path: string, status: number, message: string) {
    super(message);
    this.name = "ApiError";
    this.path = path;
    this.status = status;
  }
}

const MISSING_LEASE_TEXT =
  /no active|not leased|not held|unknown lease|worker not found/i;

export function isCertainMissingLeaseError(err: unknown): boolean {
  if (err instanceof ApiError) {
    if (!err.path.endsWith("/handback")) return false;
    return err.status === 404 || MISSING_LEASE_TEXT.test(err.message);
  }
  if (err instanceof Error) {
    if (/^Session check unavailable/i.test(err.message)) return false;
    return (
      /Request failed \(404\)/i.test(err.message) ||
      MISSING_LEASE_TEXT.test(err.message)
    );
  }
  return false;
}

async function readBoundedText(response: Response): Promise<string | null> {
  const reader = response.body?.getReader();
  if (!reader) return null;
  const chunks: Uint8Array[] = [];
  let length = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      length += value.length;
      if (length > MAX_RESPONSE)
        throw new Error("Response exceeds the console safety limit.");
      chunks.push(value);
    }
  } finally {
    await reader.cancel().catch(() => {});
  }
  const buffer = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    buffer.set(chunk, offset);
    offset += chunk.length;
  }
  return new TextDecoder().decode(buffer);
}

async function readJson(path: string, init?: RequestInit): Promise<unknown> {
  const response = await fetch(path, {
    ...init,
    signal: AbortSignal.any([
      ...(init?.signal ? [init.signal] : []),
      AbortSignal.timeout(15000),
    ]),
  });
  if (!response.ok) {
    let detail = "";
    try {
      const text = await readBoundedText(response);
      if (text) {
        const parsed = JSON.parse(text);
        if (typeof parsed?.error === "string" && parsed.error) {
          detail = `: ${parsed.error}`;
        }
      }
    } catch {
      /* preserve fallback HTTP error text */
    }
    throw new ApiError(
      path,
      response.status,
      detail
        ? `Request failed (${response.status})${detail}`
        : `Request failed (${response.status}). Check the host or configuration.`,
    );
  }
  const text = await readBoundedText(response);
  if (text === null) return {};
  return JSON.parse(text);
}
async function interactiveToken(signal?: AbortSignal): Promise<string> {
  let session: Row;
  try {
    session = await getJson("/api/auth/session", { signal });
  } catch (err) {
    if (err instanceof ApiError) {
      throw new ApiError(
        "/api/auth/session",
        err.status,
        `Session check unavailable (HTTP ${err.status}).`,
      );
    }
    throw err;
  }
  if (session.interactive !== true || typeof session.csrf_token !== "string")
    throw new Error("Actions require an interactive loopback console.");
  return session.csrf_token;
}
export async function postJson(path: string, body: Row): Promise<Row> {
  const token = await interactiveToken();
  return getJson(path, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Keel-Token": token,
    },
    body: JSON.stringify(body),
  });
}
/** Spec 47 Context Hub actions; the server binds plans to the local operator. */
export const contextHubState = "/api/context-hub/state";
/** Spec 52 patch-loop and churn-hotspot report route. */
export const patchLoopsPath = "/api/patch-loops";
/** Spec 53 on-demand context and context efficiency summary route. */
export const onDemandContextPath = "/api/on-demand-context";
export const contextHubAction = (action: string, body: Row) =>
  postJson(`/api/context-hub/${action}`, body);
/** How long a "pending" probe is polled before it is reported unavailable. */
const PENDING_ATTEMPTS = 40;
const PENDING_INTERVAL_MS = 500;
/** Routes in keel/src/ui.rs that accept `?refresh=1` without returning 404. */
const REFRESHABLE_PATHS = new Set([
  "/api/status",
  "/api/inspect",
  "/api/overview",
  "/api/method",
  "/api/patch-loops",
  "/api/on-demand-context",
  "/api/method-evidence",
  "/api/benchmarks",
  "/api/housekeep",
  "/api/quota",
  "/api/sessions",
  "/api/tracing",
  "/api/advise",
  "/api/traces",
  "/api/projects",
  "/api/factories",
  "/api/ci",
  "/api/workers",
  "/api/network",
  "/api/accounts",
  "/api/coordinators",
  "/api/decisions",
  "/api/loops",
  "/api/slo",
]);
/** Share the refresh allowlist and pending probe polling with manual checks. */
export async function loadResource(
  path: string,
  force: boolean,
  signal: AbortSignal,
) {
  const basePath = path.split("?")[0];
  if (path === contextHubState) {
    const token = await interactiveToken(signal);
    return getJson(path, { signal, headers: { "X-Keel-Token": token } });
  }
  const canRefresh = force && REFRESHABLE_PATHS.has(basePath);
  const fresh = `${path}${path.includes("?") ? "&" : "?"}refresh=1`;
  let data = await getJson(canRefresh ? fresh : path, { signal });
  // A slow probe answers "pending" first; poll the cached route until it lands.
  for (let n = 0; data.status === "pending" && n < PENDING_ATTEMPTS; n++) {
    await new Promise((resolve) => setTimeout(resolve, PENDING_INTERVAL_MS));
    signal.throwIfAborted();
    data = await getJson(path, { signal });
  }
  if (data.status === "pending") throw new Error("Probe is still running");
  return data;
}

let resourceSeq = 0;

/**
 * Load one API resource. A new `revision` reloads it and keeps the last data
 * on screen meanwhile. `force` asks the server to bypass its probe cache.
 * A null or empty `path` disables the resource: nothing is fetched, the last
 * settled data stays readable and the state reports `loading: false`.
 */
export function useResource(path: string | null, revision = 0, force = false) {
  const [state, setState] = useState<{
    data: Row;
    error: string;
    errorStatus?: number | null;
    loading: boolean;
    startedSeq?: number;
    settledSeq?: number;
  }>(() => ({
    data: {},
    error: "",
    errorStatus: null,
    loading: Boolean(path),
    startedSeq: path ? ++resourceSeq : 0,
    settledSeq: 0,
  }));
  useEffect(() => {
    if (!path) {
      setState((s) => (s.loading ? { ...s, loading: false } : s));
      return;
    }
    const controller = new AbortController();
    const { signal } = controller;
    const started = ++resourceSeq;
    setState((s) => ({ ...s, loading: true, startedSeq: started }));
    (async () => {
      const data = await loadResource(path, force, signal);
      if (!signal.aborted)
        setState({
          data,
          error: "",
          errorStatus: null,
          loading: false,
          startedSeq: started,
          settledSeq: ++resourceSeq,
        });
    })().catch((error: unknown) => {
      if (!signal.aborted)
        setState((s) => ({
          data: path === contextHubState ? {} : s.data,
          error: error instanceof Error ? error.message : "Unavailable",
          errorStatus: error instanceof ApiError ? error.status : null,
          loading: false,
          startedSeq: started,
          settledSeq: ++resourceSeq,
        }));
    });
    return () => controller.abort();
  }, [path, revision, force]);
  return state;
}
// EventSource owns reconnect backoff. A bounded server event invalidates snapshots;
// no transcript or terminal bytes accumulate in this global subscription.
export function useFleetEvents() {
  const [revision, setRevision] = useState(0);
  const [connected, setConnected] = useState(false);
  useEffect(() => {
    const source = new EventSource("/api/events");
    source.onopen = () => setConnected(true);
    source.onmessage = () => setRevision((n) => n + 1);
    source.onerror = () => setConnected(false);
    return () => source.close();
  }, []);
  return { revision, connected, refresh: () => setRevision((n) => n + 1) };
}
