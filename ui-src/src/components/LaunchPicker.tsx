// Worker launch picker (P3-1): a two-pane dialog. The left pane picks Where
// (machine), Agent, Project and Isolation; the right pane shows model and
// effort only when the server's dispatch schema offers them, the task, and a
// plain summary. Review plan hands off to the guarded Plan → Confirm drawer.
// Every option the backend cannot honour is shown disabled with the reason —
// the picker never fabricates a choice.
import * as Dialog from "@radix-ui/react-dialog";
import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from "react";
import { useResource } from "../api";
import type { LaunchSummary } from "../console/inspectors";
import {
  HARNESS_TOOLS,
  isEmergencyStopped,
  isRemoteWorker,
  type Api,
} from "../console/model";
import { SOURCES, type Console } from "../console/store";
import { shellWord } from "../format";
import {
  LIVE_UPDATES_ENABLE,
  isolationValue,
  modelOptions,
  useCapabilities,
  type Capabilities,
  type IsolationChoice,
} from "../lib/capabilities";
import { serverMode, type Row } from "../model";
import { harnessName } from "../vocab";
import { BrandMark } from "./BrandMark";
import { Banner, StateGlyph } from "./kit";
import {
  CONNECTION_WORDS,
  HostConnectionCue,
  HostMark,
  connectionMode,
  hostOs,
} from "./PeerHealth";
import { RunAction } from "./RunAction";

/** The backend's task limit, in UTF-8 bytes of the trimmed text. */
export const MAX_PROMPT_BYTES = 4000;
const encoder = new TextEncoder();
/** The trimmed task's size as the backend measures it. */
export const promptBytes = (text: string) => encoder.encode(text.trim()).length;
const SAMPLE_FOLDER = "/path/to/your/project";
export const INTERACTIVE_LABEL = "Start an interactive session instead";
export const LOCAL_MACHINE = "This machine";
export const PLACEMENT_UNAVAILABLE_REASON =
  "Automatic placement isn't available on this Keel server yet.";
export const NO_TAGS_REASON =
  "No machine has tags yet. Add tags to a host in fleet.yaml.";
export const ANYWHERE_VALUE = "__anywhere__";
export const TAG_VALUE = "__tag__";
export const NO_REPO_IDENTITY_REASON =
  "Pick a project with a normalized remote URL to use automatic placement.";

/** Format a tag combination honestly when zero machines match. */
export function noTagMatchMessage(tags: string[]): string {
  const joined =
    tags.length === 2 ? `both ${tags[0]} and ${tags[1]}` : tags.join(", ");
  return `No machine has ${joined}.`;
}

export interface RepoHint {
  state: "present" | "absent" | "not_checked" | "clone_path_taken" | "unknown";
  text: string;
  clonePath?: string;
}

/** Operator-facing repo state hint for one host, never inferring absence when unknown. */
export function projectRepoStateHint(
  project: Api | undefined,
  hostId: string,
): RepoHint {
  if (!project || !hostId) return { state: "unknown", text: "" };
  const entry = project.host_repo_states?.[hostId];
  if (!entry || typeof entry !== "object") {
    return { state: "unknown", text: "" };
  }
  const name = typeof project.name === "string" ? project.name : "repository";
  switch (entry.state) {
    case "present":
      return { state: "present", text: "" };
    case "absent": {
      const clonePath =
        typeof entry.clone_path === "string" ? entry.clone_path : undefined;
      return {
        state: "absent",
        text: `Clones ${name} there first`,
        clonePath,
      };
    }
    case "clone_path_taken":
      return {
        state: "clone_path_taken",
        text:
          typeof entry.path === "string"
            ? `Clone path occupied: ${entry.path}`
            : "Clone path already occupied.",
      };
    case "not_checked":
      return {
        state: "not_checked",
        text:
          typeof entry.reason === "string"
            ? `Not checked: ${entry.reason}`
            : "Not checked",
      };
    default:
      return { state: "unknown", text: "" };
  }
}

/**
 * Pure preview choice for Anywhere / With a tag using current console status.
 * Never ranks offline, critical, or still-checking machines as eligible.
 */
export function previewPlacementHost(
  c: Console,
  machines: MachineOption[],
  requestedTags: string[],
): { host: MachineOption | null; reason: string } {
  const tagMatched = requestedTags.length
    ? machines.filter((m) => {
        const declared = hostTags(c, m.id);
        return requestedTags.every((t) => declared.includes(t));
      })
    : machines;
  if (requestedTags.length > 0 && tagMatched.length === 0) {
    return { host: null, reason: noTagMatchMessage(requestedTags) };
  }
  const eligible = tagMatched
    .filter((m) => m.health === "Online" && !m.reason)
    .sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  if (eligible.length === 0) {
    return { host: null, reason: "No machine can take this now." };
  }
  return { host: eligible[0], reason: "" };
}

