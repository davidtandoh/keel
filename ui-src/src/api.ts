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
  await acquire(init?.signal);
  try {
    return await readJson(path, init);
  } finally {
    release();
  }
}
async function readJson(path: string, init?: RequestInit): Promise<Row> {
  const response = await fetch(path, {
    ...init,
    signal: AbortSignal.any([
      ...(init?.signal ? [init.signal] : []),
      AbortSignal.timeout(15000),
    ]),
  });
  if (!response.ok)
    throw new Error(
      `Request failed (${response.status}). Check the host or configuration.`,
    );
  const reader = response.body?.getReader();
  if (!reader) return {};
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
    await reader.cancel();
  }
  const buffer = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    buffer.set(chunk, offset);
    offset += chunk.length;
  }
  return object(JSON.parse(new TextDecoder().decode(buffer)));
}
export async function postJson(path: string, body: Row): Promise<Row> {
  const session = await getJson("/api/auth/session");
  if (session.interactive !== true || typeof session.csrf_token !== "string")
    throw new Error("Actions require an interactive loopback console.");
  return getJson(path, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Keel-Token": session.csrf_token,
    },
    body: JSON.stringify(body),
  });
}
/** How long a "pending" probe is polled before it is reported unavailable. */
const PENDING_ATTEMPTS = 40;
const PENDING_INTERVAL_MS = 500;
/** Routes in keel/src/ui.rs that accept `?refresh=1` without returning 404. */
const REFRESHABLE_PATHS = new Set([
  "/api/status",
  "/api/inspect",
  "/api/overview",
  "/api/method",
  "/api/method-evidence",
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
/**
 * Load one API resource. A new `revision` reloads it and keeps the last data
 * on screen meanwhile. `force` asks the server to bypass its probe cache.
 */
export function useResource(path: string, revision = 0, force = false) {
  const [state, setState] = useState<{
    data: Row;
    error: string;
    loading: boolean;
  }>({ data: {}, error: "", loading: true });
  useEffect(() => {
    if (!path) {
      setState({ data: {}, error: "", loading: false });
      return;
    }
    const controller = new AbortController();
    const { signal } = controller;
    setState((s) => ({ ...s, loading: true }));
    (async () => {
      const basePath = path.split("?")[0];
      const canRefresh = force && REFRESHABLE_PATHS.has(basePath);
      const fresh = `${path}${path.includes("?") ? "&" : "?"}refresh=1`;
      let data = await getJson(canRefresh ? fresh : path, { signal });
      // A slow probe answers "pending" first; poll the cached route until it lands.
      for (let n = 0; data.status === "pending" && n < PENDING_ATTEMPTS; n++) {
        await new Promise((resolve) =>
          setTimeout(resolve, PENDING_INTERVAL_MS),
        );
        if (signal.aborted) return;
        data = await getJson(path, { signal });
      }
      if (data.status === "pending") throw new Error("Probe is still running");
      if (!signal.aborted) setState({ data, error: "", loading: false });
    })().catch((error: unknown) => {
      if (!signal.aborted)
        setState((s) => ({
          data: s.data,
          error: error instanceof Error ? error.message : "Unavailable",
          loading: false,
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
