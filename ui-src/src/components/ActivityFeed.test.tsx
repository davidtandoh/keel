import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import type { Row } from "../model";
import { ActivityFeed, type ActivityFilter } from "./ActivityFeed";

// The kit reads the reduced-motion query at import.
vi.hoisted(() =>
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("reduce"),
    addEventListener() {},
    removeEventListener() {},
  })),
);
afterEach(cleanup);
afterAll(() => vi.unstubAllGlobals());

const at = (second: number) =>
  new Date(Date.UTC(2026, 0, 1, 0, 0, second)).toISOString();
const ev = (kind: string, second: number | null, extra: Row = {}): Row => ({
  kind,
  label: kind,
  preview: `${kind} ${second}`,
  timestamp: second === null ? undefined : at(second),
  ...extra,
});

function Harness({
  events,
  filter = "all",
}: {
  events: Row[];
  filter?: ActivityFilter;
}) {
  const [open, setOpen] = useState<Record<string, boolean>>({});
  return (
    <ActivityFeed
      events={events}
      filter={filter}
      open={open}
      onToggle={(key, next) => setOpen((prev) => ({ ...prev, [key]: next }))}
    />
  );
}

describe("ActivityFeed", () => {
  const feed = [ev("user", 0), ev("tool", 1), ev("tool", 5), ev("output", 6)];
  const summary = () => screen.getByText("2 events · Worked for 4s");

  it("renders a collapsed native summary that toggles and keeps its state", () => {
    const { container, rerender } = render(<Harness events={feed} />);
    const details = container.querySelector("details.work-summary");
    expect(details?.hasAttribute("open")).toBe(false);
    expect(summary().closest("summary")).toBeTruthy();
    // Collapsed: the existing cards are not in the feed.
    expect(screen.queryByText("tool 1")).toBeNull();
    fireEvent.click(summary());
    expect(details?.hasAttribute("open")).toBe(true);
    expect(screen.getByText("tool 1")).toBeTruthy();
    // A poll that grows the run keeps it open and updates its count.
    rerender(
      <Harness events={[...feed.slice(0, 3), ev("tool", 8), feed[3]]} />,
    );
    expect(screen.getByText("3 events · Worked for 7s")).toBeTruthy();
    expect(container.querySelector("details.work-summary[open]")).toBeTruthy();
    fireEvent.click(screen.getByText("3 events · Worked for 7s"));
    expect(container.querySelector("details.work-summary[open]")).toBeNull();
  });

  it("keeps repeated runs independently expandable", () => {
    const same = ev("tool", 1);
    const { container } = render(
      <Harness events={[same, ev("user", 2), same]} />,
    );
    const summaries = [
      ...container.querySelectorAll("details.work-summary > summary"),
    ];
    expect(summaries).toHaveLength(2);
    fireEvent.click(summaries[0]);
    expect(summaries[0].parentElement?.hasAttribute("open")).toBe(true);
    expect(summaries[1].parentElement?.hasAttribute("open")).toBe(false);
  });

  it("names a failure on the summary line so collapsing never hides it", () => {
    render(
      <Harness events={[ev("user", 0), ev("tool", 1, { is_error: true })]} />,
    );
    const line = screen.getByText("1 event · Worked for 0s").closest("summary");
    expect(line?.textContent).toContain("error");
    expect(line?.querySelector("svg[data-shape='square-bad']")).toBeTruthy();
  });

  it("keeps filtered events unfolded as in the shared worker detail", () => {
    const { rerender } = render(
      <Harness events={[feed[0], feed[3]]} filter="conversation" />,
    );
    expect(screen.queryByText(/events ·/)).toBeNull();
    expect(screen.getByText("user 0")).toBeTruthy();
    rerender(<Harness events={feed.slice(1, 3)} filter="tools" />);
    expect(screen.queryByText(/events ·/)).toBeNull();
    expect(screen.getByText("tool 1")).toBeTruthy();
    expect(screen.queryByText("user 0")).toBeNull();
  });
});