/** Declared tags for one host from `/api/shell` metadata. */
export function hostTags(c: Console, id: string): string[] {
  const raw = c.e.shell?.hosts_meta?.[id]?.tags;
  if (!Array.isArray(raw)) return [];
  return raw.filter(
    (tag): tag is string => typeof tag === "string" && tag.length > 0,
  );
}

/** Fleet-wide declared tags and machine counts, sorted lexically. */
export function fleetTagCounts(
  c: Console,
): Array<{ tag: string; count: number }> {
  const meta: Record<string, Api> = c.e.shell?.hosts_meta ?? {};
  const counts = new Map<string, number>();
  for (const id of Object.keys(meta)) {
    for (const tag of hostTags(c, id)) {
      counts.set(tag, (counts.get(tag) ?? 0) + 1);
    }
  }
  return [...counts.entries()]
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([tag, count]) => ({ tag, count }));
}

/** The interactive command for the picked agent and folder, when it is safe. */
export function interactiveCommand(agent: string, cwd: string) {
  if (!cwd) return agent;
  if (cwd.startsWith("/")) return `cd ${shellWord(cwd)} && ${agent}`;
}

export interface MachineOption {
  id: string;
  local: boolean;
  /** Glyph state word for the machine's health. */
  health: string;
  /** Why it cannot be picked, or "" when it can. */
  reason: string;
}

/**
 * A machine's health as a glyph word, from the floor model and status. Online
 * needs positive evidence (a report with data); a probe still in flight is
 * Checking, never Online.
 */
export function machineHealth(c: Console, id: string): string {
  const report = Array.isArray(c.e.status?.hosts)
    ? c.e.status.hosts.find((entry: Api) => entry?.id === id)
    : undefined;
  const view = c.floor?.hosts.find((entry) => entry.id === id);
  if (report?.error && !report.data) return "Offline";
  if (view?.tone === "pending") return "Checking";
  if (view?.offline) return "Offline";
  if (view?.tone === "bad") return "Critical";
  if (view?.tone === "warn") return "Warning";
  if (view?.tone === "good" || report?.data) return "Online";
  return "Checking";
}

/** Where a worker can start: this machine first, then SSH hosts. */
export function machineOptions(
  c: Console,
  caps: Capabilities,
): MachineOption[] {
  const meta: Record<string, Api> = c.e.shell?.hosts_meta ?? {};
  const ids = Object.keys(meta);
  const local = ids.filter((id) => meta[id]?.connection_kind === "local");
  const remote = ids.filter((id) => meta[id]?.connection_kind !== "local");
  const options: MachineOption[] = (local.length ? local : [LOCAL_MACHINE]).map(
    (id) => ({
      id,
      local: true,
      health: id === LOCAL_MACHINE ? "Online" : machineHealth(c, id),
      reason: "",
    }),
  );
  for (const id of remote) {
    const health = machineHealth(c, id);
    options.push({
      id,
      local: false,
      health,
      reason: !caps.dispatch.remoteHost
        ? "This Keel server starts workers on this machine only, so SSH machines can't be picked yet."
        : health === "Offline"
          ? `${id} is offline.`
          : "",
    });
  }
  return options;
}

export interface AgentOption {
  id: string;
  reason: string;
  /** Installed state on the chosen machine: true, false or not checked. */
  installed: boolean | null;
}

/** Agents Keel can start, plus installed ones it cannot, each with a reason. */
export function agentOptions(
  c: Console,
  caps: Capabilities,
  machine: string,
): AgentOption[] {
  const ids = [
    ...caps.dispatch.agents,
    ...HARNESS_TOOLS.filter(
      (tool) =>
        !caps.dispatch.agents.includes(tool) &&
        c.e.toolMatrix?.[tool]?.hosts?.[machine]?.present === true,
    ),
  ];
  return ids.map((id) => {
    const tool = c.e.toolMatrix?.[id]?.hosts?.[machine];
    const installed =
      tool && typeof tool.present === "boolean" ? tool.present : null;
    const where = machine === LOCAL_MACHINE ? "this machine" : machine;
    return {
      id,
      installed,
      reason: !caps.dispatch.available
        ? "This Keel server doesn't offer starting workers."
        : !caps.dispatch.agents.includes(id)
          ? `Keel can't start ${harnessName(id)} workers yet.`
          : installed === false
            ? `${harnessName(id)} isn't installed on ${where}.`
            : "",
    };
  });
}

