import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it } from "vitest";
import { TraceTimeline, timelineModel, traceDuration } from "./TraceTimeline";

afterEach(cleanup);
it("preserves overlap and gaps in absolute timestamps", () => {
  const model = timelineModel(
    [
      { start_ms: 100000, duration_ms: 2000 },
      { start_ms: 101000, duration_ms: 500 },
      { start_ms: 104000, duration_ms: 1000 },
    ],
    6000,
  );
  expect(model.rows.map((r) => r.start)).toEqual([0, 1000, 4000]);
  expect(model.total).toBe(6000);
  expect(
    timelineModel([{ start_ms: 102000, duration_ms: 1000 }], 5000, 100000)
      .rows[0].start,
  ).toBe(2000);
  expect(model.estimated).toBe(false);
});
it("derives missing offsets and keeps invalid or zero durations finite", () => {
  const model = timelineModel(
    [{ duration_ms: 2000 }, { duration_ms: -1 }, { duration_ms: 1000 }],
    0,
  );
  expect(model.rows.map((r) => r.start)).toEqual([0, 2000, 2000]);
  expect(model.total).toBe(3000);
  expect(model.estimated).toBe(true);
  expect(timelineModel([], 0).total).toBe(0);
  expect(traceDuration(86000)).toBe("1 m 26 s");
  expect(traceDuration(41000)).toBe("41 s");
  expect(traceDuration(120)).toBe("<1 s");
});
it("opens step preview, status and retries through keyboard selection", async () => {
  const user = userEvent.setup();
  render(
    <TraceTimeline
      steps={[
        {
          step_id: "a",
          kind: "tool",
          label: "Test",
          duration_ms: 1000,
          status: "error",
          retry_count: 2,
          preview: "Failure detail",
        },
      ]}
      duration={1000}
    />,
  );
  expect(screen.queryByText("Failure detail")).toBeNull();
  const bar = screen.getByRole("button", {
    name: /Tool: Test.*1 s.*error.*2 retries/i,
  });
  bar.focus();
  await user.keyboard("{Enter}");
  expect(
    screen.getByRole("complementary", { name: "Step detail" }),
  ).toBeTruthy();
  expect(screen.getByText("Failure detail")).toBeTruthy();
  expect(bar.getAttribute("aria-pressed")).toBe("true");
  await user.click(screen.getByRole("button", { name: "Close step detail" }));
  expect(screen.queryByText("Failure detail")).toBeNull();
  expect(document.activeElement).toBe(bar);
  await user.keyboard(" ");
  expect(screen.getByText("Failure detail")).toBeTruthy();
  await user.keyboard("{Escape}");
  expect(screen.queryByText("Failure detail")).toBeNull();
});

it("renders a shared scale, kind labels and zero-duration markers", () => {
  const kinds = [
    "prompt",
    "llm",
    "tool",
    "retry_loop",
    "error",
    "answer",
    "future",
  ];
  const { container } = render(
    <TraceTimeline
      duration={10000}
      steps={kinds.map((kind, i) => ({
        step_id: String(i),
        kind,
        label: kind,
        start_ms: 100000 + i * 1000,
        duration_ms: i === 6 ? 0 : 1000,
        status: "ok",
      }))}
    />,
  );
  const bars = container.querySelectorAll(".trace-track rect");
  expect(bars[0].getAttribute("x")).toBe("0");
  expect(bars[1].getAttribute("x")).toBe("100");
  expect(bars[1].getAttribute("width")).toBe("100");
  expect(container.querySelectorAll(".trace-instant")).toHaveLength(1);
  expect(screen.getAllByRole("button")).toHaveLength(7);
  expect(screen.getByLabelText("Retry")).toBeTruthy();
  expect(screen.getByLabelText("Error")).toBeTruthy();
});

it("keeps empty timelines readable without invalid coordinates", () => {
  render(<TraceTimeline steps={[]} duration={0} />);
  expect(
    screen.getByText("No prompt, model, tool, or answer spans."),
  ).toBeTruthy();
  expect(screen.queryAllByRole("button")).toHaveLength(0);
});
