// Workers detail pane (W3): the same WorkerPane as the bottom dock, an
// identity header instead of a PID title, Details ▸ for identifiers and
// terminal attach, honest nudge receipts and folded activity.
import { act, cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as api from "../api";
import { ACK_SPINNER_MS } from "../components/kit";
import { WorkerDock } from "../components/WorkerDock";
import { ConsoleProvider, type Console } from "../console/store";
import type { Worker } from "../model";
import { WorkerDetail } from "./WorkerDetail";

// The stage clock reads this query at import. The detail renders wide.
vi.hoisted(() =>
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("reduce"),
    addEventListener() {},
    removeEventListener() {},
  })),
);

const SESSION = {
  interactive: true,
  mode: "local_interactive",
  capabilities: { nudge: true },
};

const at = (seconds: number) =>
  new Date(Date.UTC(2026, 11, 20, 9, 0, seconds)).toISOString();

const FEED = [
  { kind: "user", preview: "Fix the parser", timestamp: at(0) },
  { kind: "tool", label: "Read", preview: "src/a.rs", timestamp: at(1) },
  { kind: "thought", preview: "Plan the fix", timestamp: at(20) },
  { kind: "error", label: "Error", preview: "exit 1", timestamp: at(126) },
  { kind: "output", preview: "Fixed", timestamp: at(130) },
];

const asking: Worker = {
  host: "alpha",
  pid: 4242,
  harness: "codex",
  state: "running",
  lifecycle: "needs_captain",
  summary: "Rename the parser module",
  project: "sample",
  branch: "topic",
  worktree: "sample-topic",
  cpu_percent: 12.5,
  rss_mb: 300,
  elapsed: "8m",
  glass_session: "session-7",
  current_action: "Which name should it take?",
};

function makeConsole(over: Partial<Console> = {}, hostsMeta = {}): Console {
  return {
    view: "workers",
    factory: "",
    open: vi.fn(),
    close: vi.fn(),
    show: vi.fn(),
    plan: vi.fn(),
    pin: vi.fn(),
    unpin: vi.fn(),
    select: vi.fn(),
    takeover: vi.fn(),
    handback: vi.fn(),
    refresh: vi.fn(),
    openPalette: vi.fn(),
    setFactory: vi.fn(),
    drawer: null,
    floor: null,
    revision: 0,
    connected: true,
    sessionsNote: "",
    unavailable: 0,
    stage: { current: null },
    theme: "dark",
    paneControls: { session: SESSION },
    ...over,
    e: {
      shell: { meta: { config_loaded: true }, hosts_meta: hostsMeta },
      status: { hosts: [] },
      decisions: { items: [] },
      workers: { workers: [asking] },
      factories: [],
      loops: [],
      session: SESSION,
    },
  } as unknown as Console;
}

const mount = (view: ReactElement, c: Console) =>
  render(<ConsoleProvider value={c}>{view}</ConsoleProvider>);

const feed = (events: Record<string, unknown>[]) =>
  vi.spyOn(api, "useResource").mockReturnValue({
    data: { events },
    loading: false,
    error: "",
  } as unknown as ReturnType<typeof api.useResource>);

const detail = (c: Console, worker = asking, onClose = vi.fn()) =>
  mount(<WorkerDetail worker={worker} onClose={onClose} />, c);

const dock = (c: Console) =>
  mount(
    <WorkerDock
      workers={[asking]}
      onWorkers={vi.fn()}
      revision={0}
      session={SESSION}
    />,
    c,
  );

