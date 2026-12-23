// Unified Setup Hub modal: Tracing & Agents, Retro & Schedules, and Method Kit & Skills.
import { useEffect, useRef, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import * as Tabs from "@radix-ui/react-tabs";
import { getJson, postJson } from "../api";
import { L0_BUDGET_LINES } from "../console/model";
import type { SetupHubTab } from "../console/store";
import type { Row } from "../model";
import { Command, InfoTip, Pill, Tags } from "./kit";
import { useReturnFocus } from "../lib/returnFocus";

interface HostSummary {
  id: string;
  profile: string;
  connection_kind: string;
  tracing_endpoint?: string | null;
}

interface HarnessHint {
  agent: "claude" | "codex" | "antigravity" | "kiro";
  config_present: boolean;
  config_path?: string | null;
  configured: boolean;
}

interface DetectedKitRoot {
  path: string;
  label: string;
  has_core_md: boolean;
  has_skills_dir: boolean;
  skill_count: number;
}

/**
 * One `available_backends` entry (Rust `TraceBackendRecipe`); unknown fields
 * are ignored. `requires` holds `a|b` alternative groups; a group listed in
 * `missing_prerequisites` was not found on PATH.
 */
export interface TraceBackend {
  id: string;
  engine?: string;
  label?: string;
  mode?: string;
  tier?: string;
  description?: string;
  requires?: string[];
  missing_prerequisites?: string[];
  prerequisites_met?: boolean;
}

/**
 * Fallback when an older server omits `available_backends`.
 * owner: Studio Setup Hub · provenance: Spec 32 tracing tiers ·
 * discovery_gap: servers before Spec 32 do not advertise backends.
 */
export const FALLBACK_BACKENDS: TraceBackend[] = [
  {
    id: "local",
    mode: "local",
    description: "Harness transcripts and ~/.keel/traces/*.jsonl. No server.",
  },
  {
    id: "keel-hub",
    mode: "hub",
    description: "Pure-Rust OTLP collector on an always-on box.",
  },
  { id: "langfuse", mode: "addon", requires: ["docker"] },
  { id: "phoenix", mode: "addon", requires: ["docker|uv|python3"] },
  { id: "mlflow", mode: "addon", requires: ["mlflow|uv|python3"] },
  { id: "otlp", mode: "addon", requires: [] },
];
const BACKEND_NAMES: Record<string, string> = {
  local: "Local",
  "keel-hub": "Keel Hub",
  langfuse: "Langfuse",
  phoenix: "Phoenix",
  mlflow: "MLflow",
  otlp: "OTLP",
};
export type BackendMode = "local" | "hub" | "addon";
export const backendEngine = (b: TraceBackend) => b.engine || b.id;
export function backendMode(b: TraceBackend): BackendMode {
  const raw = String(b.mode ?? b.tier ?? "").toLowerCase();
  const id = backendEngine(b);
  if (raw.includes("local") || raw === "day0" || (!raw && id === "local"))
    return "local";
  if (raw.includes("hub") || (!raw && id === "keel-hub")) return "hub";
  return "addon";
}
const MODES: { id: BackendMode; title: string; note: string }[] = [
  { id: "local", title: "Local", note: "Day-0 default · zero server" },
  { id: "hub", title: "Keel Hub", note: "Always-on box · tailnet-only" },
  { id: "addon", title: "External add-on", note: "Bring your own store" },
];
/** Prerequisite pills; presence is known only when the server checked PATH. */
export function prereqs(
  b: TraceBackend,
): { name: string; present?: boolean }[] {
  const missing = Array.isArray(b.missing_prerequisites)
    ? b.missing_prerequisites.map(String)
    : null;
  return (Array.isArray(b.requires) ? b.requires : []).map((group) => {
    const name = String(group).split("|").join(" or ");
    const present =
      missing != null
        ? !missing.includes(String(group))
        : b.prerequisites_met === true
          ? true
          : undefined;
    return { name, present };
  });
}

/** One composable Method Pack asset (Spec 36 `method.pack`). */
export interface PackAsset {
  id: string;
  name?: string;
  summary?: string;
  l0_lines?: number;
  selected?: boolean;
  installed?: boolean;
}
export interface PackCategory {
  id: string;
  label?: string;
  assets?: PackAsset[];
}
export interface MethodPack {
  /** Root the server scanned for this inventory, when advertised. */
  kit_root?: string | null;
  effective_kit_root?: string | null;
  l0_line_budget?: number;
  estimated_l0_lines?: number;
  estimated_l0_tokens?: number;
  categories?: PackCategory[];
}

/** The L0 budget when an older server omits it (Spec 36: `<= 100` lines). */
export const DEFAULT_L0_BUDGET = L0_BUDGET_LINES;
/**
 * Tokens per line when the server sends no estimate to derive a ratio from.
 * Matches Rust `method_pack.rs` (`estimated_l0_lines * 13`).
 */
const FALLBACK_TOKENS_PER_LINE = 13;
/** The built-in design asset; Rust `method_pack.rs` `QUIET`. */
export const QUIET_CRAFT_ASSET = "design-pack-quiet-craft";

const normRoot = (path: string | null | undefined) =>
  String(path ?? "")
    .trim()
    .replace(/\/+$/, "");

/**
 * Live L0 cost of a pack selection. The token ratio follows the server's own
 * estimate so the UI never keeps a second tokenizer.
 */
export function packBudget(pack: MethodPack, selected: ReadonlySet<string>) {
  const budget =
    typeof pack.l0_line_budget === "number" && pack.l0_line_budget > 0
      ? pack.l0_line_budget
      : DEFAULT_L0_BUDGET;
  let lines = 0;
  for (const category of pack.categories ?? [])
    for (const asset of category.assets ?? [])
      if (selected.has(asset.id)) lines += Number(asset.l0_lines) || 0;
  const serverLines = Number(pack.estimated_l0_lines) || 0;
  const serverTokens = Number(pack.estimated_l0_tokens) || 0;
  const ratio =
    serverLines > 0 && serverTokens > 0
      ? serverTokens / serverLines
      : FALLBACK_TOKENS_PER_LINE;
  return {
    budget,
    lines,
    tokens: Math.round(lines * ratio),
    over: lines > budget,
  };
}

interface SetupHubState {
  config_path?: string | null;
  /** `config_path` with the home prefix shown as `~`. */
  display_config_path?: string | null;
  config_exists: boolean;
  config_digest: string;
  rung?: number | null;
  hosts: HostSummary[];
  tracing: {
    configured: boolean;
    primary_host?: string | null;
    engine?: string | null;
    port?: number | null;
    endpoint?: string | null;
    export_from: string[];
    experiment_id?: string | null;
    available_backends?: TraceBackend[];
    availability: {
      collectors_on_path: string[];
      harness_hints: HarnessHint[];
      default_loopback_endpoint: string;
    };
  };
  schedules: {
    count: number;
    presets_configured: string[];
    items: { id: string; host: string; kind: string; cron: string }[];
  };
  method: {
    configured: boolean;
    kit_root?: string | null;
    /** The root the pack inventory was actually scanned from. */
    effective_kit_root?: string | null;
    skill_roots: string[];
    traces_path?: string | null;
    playbooks_path?: string | null;
    detected_kits: DetectedKitRoot[];
    pack?: MethodPack | null;
  };
}

interface SetupPlanResponse {
  plan_id: string;
  action_id: string;
  summary: string;
  command_preview: string;
  affected_paths: string[];
  expires_utc: string;
  preview?: {
    rendered_yaml?: string;
    warnings?: string[];
    agent_previews?: { agent: string; config_path: string; snippet: string }[];
    schedule_previews?: {
      id: string;
      host: string;
      kind: string;
      cron: string;
      recommended_platform: string;
      launchd_plist: string;
      systemd_service: string;
      systemd_timer: string;
    }[];
    [key: string]: unknown;
  };
}

const AGENT_OPTIONS: {
  id: "claude" | "codex" | "antigravity" | "kiro";
  label: string;
}[] = [
  { id: "claude", label: "Claude" },
  { id: "codex", label: "Codex" },
  { id: "antigravity", label: "Antigravity" },
  { id: "kiro", label: "Kiro" },
];

const SCHEDULE_PRESETS: {
  id: "hygiene_cleanup" | "backpass_review" | "tool_drift_check";
  label: string;
  detail: string;
}[] = [
  {
    id: "hygiene_cleanup",
    label: "Hygiene cleanup",
    detail: "Weekly safe cache & worktree cleanup (Sundays 04:00 UTC)",
  },
  {
    id: "backpass_review",
    label: "Retro review",
    detail: "Daily skill & instruction hygiene audit (02:00 UTC)",
  },
  {
    id: "tool_drift_check",
    label: "Tool drift check",
    detail: "Weekly cross-host harness version check (Wednesdays 09:00 UTC)",
  },
];

export function SetupHubModal({
  open,
  initialTab = "tracing",
  onOpenChange,
  interactive,
  onApplied,
}: {
  open: boolean;
  initialTab?: SetupHubTab;
  onOpenChange: (open: boolean) => void;
  interactive: boolean;
  onApplied: () => void;
}) {
  const returnFocus = useReturnFocus();
  const [tab, setTab] = useState<SetupHubTab>(initialTab);
  const [loading, setLoading] = useState(false);
  const [state, setState] = useState<SetupHubState | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [plan, setPlan] = useState<SetupPlanResponse | null>(null);
  const [receipt, setReceipt] = useState<{
    status: string;
    summary: string;
    output_preview?: string;
  } | null>(null);

  // Tracing tab fields
  const [primaryHost, setPrimaryHost] = useState("local");
  const [engine, setEngine] = useState("local");
  const [endpoint, setEndpoint] = useState("");
  const [experimentId, setExperimentId] = useState("");
  const [enabledAgents, setEnabledAgents] = useState<string[]>([
    "claude",
    "codex",
    "antigravity",
  ]);
  const [exportFrom, setExportFrom] = useState<string[]>([]);
  // Fields the operator typed this session; untouched ones are never sent so
  // the server keeps distinct ingest_url / ui_url routes.
  const [dirty, setDirty] = useState<{
    endpoint: boolean;
    experiment: boolean;
  }>({ endpoint: false, experiment: false });

  // Schedules tab fields
  const [presets, setPresets] = useState<string[]>([
    "hygiene_cleanup",
    "backpass_review",
  ]);
  const [schedHost, setSchedHost] = useState("");
  const [replaceSchedules, setReplaceSchedules] = useState(false);
  const [backpassDryRun, setBackpassDryRun] = useState(false);

  // Method kit tab fields
  const [kitRoot, setKitRoot] = useState("");
  const [skillRootsText, setSkillRootsText] = useState("");
  const [tracesPath, setTracesPath] = useState("");
  const [playbooksPath, setPlaybooksPath] = useState("");
  const [packSelected, setPackSelected] = useState<Set<string>>(new Set());
  // Bumped after an applied Method change so the asset inventory is rescanned.
  const [reloadSeq, setReloadSeq] = useState(0);
  const reloadingRef = useRef(false);
  const backendRef = useRef<HTMLFieldSetElement>(null);

  useEffect(() => {
    if (open) setTab(initialTab);
  }, [open, initialTab]);

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    const reloading = reloadingRef.current;
    reloadingRef.current = false;
    if (!reloading) {
      setLoading(true);
      setError("");
      setPlan(null);
      setReceipt(null);
    }
    void getJson("/api/setup/state")
      .then((raw) => {
        if (cancelled) return;
        const data = raw as unknown as SetupHubState;
        setState(data);
        const hosts = data.hosts ?? [];
        setPrimaryHost(data.tracing?.primary_host || hosts[0]?.id || "local");
        setEngine(data.tracing?.engine || "local");
        setEndpoint(data.tracing?.endpoint ?? "");
        setExperimentId(data.tracing?.experiment_id ?? "");
        setDirty({ endpoint: false, experiment: false });
        const hints = data.tracing?.availability?.harness_hints ?? [];
        const preselected = hints
          .filter((h) => h.configured || h.config_present)
          .map((h) => h.agent);
        if (preselected.length) setEnabledAgents(preselected);
        // Keep every saved exporter, including ones the remote-host list
        // hides, so an unrelated tracing edit never drops one.
        setExportFrom(data.tracing?.export_from ?? []);

        const existingPresets = data.schedules?.presets_configured ?? [];
        if (existingPresets.length) setPresets(existingPresets);

        setKitRoot(
          data.method?.effective_kit_root ??
            data.method?.pack?.effective_kit_root ??
            data.method?.pack?.kit_root ??
            data.method?.kit_root ??
            "",
        );
        setSkillRootsText((data.method?.skill_roots ?? []).join("\n"));
        setTracesPath(data.method?.traces_path ?? "");
        setPlaybooksPath(data.method?.playbooks_path ?? "");
        setPackSelected(
          new Set(
            (data.method?.pack?.categories ?? []).flatMap((category) =>
              (category.assets ?? [])
                .filter((asset) => asset.selected)
                .map((asset) => asset.id),
            ),
          ),
        );
      })
      .catch((err) => {
        if (!cancelled) {
          setError(
            err instanceof Error
              ? err.message
              : "Could not load Setup Hub state.",
          );
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [open, reloadSeq]);

  const planEpochRef = useRef(0);
  // True while a preview request is in flight (not while confirming).
  const previewPendingRef = useRef(false);

  function clearDraftStatus() {
    planEpochRef.current += 1;
    // A draft change orphans any in-flight preview; its result is discarded,
    // so release the Preview button now instead of waiting on a stale epoch.
    if (previewPendingRef.current) {
      previewPendingRef.current = false;
      setBusy(false);
    }
    setError("");
    setPlan(null);
    setReceipt(null);
  }

  async function requestPlan(actionId: string, params: Row) {
    const epoch = ++planEpochRef.current;
    previewPendingRef.current = true;
    setBusy(true);
    setError("");
    setPlan(null);
    setReceipt(null);
    try {
      const res = (await postJson("/api/actions/plan", {
        action_id: actionId,
        params,
      })) as unknown as SetupPlanResponse;
      if (epoch === planEpochRef.current) {
        setPlan(res);
      }
    } catch (err) {
      if (epoch === planEpochRef.current) {
        setError(err instanceof Error ? err.message : "Could not create plan.");
      }
    } finally {
      if (epoch === planEpochRef.current) {
        previewPendingRef.current = false;
        setBusy(false);
      }
    }
  }

  async function confirmPlan() {
    if (!plan) return;
    setBusy(true);
    setError("");
    try {
      const res = (await postJson("/api/actions/confirm", {
        plan_id: plan.plan_id,
      })) as { status: string; summary: string; output_preview?: string };
      setReceipt(res);
      const applied = plan.action_id;
      setPlan(null);
      if (res.status === "succeeded") {
        onApplied();
        if (
          applied === "setup.method_root" ||
          applied === "setup.method_pack"
        ) {
          reloadingRef.current = true;
          setReloadSeq((value) => value + 1);
        }
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to apply setup.");
    } finally {
      setBusy(false);
    }
  }

  function toggleValue(list: string[], value: string): string[] {
    return list.includes(value)
      ? list.filter((item) => item !== value)
      : [...list, value];
  }

  const hosts = state?.hosts ?? [];
  const localHosts = hosts.filter((h) => h.connection_kind === "local");
  const isLocalEngine = engine === "local";
  const hostChoices: { id: string; profile: string }[] = isLocalEngine
    ? localHosts.length
      ? localHosts
      : [{ id: "local", profile: "laptop" }]
    : hosts.length
      ? hosts
      : [{ id: "local", profile: "laptop" }];
  const remoteExportHosts = isLocalEngine
    ? []
    : hosts.filter(
        (h) =>
          h.id !== primaryHost &&
          h.id !== "local" &&
          h.connection_kind !== "local",
      );
  const loadedEngine = state?.tracing?.engine || "local";

  /**
   * Switch backend without carrying the previous backend's routing: untouched
   * endpoint / experiment fields reset (restored when returning to the saved
   * backend) and Local moves to a local host with no exporters.
   */
  function selectEngine(next: string) {
    if (next === engine) return;
    setEngine(next);
    const saved = next === loadedEngine;
    if (!dirty.endpoint)
      setEndpoint(saved ? (state?.tracing?.endpoint ?? "") : "");
    if (!dirty.experiment)
      setExperimentId(saved ? (state?.tracing?.experiment_id ?? "") : "");
    if (next === "local") {
      const current = hosts.find((h) => h.id === primaryHost);
      if (current?.connection_kind !== "local")
        setPrimaryHost(localHosts[0]?.id ?? "local");
      setExportFrom([]);
      if (!dirty.endpoint) setEndpoint("");
    } else if (saved) {
      setExportFrom(state?.tracing?.export_from ?? []);
    }
    clearDraftStatus();
  }
  const hints = state?.tracing?.availability?.harness_hints ?? [];
  const detectedKits = state?.method?.detected_kits ?? [];
  const collectors = state?.tracing?.availability?.collectors_on_path ?? [];
  const advertised = state?.tracing?.available_backends;
  const backends =
    Array.isArray(advertised) && advertised.length
      ? advertised
      : FALLBACK_BACKENDS;
  const selectedBackend = backends.find((b) => backendEngine(b) === engine);
  const selectedMode = selectedBackend ? backendMode(selectedBackend) : "addon";
  const configPath =
    state?.display_config_path ??
    state?.config_path ??
    "~/.config/keel/fleet.yaml";
  const bootstrapCommand = `keel tracing bootstrap --backend ${engine} --host ${primaryHost || "local"} --config ${configPath} --dry-run`;
  const pack = state?.method?.pack ?? null;
  const packCategories = (pack?.categories ?? []).filter(
    (category) => (category.assets ?? []).length > 0,
  );
  const meter = pack ? packBudget(pack, packSelected) : null;
  // The root the listed assets came from; a different typed root has not
  // been scanned, so its asset IDs cannot be trusted for a pack preview.
  const scannedRoot = normRoot(
    state?.method?.effective_kit_root ??
      pack?.effective_kit_root ??
      pack?.kit_root ??
      state?.method?.kit_root,
  );
  const packStale =
    packCategories.length > 0 &&
    normRoot(kitRoot) !== "" &&
    normRoot(kitRoot) !== scannedRoot;

  function focusBackends() {
    const target =
      backendRef.current?.querySelector<HTMLInputElement>("input:checked") ??
      backendRef.current?.querySelector<HTMLInputElement>("input");
    target?.focus();
    backendRef.current?.scrollIntoView?.({ block: "nearest" });
  }

  function planTracing(agents: string[] = enabledAgents) {
    const params: Row = {
      primary_host: primaryHost || "local",
      engine,
      enabled_agents: agents,
      // Hidden saved exporters (not offered as remote checkboxes) are kept.
      export_from: isLocalEngine
        ? []
        : exportFrom.filter((id) => id !== primaryHost),
    };
    // Send only edited routing: an unchanged endpoint would overwrite the
    // saved ingest_url / ui_url pair, and a stale one would retarget a new backend.
    if (dirty.endpoint && endpoint.trim()) params.endpoint = endpoint.trim();
    const keepExperiment = engine === loadedEngine && experimentId.trim();
    if ((dirty.experiment || keepExperiment) && experimentId.trim())
      params.experiment_id = experimentId.trim();
    void requestPlan("setup.tracing", params);
  }

  function planSchedules() {
    const params: Row = {
      presets,
      replace: replaceSchedules,
    };
    if (schedHost) params.host = schedHost;
    void requestPlan("setup.schedules", params);
  }

  function planMethod() {
    const skillRoots = skillRootsText
      .split(/[\n,]/)
      .map((item) => item.trim())
      .filter(Boolean);
    const params: Row = {
      skill_roots: skillRoots,
    };
    if (kitRoot.trim()) params.kit_root = kitRoot.trim();
    if (tracesPath.trim()) params.traces_path = tracesPath.trim();
    if (playbooksPath.trim()) params.playbooks_path = playbooksPath.trim();
    void requestPlan("setup.method_root", params);
  }

  function planMethodPack() {
    const params: Row = {
      selected_assets: packCategories.flatMap((category) =>
        (category.assets ?? [])
          .filter((asset) => packSelected.has(asset.id))
          .map((asset) => asset.id),
      ),
      // One source of truth: the Quiet Craft asset checkbox.
      enable_quiet_craft: packSelected.has(QUIET_CRAFT_ASSET),
    };
    if (kitRoot.trim()) params.kit_root = kitRoot.trim();
    void requestPlan("setup.method_pack", params);
  }

  /** The tab's primary preview, drawn in the shared footer. */
  const primaryAction: { label: string; run: () => void; disabled?: boolean } =
    tab === "tracing"
      ? { label: "Preview Tracing Plan", run: () => planTracing() }
      : tab === "schedules"
        ? {
            label: "Preview Schedules Plan",
            run: planSchedules,
            disabled: presets.length === 0,
          }
        : packCategories.length > 0 && !packStale
          ? { label: "Preview Method Pack", run: planMethodPack }
          : { label: "Preview Method Plan", run: planMethod };

  return (
    <Dialog.Root
      open={open}
      onOpenChange={(next) => {
        onOpenChange(next);
        if (!next) clearDraftStatus();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="overlay" />
        <Dialog.Content
          className="modal onboard-modal setup-hub-modal"
          {...returnFocus}
        >
          <header className="modal-head">
            <div>
              <p className="eyebrow">Setup Hub</p>
              <Dialog.Title>Configure Keel Studio</Dialog.Title>
            </div>
            <Dialog.Close asChild>
              <button
                type="button"
                className="modal-dismiss"
                aria-label="Dismiss Setup Hub"
              >
                ✕
              </button>
            </Dialog.Close>
          </header>
          <Dialog.Description className="hint">
            Configure tracing, maintenance schedules, and optional Method kit /
            skill roots. Every change previews YAML diffs before writing{" "}
            <code>{configPath}</code>.
          </Dialog.Description>

          {!interactive && (
            <p className="hint warn" role="status">
              Setup changes require an interactive loopback console. Open Studio
              on loopback to apply configuration changes.
            </p>
          )}

          {loading ? (
            <p className="hint">Loading Setup Hub configuration…</p>
          ) : (
            <Tabs.Root
              value={tab}
              onValueChange={(next) => {
                setTab(next as SetupHubTab);
                clearDraftStatus();
              }}
            >
              <Tabs.List className="setup-tabs" aria-label="Setup Hub domains">
                <Tabs.Trigger value="tracing">
                  Tracing &amp; Agents
                </Tabs.Trigger>
                <Tabs.Trigger value="schedules">
                  Retro &amp; Schedules
                </Tabs.Trigger>
                <Tabs.Trigger value="method">
                  Method Kit &amp; Skills
                </Tabs.Trigger>
              </Tabs.List>

              <Tabs.Content value="tracing" className="setup-panel">
                <Tags>
                  {state?.tracing?.configured ? (
                    <Pill tone="good">Tracing configured</Pill>
                  ) : (
                    <button
                      type="button"
                      className="pill warn pill-action"
                      title="Choose a trace backend below"
                      onClick={focusBackends}
                    >
                      Tracing unconfigured
                    </button>
                  )}
                  {!state?.tracing?.configured && (
                    <span className="hint">
                      Pick a backend, then preview the plan.
                    </span>
                  )}
                  {collectors.length > 0 && (
                    <Pill>Collectors: {collectors.join(", ")}</Pill>
                  )}
                </Tags>
                <fieldset className="backend-modes" ref={backendRef}>
                  <legend className="eyebrow title-with-tip">
                    Trace backend
                    <InfoTip
                      label="Trace backends"
                      text="Local reads transcripts on this machine. Keel Hub collects OTLP on one always-on host. Add-ons forward to an external store you run."
                    />
                  </legend>
                  {MODES.map((mode) => {
                    const members = backends.filter(
                      (b) => backendMode(b) === mode.id,
                    );
                    if (!members.length) return null;
                    return (
                      <div
                        key={mode.id}
                        className="backend-mode"
                        role="radiogroup"
                        aria-label={mode.title}
                      >
                        <span>
                          <strong>{mode.title}</strong>{" "}
                          <span className="hint">· {mode.note}</span>
                        </span>
                        <div className="setup-check-grid">
                          {members.map((b) => {
                            const id = backendEngine(b);
                            return (
                              <label key={id} className="onboard-consent">
                                <input
                                  type="radio"
                                  name="trace-backend"
                                  value={id}
                                  checked={engine === id}
                                  onChange={() => selectEngine(id)}
                                />
                                <span>
                                  {b.label || BACKEND_NAMES[id] || id}
                                </span>
                              </label>
                            );
                          })}
                        </div>
                        {selectedBackend &&
                          backendMode(selectedBackend) === mode.id &&
                          selectedBackend.description && (
                            <span className="hint">
                              {selectedBackend.description}
                            </span>
                          )}
                      </div>
                    );
                  })}
                </fieldset>
                {selectedMode !== "local" && (
                  <div className="setup-checks">
                    <Tags>
                      {selectedMode === "hub" && (
                        <>
                          <Pill>{primaryHost || "local"}</Pill>
                          <Pill>tailnet-only</Pill>
                        </>
                      )}
                      {selectedBackend &&
                        prereqs(selectedBackend).map((p) => (
                          <Pill
                            key={p.name}
                            tone={
                              p.present === true
                                ? "good"
                                : p.present === false
                                  ? "warn"
                                  : ""
                            }
                          >
                            {p.name}
                          </Pill>
                        ))}
                    </Tags>
                    <Command text={bootstrapCommand} />
                  </div>
                )}
                <div className="onboard-fields">
                  <label className="field field-wide">
                    Primary collector host
                    <select
                      value={primaryHost}
                      onChange={(e) => {
                        setPrimaryHost(e.target.value);
                        clearDraftStatus();
                      }}
                    >
                      {hostChoices.map((h) => (
                        <option key={h.id} value={h.id}>
                          {h.id} ({h.profile})
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="field">
                    Endpoint URL (optional)
                    <input
                      value={endpoint}
                      onChange={(e) => {
                        setEndpoint(e.target.value);
                        setDirty((d) => ({ ...d, endpoint: true }));
                        clearDraftStatus();
                      }}
                      placeholder={
                        state?.tracing?.availability
                          ?.default_loopback_endpoint ?? "http://127.0.0.1:4318"
                      }
                    />
                  </label>
                  <label className="field">
                    Experiment ID (optional)
                    <input
                      value={experimentId}
                      onChange={(e) => {
                        setExperimentId(e.target.value);
                        setDirty((d) => ({ ...d, experiment: true }));
                        clearDraftStatus();
                      }}
                      placeholder="keel-fleet"
                    />
                  </label>
                </div>
                <div className="setup-checks">
                  <span className="eyebrow">Traced agent harnesses</span>
                  <div className="setup-check-grid">
                    {AGENT_OPTIONS.map((agent) => {
                      const hint = hints.find((h) => h.agent === agent.id);
                      const checked = enabledAgents.includes(agent.id);
                      return (
                        <label key={agent.id} className="onboard-consent">
                          <input
                            type="checkbox"
                            checked={checked}
                            onChange={() => {
                              setEnabledAgents((prev) =>
                                toggleValue(prev, agent.id),
                              );
                              clearDraftStatus();
                            }}
                          />
                          <span>{agent.label}</span>
                          {hint?.configured && <Pill tone="good">Aligned</Pill>}
                          {!hint?.configured && hint?.config_present && (
                            <Pill>Detected</Pill>
                          )}
                          {hint && !hint.configured && (
                            <button
                              type="button"
                              className="quick-action"
                              aria-label={`Configure ${agent.label}`}
                              disabled={!interactive || busy}
                              onClick={(event) => {
                                event.preventDefault();
                                const next = checked
                                  ? enabledAgents
                                  : [...enabledAgents, agent.id];
                                setEnabledAgents(next);
                                planTracing(next);
                              }}
                            >
                              Configure
                            </button>
                          )}
                        </label>
                      );
                    })}
                  </div>
                </div>
                {remoteExportHosts.length > 0 && (
                  <div className="setup-checks">
                    <span className="eyebrow">Export from remote hosts</span>
                    <div className="setup-check-grid">
                      {remoteExportHosts.map((h) => (
                        <label key={h.id} className="onboard-consent">
                          <input
                            type="checkbox"
                            checked={exportFrom.includes(h.id)}
                            onChange={() => {
                              setExportFrom((prev) => toggleValue(prev, h.id));
                              clearDraftStatus();
                            }}
                          />
                          <span>{h.id}</span>
                        </label>
                      ))}
                    </div>
                  </div>
                )}
              </Tabs.Content>

              <Tabs.Content value="schedules" className="setup-panel">
                <Tags>
                  <Pill
                    tone={(state?.schedules?.count ?? 0) > 0 ? "good" : "warn"}
                  >
                    {state?.schedules?.count ?? 0} declared schedules
                  </Pill>
                </Tags>
                <div className="setup-checks">
                  <span className="eyebrow">Standard maintenance presets</span>
                  {SCHEDULE_PRESETS.map((preset) => (
                    <label key={preset.id} className="onboard-consent">
                      <input
                        type="checkbox"
                        checked={presets.includes(preset.id)}
                        onChange={() => {
                          setPresets((prev) => toggleValue(prev, preset.id));
                          clearDraftStatus();
                        }}
                      />
                      <span>
                        <strong>{preset.label}</strong>{" "}
                        <span className="hint">— {preset.detail}</span>
                      </span>
                    </label>
                  ))}
                </div>
                <div className="onboard-fields">
                  <label className="field">
                    Target host
                    <select
                      value={schedHost}
                      onChange={(e) => {
                        setSchedHost(e.target.value);
                        clearDraftStatus();
                      }}
                    >
                      <option value="">Default (local / all)</option>
                      {hosts.map((h) => (
                        <option key={h.id} value={h.id}>
                          {h.id}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="onboard-consent">
                    <input
                      type="checkbox"
                      checked={replaceSchedules}
                      onChange={(e) => {
                        setReplaceSchedules(e.target.checked);
                        clearDraftStatus();
                      }}
                    />
                    <span>Replace existing managed schedule entries</span>
                  </label>
                </div>
                <div className="controls">
                  <button
                    type="button"
                    disabled={!interactive || busy}
                    onClick={() =>
                      void requestPlan("backpass.run", {
                        dry_run: backpassDryRun,
                      })
                    }
                  >
                    Run Retro now
                  </button>
                  <label className="onboard-consent">
                    <input
                      type="checkbox"
                      checked={backpassDryRun}
                      onChange={(e) => {
                        setBackpassDryRun(e.target.checked);
                        clearDraftStatus();
                      }}
                    />
                    <span className="hint">Dry run</span>
                  </label>
                </div>
              </Tabs.Content>

              <Tabs.Content value="method" className="setup-panel">
                <Tags>
                  <Pill tone={state?.method?.configured ? "good" : ""}>
                    {state?.method?.configured
                      ? "Method kit connected"
                      : "Method kit optional"}
                  </Pill>
                </Tags>
                {detectedKits.length > 0 && (
                  <div className="setup-checks">
                    <span className="eyebrow">Detected workspace kits</span>
                    <div className="chips">
                      {detectedKits.map((kit) => (
                        <button
                          key={kit.path}
                          type="button"
                          onClick={() => {
                            setKitRoot(kit.path);
                            if (kit.has_skills_dir) {
                              const skillsPath = `${kit.path.replace(/\/$/, "")}/skills`;
                              setSkillRootsText((prev) => {
                                const existing = prev
                                  .split(/[\n,]/)
                                  .map((s) => s.trim())
                                  .filter(Boolean);
                                return existing.includes(skillsPath)
                                  ? prev
                                  : [...existing, skillsPath].join("\n");
                              });
                            }
                            clearDraftStatus();
                          }}
                        >
                          {kit.label} · {kit.skill_count} skills
                        </button>
                      ))}
                    </div>
                  </div>
                )}
                <div className="onboard-fields">
                  <label className="field">
                    Method kit root (optional)
                    <input
                      value={kitRoot}
                      onChange={(e) => {
                        setKitRoot(e.target.value);
                        clearDraftStatus();
                      }}
                      placeholder="~/workspace/method-kit"
                    />
                  </label>
                  <label className="field">
                    Additional skill roots (comma or newline separated)
                    <input
                      value={skillRootsText}
                      onChange={(e) => {
                        setSkillRootsText(e.target.value);
                        clearDraftStatus();
                      }}
                      placeholder="~/skills, ~/workspace/project/.claude/skills"
                    />
                  </label>
                </div>
                <details>
                  <summary>Advanced paths (traces &amp; playbooks)</summary>
                  <div className="onboard-fields">
                    <label className="field">
                      Traces path (optional)
                      <input
                        value={tracesPath}
                        onChange={(e) => {
                          setTracesPath(e.target.value);
                          clearDraftStatus();
                        }}
                        placeholder="~/.keel/traces"
                      />
                    </label>
                    <label className="field">
                      Playbooks path (optional)
                      <input
                        value={playbooksPath}
                        onChange={(e) => {
                          setPlaybooksPath(e.target.value);
                          clearDraftStatus();
                        }}
                        placeholder="~/playbooks"
                      />
                    </label>
                  </div>
                </details>
                {pack && scannedRoot && (
                  <p className="hint">
                    Assets scanned from <code>{scannedRoot}</code>
                  </p>
                )}
                {packStale && (
                  <p className="hint warn" role="status">
                    The asset list below was scanned from{" "}
                    <code>{scannedRoot || "the default kit"}</code>, not{" "}
                    <code>{normRoot(kitRoot)}</code>. Preview and apply the root
                    change first; the assets are rescanned after it applies.
                  </p>
                )}
                {pack && meter && (
                  <div className="setup-checks method-pack">
                    <div className="pack-budget">
                      <span className="eyebrow title-with-tip">
                        L0 context budget
                        <InfoTip
                          label="L0 context budget"
                          text="Lines every session loads before work starts. Keep the always-loaded pack at or under the budget; skills and playbooks load on demand."
                        />
                      </span>
                      <span
                        className={`pack-budget-text ${meter.over ? "warn" : "good"}`}
                        role="status"
                        aria-label="L0 context budget"
                      >
                        {meter.lines} / {meter.budget} lines · ~{meter.tokens}{" "}
                        tokens
                      </span>
                      <div
                        className={`pack-meter ${meter.over ? "warn" : "good"}`}
                        role="meter"
                        aria-label="L0 lines used"
                        aria-valuemin={0}
                        aria-valuemax={meter.budget}
                        aria-valuenow={Math.min(meter.lines, meter.budget)}
                        aria-valuetext={
                          meter.over
                            ? `${meter.lines} of ${meter.budget} lines, ${meter.lines - meter.budget} over budget`
                            : `${meter.lines} of ${meter.budget} lines`
                        }
                      >
                        <span
                          style={{
                            transform: `scaleX(${Math.min(1, Math.max(0, meter.lines / meter.budget))})`,
                          }}
                        />
                      </div>
                    </div>
                    {packCategories.map((category) => (
                      <fieldset key={category.id} className="pack-category">
                        <legend className="eyebrow">
                          {category.label || category.id}
                        </legend>
                        <div className="pack-assets">
                          {(category.assets ?? []).map((asset) => (
                            <label
                              key={asset.id}
                              className="onboard-consent pack-asset"
                            >
                              <input
                                type="checkbox"
                                checked={packSelected.has(asset.id)}
                                onChange={() => {
                                  setPackSelected((prev) => {
                                    const next = new Set(prev);
                                    if (next.has(asset.id))
                                      next.delete(asset.id);
                                    else next.add(asset.id);
                                    return next;
                                  });
                                  clearDraftStatus();
                                }}
                              />
                              <span className="pack-asset-text">
                                <strong>{asset.name || asset.id}</strong>
                                {asset.summary && (
                                  <span className="hint">{asset.summary}</span>
                                )}
                              </span>
                              <span className="hint">
                                {Number(asset.l0_lines) || 0} L0
                              </span>
                              {asset.installed && (
                                <Pill tone="good">Installed</Pill>
                              )}
                            </label>
                          ))}
                        </div>
                      </fieldset>
                    ))}
                    <div className="controls controls-start">
                      <button
                        type="button"
                        disabled={!interactive || busy}
                        onClick={planMethod}
                      >
                        Preview root changes only
                      </button>
                    </div>
                  </div>
                )}
              </Tabs.Content>
            </Tabs.Root>
          )}

          {error && (
            <p className="hint bad" role="alert">
              {error}
            </p>
          )}

          {plan && (
            <div
              className="onboard-section"
              role="region"
              aria-label="Setup plan preview"
            >
              <h3>Plan preview · {plan.action_id}</h3>
              <p>{plan.summary}</p>
              <Command text={plan.command_preview} />
              {plan.preview?.warnings && plan.preview.warnings.length > 0 && (
                <ul className="hint warn">
                  {plan.preview.warnings.map((w, idx) => (
                    <li key={idx}>{w}</li>
                  ))}
                </ul>
              )}
              {plan.preview?.rendered_yaml && (
                <details open>
                  <summary>
                    {plan.action_id === "setup.method_pack"
                      ? "Method pack manifest preview"
                      : "Rendered fleet.yaml preview"}
                  </summary>
                  <pre className="log">{plan.preview.rendered_yaml}</pre>
                </details>
              )}
              {plan.preview?.agent_previews &&
                plan.preview.agent_previews.length > 0 && (
                  <details>
                    <summary>
                      Per-agent hook previews (
                      {plan.preview.agent_previews.length})
                    </summary>
                    {plan.preview.agent_previews.map((ap) => (
                      <div key={ap.agent} className="field">
                        <span className="eyebrow">
                          {ap.agent} · {ap.config_path}
                        </span>
                        <pre className="log">{ap.snippet}</pre>
                      </div>
                    ))}
                  </details>
                )}
              {plan.preview?.schedule_previews &&
                plan.preview.schedule_previews.length > 0 && (
                  <details>
                    <summary>
                      launchd / systemd unit previews (
                      {plan.preview.schedule_previews.length})
                    </summary>
                    {plan.preview.schedule_previews.map((sp) => (
                      <div key={sp.id} className="field">
                        <span className="eyebrow">
                          {sp.id} · {sp.host} ({sp.recommended_platform}) ·{" "}
                          {sp.cron}
                        </span>
                        <pre className="log">
                          {sp.recommended_platform === "launchd"
                            ? sp.launchd_plist
                            : `${sp.systemd_service}\n---\n${sp.systemd_timer}`}
                        </pre>
                      </div>
                    ))}
                  </details>
                )}
              <div className="controls">
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => setPlan(null)}
                >
                  Discard
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={busy || !interactive}
                  onClick={() => void confirmPlan()}
                >
                  Confirm &amp; Apply
                </button>
              </div>
            </div>
          )}

          {receipt && (
            <div className="onboard-section" role="status">
              <Tags>
                <Pill tone={receipt.status === "succeeded" ? "good" : "bad"}>
                  {receipt.status}
                </Pill>
              </Tags>
              <p>{receipt.summary}</p>
              {receipt.output_preview && (
                <pre className="log">{receipt.output_preview}</pre>
              )}
            </div>
          )}

          <footer className="modal-footer" aria-label="Setup Hub actions">
            <Dialog.Close asChild>
              <button type="button" className="ghost">
                Close
              </button>
            </Dialog.Close>
            {!loading && state && (
              <button
                type="button"
                className="primary"
                disabled={!interactive || busy || primaryAction.disabled}
                onClick={primaryAction.run}
              >
                {primaryAction.label}
              </button>
            )}
          </footer>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
