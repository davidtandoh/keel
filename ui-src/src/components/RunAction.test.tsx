import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { ConsoleProvider, type Console } from "../console/store";
import { RunAction } from "./RunAction";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function mount(action: ReactElement) {
  const user = userEvent.setup();
  const plan = vi.fn();
  const refresh = vi.fn();
  const request = vi.fn();
  vi.stubGlobal("fetch", request);
  render(
    <ConsoleProvider
      value={
        {
          plan,
          refresh,
          e: { session: { interactive: true } },
        } as unknown as Console
      }
    >
      {action}
    </ConsoleProvider>,
  );
  return { user, plan, refresh, request };
}

it("opens the guarded plan by keyboard without running a command", async () => {
  const { user, plan, request } = mount(
    <RunAction
      label="Preview cleanup"
      action="inspect.clean_preview"
      params={{ host: "local" }}
      command="keel inspect --clean"
    />,
  );
  await user.tab();
  await user.keyboard("{Enter}");
  expect(plan).toHaveBeenCalledWith("inspect.clean_preview", { host: "local" });
  expect(request).not.toHaveBeenCalled();
});

const tracing = (
  <RunAction
    label="Re-check tracing"
    source="tracing"
    command="keel tracing status"
  />
);

it("discloses the original command and copies it without running", async () => {
  const { user, request } = mount(tracing);
  const summary = screen.getByText("Show command");
  expect(summary.closest("details")?.open).toBe(false);
  await user.click(summary);
  expect(summary.closest("details")?.open).toBe(true);
  await user.click(
    screen.getByRole("button", { name: "Copy keel tracing status" }),
  );
  expect(await navigator.clipboard.readText()).toBe("keel tracing status");
  expect(request).not.toHaveBeenCalled();
});

it("forces one probe and reloads cached evidence after it settles", async () => {
  const { user, request, refresh } = mount(tracing);
  let finish!: (response: Response) => void;
  request.mockReturnValueOnce(
    new Promise<Response>((resolve) => (finish = resolve)),
  );
  const button = screen.getByRole("button", { name: "Re-check tracing" });
  await user.click(button);
  expect(button.getAttribute("aria-busy")).toBe("true");
  expect(button.hasAttribute("disabled")).toBe(true);
  await user.click(button);
  expect(request).toHaveBeenCalledTimes(1);
  expect(request.mock.calls[0][0]).toBe("/api/tracing?refresh=1");
  expect(refresh).not.toHaveBeenCalled();
  finish(Response.json({ healthy: true }));
  const result = await screen.findByText("Updated.");
  expect(result.getAttribute("role")).toBe("status");
  expect(button.hasAttribute("disabled")).toBe(false);
  expect(refresh).toHaveBeenCalledWith();
});

it("reports a failed probe and allows a retry", async () => {
  const { user, request, refresh } = mount(
    <RunAction
      label="Preview cleanup"
      source="housekeep"
      command="keel housekeep --dry-run"
    />,
  );
  request
    .mockResolvedValueOnce(Response.json({ status: "unavailable" }))
    .mockResolvedValueOnce(new Response(null, { status: 503 }))
    .mockResolvedValueOnce(Response.json({ candidates: [] }));
  const button = screen.getByRole("button", { name: "Preview cleanup" });
  for (let i = 0; i < 2; i++) {
    await user.click(button);
    expect(await screen.findByText("Refresh failed. Try again.")).toBeTruthy();
    expect(refresh).not.toHaveBeenCalled();
  }
  await user.click(button);
  expect(request.mock.calls[2][0]).toBe("/api/housekeep?refresh=1");
  expect(await screen.findByText("Updated.")).toBeTruthy();
});

it("accepts the fleet probe, whose hosts sit under a status object", async () => {
  const { user, request, refresh } = mount(
    <RunAction label="Run doctor" source="status" command="keel doctor" />,
  );
  request.mockResolvedValueOnce(Response.json({ status: { hosts: [] } }));
  await user.click(screen.getByRole("button", { name: "Run doctor" }));
  expect(await screen.findByText("Updated.")).toBeTruthy();
  expect(request.mock.calls[0][0]).toBe("/api/status?refresh=1");
  expect(refresh).toHaveBeenCalledOnce();
});

it("opens a guided flow without planning or fetching", async () => {
  const onOpen = vi.fn();
  const { user, plan, request } = mount(
    <RunAction label="Start a worker" onOpen={onOpen} command="codex" />,
  );
  await user.click(screen.getByRole("button", { name: "Start a worker" }));
  expect(onOpen).toHaveBeenCalledOnce();
  expect(plan).not.toHaveBeenCalled();
  expect(request).not.toHaveBeenCalled();
});
