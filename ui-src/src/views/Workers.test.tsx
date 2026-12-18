import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState, type ReactNode } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ConsoleProvider, type Console } from "../console/store";
import { WorkersView } from "./Workers";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
beforeEach(() => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () =>
      Response.json({ projects: [{ name: "sample", path: "/work/sample" }] }),
    ),
  );
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function mount(e: Record<string, unknown> = {}, over: Partial<Console> = {}) {
  const plan = vi.fn();
  function Harness() {
    const [drawer, setDrawer] = useState<((c: Console) => ReactNode) | null>(
      null,
    );
    const value = {
      view: "workers",
      factory: "",
      unavailable: 0,
      plan,
      show: vi.fn(),
      open: (_: string, __: string, body: (c: Console) => ReactNode) =>
        setDrawer(() => body),
      ...over,
      e: {
        factories: [],
        loops: [],
        workers: { workers: [] },
        session: { interactive: true },
        ...e,
      },
    } as unknown as Console;
    return (
      <ConsoleProvider value={value}>
        <WorkersView host="" onHost={() => {}} />
        {drawer && <aside aria-label="drawer">{drawer(value)}</aside>}
      </ConsoleProvider>
    );
  }
  render(<Harness />);
  return { plan };
}

it("teaches the empty roster and plans a worker only from complete input", async () => {
  const user = userEvent.setup();
  const { plan } = mount();
  expect(screen.queryByRole("table")).toBeNull();
  await user.click(screen.getByRole("button", { name: "Start a worker" }));
  const form = within(screen.getByLabelText("drawer"));
  const review = form.getByRole("button", { name: "Review plan" });
  await user.click(review);
  expect(form.getByRole("alert").textContent).toMatch(/folder path/);
  await user.type(form.getByLabelText("Folder"), "/work/sample project");
  await user.click(review);
  expect(form.getByRole("alert").textContent).toMatch(/task/);
  expect(plan).not.toHaveBeenCalled();
  await user.click(form.getByText("Start an interactive session instead"));
  expect(form.getByText("cd '/work/sample project' && codex")).toBeTruthy();
  await user.click(form.getByRole("button", { name: "Claude" }));
  expect(form.getByText("cd '/work/sample project' && claude")).toBeTruthy();
  await user.type(form.getByLabelText("Task"), "Fix the tests");
  await user.click(review);
  expect(plan).toHaveBeenCalledExactlyOnceWith("job.dispatch", {
    agent: "claude",
    cwd: "/work/sample project",
    prompt: "Fix the tests",
  });
});

it("collapses to one line only when milestone evidence is trustworthy", () => {
  mount();
  expect(screen.getByText("No milestones running")).toBeTruthy();
  for (const [e, over] of [
    [{ overviewChecking: true }, {}],
    [{}, { unavailable: 1 }],
  ] as const) {
    cleanup();
    mount(e, over);
    expect(screen.queryByText("No milestones running")).toBeNull();
  }
});

it("highlights the current stage of each milestone", async () => {
  mount({
    loops: [
      { milestone_id: "alpha", phase: { kind: "building" } },
      {
        milestone_id: "beta",
        phase: { kind: "paused", previous_phase: { kind: "cross_model_qa" } },
      },
      { milestone_id: "gamma", phase: { kind: "complete" } },
      { milestone_id: "delta", phase: { kind: "mystery" } },
    ],
  });
  expect(screen.getByText("3 running · 1 complete")).toBeTruthy();
  const rows = screen.getAllByRole("listitem");
  const read = rows.map((row) => [
    row.textContent,
    row.querySelectorAll(".is-done").length,
    row.querySelectorAll(".is-current").length,
  ]);
  expect(read).toEqual([
    ["alphaBuild", 2, 1],
    ["betaWaiting at Review", 3, 1],
    ["deltaStage not reported", 0, 0],
    ["gammaComplete", 6, 0],
  ]);
  expect(document.body.textContent).not.toContain("No active evidence");
});
