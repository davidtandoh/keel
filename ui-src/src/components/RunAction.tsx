import { useEffect, useRef, useState } from "react";
import { loadResource } from "../api";
import { ACTION_READONLY_HINT } from "../console/actions";
import { SOURCES, useConsole } from "../console/store";
import type { Row } from "../model";
import { actionIcon, DomainIcon, type DomainIconName } from "./icons";
import { CheckDraw, Command, LiveSpinner } from "./kit";

type RefreshSource =
  | "tracing"
  | "housekeep"
  | "method"
  | "methodEvidence"
  | "mates"
  | "advise"
  | "status"
  | "doctor"
  | "projects"
  | "accounts";

type RunActionProps = {
  label: string;
  command?: string;
  commandLabel?: string;
  /** Guarded actions and refreshes already have an icon. */
  icon?: DomainIconName;
  /** Block the button, e.g. while a form can't go ahead yet. */
  disabled?: boolean;
  /** The id of the text that says why it is blocked. */
  describedBy?: string;
  title?: string;
  disabledReason?: string;
} & (
  | { action: string; params?: Row; source?: never; onOpen?: never }
  | {
      source: RefreshSource | [RefreshSource, RefreshSource];
      /** A valid report can omit the item selected in the drawer. */
      hasResult?: (data: Row | null) => boolean;
      action?: never;
      params?: never;
      onOpen?: never;
    }
  // Opens a guided flow that ends in its own Plan -> Confirm step.
  | { onOpen: () => void; action?: never; params?: never; source?: never }
);

const messages = {
  idle: "",
  busy: "Checking…",
  done: "Updated.",
  failed: "Refresh failed. Try again.",
  unconfigured: "Setup needed.",
};

export function RunAction(props: RunActionProps) {
  const c = useConsole();
  const probe = useRef<AbortController | null>(null);
  const [result, setResult] = useState<keyof typeof messages>("idle");
  const busy = result === "busy";
  const readonlyAction =
    Boolean(props.action) && c.e.session?.interactive === false;
  const isDisabled = busy || Boolean(props.disabled) || readonlyAction;
  const disabledTitle =
    props.disabledReason ?? (readonlyAction ? ACTION_READONLY_HINT : undefined);
  const sources = props.source ? [props.source].flat() : [];
  const hasResult = props.source && props.hasResult;
  const missing =
    result === "done" &&
    hasResult &&
    sources.some((source) => !hasResult(c.e[source]));
  const icon = props.icon ?? (props.source ? "sync" : actionIcon(props.action));
  useEffect(() => () => probe.current?.abort(), []);

  async function run() {
    if (props.disabled) return;
    if (props.onOpen) {
      props.onOpen();
      return;
    }
    if (!props.source) {
      c.plan(props.action, props.params);
      return;
    }
    probe.current = new AbortController();
    const { signal } = probe.current;
    setResult("busy");
    try {
      let updated = true;
      for (const source of sources) {
        let data: Row;
        try {
          data = await loadResource(SOURCES[source], true, signal);
        } catch {
          if (source === "doctor" && !signal.aborted) {
            data = await loadResource(SOURCES.status, true, signal);
          } else {
            throw new Error("refresh failed");
          }
        }
        if (signal.aborted) return;
        // A status word marks a failure. /api/status nests its hosts under `status`.
        const failed = typeof data.status === "string" || data.error;
        if (!Object.keys(data).length || failed) {
          setResult(data.status === "unconfigured" ? "unconfigured" : "failed");
          return;
        }
        if (hasResult && !hasResult(data)) updated = false;
      }
      // Reload cached evidence only after all requested probes succeed.
      c.refresh();
      setResult(updated ? "done" : "idle");
    } catch {
      if (!signal.aborted) setResult("failed");
    }
  }

  return (
    <div className="run-action">
      <div className="card-row">
        <button
          type="button"
          className="primary"
          onClick={run}
          disabled={isDisabled}
          title={isDisabled ? (disabledTitle ?? props.title) : props.title}
          aria-describedby={props.describedBy}
          aria-busy={busy}
        >
          {busy ? <LiveSpinner /> : icon && <DomainIcon name={icon} />}
          {props.label}
        </button>
        <span
          className={`hint run-action-status${!missing && result === "done" ? " is-done" : !missing && result === "failed" ? " is-failed" : ""}`}
          role="status"
        >
          {!missing && result === "done" && <CheckDraw />}
          {missing ? "" : messages[result]}
        </span>
      </div>
      {props.command && (
        <details>
          <summary>{props.commandLabel ?? "Show command"}</summary>
          <Command text={props.command} />
        </details>
      )}
    </div>
  );
}