type Missing = { field: string; text: string } | null;

/** One native radio row: arrow keys, Tab and Space work as in any form. */
function Choice({
  name,
  value,
  checked,
  disabled,
  onPick,
  children,
  reason,
  describedBy,
}: {
  name: string;
  value: string;
  checked: boolean;
  disabled?: boolean;
  onPick: () => void;
  children: ReactNode;
  reason?: string;
  describedBy?: string;
}) {
  const reasonId = useId();
  return (
    <div
      className={`lp-choice${checked ? " is-checked" : ""}${disabled ? " is-disabled" : ""}`}
    >
      <label className="lp-choice-label">
        <input
          type="radio"
          name={name}
          value={value}
          checked={checked}
          disabled={disabled}
          aria-describedby={
            [reason ? reasonId : "", describedBy ?? ""]
              .filter(Boolean)
              .join(" ") || undefined
          }
          onChange={onPick}
          // Clicking the already-checked default also makes it an explicit pick.
          onClick={checked ? onPick : undefined}
        />
        <span className="lp-choice-main">{children}</span>
      </label>
      {reason && (
        <span id={reasonId} className="lp-reason">
          {reason}
        </span>
      )}
    </div>
  );
}

export function LaunchPicker({
  c,
  open,
  onOpenChange,
  returnFocus,
  selectedHost = "",
}: {
  c: Console;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Where focus goes back on Escape or Cancel: the invoking button. */
  returnFocus?: RefObject<HTMLElement | null>;
  /** The machine the Workers page is scoped to, for the hub-local note. */
  selectedHost?: string;
}) {
  const id = useId();
  const caps = useCapabilities(open);
  const loaded = useResource(open ? SOURCES.projects : null, 0, false);
  const projects: Api[] = useMemo(
    () =>
      (Array.isArray(loaded.data.projects) ? loaded.data.projects : [])
        .filter(
          (project: Api) =>
            typeof project?.path === "string" &&
            project.is_linked_worktree !== true,
        )
        .sort((a: Api, b: Api) => String(a.name).localeCompare(String(b.name))),
    [loaded.data],
  );
  const machines = machineOptions(c, caps);
  const tagCounts = fleetTagCounts(c);
  // "" until the operator picks; an explicit pick is never silently replaced.
  const [machine, setMachine] = useState("");
  const [selectedTags, setSelectedTags] = useState<string[]>([]);
  const [agent, setAgent] = useState("");
  const [projectPath, setProjectPath] = useState("");
  const [customPath, setCustomPath] = useState("");
  const [isolation, setIsolation] = useState<IsolationChoice | "">("");
  const [model, setModel] = useState("");
  const [effort, setEffort] = useState("");
  const [missing, setMissing] = useState<Missing>(null);
  const missingRef = useRef<HTMLParagraphElement>(null);
  const prompt = useRef<HTMLTextAreaElement>(null);
  const [task, setTask] = useState("");
  // A successful review hands focus to the plan drawer instead.
  const handedOff = useRef(false);
  const mode = serverMode(c.e.session);
  const stopped = isEmergencyStopped(c.e);
  const noConfig = c.e.shell?.meta?.config_loaded === false;
  const readOnly = mode.interactive === false;
  const remoteSelected =
    Boolean(selectedHost) && isRemoteWorker(c.e, selectedHost);

  const isAnywhere = machine === ANYWHERE_VALUE;
  const isTagMode = machine === TAG_VALUE;
  const isAutoPlacement = isAnywhere || isTagMode;
  const anywhereEnabled = caps.dispatch.placement;
  const tagEnabled = caps.dispatch.placement && tagCounts.length > 0;
  const activeTags = isTagMode ? selectedTags : [];
  const placementPreview = isAutoPlacement
    ? previewPlacementHost(c, machines, activeTags)
    : { host: null, reason: "" };

  // Defaults: the first machine and agent that can be picked. An explicit
  // pick stays chosen even when it becomes unavailable, and blocks review.
  const pickable = machines.filter((option) => !option.reason);
  const chosenMachine: MachineOption | undefined = isAutoPlacement
    ? (placementPreview.host ?? undefined)
    : machine
      ? (machines.find((option) => option.id === machine) ?? {
          id: machine,
          local: false,
          health: "Offline",
          reason: `${machine} is no longer in the fleet.`,
        })
      : (pickable[0] ?? machines[0]);
  const agents = agentOptions(
    c,
    caps,
    chosenMachine?.id ?? (isAutoPlacement ? LOCAL_MACHINE : LOCAL_MACHINE),
  );
  const chosenAgent: AgentOption | undefined = agent
    ? (agents.find((option) => option.id === agent) ?? {
        id: agent,
        installed: null,
        reason: `Keel can't start ${harnessName(agent)} workers here.`,
      })
    : agents.find((option) => !option.reason);
  const options = modelOptions(caps.dispatch, chosenAgent?.id);
  const worktreeAllowed = isolationValue(caps.dispatch, "worktree") != null;
  const folderAllowed = isolationValue(caps.dispatch, "folder") != null;
  const chosenIsolation: IsolationChoice | null =
    isolation === "worktree" && worktreeAllowed
      ? "worktree"
      : isolation === "folder" && folderAllowed
        ? "folder"
        : worktreeAllowed
          ? "worktree"
          : folderAllowed
            ? "folder"
            : null;

  // Model and effort belong to one agent on one machine: a change of either
  // clears them, so a choice never leaks into another adapter's launch.
  const effectiveKey = `${chosenMachine?.id ?? ""}\u0000${chosenAgent?.id ?? ""}`;
  useEffect(() => {
    setModel("");
    setEffort("");
  }, [effectiveKey]);
  useEffect(() => {
    if (!open) {
      setMissing(null);
      setTask("");
      setMachine("");
      setSelectedTags([]);
      setAgent("");
      setIsolation("");
    }
  }, [open]);

  const project = projects.find((entry) => entry.path === projectPath);
  const repoValue =
    typeof project?.remote_url === "string"
      ? project.remote_url
      : typeof project?.repo_identity === "string"
        ? `https://${project.repo_identity}.git`
        : "";
  const previewRepoHint = chosenMachine
    ? projectRepoStateHint(project, chosenMachine.id)
    : { state: "unknown" as const, text: "" };
  // One polite live-region string that updates only when machine or clone state changes (never sample age).
  const previewAnnouncement = isAutoPlacement
    ? isTagMode && selectedTags.length === 0
      ? "Choose at least one tag."
      : placementPreview.host
        ? previewRepoHint.state === "absent" ||
          previewRepoHint.state === "not_checked" ||
          previewRepoHint.state === "clone_path_taken"
          ? `Now: ${placementPreview.host.id}. ${previewRepoHint.text}.`
          : `Now: ${placementPreview.host.id}. ${placementPreview.host.health}.`
        : placementPreview.reason
    : "";
  // A typed folder is only the fallback when there are no projects to pick.
  const useCustom = !loaded.loading && !projects.length;
  const folderInput = useRef<HTMLInputElement>(null);
  const projectList = useRef<HTMLDivElement>(null);
  const cwd = (useCustom ? customPath : (project?.path ?? "")).trim();
  const hostWord = isAnywhere
    ? placementPreview.host
      ? `Anywhere (now: ${placementPreview.host.id})`
      : "Anywhere"
    : isTagMode
      ? placementPreview.host
        ? `With a tag (now: ${placementPreview.host.id})`
        : "With a tag"
      : chosenMachine?.local
        ? chosenMachine.id === LOCAL_MACHINE
          ? "this machine"
          : `${chosenMachine.id} (this machine)`
        : (chosenMachine?.id ?? "this machine");
  const projectWord = project
    ? String(project.name)
    : cwd || "No project picked";
  const isolationWord =
    chosenIsolation === "worktree"
      ? "New worktree"
      : chosenIsolation === "folder"
        ? `Existing folder${cwd ? ` (${cwd})` : ""}`
        : "None available";
  const bytes = promptBytes(task);
  const tooLong = bytes > MAX_PROMPT_BYTES;
  const validModel = options.models.includes(model) ? model : "";
  const validEffort = options.efforts.includes(effort) ? effort : "";

  // Why Review plan can't go ahead right now, or "" when it can.
  const blocked = stopped
    ? "Emergency stop active on hub — run keel stop --clear."
    : noConfig
      ? "Create a fleet config before starting a worker."
      : readOnly
        ? mode.detail
        : !caps.loaded
          ? "Checking what this Keel server supports…"
          : !caps.dispatch.available
            ? "This Keel server doesn't offer starting workers."
            : isAutoPlacement && !caps.dispatch.placement
              ? PLACEMENT_UNAVAILABLE_REASON
              : isTagMode && selectedTags.length === 0
                ? "Choose at least one tag."
                : isAutoPlacement && placementPreview.reason
                  ? placementPreview.reason
                  : !chosenMachine
                    ? "Pick a machine first."
                    : chosenMachine.reason
                      ? `${chosenMachine.reason} Pick another machine.`
                      : !chosenAgent
                        ? "No agent Keel can start is installed here."
                        : chosenAgent.reason
                          ? `${chosenAgent.reason} Pick another agent.`
                          : !chosenIsolation
                            ? "This Keel server offers no isolation Keel recognises."
                            : "";

  function review() {
    const text = task.trim();
    if (blocked || !chosenAgent || !chosenIsolation) {
      setMissing({
        field:
          isAutoPlacement || chosenMachine?.reason || !chosenMachine
            ? "where"
            : "agent",
        text: blocked || "Pick a machine first.",
      });
      missingRef.current?.focus();
      return;
    }
    if (isAutoPlacement) {
      if (!repoValue) {
        setMissing({ field: "project", text: NO_REPO_IDENTITY_REASON });
        missingRef.current?.focus();
        return;
      }
    } else if (!cwd.startsWith("/")) {
      setMissing(
        useCustom
          ? {
              field: "folder",
              text: "Enter the full folder path, starting with /.",
            }
          : { field: "project", text: "Pick a project." },
      );
      if (useCustom) folderInput.current?.focus();
      else
        projectList.current?.querySelector<HTMLInputElement>("input")?.focus();
      return;
    }
    if (!text) {
      setMissing({ field: "task", text: "Describe the task first." });
      prompt.current?.focus();
      return;
    }
    if (tooLong) {
      setMissing({
        field: "task",
        text: `The task is too long: ${bytes.toLocaleString("en-US")} of ${MAX_PROMPT_BYTES.toLocaleString("en-US")} bytes. Shorten it first.`,
      });
      prompt.current?.focus();
      return;
    }
    const params: Row = isAutoPlacement
      ? {
          agent: chosenAgent.id,
          prompt: text,
          repo: repoValue,
          placement: {
            strategy: "auto",
            tags: isTagMode ? [...selectedTags] : [],
          },
        }
      : chosenMachine && !chosenMachine.local && caps.dispatch.remoteHost
        ? {
            agent: chosenAgent.id,
            host: chosenMachine.id,
            prompt: text,
            ...(repoValue ? { repo: repoValue } : { cwd }),
          }
        : { agent: chosenAgent.id, cwd, prompt: text };
    if (!isAutoPlacement) {
      const iso = isolationValue(caps.dispatch, chosenIsolation);
      if (iso) params.isolation = iso;
      if (validModel) params.model = validModel;
      if (validEffort) params[caps.dispatch.effortField] = validEffort;
    }
    const launch: LaunchSummary = {
      host: isAutoPlacement
        ? (placementPreview.host?.id ?? "auto")
        : (chosenMachine?.id ?? LOCAL_MACHINE),
      local: isAutoPlacement
        ? Boolean(placementPreview.host?.local)
        : Boolean(chosenMachine?.local),
      agent: chosenAgent.id,
      project: project ? String(project.name) : "",
      folder: isAutoPlacement ? repoValue : cwd,
      isolation: chosenIsolation,
      model: validModel || undefined,
      effort: validEffort || undefined,
    };
    handedOff.current = true;
    onOpenChange(false);
    c.plan("job.dispatch", params, launch);
  }

  const offersModel = options.models.length > 0 || options.efforts.length > 0;
  const groupLabel = (key: string) => `${id}-${key}`;

  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay className="overlay" />
        <Dialog.Content
          className="modal launch-picker"
          onOpenAutoFocus={(event) => {
            event.preventDefault();
            handedOff.current = false;
            (event.currentTarget as HTMLElement)
              ?.querySelector<HTMLInputElement>("input[type=radio]:checked")
              ?.focus();
          }}
          onCloseAutoFocus={(event) => {
            // Escape and Cancel return to the invoking button; a reviewed
            // plan leaves focus to the plan drawer.
            event.preventDefault();
            if (!handedOff.current) returnFocus?.current?.focus();
            handedOff.current = false;
          }}
        >
          <p className="eyebrow">Workers</p>
          <Dialog.Title>Start a worker</Dialog.Title>
          <Dialog.Description className="hint">
            Pick where it runs, which agent, which project and how it is
            isolated. You confirm the plan before anything starts.
          </Dialog.Description>
          {stopped && (
            <Banner tone="bad" title="Emergency stop active">
              New dispatch is held on this hub
              {c.e.control?.reason ? `: ${c.e.control.reason}` : "."} Run{" "}
              <code>keel stop --clear</code> to resume.
            </Banner>
          )}
          {noConfig && !stopped && (
            <Banner tone="warn" title="Fleet config required">
              Create a fleet configuration before starting a worker from Studio.
            </Banner>
          )}
          {readOnly && !stopped && (
            <Banner tone="warn" title="Read-only console">
              Open Studio on this machine's loopback address to start a worker
              here.
            </Banner>
          )}
          {!caps.dispatch.remoteHost && (
            <p className="hint start-scope" role="note">
              Hub-local only in v1 — starts on this hub.
              {remoteSelected ? ` Does not dispatch onto ${selectedHost}.` : ""}
            </p>
          )}
          <form
            className="lp-panes"
            onSubmit={(event) => {
              event.preventDefault();
              review();
            }}
          >
            <div className="lp-pane lp-left">
              <fieldset
                className="lp-group"
                aria-describedby={
                  missing?.field === "where" ? `${id}-missing` : undefined
                }
              >
                <legend id={groupLabel("where")} className="start-label">
                  Where
                </legend>
                {machines.map((option) => {
                  const cue = option.local
                    ? null
                    : connectionMode(c.e, option.id);
                  return (
                    <div key={option.id} className="lp-row">
                      <Choice
                        name={`${id}-where`}
                        value={option.id}
                        checked={chosenMachine?.id === option.id}
                        disabled={
                          Boolean(option.reason) &&
                          chosenMachine?.id !== option.id
                        }
                        reason={option.reason}
                        onPick={() => {
                          setMachine(option.id);
                          if (missing?.field === "where") setMissing(null);
                        }}
                      >
                        <StateGlyph
                          state={option.health}
                          label={`${option.id}: ${option.health}`}
                        />
                        <HostMark
                          os={hostOs(c.e, option.id)}
                          className="inline-icon"
                        />
                        <span className="lp-name">{option.id}</span>
                        {option.local ? (
                          option.id !== LOCAL_MACHINE && (
                            <span className="lp-meta">This machine</span>
                          )
                        ) : (
                          <HostConnectionCue mode={cue} />
                        )}
                        {hostTags(c, option.id).length > 0 && (
                          <span className="lp-tags" aria-label="Tags">
                            {hostTags(c, option.id).map((tag) => (
                              <span key={tag} className="lp-tag">
                                {tag}
                              </span>
                            ))}
                          </span>
                        )}
                      </Choice>
                      {!option.local &&
                        cue === "polling" &&
                        caps.liveUpdatesEnable && (
                          <button
                            type="button"
                            className="link-button lp-live"
                            title={`${CONNECTION_WORDS.live[1]}. Optional: workers start either way.`}
                            onClick={() => {
                              handedOff.current = true;
                              onOpenChange(false);
                              c.plan(LIVE_UPDATES_ENABLE, { host: option.id });
                            }}
                          >
                            Enable live updates
                          </button>
                        )}
                    </div>
                  );
                })}
                <div className="lp-row">
                  <Choice
                    name={`${id}-where`}
                    value={ANYWHERE_VALUE}
                    checked={isAnywhere}
                    disabled={!anywhereEnabled}
                    describedBy={
                      isAnywhere && previewAnnouncement
                        ? `${id}-preview`
                        : undefined
                    }
                    reason={
                      anywhereEnabled ? undefined : PLACEMENT_UNAVAILABLE_REASON
                    }
                    onPick={() => {
                      setMachine(ANYWHERE_VALUE);
                      setSelectedTags([]);
                      if (missing?.field === "where") setMissing(null);
                    }}
                  >
                    <span className="lp-name">Anywhere</span>
                    <span className="lp-meta">
                      Picks whichever device is free.
                    </span>
                  </Choice>
                </div>
                <div className="lp-row">
                  <Choice
                    name={`${id}-where`}
                    value={TAG_VALUE}
                    checked={isTagMode}
                    disabled={!tagEnabled}
                    describedBy={
                      isTagMode && previewAnnouncement
                        ? `${id}-preview`
                        : undefined
                    }
                    reason={
                      !caps.dispatch.placement
                        ? PLACEMENT_UNAVAILABLE_REASON
                        : tagCounts.length === 0
                          ? NO_TAGS_REASON
                          : undefined
                    }
                    onPick={() => {
                      setMachine(TAG_VALUE);
                      if (missing?.field === "where") setMissing(null);
                    }}
                  >
                    <span className="lp-name">With a tag</span>
                    <span className="lp-meta">
                      Picks a free device that has every tag you choose.
                    </span>
                    {tagCounts.length > 0 && !isTagMode && (
                      <span className="lp-tags" aria-label="Declared tags">
                        {tagCounts.map(({ tag, count }) => (
                          <span key={tag} className="lp-tag">
                            {tag} ({count})
                          </span>
                        ))}
                      </span>
                    )}
                  </Choice>
                </div>
                {isTagMode && tagCounts.length > 0 && (
                  <fieldset className="lp-tag-picker">
                    <legend className="start-label">Tags</legend>
                    {tagCounts.map(({ tag, count }) => {
                      const active = selectedTags.includes(tag);
                      return (
                        <label key={tag} className="lp-tag-option">
                          <input
                            type="checkbox"
                            checked={active}
                            onChange={() => {
                              setSelectedTags((prev) =>
                                prev.includes(tag)
                                  ? prev.filter((item) => item !== tag)
                                  : [...prev, tag].sort(),
                              );
                              if (missing?.field === "where") setMissing(null);
                            }}
                          />
                          <span>
                            {tag} ({count})
                          </span>
                        </label>
                      );
                    })}
                  </fieldset>
                )}
                {isAutoPlacement && previewAnnouncement && (
                  <p
                    id={`${id}-preview`}
                    className="hint lp-preview"
                    role="status"
                    aria-live="polite"
                  >
                    {previewAnnouncement}
                    {previewRepoHint.clonePath && (
                      <span className="lp-clone-path">
                        {" "}
                        {previewRepoHint.clonePath}
                      </span>
                    )}
                  </p>
                )}
              </fieldset>
              <fieldset className="lp-group">
                <legend id={groupLabel("agent")} className="start-label">
                  Agent
                </legend>
                {agents.map((option) => (
                  <Choice
                    key={option.id}
                    name={`${id}-agent`}
                    value={option.id}
                    checked={chosenAgent?.id === option.id}
                    disabled={
                      Boolean(option.reason) && chosenAgent?.id !== option.id
                    }
                    reason={
                      option.reason ||
                      (option.installed === null
                        ? `Not checked on ${hostWord}.`
                        : undefined)
                    }
                    onPick={() => {
                      setAgent(option.id);
                      if (missing?.field === "agent") setMissing(null);
                    }}
                  >
                    <BrandMark id={option.id} />
                    <span className="lp-name">{harnessName(option.id)}</span>
                  </Choice>
                ))}
              </fieldset>
              <fieldset
                className="lp-group lp-projects"
                aria-describedby={
                  missing?.field === "project" ? `${id}-missing` : undefined
                }
              >
                <legend id={groupLabel("project")} className="start-label">
                  Project
                </legend>
                {loaded.loading && !projects.length && (
                  <p className="hint">Loading projects…</p>
                )}
                {projects.length > 0 && (
                  <div className="lp-scroll" ref={projectList}>
                    {projects.map((entry) => (
                      <Choice
                        key={entry.path}
                        name={`${id}-project`}
                        value={entry.path}
                        checked={projectPath === entry.path}
                        onPick={() => {
                          setProjectPath(entry.path);
                          if (missing?.field === "project") setMissing(null);
                        }}
                      >
                        <span className="lp-name">{entry.name}</span>
                        <span className="lp-meta">
                          {entry.delivery?.branch
                            ? `${entry.delivery.branch} · `
                            : ""}
                          {entry.path}
                        </span>
                      </Choice>
                    ))}
                  </div>
                )}
                {useCustom && (
                  <div className="lp-folder">
                    <span className="hint">
                      {loaded.error
                        ? "Projects couldn't be loaded. Enter a folder instead."
                        : "No projects found. Enter a folder instead."}
                    </span>
                    <label>
                      <span className="start-label">Folder</span>
                      <input
                        ref={folderInput}
                        type="text"
                        value={customPath}
                        onChange={(event) => setCustomPath(event.target.value)}
                        placeholder={SAMPLE_FOLDER}
                        autoComplete="off"
                        spellCheck={false}
                      />
                    </label>
                  </div>
                )}
              </fieldset>
              <fieldset className="lp-group">
                <legend id={groupLabel("isolation")} className="start-label">
                  Isolation
                </legend>
                <Choice
                  name={`${id}-isolation`}
                  value="worktree"
                  checked={chosenIsolation === "worktree"}
                  disabled={!worktreeAllowed}
                  reason={
                    worktreeAllowed
                      ? "Keel makes a fresh Git worktree, so the agent never touches your checkout."
                      : "This Keel server can't create a worktree for a worker yet."
                  }
                  onPick={() => setIsolation("worktree")}
                >
                  <span className="lp-name">New worktree</span>
                </Choice>
                <Choice
                  name={`${id}-isolation`}
                  value="folder"
                  checked={chosenIsolation === "folder"}
                  disabled={!folderAllowed}
                  reason={
                    folderAllowed
                      ? "The agent works directly in the project folder, which other workers may share."
                      : "This Keel server only starts workers in a new worktree."
                  }
                  onPick={() => setIsolation("folder")}
                >
                  <span className="lp-name">Existing folder</span>
                </Choice>
              </fieldset>
            </div>
            <div className="lp-pane lp-right">
              {offersModel ? (
                <div className="lp-group lp-model">
                  {options.models.length > 0 && (
                    <label>
                      <span className="start-label">Model</span>
                      <select
                        value={validModel}
                        onChange={(event) => setModel(event.target.value)}
                      >
                        <option value="">Agent default</option>
                        {options.models.map((value) => (
                          <option key={value} value={value}>
                            {value}
                          </option>
                        ))}
                      </select>
                    </label>
                  )}
                  {options.efforts.length > 0 && (
                    <label>
                      <span className="start-label">Reasoning effort</span>
                      <select
                        value={validEffort}
                        onChange={(event) => setEffort(event.target.value)}
                      >
                        <option value="">Agent default</option>
                        {options.efforts.map((value) => (
                          <option key={value} value={value}>
                            {value}
                          </option>
                        ))}
                      </select>
                    </label>
                  )}
                </div>
              ) : (
                <p className="hint lp-model-note">
                  {chosenAgent ? harnessName(chosenAgent.id) : "The agent"} uses
                  its own model and reasoning settings. Keel doesn't choose
                  them.
                </p>
              )}
              <label className="lp-task">
                <span className="start-label">Task</span>
                <textarea
                  ref={prompt}
                  rows={5}
                  value={task}
                  aria-invalid={tooLong || undefined}
                  aria-describedby={tooLong ? `${id}-bytes` : undefined}
                  onChange={(event) => {
                    setTask(event.target.value);
                    if (missing?.field === "task") setMissing(null);
                  }}
                  onKeyDown={(event) => {
                    if (
                      event.key === "Enter" &&
                      (event.metaKey || event.ctrlKey)
                    ) {
                      event.preventDefault();
                      review();
                    }
                  }}
                  placeholder="What should the agent do?"
                />
              </label>
              {tooLong && (
                <p className="hint bad" id={`${id}-bytes`}>
                  {bytes.toLocaleString("en-US")} of{" "}
                  {MAX_PROMPT_BYTES.toLocaleString("en-US")} bytes. Shorten the
                  task to review the plan.
                </p>
              )}
              <section className="lp-summary" aria-label="What will run">
                <h3>What will run</h3>
                <dl>
                  <dt>Where</dt>
                  <dd>{hostWord}</dd>
                  <dt>Agent</dt>
                  <dd>
                    {chosenAgent
                      ? harnessName(chosenAgent.id)
                      : "None available"}
                  </dd>
                  <dt>Project</dt>
                  <dd>{projectWord}</dd>
                  <dt>Isolation</dt>
                  <dd>{isolationWord}</dd>
                  {validModel && (
                    <>
                      <dt>Model</dt>
                      <dd>{validModel}</dd>
                    </>
                  )}
                  {validEffort && (
                    <>
                      <dt>Effort</dt>
                      <dd>{validEffort}</dd>
                    </>
                  )}
                </dl>
              </section>
              {missing ? (
                <p
                  ref={missingRef}
                  tabIndex={-1}
                  className="hint bad"
                  role="alert"
                  id={`${id}-missing`}
                >
                  {missing.text}
                </p>
              ) : (
                blocked && (
                  <p className="hint" role="status" id={`${id}-blocked`}>
                    {blocked}
                  </p>
                )
              )}
              <div className="lp-actions">
                <RunAction
                  label="Review plan"
                  icon="preview"
                  onOpen={review}
                  disabled={Boolean(blocked)}
                  describedBy={
                    blocked && !missing ? `${id}-blocked` : undefined
                  }
                  commandLabel={INTERACTIVE_LABEL}
                  command={
                    chosenMachine?.local && chosenAgent
                      ? interactiveCommand(chosenAgent.id, cwd)
                      : undefined
                  }
                />
                <Dialog.Close type="button">Cancel</Dialog.Close>
              </div>
              <p className="hint">
                You confirm the plan before anything starts.
              </p>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
