import { isTyping } from "../keyboard";
// The Workers detail pane: one worker beside the list at 1100 px and wider,
// a full-width view with "‹ Workers" below that. It renders the same
// WorkerPane as the bottom dock, which stays hidden on Workers while this is
// open; pinned workers become a small "Pinned · n" switcher in the header.
import { useEffect, useRef } from "react";
import { short } from "../format";
import { workerKey, workerSummary, type Worker } from "../model";
import { useConsole } from "../console/store";
import { WorkerPane } from "../components/WorkerPane";

/** Below this width the detail replaces the list instead of sitting beside it. */
const NARROW = "(max-width: 1099.98px)";
export const narrow = () =>
  typeof window.matchMedia === "function" &&
  Boolean(window.matchMedia(NARROW)?.matches);

export function WorkerDetail({
  worker,
  onClose,
}: {
  worker: Worker;
  onClose: (focusSelected?: boolean) => void;
}) {
  const c = useConsole();
  const key = workerKey(worker);
  const back = useRef<HTMLButtonElement>(null);
  // A full-width detail hides the list, so focus moves into the detail.
  useEffect(() => {
    if (
      narrow() &&
      !back.current?.parentElement?.contains(document.activeElement)
    )
      back.current?.focus();
  }, []);
  const pinned = c.pinned ?? [];
  const isPinned = Boolean(c.watching?.[key]);
  return (
    <section
      className="worker-detail"
      aria-label="Worker detail"
      tabIndex={-1}
      onKeyDown={(event) => {
        if (
          event.defaultPrevented ||
          event.nativeEvent.isComposing ||
          event.ctrlKey ||
          event.metaKey ||
          event.altKey ||
          !event.currentTarget.contains(event.target as Node) ||
          isTyping(event.target)
        )
          return;
        const key = event.key.toUpperCase();
        if (key === "ESCAPE") {
          event.preventDefault();
          onClose(true);
        } else if (key === "R" || key === "T") {
          event.preventDefault();
          if (event.repeat) return;
          const field =
            event.currentTarget.querySelector<HTMLInputElement>(
              ".nudge-box input",
            );
          if (key === "R" && field) field.focus();
          else
            event.currentTarget
              .querySelector<HTMLButtonElement>(
                `button[aria-keyshortcuts="${key}"]`,
              )
              ?.click();
        }
      }}
    >
      <button
        ref={back}
        type="button"
        className="detail-back"
        onClick={() => onClose(true)}
      >
        <span aria-hidden="true">‹ </span>Workers
      </button>
      <WorkerPane
        layout="detail"
        worker={worker}
        controls={c.paneControls ?? {}}
        revision={c.revision}
        onTakeControl={() => c.takeover(worker)}
        actions={
          <>
            {pinned.length > 0 && (
              <div
                className="pinned-switcher"
                role="group"
                aria-label={`Pinned · ${pinned.length}`}
              >
                <span className="pinned-label" aria-hidden="true">
                  Pinned · {pinned.length}
                </span>
                {pinned.map((entry) => {
                  const current = workerKey(entry) === key;
                  const name = workerSummary(entry);
                  return (
                    <button
                      key={workerKey(entry)}
                      type="button"
                      className="pinned-chip"
                      aria-current={current ? "true" : undefined}
                      aria-label={name}
                      title={`${name} · ${entry.host}`}
                      onClick={() => c.select?.(entry)}
                    >
                      {short(name, 20)}
                    </button>
                  );
                })}
              </div>
            )}
            <button
              type="button"
              aria-pressed={isPinned}
              title={
                isPinned
                  ? "Stop keeping this worker in the dock on other pages"
                  : "Keep this worker in the dock on other pages"
              }
              onClick={() => (isPinned ? c.unpin?.(worker) : c.pin(worker))}
            >
              {isPinned ? "Pinned" : "Pin"}
            </button>
            <button
              type="button"
              className="detail-close"
              aria-label="Close worker detail"
              title="Close"
              onClick={() => onClose()}
            >
              ×
            </button>
          </>
        }
      />
    </section>
  );
}
