// What this Keel server can actually do, read from its action catalog
// (GET /api/actions). The launch picker and Add machine only offer a choice
// when the server's schema accepts it, so the UI never fabricates a model
// list, a remote start or a live-updates helper the backend cannot deliver.
import { useEffect, useState } from "react";
import { getJsonValue } from "../api";

/** The agents job.dispatch accepted before the catalog was readable. */
export const DEFAULT_DISPATCH_AGENTS = ["codex", "claude"];

/** Action ids the live-updates helper would use once the backend ships it. */
export const LIVE_UPDATES_ENABLE = "host.live_updates_enable";
export const LIVE_UPDATES_REMOVE = "host.live_updates_remove";

/** The isolation values the picker understands, by choice. */
const ISOLATION_VALUES: Record<IsolationChoice, string[]> = {
  worktree: ["worktree", "new_worktree"],
  folder: ["folder", "existing_folder", "existing", "in_place"],
};
export type IsolationChoice = "worktree" | "folder";

/** Model and reasoning-effort choices. Empty means "not offered". */
export interface ModelOptions {
  models: string[];
  efforts: string[];
}

export interface DispatchCapabilities {
  /** The catalog lists job.dispatch, so a worker can be started at all. */
  available: boolean;
  /** Agents the dispatch schema accepts. */
  agents: string[];
  /** The schema takes a `host`, so a worker can start on an SSH machine. */
  remoteHost: boolean;
  /** The schema takes `placement`, so Anywhere and With a tag are usable. */
  placement: boolean;
  /**
   * Isolation values the schema accepts, e.g. `worktree` and `folder`, or
   * null when the schema has no isolation field (the folder is used as is).
   */
  isolation: string[] | null;
  /** Options any agent accepts. */
  models: string[];
  efforts: string[];
  /** Per-agent options from `allOf: [{ if: agent, then: … }]`; they win. */
  byAgent: Record<string, ModelOptions>;
  /** The schema's name for reasoning effort. */
  effortField: "effort" | "reasoning_effort";
}

/**
 * Where the catalog stands: still loading, unreachable (an older server or a
 * failed request) or answered.
 */
export type CatalogState = "loading" | "unavailable" | "answered";

export interface Capabilities {
  catalog: CatalogState;
  /** The catalog settled, answered or not; false while loading. */
  loaded: boolean;
  dispatch: DispatchCapabilities;
  /** host.onboard accepts `live_updates`, so Add machine can install it. */
  onboardLiveUpdates: boolean;
  /** Guarded actions that add or remove the helper on an existing host. */
  liveUpdatesEnable: boolean;
  liveUpdatesRemove: boolean;
}

const LEGACY_DISPATCH: DispatchCapabilities = {
  available: true,
  agents: DEFAULT_DISPATCH_AGENTS,
  remoteHost: false,
  placement: false,
  isolation: null,
  models: [],
  efforts: [],
  byAgent: {},
  effortField: "effort",
};

/** Before the catalog answers: nothing optional is offered yet. */
export const NO_CAPABILITIES: Capabilities = {
  catalog: "loading",
  loaded: false,
  dispatch: LEGACY_DISPATCH,
  onboardLiveUpdates: false,
  liveUpdatesEnable: false,
  liveUpdatesRemove: false,
};

/**
 * No readable catalog: an older server without /api/actions still accepted
 * the two default agents in the folder, and nothing optional.
 */
export const UNAVAILABLE_CAPABILITIES: Capabilities = {
  ...NO_CAPABILITIES,
  catalog: "unavailable",
  loaded: true,
};

type Json = Record<string, unknown>;
const isObject = (value: unknown): value is Json =>
  Boolean(value) && typeof value === "object" && !Array.isArray(value);

/** A property's enum values as strings, or [] when it has none. */
function enumOf(props: Json, ...names: string[]): string[] {
  for (const name of names) {
    const prop = props[name];
    if (isObject(prop) && Array.isArray(prop.enum))
      return prop.enum.filter(
        (value): value is string => typeof value === "string" && value !== "",
      );
  }
  return [];
}

