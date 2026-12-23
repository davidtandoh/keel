import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
});

import {
  NotificationBadge,
  NotificationToasts,
  parseDeepLinkView,
  shouldAutoDismiss,
  toneForSeverity,
  useNotificationsFeed,
  type NotificationItem,
} from "./Notifications";

function makeEvent(
  overrides: Partial<NotificationItem> = {},
): NotificationItem {
  return {
    id: "evt-1",
    kind: "worker_needs_input",
    severity: "warn",
    source_host: "station-a",
    observed_utc: "2026-12-21T15:00:00Z",
    summary: "[station-a] Worker codex-42 needs input",
    deep_link: "/#/workers",
    ...overrides,
  };
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

beforeEach(() => {
  vi.restoreAllMocks();
});

it("maps worker_needs_input to amber warn tone and parses deep links", () => {
  expect(toneForSeverity("warn", "worker_needs_input")).toBe("warn");
  expect(toneForSeverity("critical", "worker_needs_input")).toBe("warn");
  expect(toneForSeverity("critical", "host_offline")).toBe("bad");
  expect(toneForSeverity("info", "job_finished")).toBe("");
  expect(shouldAutoDismiss("info")).toBe(true);
  expect(shouldAutoDismiss("warn")).toBe(false);
  expect(shouldAutoDismiss("critical")).toBe(false);
  expect(parseDeepLinkView("/#/workers")).toBe("workers");
  expect(parseDeepLinkView("/#/tracing")).toBe("flows");
  expect(parseDeepLinkView("/#/decisions")).toBe("decisions");
  expect(parseDeepLinkView("/#/machines")).toBe("machines");
  expect(parseDeepLinkView("/#/unknown")).toBeNull();
});

it("auto-dismisses info toasts while keeping warn and critical sticky", () => {
  vi.useFakeTimers();
  const onNavigate = vi.fn();
  const events: NotificationItem[] = [
    makeEvent({
      id: "info-1",
      kind: "job_finished",
      severity: "info",
      summary: "[local] Job abc succeeded",
    }),
    makeEvent({
      id: "warn-1",
      kind: "worker_needs_input",
      severity: "warn",
      summary: "[station-a] Worker codex-42 needs input",
    }),
    makeEvent({
      id: "crit-1",
      kind: "host_offline",
      severity: "critical",
      summary: "[station-b] Host offline (unreachable)",
      deep_link: "/#/machines",
    }),
  ];

  render(
    <NotificationToasts
      events={events}
      onNavigate={onNavigate}
      autoDismissMs={4000}
    />,
  );

  expect(screen.getByText("[local] Job abc succeeded")).toBeTruthy();
  const warnToast = screen
    .getByText("[station-a] Worker codex-42 needs input")
    .closest("[data-tone]");
  expect(warnToast?.getAttribute("data-tone")).toBe("warn");
  expect(warnToast?.getAttribute("data-sticky")).toBe("true");

  act(() => {
    vi.advanceTimersByTime(4100);
  });

  expect(screen.queryByText("[local] Job abc succeeded")).toBeNull();
  expect(
    screen.getByText("[station-a] Worker codex-42 needs input"),
  ).toBeTruthy();
  expect(
    screen.getByText("[station-b] Host offline (unreachable)"),
  ).toBeTruthy();
});

it("dismisses sticky toast and navigates via deep link", async () => {
  const user = userEvent.setup();
  const onNavigate = vi.fn();
  render(<NotificationToasts events={[makeEvent()]} onNavigate={onNavigate} />);

  await user.click(screen.getByRole("button", { name: /view in workers/i }));
  expect(onNavigate).toHaveBeenCalledWith("workers");
  expect(
    screen.queryByText("[station-a] Worker codex-42 needs input"),
  ).toBeNull();
});

it("renders partial coverage warning in badge popover", async () => {
  const user = userEvent.setup();
  const onNavigate = vi.fn();
  render(
    <NotificationBadge
      data={{
        enabled: true,
        coverage: "partial",
        unreachable_hosts: ["worker-b"],
        active_alerts_count: 1,
        events: [makeEvent()],
      }}
      onNavigate={onNavigate}
    />,
  );

  await user.click(
    screen.getByRole("button", { name: /1 active notification/i }),
  );
  expect(
    screen.getByText(/partial coverage: unreachable worker-b/i),
  ).toBeTruthy();
  await user.click(screen.getByRole("button", { name: /open workers/i }));
  expect(onNavigate).toHaveBeenCalledWith("workers");
});

it("does not fetch when disabled and refetches on SSE revision increment", async () => {
  const fetchMock = vi.fn().mockImplementation(
    async () =>
      new Response(
        JSON.stringify({
          enabled: true,
          coverage: "complete",
          unreachable_hosts: [],
          active_alerts_count: 1,
          events: [makeEvent()],
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      ),
  );
  vi.stubGlobal("fetch", fetchMock);

  function Harness({
    enabled,
    revision,
  }: {
    enabled: boolean;
    revision: number;
  }) {
    const data = useNotificationsFeed(enabled, revision);
    return <span>{data?.events?.length ?? 0}</span>;
  }

  const { rerender } = render(<Harness enabled={false} revision={0} />);
  expect(fetchMock).not.toHaveBeenCalled();

  rerender(<Harness enabled={true} revision={1} />);
  await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
  expect(fetchMock.mock.calls[0]?.[0]).toBe("/api/notifications");

  rerender(<Harness enabled={true} revision={2} />);
  await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(2));
});
