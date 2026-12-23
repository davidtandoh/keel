// Shared /api/actions catalog reader and capability gating helper.
import { useEffect, useState } from "react";
import { getJson } from "../api";
import type { Api } from "./model";

export const ACTION_UNSUPPORTED_HINT =
  "This server does not offer this action.";
export const ACTION_READONLY_HINT =
  "Actions require an interactive loopback console.";

/**
 * Action IDs the server advertises at `/api/actions`, or null when the
 * catalog is unavailable or empty (older servers): then only the console's
 * interactive mode gates the buttons.
 */
export function advertisedActions(raw: unknown): Set<string> | null {
  const entries = Array.isArray(raw)
    ? raw
    : Array.isArray((raw as Api)?.actions)
      ? (raw as Api).actions
      : [];
  const ids = entries
    .map((entry: Api) => (typeof entry === "string" ? entry : entry?.action_id))
    .filter((id: unknown): id is string => typeof id === "string");
  return ids.length ? new Set(ids) : null;
}

export function useActionCatalog(active: boolean): Set<string> | null {
  const [catalog, setCatalog] = useState<Set<string> | null>(null);
  useEffect(() => {
    if (!active) return;
    let live = true;
    getJson("/api/actions")
      .then((raw) => live && setCatalog(advertisedActions(raw)))
      .catch(() => live && setCatalog(null));
    return () => {
      live = false;
    };
  }, [active]);
  return catalog;
}

export function actionGateState(
  interactive: boolean,
  catalog: Set<string> | null,
  actionId: string | string[],
): { allowed: boolean; reason?: string } {
  if (!interactive) {
    return { allowed: false, reason: ACTION_READONLY_HINT };
  }
  if (catalog !== null) {
    const ids = Array.isArray(actionId) ? actionId : [actionId];
    if (!ids.some((id) => catalog.has(id))) {
      return { allowed: false, reason: ACTION_UNSUPPORTED_HINT };
    }
  }
  return { allowed: true };
}
