import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import type { Worker } from "../model";
import { ActivityTimeline } from "./ActivityTimeline";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});

afterEach(cleanup);
afterAll(() => vi.unstubAllGlobals());

describe("ActivityTimeline", () => {
  it("renders a clean one-line empty state when there are no workers", () => {
    const { container } = render(<ActivityTimeline workers={[]} />);
    expect(
      screen.getByText("No active or recent workers detected."),
    ).toBeTruthy();
    expect(screen.queryByRole("list")).toBeNull();
    expect(container.querySelector("[style]")).toBeNull();
  });

  it("groups workers by harness and host, color-codes status, and pins on click", async () => {
    const user = userEvent.setup();
    const onSelect = vi.fn();
    const workers: Worker[] = [
      {
        host: "node-1",
        pid: 101,
        harness: "codex",
        state: "working",
        elapsed: "4m",
        cpu_percent: 25,
      },
      {
        host: "node-2",
        pid: 102,
        harness: "claude",
        state: "human_driving",
        elapsed: "12m",
      },
      {
        host: "node-2",
        pid: 103,
        harness: "agy",
        state: "idle",
        elapsed: "30m",
      },
    ];

    const { container } = render(
      <ActivityTimeline workers={workers} onSelectWorker={onSelect} />,
    );
    expect(container.querySelector("[style]")).toBeNull();

    const lanes = screen.getAllByRole("listitem");
    expect(lanes).toHaveLength(3);
    expect(lanes[0].textContent).toContain("Codex");
    expect(lanes[0].textContent).toContain("node-1");
    expect(lanes[1].textContent).toContain("Claude");
    expect(lanes[1].textContent).toContain("node-2");
    expect(lanes[2].textContent).toContain("Antigravity");

    const codexBtn = within(lanes[0]).getByRole("button", {
      name: "Watch Codex #101 · node-1 · Working · 4m",
    });
    expect(codexBtn.classList.contains("is-working")).toBe(true);

    const claudeBtn = within(lanes[1]).getByRole("button", {
      name: "Watch Claude #102 · node-2 · Waiting · 12m",
    });
    expect(claudeBtn.classList.contains("is-waiting")).toBe(true);

    const agyBtn = within(lanes[2]).getByRole("button", {
      name: "Watch Antigravity #103 · node-2 · Idle · 30m",
    });
    expect(agyBtn.classList.contains("is-idle")).toBe(true);

    await user.click(codexBtn);
    expect(onSelect).toHaveBeenCalledWith(workers[0]);
  });
});
