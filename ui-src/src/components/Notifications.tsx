import { useCallback, useEffect, useState } from "react";
import { getJson } from "../api";
import { isView, type ViewId } from "../console/store";
import { stamp } from "../format";
import { DomainIcon } from "./icons";

export interface NotificationItem {
  id: string;
  dedupe_key?: string;
  kind: string;
  severity: "info" | "warn" | "critical" | string;
  source_host: string;
  observed_utc: string;
  summary: string;
  deep_link?: string | null;
  evidence_source?: string;
}

export interface NotificationsPayload {
  enabled: boolean;
  role?: string;
  coverage?: "complete" | "partial" | string;
  unreachable_hosts?: string[];
  active_alerts_count?: number;
  unread_count?: number;
  quiet_hours_active?: boolean;
  events?: NotificationItem[];
}

export const INFO_AUTO_DISMISS_MS = 5000;

export function toneForSeverity(
  severity: string,
  kind?: string,
): "" | "warn" | "bad" {
  if (kind === "worker_needs_input") return "warn";
  if (severity === "critical") return "bad";
  if (severity === "warn") return "warn";
  return "";
}

export function shouldAutoDismiss(severity: string): boolean {
  return severity === "info";
}

export function parseDeepLinkView(link?: string | null): ViewId | null {
  if (!link) return null;
  const cleaned = link.replace(/^\/?#\/?/, "").split("?")[0];
  if (cleaned === "tracing") return "flows";
  if (cleaned === "matrix") return "machines";
  return isView(cleaned) ? cleaned : null;
}

export function useNotificationsFeed(enabled: boolean, revision: number) {
  const [data, setData] = useState<NotificationsPayload | null>(null);
  useEffect(() => {
    if (!enabled) {
      setData(null);
      return;
    }
    const controller = new AbortController();
    getJson("/api/notifications", { signal: controller.signal })
      .then((res) => {
        if (!controller.signal.aborted) {
          setData(res as unknown as NotificationsPayload);
        }
      })
      .catch(() => {
        /* keep previous state; never surface notification poll failures as console errors */
      });
    return () => controller.abort();
  }, [enabled, revision]);
  return data;
}

export function NotificationBadge({
  data,
  onNavigate,
}: {
  data: NotificationsPayload | null;
  onNavigate: (view: ViewId) => void;
}) {
  const [open, setOpen] = useState(false);
  if (!data?.enabled) return null;
  const events = Array.isArray(data.events) ? data.events : [];
  const count = data.active_alerts_count ?? data.unread_count ?? events.length;
  const partial = data.coverage === "partial";
  const unreachable = Array.isArray(data.unreachable_hosts)
    ? data.unreachable_hosts
    : [];
  const highestTone = events.some((ev) => ev.severity === "critical")
    ? "bad"
    : events.some(
          (ev) => ev.severity === "warn" || ev.kind === "worker_needs_input",
        ) || partial
      ? "warn"
      : "";

  return (
    <div className="notify-badge-wrap">
      <button
        type="button"
        className={`tbtn notify-badge ${highestTone}`}
        aria-label={
          count > 0
            ? `${count} active notifications`
            : "Notifications (all clear)"
        }
        aria-expanded={open}
        onClick={() => setOpen((prev) => !prev)}
      >
        <DomainIcon name="alert" />
        <span className="notify-badge-label">Alerts</span>
        {(count > 0 || partial) && (
          <span className={`notify-count ${highestTone}`}>
            {partial && count === 0 ? "!" : count}
          </span>
        )}
      </button>
      {open && (
        <div
          className="notify-popover"
          role="dialog"
          aria-label="Recent notifications"
        >
          <div className="notify-popover-head">
            <b>Notifications</b>
            <button
              type="button"
              className="notify-dismiss"
              aria-label="Close notifications"
              onClick={() => setOpen(false)}
            >
              Close
            </button>
          </div>
          {partial && (
            <p className="notify-partial" role="status">
              <span className="notify-dot warn" aria-hidden="true" />
              <span>
                Partial coverage: unreachable{" "}
                {unreachable.length ? unreachable.join(", ") : "hosts"}
              </span>
            </p>
          )}
          {events.length === 0 ? (
            <p className="notify-empty">
              {partial
                ? "No local alerts; coverage is incomplete."
                : "No recent notifications."}
            </p>
          ) : (
            <ul className="notify-list">
              {events.slice(0, 8).map((ev) => {
                const tone = toneForSeverity(ev.severity, ev.kind);
                const target = parseDeepLinkView(ev.deep_link);
                return (
                  <li key={ev.id} className={`notify-row ${tone}`}>
                    <div className="notify-row-meta">
                      <span
                        className={`notify-dot ${tone}`}
                        aria-hidden="true"
                      />
                      <span className={`notify-sev ${tone}`}>
                        {ev.kind === "worker_needs_input"
                          ? "Needs you"
                          : ev.severity}
                      </span>
                      <span className="notify-host">{ev.source_host}</span>
                      <span className="notify-time">
                        {stamp(ev.observed_utc)}
                      </span>
                    </div>
                    <p className="notify-row-text">{ev.summary}</p>
                    {target && (
                      <button
                        type="button"
                        className="notify-link"
                        onClick={() => {
                          onNavigate(target);
                          setOpen(false);
                        }}
                      >
                        Open {target === "flows" ? "tracing" : target} →
                      </button>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}

export function NotificationToasts({
  events,
  onNavigate,
  autoDismissMs = INFO_AUTO_DISMISS_MS,
}: {
  events: NotificationItem[];
  onNavigate: (view: ViewId) => void;
  autoDismissMs?: number;
}) {
  const [dismissed, setDismissed] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const dismiss = useCallback((id: string) => {
    setDismissed((prev) => {
      if (prev.has(id)) return prev;
      const next = new Set(prev);
      next.add(id);
      return next;
    });
  }, []);

  const visible = events.filter((ev) => !dismissed.has(ev.id)).slice(0, 3);

  useEffect(() => {
    const timers: number[] = [];
    for (const ev of visible) {
      if (shouldAutoDismiss(ev.severity)) {
        timers.push(window.setTimeout(() => dismiss(ev.id), autoDismissMs));
      }
    }
    return () => {
      for (const id of timers) window.clearTimeout(id);
    };
  }, [visible, dismiss, autoDismissMs]);

  if (!visible.length) return null;

  return (
    <div
      className="notify-stack"
      role="region"
      aria-label="Live notifications"
      aria-live="polite"
    >
      {visible.map((ev) => {
        const tone = toneForSeverity(ev.severity, ev.kind);
        const target = parseDeepLinkView(ev.deep_link);
        const sticky = !shouldAutoDismiss(ev.severity);
        return (
          <div
            key={ev.id}
            role={ev.severity === "critical" ? "alert" : "status"}
            data-severity={ev.severity}
            data-tone={tone || "info"}
            data-sticky={sticky ? "true" : "false"}
            className={`notify-toast ${tone}`}
          >
            <div className="notify-toast-head">
              <span className={`notify-dot ${tone}`} aria-hidden="true" />
              <span className={`notify-sev ${tone}`}>
                {ev.kind === "worker_needs_input" ? "Needs you" : ev.severity}
              </span>
              <span className="notify-host">{ev.source_host}</span>
              <button
                type="button"
                className="notify-dismiss"
                aria-label={`Dismiss ${ev.summary}`}
                onClick={() => dismiss(ev.id)}
              >
                Dismiss
              </button>
            </div>
            <p className="notify-toast-body">{ev.summary}</p>
            {target && (
              <button
                type="button"
                className="notify-link"
                onClick={() => {
                  onNavigate(target);
                  dismiss(ev.id);
                }}
              >
                View in {target === "flows" ? "tracing" : target} →
              </button>
            )}
          </div>
        );
      })}
    </div>
  );
}
