// "Start a worker" for people: open the two-pane launch picker (P3-1), then
// review the guarded job.dispatch plan. Nothing starts before Confirm.
// The trigger stays disabled, with the reason, while the hub holds new
// dispatch: emergency stop, a read-only console or no fleet config.
import { useRef, useState } from "react";
import { isEmergencyStopped } from "../console/model";
import { useConsole, type Console } from "../console/store";
import { serverMode } from "../model";
import { INTERACTIVE_LABEL, LaunchPicker } from "./LaunchPicker";
import { RunAction } from "./RunAction";

/** Why new dispatch is held on this hub, or "" when it can go ahead. */
export function dispatchHold(c: Console): string {
  const mode = serverMode(c.e.session);
  if (isEmergencyStopped(c.e))
    return "Emergency stop active on hub — run keel stop --clear";
  if (c.e.shell?.meta?.config_loaded === false)
    return "Create a fleet config before starting a worker";
  if (mode.interactive === false) return mode.detail;
  return "";
}

/**
 * One launch picker and the opener that remembers who invoked it. Mount the
 * returned `picker` in a parent that outlives roster refreshes, so an open
 * draft survives the buttons that open it coming and going.
 */
export function useLaunchPicker(c: Console, selectedHost = "") {
  const [open, setOpen] = useState(false);
  const opener = useRef<HTMLElement | null>(null);
  const start = () => {
    if (dispatchHold(c)) return;
    opener.current =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    setOpen(true);
  };
  const picker = (
    <LaunchPicker
      c={c}
      open={open}
      onOpenChange={setOpen}
      returnFocus={opener}
      selectedHost={selectedHost}
    />
  );
  return { start, picker };
}

/**
 * `compact` drops the interactive-command hint, for a busy page header.
 * `onStart` opens a picker the parent owns; without it the button owns one.
 */
export function StartWorker({
  compact = false,
  onStart,
  selectedHost = "",
}: {
  compact?: boolean;
  onStart?: () => void;
  selectedHost?: string;
}) {
  const c = useConsole();
  const own = useLaunchPicker(c, selectedHost);
  const hold = dispatchHold(c);
  return (
    <>
      <RunAction
        label="Start a worker"
        icon="start"
        disabled={Boolean(hold)}
        title={hold || "Start a worker (hub-local only in v1)"}
        {...(compact
          ? {}
          : { commandLabel: INTERACTIVE_LABEL, command: "codex" })}
        onOpen={onStart ?? own.start}
      />
      {!onStart && own.picker}
    </>
  );
}