/** Per-agent model and effort enums from JSON Schema `if`/`then` branches. */
function agentBranches(schema: Json): Record<string, ModelOptions> {
  const out: Record<string, ModelOptions> = {};
  const branches = [schema.allOf, schema.oneOf, schema.anyOf].flatMap((list) =>
    Array.isArray(list) ? list : [],
  );
  for (const branch of branches) {
    if (!isObject(branch) || !isObject(branch.if) || !isObject(branch.then))
      continue;
    const when = isObject(branch.if.properties) ? branch.if.properties : {};
    const agent = when.agent;
    const ids = !isObject(agent)
      ? []
      : typeof agent.const === "string"
        ? [agent.const]
        : enumOf(when, "agent");
    const then = isObject(branch.then.properties) ? branch.then.properties : {};
    for (const id of ids)
      out[id] = {
        models: enumOf(then, "model"),
        efforts: enumOf(then, "effort", "reasoning_effort"),
      };
  }
  return out;
}

/** Parse the action catalog. Anything missing or malformed means "no". */
export function readCapabilities(catalog: unknown): Capabilities {
  if (!Array.isArray(catalog)) return UNAVAILABLE_CAPABILITIES;
  const actions = new Map<string, Json>();
  for (const entry of catalog)
    if (isObject(entry) && typeof entry.action_id === "string")
      actions.set(entry.action_id, entry);
  const schemaOf = (id: string): Json => {
    const schema = actions.get(id)?.schema;
    return isObject(schema) ? schema : {};
  };
  const props = (id: string): Json => {
    const schema = schemaOf(id);
    return isObject(schema.properties) ? schema.properties : {};
  };
  const available = actions.has("job.dispatch");
  const dispatch = props("job.dispatch");
  const agents = enumOf(dispatch, "agent");
  const onboard = props("host.onboard");
  return {
    catalog: "answered",
    loaded: true,
    dispatch: {
      available,
      // An answered catalog without job.dispatch offers no agent at all.
      agents: !available
        ? []
        : agents.length
          ? agents
          : DEFAULT_DISPATCH_AGENTS,
      remoteHost: isObject(dispatch.host),
      placement: isObject(dispatch.placement),
      isolation: isObject(dispatch.isolation)
        ? enumOf(dispatch, "isolation")
        : null,
      models: enumOf(dispatch, "model"),
      efforts: enumOf(dispatch, "effort", "reasoning_effort"),
      byAgent: agentBranches(schemaOf("job.dispatch")),
      effortField: isObject(dispatch.reasoning_effort)
        ? "reasoning_effort"
        : "effort",
    },
    onboardLiveUpdates: isObject(onboard.live_updates),
    liveUpdatesEnable: actions.has(LIVE_UPDATES_ENABLE),
    liveUpdatesRemove: actions.has(LIVE_UPDATES_REMOVE),
  };
}

/** The model and effort choices for one agent, never another agent's. */
export function modelOptions(
  dispatch: DispatchCapabilities,
  agent: string | undefined,
): ModelOptions {
  if (!agent) return { models: [], efforts: [] };
  const own = dispatch.byAgent[agent];
  return {
    models: own?.models.length ? own.models : dispatch.models,
    efforts: own?.efforts.length ? own.efforts : dispatch.efforts,
  };
}

/**
 * The schema value for an isolation choice: a recognised enum value, "" when
 * the schema has no isolation field and the folder is used as is, or
 * undefined when the server does not support that choice.
 */
export function isolationValue(
  dispatch: DispatchCapabilities,
  choice: IsolationChoice,
): string | undefined {
  if (dispatch.isolation === null) return choice === "folder" ? "" : undefined;
  return dispatch.isolation.find((value) =>
    ISOLATION_VALUES[choice].includes(value.toLowerCase()),
  );
}

/**
 * Read the catalog while `active`. Each activation starts from "loading", so
 * a reopened dialog never acts on a stale answer. An older server without
 * /api/actions, or any failure, leaves every optional capability off.
 */
export function useCapabilities(active = true): Capabilities {
  const [caps, setCaps] = useState<Capabilities>(NO_CAPABILITIES);
  useEffect(() => {
    setCaps(NO_CAPABILITIES);
    if (!active) return;
    const controller = new AbortController();
    getJsonValue("/api/actions", { signal: controller.signal })
      .then((catalog) => {
        if (!controller.signal.aborted) setCaps(readCapabilities(catalog));
      })
      .catch(() => {
        if (!controller.signal.aborted) setCaps(UNAVAILABLE_CAPABILITIES);
      });
    return () => controller.abort();
  }, [active]);
  return caps;
}