beforeEach(() => {
  feed(FEED);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

/** What a pane says about its worker: header, decision and work summary. */
function paneReading() {
  const pane = document.querySelector(".worker-pane")!;
  return {
    header: pane.querySelector(".pane-identity .pane-meta")?.textContent,
    summary: pane.querySelector(".pane-summary")?.textContent,
    status: pane.querySelector(".pane-identity .state-badge")?.textContent,
    decision: pane.querySelector(".dock-decision")?.textContent,
    runs: [...pane.querySelectorAll(".event-run > summary")].map(
      (node) => node.textContent,
    ),
    receipt: Boolean(pane.querySelector('[aria-label="Nudge receipt"]')),
  };
}

describe("one WorkerPane in the detail pane and the dock", () => {
  it("renders the same decision, identity and work summary in both", () => {
    const c = makeConsole();
    detail(c);
    const inDetail = paneReading();
    expect(
      document.querySelector(".worker-detail .worker-pane.is-detail"),
    ).toBeTruthy();
    cleanup();
    dock(c);
    const inDock = paneReading();
    expect(document.querySelector(".dock .worker-pane.is-dock")).toBeTruthy();
    expect(inDock).toEqual(inDetail);
    expect(inDetail.decision).toContain("Which name should it take?");
    expect(inDetail.runs).toHaveLength(1);
    expect(inDetail.receipt).toBe(true);
  });
});

describe("identity header", () => {
  it("names the work, harness, machine and branch, never the PID", () => {
    detail(makeConsole({}, { alpha: { connection_kind: "ssh" } }));
    const header = document.querySelector<HTMLElement>(".pane-identity")!;
    expect(
      within(header).getByRole("heading", { name: "Rename the parser module" }),
    ).toBeTruthy();
    expect(header.querySelector(".state-badge")?.textContent).toBe("Needs you");
    // The state reads by shape as well as the word.
    expect(header.querySelector(".state-glyph.diamond")).toBeTruthy();
    expect(header.textContent).toContain("Codex");
    expect(header.textContent).toMatch(/alpha.*SSH polling/);
    expect(header.textContent).toContain("sample · topic");
    expect(header.textContent).not.toContain("4242");
    expect(header.textContent).not.toMatch(/codex · alpha \//);
  });

  it("keeps identifiers, lease wording and attach under Details", () => {
    detail(makeConsole());
    const details = document.querySelector<HTMLDetailsElement>(
      "details.pane-details",
    )!;
    expect(details.open).toBe(false);
    expect(details.querySelector(":scope > summary")?.textContent).toBe(
      "Details",
    );
    const facts = details.querySelector(".pane-facts")!.textContent;
    for (const fact of [
      "PID4242",
      "CPU12.5%",
      "RAM300 MB",
      "Age8m",
      "Sessionsession-7",
      "ControlRead-only",
    ])
      expect(facts).toContain(fact);
    const attach = details.querySelector<HTMLDetailsElement>(
      "details.pane-attach",
    )!;
    expect(attach.querySelector("summary")?.textContent).toBe(
      "Continue in your terminal",
    );
    const note = within(attach).getByRole("note", { name: "CLI attach" });
    expect(within(note).getByRole("button", { name: /^Copy / })).toBeTruthy();
    // Nothing about the process sits outside Details.
    const outside = document.querySelector(".worker-pane")!.cloneNode(true) as
      HTMLElement | undefined;
    outside!.querySelector("details.pane-details")!.remove();
    expect(outside!.textContent).not.toContain("4242");
    expect(outside!.textContent).not.toContain("Operator lease");
  });

  it("keeps terminal instructions collapsed after restoring control", () => {
    detail(
      makeConsole({
        paneControls: {
          session: SESSION,
          leases: { "alpha:4242": { milestone: "m1-task", reservedAt: 1 } },
        },
      }),
    );
    const details = document.querySelector<HTMLDetailsElement>(
      "details.pane-details",
    )!;
    expect(details.open).toBe(false);
    expect(
      details.querySelector<HTMLDetailsElement>("details.pane-attach")!.open,
    ).toBe(false);
    expect(screen.getByText("Control restored")).toBeTruthy();
    expect(details.textContent).not.toMatch(/lease|Server granted/i);
    expect(
      screen.getByText("You're in control", { selector: ".ctrl-pill" }),
    ).toBeTruthy();
  });
});

describe("control line", () => {
  it("says Agent driving and offers Nudge, Take control and the handoff", async () => {
    const user = userEvent.setup();
    const c = makeConsole();
    detail(c, {
      ...asking,
      glass_kind: "omnigent",
      glass_url: "http://127.0.0.1:9/s",
    });
    const line = document.querySelector<HTMLElement>(".ctrl-bar")!;
    expect(
      within(line).getByText("Agent driving", { selector: ".ctrl-pill" }),
    ).toBeTruthy();
    expect(within(line).getByRole("button", { name: "Nudge" })).toBeTruthy();
    expect(
      within(line).getByRole("link", { name: "Open in Omnigent" }),
    ).toBeTruthy();
    // Take control goes through the app so the worker is pinned first.
    await user.click(
      within(line).getByRole("button", { name: "Take control" }),
    );
    expect(c.takeover).toHaveBeenCalledWith(
      expect.objectContaining({ pid: 4242 }),
    );
  });
});

describe("honest nudge receipts", () => {
  const send = async (c: Console, text = "Use parse_v2") => {
    detail(c);
    act(() => screen.getByRole("button", { name: "Nudge" }).click());
    const input = screen.getByRole("textbox", { name: "Nudge message" });
    const { fireEvent } = await import("@testing-library/react");
    fireEvent.change(input, { target: { value: text } });
    fireEvent.submit(input.closest("form")!);
  };
  const receipt = () =>
    within(screen.getByRole("group", { name: "Nudge receipt" })).getByRole(
      "status",
    );

  it("shows Sending… only after 1.5 s without an acknowledgement", async () => {
    vi.useFakeTimers();
    vi.spyOn(api, "postJson").mockReturnValue(new Promise(() => {}));
    await send(makeConsole());
    expect(receipt().textContent).toBe("");
    await act(async () => vi.advanceTimersByTime(ACK_SPINNER_MS - 100));
    expect(receipt().textContent).toBe("");
    await act(async () => vi.advanceTimersByTime(200));
    expect(receipt().textContent).toBe("Sending…");
  });

  it("never says Delivered for an accepted but unacknowledged send", async () => {
    vi.useFakeTimers();
    vi.spyOn(api, "postJson").mockResolvedValue({ accepted: true });
    await send(makeConsole());
    await act(async () => vi.advanceTimersByTime(5000));
    expect(receipt().textContent).toBe("Sending…");
    expect(receipt().textContent).not.toContain("Delivered");
  });

  it("says Delivered once the server acknowledges", async () => {
    vi.spyOn(api, "postJson").mockResolvedValue({ status: "delivered" });
    const onNudgePending = vi.fn();
    await send(
      makeConsole({ paneControls: { session: SESSION, onNudgePending } }),
    );
    await vi.waitFor(() => expect(receipt().textContent).toBe("Delivered"));
    expect(onNudgePending.mock.calls).toEqual([
      ["alpha:4242", true],
      ["alpha:4242", false],
    ]);
    expect(receipt().querySelector(".keel-check")).toBeTruthy();
  });

  it("says Sent · confirming on next check for SSH polling", async () => {
    vi.spyOn(api, "postJson").mockResolvedValue({});
    await send(makeConsole({}, { alpha: { connection_kind: "ssh" } }));
    await vi.waitFor(() =>
      expect(receipt().textContent).toBe("Sent · confirming on next check"),
    );
  });

  it("says Not delivered · Retry and retries the same text with a new id", async () => {
    const post = vi
      .spyOn(api, "postJson")
      .mockResolvedValue({ status: "failed", reason: "no session" });
    await send(makeConsole());
    await vi.waitFor(() =>
      expect(receipt().textContent).toMatch(/^Not delivered.*·Retry$/),
    );
    expect(receipt().querySelector(".square-bad")).toBeTruthy();
    act(() => within(receipt()).getByRole("button", { name: "Retry" }).click());
    await vi.waitFor(() => expect(post).toHaveBeenCalledTimes(2));
    const [first, second] = post.mock.calls.map(
      ([, body]) => body as Record<string, unknown>,
    );
    expect(second.text).toBe(first.text);
    expect(second.client_message_id).not.toBe(first.client_message_id);
  });

  it("says Outcome unknown · Check again, which repeats the same request id", async () => {
    const post = vi
      .spyOn(api, "postJson")
      .mockResolvedValue({ status: "unknown" });
    await send(makeConsole());
    await vi.waitFor(() =>
      expect(receipt().textContent).toBe("Outcome unknown·Check again"),
    );
    expect(receipt().textContent).not.toContain("Delivered");
    act(() =>
      within(receipt()).getByRole("button", { name: "Check again" }).click(),
    );
    await vi.waitFor(() => expect(post).toHaveBeenCalledTimes(2));
    const [first, second] = post.mock.calls.map(
      ([, body]) => body as Record<string, unknown>,
    );
    expect(second.client_message_id).toBe(first.client_message_id);
  });
});

describe("activity", () => {
  it("folds work runs into one line with duration and an error flag", async () => {
    const user = userEvent.setup();
    detail(makeConsole());
    expect(screen.getAllByRole("tab").map((tab) => tab.textContent)).toEqual([
      "Activity",
      "Diffs",
      "Terminal",
    ]);
    const run = document.querySelector<HTMLDetailsElement>(".event-run")!;
    expect(run.querySelector("summary")?.textContent).toBe(
      "›3 events · Worked for 2m 05s·error",
    );
    expect(run.querySelector(".run-error .square-bad")).toBeTruthy();
    expect(run.open).toBe(false);
    // The conversation stays readable around the fold.
    expect(screen.getByText("Fix the parser")).toBeTruthy();
    expect(screen.getByText("Fixed")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Tools" }));
    expect(document.querySelector(".event-run")).toBeNull();
  });
});

describe("detail header controls", () => {
  const second: Worker = { ...asking, pid: 7, summary: "Write release notes" };

  it("switches between pinned workers from a Pinned · n group", async () => {
    const user = userEvent.setup();
    const c = makeConsole({
      pinned: [asking, second],
      watching: { "alpha:4242": true, "alpha:7": true },
    });
    detail(c);
    const group = screen.getByRole("group", { name: "Pinned · 2" });
    expect(
      within(group)
        .getByRole("button", { name: "Rename the parser module" })
        .getAttribute("aria-current"),
    ).toBe("true");
    await user.click(
      within(group).getByRole("button", { name: "Write release notes" }),
    );
    expect(c.select).toHaveBeenCalledWith(second);
  });

  it("pins, unpins and closes", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    const c = makeConsole();
    detail(c, asking, onClose);
    expect(screen.queryByRole("group", { name: /^Pinned/ })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Pin" }));
    expect(c.pin).toHaveBeenCalledWith(asking);
    cleanup();
    const pinned = makeConsole({ watching: { "alpha:4242": true } });
    detail(pinned, asking, onClose);
    const toggle = screen.getByRole("button", { name: "Pinned" });
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    await user.click(toggle);
    expect(pinned.unpin).toHaveBeenCalledWith(asking);
    await user.click(screen.getByRole("button", { name: "Workers" }));
    await user.click(
      screen.getByRole("button", { name: "Close worker detail" }),
    );
    expect(onClose).toHaveBeenCalledTimes(2);
  });
});
