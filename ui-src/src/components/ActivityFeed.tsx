import { label, type Row } from "../model";
import { short } from "../format";
import { StateGlyph } from "./kit";

/** The Worker Dock activity filter. */
export type ActivityFilter = "all" | "conversation" | "tools";

import { foldActivity, runSummary } from "./activityRuns";
import { eventKey } from "./nudge";

/** One activity event, rendered as its kind's card. */
export function EventCard({ event }: { event: Row }) {
  const kind = String(event.kind ?? "output");
  const ts = label(event.timestamp, "time unknown");
  const evLabel = label(event.label, kind);
  const preview = label(event.preview, "");
  if (kind === "thought") {
    return (
      <details className="event event-card event-thought">
        <summary>
          <span className="event-label">Thinking</span>
          <small>{ts}</small>
          <span className="hint">{short(preview, 72)}</span>
        </summary>
        <pre>{preview}</pre>
      </details>
    );
  }
  const isUser = kind === "user";
  const [className, tone, badge] =
    kind === "tool"
      ? ["event-tool", "", evLabel]
      : kind === "error" || kind === "status"
        ? [`event-${kind}`, kind === "error" ? "bad" : "warn", evLabel]
        : isUser
          ? ["event-user", "", "User"]
          : ["event-output", "good", "Assistant"];
  return (
    <div className={`event event-card ${className}`}>
      <div className="event-meta">
        <span className={`event-label ${tone}`.trim()}>{badge}</span>
        <small>{ts}</small>
      </div>
      <pre>{preview}</pre>
    </div>
  );
}

/**
 * The Activity feed: conversation cards with collapsed work summaries
 * between them. `open` holds each summary's expansion by stable key, owned by
 * the caller so it survives polls and view switches.
 */
export function ActivityFeed({
  events,
  filter,
  open,
  onToggle,
}: {
  events: Row[];
  filter: ActivityFilter;
  open: Record<string, boolean>;
  onToggle: (key: string, open: boolean) => void;
}) {
  const seen = new Map<string, number>();
  const keyOf = (event: Row) => {
    const base = eventKey(event);
    const count = seen.get(base) ?? 0;
    seen.set(base, count + 1);
    return count ? `${base}\u0000${count}` : base;
  };
  if (filter !== "all")
    return (
      <>
        {events.map((event) => (
          <EventCard key={keyOf(event)} event={event} />
        ))}
      </>
    );
  return (
    <>
      {foldActivity(events, keyOf).map((item) => {
        if (item.kind === "event")
          return <EventCard key={item.key} event={item.event} />;
        const expanded = open[item.key] === true;
        return (
          <details
            key={item.key}
            className={`event-run work-summary${item.failed ? " is-failed has-error" : ""}`}
            open={expanded}
          >
            <summary
              onClick={(event) => {
                event.preventDefault();
                onToggle(item.key, !expanded);
              }}
            >
              <span className="run-chevron" aria-hidden="true">
                ›
              </span>
              <span className="run-summary">
                {runSummary(item.events.length, item.durationMs)}
              </span>
              {item.failed && (
                <span className="run-error work-summary-error">
                  <span aria-hidden="true">·</span>
                  <StateGlyph state="Failed" decorative animate={false} />
                  error
                </span>
              )}
            </summary>
            {expanded && (
              <div className="work-summary-events">
                {item.events.map((event, index) => (
                  <EventCard key={index} event={event} />
                ))}
              </div>
            )}
          </details>
        );
      })}
    </>
  );
}
