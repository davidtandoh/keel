// The fixed vocabulary of the console. Internal slot and harness identifiers
// stay in the API; these are the words an operator reads.
type Words = Record<string, string>;
export const roleNames: Words = {
  control_plane: "Control Plane",
  trace_store: "Trace Store",
  trace_exporter: "Trace Exporter",
};
export const layerNames: Words = {
  delivery: "Delivery",
  knowledge: "Knowledge",
  visibility: "Visibility",
  guardrails: "Guardrails",
  runtime: "Runtime",
};
// The "glass" slot is the worker UI adapter; session_backend manages panes.
export const componentNames: Words = {
  glass: "Worker UI",
  session_backend: "Session Manager",
  knowledge: "Knowledge",
  tracing: "Tracing",
  schedules: "Schedules",
  fleet: "Fleet",
  governor: "Governor",
  secrets: "Secrets",
  front_door: "Inbox Relay",
  voice: "Voice",
  previews: "Previews",
};
// The method backend reports Antigravity and Gemini projections as "gemini".
export const harnessNames: Words = {
  claude: "Claude",
  codex: "Codex",
  gemini: "Gemini / Antigravity",
  kiro: "Kiro",
  "kiro-cli": "Kiro",
  agy: "Antigravity",
  antigravity: "Antigravity",
  cursor: "Cursor",
  "cursor-cli": "Cursor",
};
export const projectionLabels: Words = {
  synced: "In sync",
  drifted: "Drifted",
  local_only: "Local only",
  missing: "Missing",
};
export const harnessName = (id: string) => harnessNames[id] ?? id;
