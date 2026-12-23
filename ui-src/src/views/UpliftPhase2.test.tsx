// Visual & UX uplift Phase 2 (P2-1 … P2-10): shape-coded glyphs, structured
// decisions, one "Needs you" queue, machine tints and grouping, connection
// cues and honest delivery receipts.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
import {
  afterAll,
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
} from "vitest";
import * as api from "../api";
import {
  DeliveryReceipt,
  StateGlyph,
  stateGlyph,
  useDelivery,
  type DeliveryMode,
} from "../components/kit";
import {
  CONNECTION_WORDS,
  HostConnectionCue,
  connectionMode,
  deliveryMode,
} from "../components/PeerHealth";
import { SidebarRail } from "../components/Strip";
import { WorkerDock } from "../components/WorkerDock";
import { acknowledgesNudge } from "../components/nudge";
import {
  DecisionCard,
  confirmOutcome,
  decisionPriority,
  openPlan,
  workerDecision,
} from "../console/inspectors";
import { fleetSnapshot, needsYouQueue } from "../console/headline";
import type { Evidence } from "../console/model";
import { ConsoleProvider, type Console } from "../console/store";
import {
  GROUP_COUNT,
  GROUP_TINT_PERCENT,
  TINT_STORE_KEY,
  allocateGroupTints,
  hashId,
  resetGroupTints,
} from "../lib/groupTint";
import { LIFECYCLE_LABELS, LIFECYCLE_STATES, type Worker } from "../model";
import type { HostView } from "../stage/stageEngine";
import { DecisionsView } from "./Decisions";
import { FloorMap } from "./FloorMap";
import { GROUP_KEY, WorkersView } from "./Workers";

// The stage clock reads this query at import; tests flip `media.reduce`.
const media = vi.hoisted(() => {
  const state = { reduce: true };
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("reduce") ? state.reduce : false,
    addEventListener() {},
    removeEventListener() {},
  }));
  return state;
});
beforeEach(() => {
  media.reduce = true;
  window.localStorage?.removeItem(GROUP_KEY);
  resetGroupTints();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
});
afterAll(() => vi.unstubAllGlobals());

function makeConsole(
  overrides: Partial<Console> = {},
  evidence: Record<string, unknown> = {},
): Console {
  return {
    view: "workers",
    factory: "",
    open: vi.fn(),
    close: vi.fn(),
    show: vi.fn(),
    plan: vi.fn(),
    pin: vi.fn(),
    unpin: vi.fn(),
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
    ...overrides,
    e: {
      shell: { meta: { config_loaded: true }, hosts_meta: {} },
      status: { hosts: [] },
      decisions: { items: [] },
      workers: { workers: [] },
      factories: [],
      loops: [],
      session: { interactive: true, mode: "local_interactive" },
      ...evidence,
    },
  } as unknown as Console;
}
const mount = (view: ReactElement, c: Console) =>
  render(<ConsoleProvider value={c}>{view}</ConsoleProvider>);

const worker = (over: Partial<Worker> = {}): Worker => ({
  host: "alpha",
  pid: 11,
  harness: "codex",
  state: "running",
  lifecycle: "working",
  summary: "Task",
  ...over,
});

// ---------------------------------------------------------------- P2-1 ---
describe("P2-1 shape-coded state glyphs", () => {
  const shapeOf = (state: string) => stateGlyph(state).shape;

  it("gives the six lifecycle categories six distinct shapes", () => {
    const categories = {
      Working: "arc",
      Idle: "ring",
      "Needs you": "diamond",
      Waiting: "dashed-ring",
      Stopped: "square",
      Blocked: "square-bad",
    };
    for (const [state, shape] of Object.entries(categories))
      expect(shapeOf(state)).toBe(shape);
    expect(new Set(Object.values(categories)).size).toBe(6);
    expect(shapeOf("Recovering")).toBe("dashed-ring");
    expect(shapeOf("Failed")).toBe("square-bad");
  });

  it("never paints a working worker green; green is healthy or succeeded", () => {
    expect(stateGlyph("Working").tone).toBe("info");
    for (const lifecycle of LIFECYCLE_STATES)
      if (stateGlyph(LIFECYCLE_LABELS[lifecycle]).tone === "good")
        throw new Error(`${lifecycle} is green`);
    expect(stateGlyph("Healthy")).toMatchObject({
      shape: "check",
      tone: "good",
    });
    expect(stateGlyph("Succeeded")).toMatchObject({
      shape: "check",
      tone: "good",
    });
  });

  it("fails closed for unknown words and keeps the bad tone for Unknown", () => {
    expect(stateGlyph("Unknown")).toMatchObject({
      shape: "square-bad",
      tone: "bad",
    });
    expect(stateGlyph("frobnicated")).toMatchObject({
      shape: "dashed-ring",
      tone: "muted",
      word: "frobnicated",
    });
  });

  it("names a standalone glyph and hides a glyph paired with its word", () => {
    const { container, rerender } = render(<StateGlyph state="Needs you" />);
    expect(screen.getByRole("img", { name: "Needs you" })).toBeTruthy();
    rerender(<StateGlyph state="Needs you" decorative />);
    expect(screen.queryByRole("img")).toBeNull();
    expect(
      container.querySelector(".glyph-slot")?.getAttribute("aria-hidden"),
    ).toBe("true");
  });

  it("animates the arc only while working and only if asked", () => {
    const { container, rerender } = render(<StateGlyph state="Working" />);
    expect(container.querySelector(".state-glyph.arc.is-live")).toBeTruthy();
    rerender(<StateGlyph state="Working" animate={false} />);
    expect(container.querySelector(".is-live")).toBeNull();
    rerender(<StateGlyph state="Idle" />);
    expect(container.querySelector(".is-live")).toBeNull();
  });

  it("draws every worker row's state with a glyph beside its word", () => {
    const c = makeConsole(
      {},
      {
        workers: {
          workers: [
            worker({ pid: 1, lifecycle: "working", summary: "Build" }),
            worker({ pid: 2, lifecycle: "needs_captain", summary: "Ask" }),
            worker({ pid: 3, lifecycle: "stopped", summary: "Done" }),
          ],
        },
      },
    );
    mount(<WorkersView host="" onHost={vi.fn()} />, c);
    const shape = (name: RegExp) =>
      screen
        .getByRole("row", { name })
        .querySelector(".worker-status .state-glyph")
        ?.getAttribute("data-shape");
    expect(shape(/Build/)).toBe("arc");
    expect(shape(/Ask/)).toBe("diamond");
    expect(shape(/Done/)).toBe("square");
    const working = screen.getByRole("row", { name: /Build/ });
    expect(within(working).getByText("Working").className).not.toContain(
      "good",
    );
  });
});

// ---------------------------------------------------------------- P2-7 ---
describe("P2-7 glyph crossfade", () => {
  it("crossfades once per state change, with both glyphs in one slot", () => {
    media.reduce = false;
    vi.useFakeTimers();
    const { container, rerender } = render(<StateGlyph state="Waiting" />);
    const slot = () => container.querySelector(".glyph-slot")!;
    expect(slot().getAttribute("data-transitions")).toBe("0");
    // A poll with the same state does nothing.
    rerender(<StateGlyph state="Waiting" />);
    expect(container.querySelector(".is-out")).toBeNull();
    // A pushed change mounts the outgoing and incoming glyphs together.
    rerender(<StateGlyph state="Working" />);
    expect(slot().getAttribute("data-transitions")).toBe("1");
    expect(slot().querySelectorAll(".glyph-layer")).toHaveLength(2);
    const outgoing = container.querySelector(".is-out");
    expect(outgoing?.querySelector("[data-shape=dashed-ring]")).toBeTruthy();
    // The next poll carries the same state: no second transition.
    rerender(<StateGlyph state="Working" />);
    expect(slot().getAttribute("data-transitions")).toBe("1");
    expect(container.querySelector(".is-out")).toBe(outgoing);
    act(() => vi.advanceTimersByTime(140));
    expect(container.querySelector(".is-out")).toBeNull();
    expect(slot().querySelectorAll(".glyph-layer")).toHaveLength(1);
  });

  it("jumps straight to the end state under reduced motion", () => {
    media.reduce = true;
    const { container, rerender } = render(<StateGlyph state="Waiting" />);
    rerender(<StateGlyph state="Working" />);
    expect(container.querySelector(".is-out")).toBeNull();
    expect(container.querySelector("[data-shape=arc]")).toBeTruthy();
  });

  it("keeps the motion inside 140 ms and off under reduced motion in CSS", () => {
    const css = readFileSync(
      resolve(__dirname, "../styles/motion.css"),
      "utf8",
    );
    expect(css).toMatch(
      /\.glyph-layer\.is-out\s*\{\s*animation: keel-glyph-out 140ms/,
    );
    expect(css).toMatch(
      /prefers-reduced-motion: reduce\)\s*\{\s*\.state-glyph,\s*\.glyph-layer\s*\{\s*animation: none !important;/,
    );
  });
});

// ---------------------------------------------------------------- P2-2 ---
describe("P2-2 structured decision card", () => {
  const proposal = {
    id: "mcp_proposal:p1",
    source: "keel_mcp_proposal",
    severity: "warning",
    host: "local",
    title: "Pin the retry budget",
    why: "Two retries keep failing on the builder.",
    action_id: "mcp.proposal_decide",
    action_params: { proposal_id: "p1" },
  };

  it("describes Approve as recording approval, not applying the change", () => {
    const c = makeConsole();
    mount(<DecisionCard c={c} item={proposal} />, c);
    const approve = screen.getByRole("radio", { name: /^Approve/ });
    expect(approve.textContent).toContain(
      "Record approval. Apply the change separately.",
    );
    expect(approve.textContent).not.toMatch(/Apply the proposed change/);
  });

  it("resets Later and the picked answer when the decision changes", async () => {
    const user = userEvent.setup();
    const c = makeConsole();
    const { rerender } = mount(<DecisionCard c={c} item={proposal} />, c);
    await user.click(screen.getByRole("radio", { name: /^Dismiss/ }));
    await user.click(screen.getByRole("button", { name: "Later" }));
    expect(screen.getByText("Still in the queue")).toBeTruthy();
    // Same component instance, no key: a different decision arrives.
    rerender(
      <ConsoleProvider value={c}>
        <DecisionCard
          c={c}
          item={{
            ...proposal,
            id: "mcp_proposal:p2",
            title: "Raise the cache limit",
            action_params: { proposal_id: "p2" },
          }}
        />
      </ConsoleProvider>,
    );
    expect(screen.queryByText("Still in the queue")).toBeNull();
    expect(
      screen
        .getByRole("radio", { name: /^Approve/ })
        .getAttribute("aria-checked"),
    ).toBe("true");
  });

  it("maps severity to Urgent, Soon and Can wait", () => {
    expect(decisionPriority("urgent")).toEqual(["Urgent", "bad"]);
    expect(decisionPriority("warning")).toEqual(["Soon", "warn"]);
    expect(decisionPriority("info")).toEqual(["Can wait", ""]);
    expect(decisionPriority(undefined)).toEqual(["Can wait", ""]);
  });

  it("lays out priority, quiet source, question, context, options and actions", () => {
    const c = makeConsole();
    mount(<DecisionCard c={c} item={{ ...proposal, project: "keel" }} />, c);
    const card = screen.getByRole("article", { name: "Pin the retry budget" });
    expect(card.querySelectorAll(".pill").length).toBeLessThanOrEqual(2);
    expect(within(card).getByText("Soon").className).toContain("pill");
    expect(
      [...card.querySelectorAll(".decision-source-part")].map(
        (part) => part.textContent,
      ),
    ).toEqual(["MCP proposal", "local", "keel"]);
    expect(
      within(card).getByRole("heading", { name: "Pin the retry budget" })
        .className,
    ).toContain("decision-q");
    expect(card.querySelector(".decision-context")?.textContent).toBe(
      "Two retries keep failing on the builder.",
    );
    const approve = within(card).getByRole("radio", { name: /^Approve/ });
    expect(approve.getAttribute("aria-checked")).toBe("true");
    expect(within(approve).getByText("Recommended")).toBeTruthy();
    expect(within(approve).getByText("A")).toBeTruthy();
    expect(within(card).getByRole("button", { name: "Later" })).toBeTruthy();
    expect(within(card).getByRole("button", { name: "Details" })).toBeTruthy();
    // Exactly one primary action.
    expect(card.querySelectorAll("button.primary")).toHaveLength(1);
  });

  it("is answerable from the keyboard: B picks Dismiss and Enter plans it", async () => {
    const user = userEvent.setup();
    const c = makeConsole();
    mount(<DecisionCard c={c} item={proposal} />, c);
    within(screen.getByRole("article"))
      .getByRole("radio", { name: /^Approve/ })
      .focus();
    await user.keyboard("b");
    const dismiss = screen.getByRole("radio", { name: /^Dismiss/ });
    expect(dismiss.getAttribute("aria-checked")).toBe("true");
    expect(document.activeElement).toBe(dismiss);
    await user.keyboard("{Enter}");
    // Guarded: the answer opens a plan, never a direct write.
    expect(c.plan).toHaveBeenCalledWith("mcp.proposal_decide", {
      proposal_id: "p1",
      approve: false,
    });
    await user.keyboard("a{Enter}");
    expect(c.plan).toHaveBeenLastCalledWith("mcp.proposal_decide", {
      proposal_id: "p1",
      approve: true,
    });
  });

  it("uses structured API options with the recommended one first selected", async () => {
    const user = userEvent.setup();
    const c = makeConsole();
    mount(
      <DecisionCard
        c={c}
        item={{
          source: "keel_job",
          severity: "urgent",
          host: "builder",
          title: "Disk is nearly full",
          why: "Builds will fail within the hour.",
          options: [
            { label: "Later", action_id: "noop.later" },
            {
              label: "Fix now",
              action_id: "housekeep.safe_reclaim",
              action_params: { host: "builder" },
              recommended: true,
            },
            { label: "No action", action_id: "" },
          ],
        }}
      />,
      c,
    );
    const radios = screen.getAllByRole("radio");
    expect(radios).toHaveLength(2);
    expect(radios[1].getAttribute("aria-checked")).toBe("true");
    await user.click(screen.getByRole("button", { name: "Fix now" }));
    expect(c.plan).toHaveBeenCalledWith("housekeep.safe_reclaim", {
      host: "builder",
    });
  });

  it("keeps a single guarded action as the primary, Later folds and Details opens", async () => {
    const user = userEvent.setup();
    const c = makeConsole();
    mount(
      <DecisionCard
        c={c}
        item={{
          source: "keel_host_pressure",
          severity: "urgent",
          host: "alpha",
          title: "Swap is high",
          why: "Run `keel housekeep` to reclaim caches.",
          action_id: "housekeep.safe_reclaim",
          action_params: { host: "alpha" },
        }}
      />,
      c,
    );
    expect(screen.queryAllByRole("radio")).toHaveLength(0);
    const card = screen.getByRole("article");
    card.focus();
    await user.keyboard("{Enter}");
    expect(c.plan).toHaveBeenCalledWith("housekeep.safe_reclaim", {
      host: "alpha",
    });
    await user.click(screen.getByRole("button", { name: "Details" }));
    expect(c.open).toHaveBeenCalledWith(
      "Decision",
      "Swap is high",
      expect.any(Function),
    );
    await user.click(screen.getByRole("button", { name: "Later" }));
    expect(screen.getByText("Still in the queue")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Show" }));
    expect(screen.getByRole("heading", { name: "Swap is high" })).toBeTruthy();
  });

  it("keeps option-row text at 4.5:1 or better in both themes", () => {
    const tokens = readFileSync(
      resolve(__dirname, "../styles/tokens.css"),
      "utf8",
    );
    const read = (block: string, name: string) =>
      block.match(new RegExp(`--${name}: (#[0-9a-f]{6});`))?.[1] ?? "";
    const dark = tokens.slice(tokens.indexOf(':root[data-theme="dark"]'));
    const light = tokens.slice(0, tokens.indexOf(':root[data-theme="dark"]'));
    const lum = (hex: string) => {
      const [r, g, b] = [1, 3, 5].map((i) => {
        const v = parseInt(hex.slice(i, i + 2), 16) / 255;
        return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const ratio = (a: string, b: string) => {
      const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
      return (x + 0.05) / (y + 0.05);
    };
    for (const block of [light, dark]) {
      // Option label on the card and on the checked (accent-tint) row; the
      // detail line and the Recommended tag.
      for (const bg of ["card", "accent-tint"]) {
        expect(ratio(read(block, "ink"), read(block, bg))).toBeGreaterThan(4.5);
        expect(ratio(read(block, "ink-soft"), read(block, bg))).toBeGreaterThan(
          4.5,
        );
        expect(ratio(read(block, "accent"), read(block, bg))).toBeGreaterThan(
          4.5,
        );
      }
    }
  });
});

// ---------------------------------------------------------------- P2-3 ---
describe("P2-3 one Needs you queue", () => {
  const evidence = {
    shell: { meta: { config_loaded: true }, hosts_meta: {} },
    governor: { state: "GREEN", reasons: [] },
    decisions: {
      items: [
        { severity: "urgent", title: "Sign in", source: "keel_account" },
        { severity: "warning", title: "Review job", source: "keel_job" },
        { severity: "info", title: "Coverage", source: "Pressure coverage" },
      ],
      mcp_proposals: [{ proposal_id: "p9", status: "pending_review" }],
    },
    advise: {
      prioritized_recommendations: [{ priority: "high" }, { priority: "low" }],
    },
  } as Partial<Evidence>;

  it("shows the same count and label on the rail badge, footer and Decisions page", () => {
    const c = makeConsole({ view: "decisions" }, evidence);
    const queue = needsYouQueue(c);
    expect(queue).toMatchObject({
      count: 3,
      urgent: 1,
      label: "Needs you · 3",
    });
    expect(fleetSnapshot(c).headline.title).toBe("Needs you · 3");
    mount(
      <>
        <SidebarRail open onClose={vi.fn()} />
        <DecisionsView />
      </>,
      c,
    );
    const rail = screen.getByRole("complementary", { name: "Keel navigation" });
    const badge = within(
      within(rail).getByRole("button", { name: /Decisions/ }),
    ).getByLabelText("Needs you · 3");
    expect(badge.textContent).toBe("3");
    expect(rail.querySelector(".rail-state")?.textContent).toBe(
      "Needs you · 3",
    );
    const page = within(screen.getByRole("region", { name: "Decisions" }));
    expect(page.getByText(/^Needs you · 3 · 1 urgent/)).toBeTruthy();
  });

  it("labels Advisor findings as non-blocking advice, outside the count", () => {
    const c = makeConsole({}, evidence);
    mount(<SidebarRail open onClose={vi.fn()} />, c);
    const advice = screen.getByRole("group", { name: "Advice, not blocking" });
    expect(within(advice).getByText("Advice")).toBeTruthy();
    expect(advice.textContent).not.toMatch(/Needs you/);
    expect(needsYouQueue(c).count).toBe(3);
  });
});

// ---------------------------------------------------------------- P2-4 ---
describe("P2-4 decision inline in the Worker Dock", () => {
  const asking = worker({
    host: "alpha",
    pid: 42,
    lifecycle: "needs_captain",
    state: "waiting",
  });
  // The decision feed names its worker with a top-level `worker_id`, as
  // demo_seed.rs does; it carries no synthetic pid.
  const decision = {
    id: "job:42",
    source: "keel_job",
    severity: "warning",
    host: "alpha",
    title: "Approve the migration",
    why: "The worker wants to run a schema migration.",
    worker_id: "alpha:42",
    action_id: "mcp.proposal_decide",
    action_params: { proposal_id: "p42" },
  };
  const dock = (c: Console) =>
    mount(
      <WorkerDock
        workers={[asking]}
        onWorkers={vi.fn()}
        revision={0}
        session={{ interactive: true, mode: "local_interactive" }}
      />,
      c,
    );

  beforeEach(() => {
    vi.spyOn(api, "useResource").mockReturnValue({
      data: { events: [] },
      loading: false,
      error: "",
    } as unknown as ReturnType<typeof api.useResource>);
  });

  it("matches the Rust response shapes: worker_id and milestone loops", () => {
    // demo_seed.rs: a top-level worker_id and milestone for linux-box:3101.
    const seeded = {
      source: "Workers",
      severity: "warning",
      host: "linux-box",
      title: "Same test failing · linux-box · 3 retries",
      worker_id: "linux-box:3101",
      trace_id: "trace-loop-01",
      milestone: "demo-linux-loop",
    };
    const box = worker({
      host: "linux-box",
      pid: 3101,
      id: "linux-box:3101",
      branch: "feat/keel-3101",
    });
    expect(workerDecision([seeded], box)).toBe(seeded);
    expect(
      workerDecision([seeded], { ...box, pid: 3102, id: undefined }),
    ).toBeNull();
    // decisions.rs: `loop:<id>`; loop_engine.rs: branch keel/milestone/<id>.
    const loop = {
      id: "loop:m7",
      source: "keel_loop",
      severity: "urgent",
      host: "local",
      title: "Milestone m7 awaits attention",
    };
    const builder = worker({
      host: "local",
      pid: 9,
      branch: "keel/milestone/m7",
    });
    expect(workerDecision([loop], builder)).toBe(loop);
    expect(
      workerDecision([loop], { ...builder, branch: "keel/milestone/m8" }),
    ).toBeNull();
    // A loop record ties any other branch to its milestone.
    const other = worker({ host: "local", pid: 10, branch: "wip/m7" });
    expect(workerDecision([loop], other)).toBeNull();
    expect(
      workerDecision([loop], other, undefined, [
        { milestone_id: "m7", branch: "wip/m7" },
      ]),
    ).toBe(loop);
    // The old guess `loop:<branch>` never matches a real milestone item.
    expect(
      workerDecision([{ id: "loop:keel/milestone/m7" }], {
        ...builder,
        branch: "feat/x",
      }),
    ).toBeNull();
  });

  it("matches a worker's decision by key, pid and host, or milestone", () => {
    expect(workerDecision([decision], asking)).toBe(decision);
    expect(workerDecision([decision], { ...asking, pid: 7 })).toBeNull();
    const loop = { id: "loop:m1", source: "keel_loop" };
    expect(workerDecision([loop], asking, "m1")).toBe(loop);
    expect(
      workerDecision([{ action_params: { worker_key: "w-9" } }], {
        ...asking,
        id: "w-9",
      }),
    ).toBeTruthy();
  });

  it("shows the structured card beside Take control and answers through Plan", async () => {
    const user = userEvent.setup();
    const c = makeConsole({}, { decisions: { items: [decision] } });
    dock(c);
    const region = screen.getByRole("region", {
      name: "Decision for this worker",
    });
    const card = within(region).getByRole("article", {
      name: "Approve the migration",
    });
    expect(card.className).toContain("is-compact");
    expect(screen.getByRole("button", { name: /Take control/ })).toBeTruthy();
    await user.click(within(card).getByRole("button", { name: "Approve" }));
    expect(c.plan).toHaveBeenCalledWith("mcp.proposal_decide", {
      proposal_id: "p42",
      approve: true,
    });
  });

  it("shows the demo's own linux-box:3101 decision, not the fallback", () => {
    const box = worker({
      host: "linux-box",
      pid: 3101,
      id: "linux-box:3101",
      lifecycle: "needs_captain",
      state: "working",
      branch: "feat/keel-3101",
    });
    const c = makeConsole(
      {},
      {
        decisions: {
          items: [
            {
              source: "Workers",
              severity: "warning",
              host: "linux-box",
              title: "Same test failing · linux-box · 3 retries",
              why: "Codex repeated the same edit and cargo test three times.",
              worker_id: "linux-box:3101",
              milestone: "demo-linux-loop",
            },
          ],
        },
      },
    );
    mount(
      <WorkerDock
        workers={[box]}
        onWorkers={vi.fn()}
        revision={0}
        session={{ interactive: true, mode: "local_interactive" }}
      />,
      c,
    );
    const region = screen.getByRole("region", {
      name: "Decision for this worker",
    });
    expect(
      within(region).getByRole("article", {
        name: "Same test failing · linux-box · 3 retries",
      }),
    ).toBeTruthy();
    expect(
      within(region).queryByRole("button", { name: "Open Decisions" }),
    ).toBeNull();
  });

  it("offers no actions from a stale queue", () => {
    const c = makeConsole(
      {},
      { decisions: { items: [decision], stale: true } },
    );
    dock(c);
    expect(needsYouQueue(c).count).toBe(0);
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Dismiss" })).toBeNull();
    // The worker still needs an answer, so it points at Decisions.
    expect(screen.getByRole("button", { name: "Open Decisions" })).toBeTruthy();
  });

  it("keeps a retained decision visible but paused after a failed refresh", async () => {
    const user = userEvent.setup();
    const c = makeConsole(
      { decisionsStale: true },
      { decisions: { items: [decision] } },
    );
    const { unmount } = dock(c);
    // Counts and the card survive; only acting on them is paused.
    expect(needsYouQueue(c).count).toBe(1);
    const card = screen.getByRole("article", { name: "Approve the migration" });
    expect(screen.getByText(/may be out of date/)).toBeTruthy();
    const approve = within(card).getByRole("button", {
      name: "Approve",
    }) as HTMLButtonElement;
    expect(approve.disabled).toBe(true);
    await user.click(approve);
    card.focus();
    await user.keyboard("{Enter}");
    expect(c.plan).not.toHaveBeenCalled();

    // A successful refresh clears the pause and the action works again.
    const fresh = makeConsole({}, { decisions: { items: [decision] } });
    unmount();
    dock(fresh);
    expect(screen.queryByText(/may be out of date/)).toBeNull();
    await user.click(screen.getByRole("button", { name: "Approve" }));
    expect(fresh.plan).toHaveBeenCalledWith("mcp.proposal_decide", {
      proposal_id: "p42",
      approve: true,
    });
  });

  it("never carries Later or an answer from one decision to the next", async () => {
    const user = userEvent.setup();
    const c = makeConsole({}, { decisions: { items: [decision] } });
    const { rerender } = dock(c);
    await user.click(screen.getByRole("button", { name: "Later" }));
    expect(screen.getByText("Still in the queue")).toBeTruthy();
    const next = makeConsole(
      {},
      {
        decisions: {
          items: [
            {
              ...decision,
              id: "job:43",
              title: "Approve the rollback",
              action_params: { proposal_id: "p43" },
            },
          ],
        },
      },
    );
    rerender(
      <ConsoleProvider value={next}>
        <WorkerDock
          workers={[asking]}
          onWorkers={vi.fn()}
          revision={1}
          session={{ interactive: true, mode: "local_interactive" }}
        />
      </ConsoleProvider>,
    );
    expect(screen.queryByText("Still in the queue")).toBeNull();
    expect(
      screen.getByRole("article", { name: "Approve the rollback" }),
    ).toBeTruthy();
  });

  it("leaves the dock once the decision resolves", () => {
    const c = makeConsole({}, { decisions: { items: [decision] } });
    const { rerender } = dock(c);
    expect(screen.getByRole("region", { name: "Decision for this worker" }));
    const resolved = makeConsole({}, { decisions: { items: [] } });
    rerender(
      <ConsoleProvider value={resolved}>
        <WorkerDock
          workers={[{ ...asking, lifecycle: "working" }]}
          onWorkers={vi.fn()}
          revision={1}
          session={{ interactive: true, mode: "local_interactive" }}
        />
      </ConsoleProvider>,
    );
    expect(
      screen.queryByRole("region", { name: "Decision for this worker" }),
    ).toBeNull();
    expect(needsYouQueue(resolved).count).toBe(0);
  });

  it("points a needs-you worker without a queued decision to Decisions", async () => {
    const user = userEvent.setup();
    const c = makeConsole();
    dock(c);
    const region = screen.getByRole("region", {
      name: "Decision for this worker",
    });
    await user.click(
      within(region).getByRole("button", { name: "Open Decisions" }),
    );
    expect(c.show).toHaveBeenCalledWith("decisions");
  });
});

// ---------------------------------------------------------------- P2-5 ---
describe("P2-5 machine group tints", () => {
  it("hashes deterministically and allocates first-unused slots", () => {
    expect(hashId("alpha")).toBe(hashId("alpha"));
    const ids = [
      "alpha",
      "beta",
      "gamma",
      "delta",
      "eps",
      "zeta",
      "eta",
      "theta",
    ];
    const tints = allocateGroupTints(ids);
    expect(new Set(tints.values()).size).toBe(GROUP_COUNT);
    // Order does not matter, duplicates and empties are ignored.
    const again = allocateGroupTints([...ids].reverse().concat("alpha", ""));
    expect([...again.entries()].sort()).toEqual([...tints.entries()].sort());
    expect(allocateGroupTints([])).toEqual(new Map());
    expect(allocateGroupTints(["solo"]).get("solo")).toBe(
      hashId("solo") % GROUP_COUNT,
    );
    // A ninth machine reuses a slot rather than failing.
    const nine = allocateGroupTints([...ids, "iota"]);
    expect(nine.get("iota")).toBeGreaterThanOrEqual(0);
    expect(nine.get("iota")).toBeLessThan(GROUP_COUNT);
  });

  it("keeps every machine's tint when another machine joins or leaves", () => {
    // "i" and "a" both prefer the same slot; "i" was seen first.
    const preferred = hashId("i") % GROUP_COUNT;
    expect(hashId("a") % GROUP_COUNT).toBe(preferred);
    const alone = allocateGroupTints(["i"]);
    expect(alone.get("i")).toBe(preferred);
    const joined = allocateGroupTints(["a", "i"]);
    expect(joined.get("i")).toBe(preferred);
    expect(joined.get("a")).not.toBe(preferred);
    // Reordering and removal never recolour anyone.
    expect(allocateGroupTints(["i", "a"])).toEqual(joined);
    expect(allocateGroupTints(["a"]).get("a")).toBe(joined.get("a"));
    expect(allocateGroupTints(["i", "z", "a"]).get("a")).toBe(joined.get("a"));
    // Assignments survive a reload through the browser store.
    expect(
      JSON.parse(window.localStorage.getItem(TINT_STORE_KEY)!),
    ).toMatchObject({ i: preferred, a: joined.get("a") });
    resetGroupTints();
    expect(window.localStorage.getItem(TINT_STORE_KEY)).toBeNull();
    expect(allocateGroupTints(["a"]).get("a")).toBe(preferred);
  });

  it("declares eight OKLCH tokens per theme and keeps the wash at 3–6%", () => {
    const tokens = readFileSync(
      resolve(__dirname, "../styles/tokens.css"),
      "utf8",
    );
    const dark = tokens.indexOf(':root[data-theme="dark"]');
    for (const block of [tokens.slice(0, dark), tokens.slice(dark)])
      for (let i = 0; i < GROUP_COUNT; i += 1)
        expect(block).toMatch(new RegExp(`--group-${i}: oklch\\(`));
    const wash = Number(tokens.match(/--group-tint: (\d+)%/)?.[1]);
    expect(wash).toBe(GROUP_TINT_PERCENT);
    expect(wash).toBeGreaterThanOrEqual(3);
    expect(wash).toBeLessThanOrEqual(6);
    const shared = readFileSync(
      resolve(__dirname, "../styles/views/shared.css"),
      "utf8",
    );
    expect(shared).toMatch(/var\(--group, transparent\) var\(--group-tint\)/);
  });

  it("pairs every tint with the machine name on Workers and the Floor", () => {
    const c = makeConsole(
      {},
      {
        shell: {
          meta: { config_loaded: true },
          hosts_meta: { alpha: { connection_kind: "local" }, beta: {} },
        },
        workers: { workers: [worker({ host: "beta", summary: "On beta" })] },
      },
    );
    mount(<WorkersView host="" onHost={vi.fn()} />, c);
    const host = screen
      .getByRole("row", { name: /On beta/ })
      .querySelector(".worker-host")!;

    expect(host.textContent).toContain("beta");
    expect(host.querySelector(".group-swatch")).toBeTruthy();
    // The visible cell carries the wash itself.
    const cell = host.closest("td")!;
    expect(cell.className).toMatch(/group-tinted group-\d/);
    const css = readFileSync(
      resolve(__dirname, "../styles/views/workers.css"),
      "utf8",
    );
    expect(css).toMatch(
      /\.worker-table :is\(th, td\)\.group-tinted \{\s*background-color: color-mix\(\s*in oklch,\s*var\(--group, transparent\) var\(--group-tint\)/,
    );
  });
});

// ---------------------------------------------------------------- P2-6 ---
describe("P2-6 group by machine and Floor → Workers", () => {
  const roster = {
    workers: [
      worker({ host: "alpha", pid: 1, summary: "A1" }),
      worker({ host: "beta", pid: 2, summary: "B1" }),
      worker({
        host: "beta",
        pid: 3,
        summary: "B2",
        lifecycle: "needs_captain",
      }),
    ],
  };

  it("groups under collapsible machine headers and remembers the choice", async () => {
    const user = userEvent.setup();
    const c = makeConsole(
      {},
      {
        shell: {
          meta: { config_loaded: true },
          hosts_meta: { alpha: { connection_kind: "local" }, beta: {} },
        },
        workers: roster,
      },
    );
    const first = mount(<WorkersView host="" onHost={vi.fn()} />, c);
    expect(screen.queryAllByRole("rowgroup", { name: /alpha|beta/ })).toEqual(
      [],
    );
    await user.selectOptions(screen.getByLabelText("Group"), "machine");
    expect(window.localStorage.getItem(GROUP_KEY)).toBe("machine");
    const beta = screen.getByRole("rowgroup", { name: /beta/ });
    expect(within(beta).getByText("2 workers")).toBeTruthy();
    expect(within(beta).getByText("Needs you · 1")).toBeTruthy();
    const head = (group: HTMLElement) =>
      within(group.querySelector<HTMLElement>(".machine-group-head")!);
    expect(head(beta).getByText("SSH polling")).toBeTruthy();
    const alpha = screen.getByRole("rowgroup", { name: /alpha/ });
    expect(within(alpha).queryByText("SSH polling")).toBeNull();
    expect(beta.className).toMatch(/group-\d/);

    // Reduced motion collapses at once.
    const toggle = within(beta).getByRole("button", { name: /beta/ });
    await user.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(within(beta).queryByText("B1")).toBeNull();
    await user.click(toggle);
    expect(within(beta).getByText("B1")).toBeTruthy();

    // A fresh mount reads the stored choice.
    first.unmount();
    mount(<WorkersView host="" onHost={vi.fn()} />, c);
    expect((screen.getByLabelText("Group") as HTMLSelectElement).value).toBe(
      "machine",
    );
  });

  it("animates collapse over 180 ms when motion is allowed", () => {
    media.reduce = false;
    vi.useFakeTimers();
    window.localStorage.setItem(GROUP_KEY, "machine");
    const c = makeConsole({}, { workers: roster });
    mount(<WorkersView host="" onHost={vi.fn()} />, c);
    const beta = screen.getByRole("rowgroup", { name: /beta/ });
    fireEvent.click(within(beta).getByRole("button", { name: /beta/ }));
    expect(beta.className).toContain("is-closing");
    expect(within(beta).getByText("B1")).toBeTruthy();
    act(() => vi.advanceTimersByTime(180));
    expect(beta.className).toContain("is-closed");
    expect(within(beta).queryByText("B1")).toBeNull();
    const css = readFileSync(
      resolve(__dirname, "../styles/views/workers.css"),
      "utf8",
    );
    expect(css).toMatch(
      /is-closing \.worker-row \{\s*animation: keel-group-out 180ms/,
    );
  });

  it("shows a clearable machine filter set from the Floor", async () => {
    const user = userEvent.setup();
    const onHost = vi.fn();
    const c = makeConsole({}, { workers: roster });
    mount(<WorkersView host="beta" onHost={onHost} />, c);
    expect(screen.queryByText("A1")).toBeNull();
    expect(screen.getByDisplayValue("beta")).toBeTruthy();
    await user.selectOptions(screen.getByLabelText("Machine"), "");
    expect(onHost).toHaveBeenCalledWith("");
  });

  it("keeps an explicit machine with no workers instead of showing others", () => {
    const c = makeConsole({}, { workers: roster });
    mount(<WorkersView host="gamma" onHost={vi.fn()} />, c);
    expect(screen.getByDisplayValue("gamma")).toBeTruthy();
    expect(screen.getByText("No workers on gamma right now.")).toBeTruthy();
    for (const name of ["A1", "B1", "B2"])
      expect(screen.queryByText(name)).toBeNull();
  });

  it("resets the worker filter on a Floor jump", async () => {
    const user = userEvent.setup();
    const c = makeConsole({}, { workers: roster });
    const view = (host: string, jump: number) => (
      <ConsoleProvider value={c}>
        <WorkersView host={host} onHost={vi.fn()} jump={jump} />
      </ConsoleProvider>
    );
    const { rerender } = render(view("", 0));
    await user.click(screen.getByRole("button", { name: /^Working · / }));
    expect(screen.queryByText("B2")).toBeNull();
    rerender(view("beta", 1));
    expect(
      screen
        .getByRole("button", { name: /^Working · / })
        .getAttribute("aria-pressed"),
    ).toBe("false");
    expect(screen.getByText("B1")).toBeTruthy();
    expect(screen.getByText("B2")).toBeTruthy();
  });

  it("reveals machine details on keyboard focus even beside the workers button", () => {
    const css = readFileSync(
      resolve(__dirname, "../styles/views/floor.css"),
      "utf8",
    );
    expect(css).toMatch(/\.fm-card:focus-visible ~ \.fm-more/);
    expect(css).not.toMatch(/\.fm-card:focus-visible \+ \.fm-more/);
  });

  it("lets a Floor machine card open Workers filtered to it", async () => {
    const user = userEvent.setup();
    const onWorkers = vi.fn();
    vi.stubGlobal(
      "ResizeObserver",
      class {
        observe() {}
        disconnect() {}
      },
    );
    const host = {
      id: "beta",
      title: "beta",
      health: "Online",
      tone: "good",
      profile: "station",
      gauges: {},
      harnesses: [],
      plate: [],
      issues: [],
    } as unknown as HostView;
    render(
      <FloorMap
        model={{ hosts: [host], links: [], providers: [], alerts: [] } as never}
        layers={{}}
        selected={null}
        onPick={vi.fn()}
        onAdd={vi.fn()}
        tints={allocateGroupTints(["beta"])}
        modes={{ beta: "live" }}
        workers={{ beta: 2 }}
        onWorkers={onWorkers}
      />,
    );
    const card = screen.getByRole("button", { name: /^beta/ });
    expect(card.className).toMatch(/group-bar group-tinted/);
    expect(within(card).getByText("Live")).toBeTruthy();
    await user.click(
      screen.getByRole("button", { name: "Show 2 workers on beta" }),
    );
    expect(onWorkers).toHaveBeenCalledWith("beta");
  });
});

// ---------------------------------------------------------------- P2-8 ---
describe("P2-8 rail expand motion", () => {
  const rail = (c: Console) => (
    <ConsoleProvider value={c}>
      <SidebarRail open onClose={vi.fn()} />
    </ConsoleProvider>
  );
  const item = (name: RegExp) =>
    within(
      screen.getByRole("complementary", { name: "Keel navigation" }),
    ).getByRole("button", { name });

  it("marks only views revealed by Show all views, once, on expand", () => {
    vi.useFakeTimers();
    const base = { view: "overview", toggleViews: vi.fn() } as const;
    const { rerender } = render(rail(makeConsole({ ...base })));
    expect(item(/^Overview/).className).not.toContain("is-revealed");
    // An already-expanded first paint is not a reveal.
    rerender(rail(makeConsole({ ...base, expanded: true })));
    const floor = item(/^Floor/);
    expect(floor.className).toContain("is-revealed");
    expect(item(/^Overview/).className).not.toContain("is-revealed");
    // The class clears once the 160 ms animation is done.
    act(() => vi.advanceTimersByTime(400));
    expect(item(/^Floor/).className).not.toContain("is-revealed");
    const css = readFileSync(
      resolve(__dirname, "../styles/motion.css"),
      "utf8",
    );
    expect(css).toMatch(
      /\.rail \.is-revealed \{\s*animation: keel-rail-reveal 160ms/,
    );
    expect(css).toMatch(/translateY\(-4px\)/);
  });

  it("never replays the reveal while navigating with the rail expanded", () => {
    vi.useFakeTimers();
    const at = (view: string) =>
      makeConsole({ view, expanded: true, toggleViews: vi.fn() } as never);
    const { rerender } = render(rail(at("workers")));
    expect(item(/^Floor/).className).not.toContain("is-revealed");
    rerender(rail(at("floor")));
    rerender(rail(at("workers")));
    for (const name of [/^Floor/, /^Decisions/, /^Overview/])
      expect(item(name).className).not.toContain("is-revealed");
  });
});

// ---------------------------------------------------------------- P2-9 ---
describe("P2-9 host connection-mode cue", () => {
  const e = (meta: Record<string, unknown>, extra: Partial<Evidence> = {}) =>
    ({ shell: { hosts_meta: meta }, ...extra }) as unknown as Evidence;

  it("derives the mode from explicit fields, then SSH, never for local hosts", () => {
    expect(connectionMode(e({ me: { connection_kind: "local" } }), "me")).toBe(
      null,
    );
    expect(connectionMode(e({ b: { connection_kind: "ssh" } }), "b")).toBe(
      "polling",
    );
    expect(
      connectionMode(
        e({ b: { connection_kind: "ssh", transport_mode: "daemon" } }),
        "b",
      ),
    ).toBe("live");
    expect(
      connectionMode(
        e(
          { b: { connection_kind: "ssh" } },
          { status: { hosts: [{ id: "b", connection_mode: "reconnecting" }] } },
        ),
        "b",
      ),
    ).toBe("reconnecting");
    expect(connectionMode(e({}), "stranger")).toBe(null);
    expect(deliveryMode("polling")).toBe("polling");
    expect(deliveryMode("live")).toBe("live");
    expect(deliveryMode(null)).toBe("local");
  });

  it("uses the same quiet wording and tooltips everywhere, nothing when local", () => {
    const { container, rerender } = render(<HostConnectionCue mode={null} />);
    expect(container.textContent).toBe("");
    for (const mode of ["live", "polling", "reconnecting"] as const) {
      rerender(<HostConnectionCue mode={mode} />);
      const cue = container.querySelector(".conn-cue")!;
      const [word, tip] = CONNECTION_WORDS[mode];
      expect(cue.getAttribute("title")).toBe(tip);
      expect(cue.textContent).toContain(word);
      // Mode is not health: no status colour classes.
      expect(cue.outerHTML).not.toMatch(/\b(good|warn|bad)\b/);
    }
    expect(CONNECTION_WORDS.live[0]).toBe("Live");
    expect(CONNECTION_WORDS.polling[0]).toBe("SSH polling");
    expect(CONNECTION_WORDS.reconnecting[0]).toBe("Reconnecting…");
  });

  it("tells modes apart by shape and reserves width so reconnecting never shifts", () => {
    const { container, rerender } = render(<HostConnectionCue mode="live" />);
    expect(container.querySelector(".conn-mark .fill")).toBeTruthy();
    expect(container.querySelector(".conn-reserve")?.textContent).toBe(
      "Reconnecting…",
    );
    rerender(<HostConnectionCue mode="reconnecting" />);
    expect(container.querySelector("[data-shape=dashed-ring]")).toBeTruthy();
    expect(container.querySelector(".conn-reserve")?.textContent).toBe("Live");
    expect(container.querySelector("[role=alert]")).toBeNull();
    rerender(<HostConnectionCue mode="polling" />);
    expect(
      container.querySelector(".conn-mark circle:not(.fill)"),
    ).toBeTruthy();
  });
});

// --------------------------------------------------------------- P2-10 ---
describe("P2-10 delivery receipts", () => {
  let delivery: ReturnType<typeof useDelivery>;
  function Harness({ mode }: { mode: DeliveryMode }) {
    delivery = useDelivery(mode);
    return <DeliveryReceipt delivery={delivery} />;
  }
  const status = () => screen.getByRole("status");

  it("announces politely and shows a spinner only after 1.5 s on a live host", async () => {
    vi.useFakeTimers();
    let ack!: (value: unknown) => void;
    render(<Harness mode="live" />);
    expect(status().getAttribute("aria-live")).toBe("polite");
    act(() => {
      void delivery.send(() => new Promise((done) => (ack = done)));
    });
    act(() => vi.advanceTimersByTime(1400));
    expect(status().textContent).toBe("");
    act(() => vi.advanceTimersByTime(200));
    expect(status().textContent).toBe("Sending…");
    expect(status().querySelector(".keel-spinner")).toBeTruthy();
    await act(async () => ack({ ack: true }));
    expect(status().textContent).toBe("Delivered");
    expect(status().querySelector(".keel-check")).toBeTruthy();
  });

  it("stays pending on a live host when the response has no acknowledgement", async () => {
    vi.useFakeTimers();
    render(<Harness mode="live" />);
    await act(() => delivery.send(() => Promise.resolve({})));
    expect(status().textContent).not.toContain("Delivered");
    act(() => vi.advanceTimersByTime(1500));
    expect(status().textContent).toBe("Sending…");
    expect(status().querySelector(".keel-check")).toBeNull();
    // A push acknowledgement arriving later completes it.
    act(() => delivery.confirm());
    expect(status().textContent).toBe("Delivered");
  });

  it("accepts only explicit acknowledgements", async () => {
    for (const ack of [
      { ack: true },
      { delivered: true },
      { status: "delivered" },
      { status: "Acknowledged" },
    ]) {
      const { unmount } = render(<Harness mode="live" />);
      await act(() => delivery.send(() => Promise.resolve(ack)));
      expect(status().textContent).toBe("Delivered");
      unmount();
    }
    for (const empty of [
      undefined,
      null,
      "",
      { ok: true },
      { status: "accepted" },
    ]) {
      const { unmount } = render(<Harness mode="live" />);
      await act(() => delivery.send(() => Promise.resolve(empty)));
      expect(status().textContent).not.toBe("Delivered");
      unmount();
    }
  });

  it("goes straight to Delivered when a live host acks quickly", async () => {
    render(<Harness mode="live" />);
    await act(() => delivery.send(() => Promise.resolve({ ack: true })));
    expect(status().textContent).toBe("Delivered");
    expect(status().querySelector(".keel-spinner")).toBeNull();
  });

  it("is honest on SSH polling hosts until a poll confirms", async () => {
    render(<Harness mode="polling" />);
    await act(() => delivery.send(() => Promise.resolve({})));
    expect(status().textContent).toBe("Sent · confirming on next check");
    expect(status().querySelector(".keel-check")).toBeNull();
    act(() => delivery.confirm());
    expect(status().textContent).toBe("Delivered");
  });

  it("shows Not delivered with a square glyph and retries", async () => {
    const user = userEvent.setup();
    const run = vi
      .fn()
      .mockRejectedValueOnce(new Error("HTTP 501"))
      .mockResolvedValueOnce({ ack: true });
    render(<Harness mode="live" />);
    await act(() => delivery.send(run));
    expect(status().textContent).toContain("Not delivered");
    expect(status().querySelector("[data-shape=square-bad]")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(run).toHaveBeenCalledTimes(2);
    expect(status().textContent).toBe("Delivered");
  });

  it("nudges from the dock and confirms a polled send from the activity feed", async () => {
    const user = userEvent.setup();
    let events: Record<string, unknown>[] = [];
    vi.spyOn(api, "useResource").mockImplementation(
      () =>
        ({
          data: { events },
          loading: false,
          error: "",
        }) as unknown as ReturnType<typeof api.useResource>,
    );
    const post = vi.spyOn(api, "postJson").mockResolvedValue({});
    const remote = worker({ host: "beta", pid: 5 });
    const c = makeConsole(
      {},
      {
        shell: {
          meta: { config_loaded: true },
          hosts_meta: { beta: { connection_kind: "ssh" } },
        },
        workers: { workers: [remote] },
      },
    );
    const view = (revision: number) => (
      <ConsoleProvider value={c}>
        <WorkerDock
          workers={[remote]}
          onWorkers={vi.fn()}
          revision={revision}
          session={{
            interactive: true,
            mode: "local_interactive",
            capabilities: { nudge: true },
          }}
        />
      </ConsoleProvider>
    );
    const { rerender } = render(view(0));
    expect(screen.getByText("SSH polling")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Nudge" }));
    await user.type(
      screen.getByRole("textbox", { name: "Nudge message" }),
      "Please rebase",
    );
    await user.click(screen.getByRole("button", { name: "Send" }));
    expect(post).toHaveBeenCalledWith("/api/workers/beta%3A5/nudge", {
      text: "Please rebase",
      client_message_id: expect.any(String),
    });
    const receipt = () =>
      within(screen.getByRole("group", { name: "Nudge receipt" })).getByRole(
        "status",
      );
    expect(receipt().textContent).toBe("Sent · confirming on next check");
    // An unrelated event that merely contains the text never confirms.
    events = [{ kind: "user", preview: "Please rebase onto main first" }];
    rerender(view(1));
    expect(receipt().textContent).toBe("Sent · confirming on next check");
    events = [...events, { kind: "user", preview: "  Please   rebase " }];
    rerender(view(2));
    expect(receipt().textContent).toBe("Delivered");
  });
});

describe("P2-10 nudge capability, correlation and retry", () => {
  const remote = worker({ host: "beta", pid: 5 });
  const sshConsole = () =>
    makeConsole(
      {},
      {
        shell: {
          meta: { config_loaded: true },
          hosts_meta: { beta: { connection_kind: "ssh" } },
        },
        workers: { workers: [remote] },
      },
    );
  const feed = (events: Record<string, unknown>[]) =>
    vi.spyOn(api, "useResource").mockImplementation(
      () =>
        ({
          data: { events },
          loading: false,
          error: "",
        }) as unknown as ReturnType<typeof api.useResource>,
    );
  const dock = (c: Console, session: Record<string, unknown>) =>
    mount(
      <WorkerDock
        workers={[remote]}
        onWorkers={vi.fn()}
        revision={0}
        session={{ interactive: true, mode: "local_interactive", ...session }}
      />,
      c,
    );

  it("hides Nudge unless the server advertises the capability", () => {
    feed([]);
    dock(sshConsole(), {});
    expect(screen.getByRole("button", { name: /Take control/ })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Nudge" })).toBeNull();
    cleanup();
    feed([]);
    dock(sshConsole(), { capabilities: { nudge: false } });
    expect(screen.queryByRole("button", { name: "Nudge" })).toBeNull();
    cleanup();
    feed([]);
    dock(sshConsole(), { capabilities: ["nudge"] });
    expect(screen.getByRole("button", { name: "Nudge" })).toBeTruthy();
  });

  it("correlates by server message id, never by substring", () => {
    const before = new Set<string>();
    const byId = { text: "go", id: "m-1", before };
    expect(
      acknowledgesNudge(
        { kind: "user", preview: "go", message_id: "m-0" },
        byId,
      ),
    ).toBe(false);
    expect(
      acknowledgesNudge(
        { kind: "status", preview: "", message_id: "m-1" },
        byId,
      ),
    ).toBe(true);
    const byText = { text: "go", id: null, before };
    expect(
      acknowledgesNudge(
        { kind: "user", preview: "stop running cargo" },
        byText,
      ),
    ).toBe(false);
    expect(acknowledgesNudge({ kind: "user", preview: "go now" }, byText)).toBe(
      false,
    );
    expect(acknowledgesNudge({ kind: "output", preview: "go" }, byText)).toBe(
      false,
    );
    expect(acknowledgesNudge({ kind: "user", preview: " go " }, byText)).toBe(
      true,
    );
  });

  it("ignores a matching event that was already in the feed before the send", async () => {
    const user = userEvent.setup();
    feed([{ kind: "user", preview: "go", timestamp: "t1" }]);
    vi.spyOn(api, "postJson").mockResolvedValue({});
    dock(sshConsole(), { capabilities: { nudge: true } });
    await user.click(screen.getByRole("button", { name: "Nudge" }));
    await user.type(
      screen.getByRole("textbox", { name: "Nudge message" }),
      "go",
    );
    await user.click(screen.getByRole("button", { name: "Send" }));
    expect(
      within(screen.getByRole("group", { name: "Nudge receipt" })).getByRole(
        "status",
      ).textContent,
    ).toBe("Sent · confirming on next check");
  });

  it("confirms on the event carrying the issued message id", async () => {
    const user = userEvent.setup();
    let events: Record<string, unknown>[] = [];
    vi.spyOn(api, "useResource").mockImplementation(
      () =>
        ({
          data: { events },
          loading: false,
          error: "",
        }) as unknown as ReturnType<typeof api.useResource>,
    );
    vi.spyOn(api, "postJson").mockResolvedValue({ message_id: "n-7" });
    const c = sshConsole();
    const view = (revision: number) => (
      <ConsoleProvider value={c}>
        <WorkerDock
          workers={[remote]}
          onWorkers={vi.fn()}
          revision={revision}
          session={{ interactive: true, capabilities: { nudge: true } }}
        />
      </ConsoleProvider>
    );
    const { rerender } = render(view(0));
    await user.click(screen.getByRole("button", { name: "Nudge" }));
    await user.type(
      screen.getByRole("textbox", { name: "Nudge message" }),
      "go",
    );
    await user.click(screen.getByRole("button", { name: "Send" }));
    const receipt = () =>
      within(screen.getByRole("group", { name: "Nudge receipt" })).getByRole(
        "status",
      );
    // Same text, different id: not ours.
    events = [{ kind: "user", preview: "go", message_id: "n-6" }];
    rerender(view(1));
    expect(receipt().textContent).toBe("Sent · confirming on next check");
    events = [...events, { kind: "user", preview: "go", message_id: "n-7" }];
    rerender(view(2));
    expect(receipt().textContent).toBe("Delivered");
  });

  it("never retries text other than what the operator sees", async () => {
    const user = userEvent.setup();
    feed([]);
    const post = vi
      .spyOn(api, "postJson")
      .mockRejectedValue(new Error("HTTP 503"));
    dock(sshConsole(), { capabilities: { nudge: true } });
    await user.click(screen.getByRole("button", { name: "Nudge" }));
    const input = screen.getByRole("textbox", { name: "Nudge message" });
    await user.type(input, "rebase");
    await user.click(screen.getByRole("button", { name: "Send" }));
    const form = screen.getByRole("group", { name: "Nudge receipt" });
    const receipt = within(form).getByRole("status");
    expect(receipt.textContent).toContain("Not delivered");
    // The failed text sits beside Retry, so the two always match.
    expect(receipt.querySelector("q")?.textContent).toBe("rebase");
    await user.clear(input);
    await user.type(input, "pause");
    // Editing the draft withdraws the stale Retry.
    expect(within(form).queryByRole("button", { name: "Retry" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Send" }));
    const sent = post.mock.calls.map(
      ([, body]) => (body as Record<string, unknown>).text,
    );
    expect(sent).toEqual(["rebase", "pause"]);
  });

  const local = worker({ host: "local", pid: 9 });
  const localDock = (session: Record<string, unknown>, w = local) =>
    mount(
      <WorkerDock
        workers={[w]}
        onWorkers={vi.fn()}
        revision={0}
        session={{ interactive: true, mode: "local_interactive", ...session }}
      />,
      makeConsole({}, { workers: { workers: [w] } }),
    );
  const sendNudge = async (text: string) => {
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Nudge" }));
    await user.type(
      screen.getByRole("textbox", { name: "Nudge message" }),
      text,
    );
    await user.click(screen.getByRole("button", { name: "Send" }));
    return user;
  };
  const nudgeStatus = () =>
    within(screen.getByRole("group", { name: "Nudge receipt" })).getByRole(
      "status",
    );
  const clientIds = (post: { mock: { calls: unknown[][] } }) =>
    post.mock.calls.map(
      ([, body]) => (body as Record<string, unknown>).client_message_id,
    );

  it("offers Nudge only on hosts the operator session lists", () => {
    feed([]);
    localDock({ nudge_hosts: ["local"] });
    expect(screen.getByRole("button", { name: "Nudge" })).toBeTruthy();
    cleanup();
    feed([]);
    localDock({ nudge_hosts: ["host-a"] });
    expect(screen.queryByRole("button", { name: "Nudge" })).toBeNull();
  });

  it("shows each server receipt status honestly", async () => {
    for (const [receipt, text] of [
      [{ status: "delivered", evidence: "backend_ack" }, "Delivered"],
      [
        { status: "sent", evidence: "write_only" },
        "Sent · confirming on next check",
      ],
    ] as const) {
      feed([]);
      vi.spyOn(api, "postJson").mockResolvedValue({
        message_id: "n-1",
        ...receipt,
      });
      localDock({ nudge_hosts: ["local"] });
      await sendNudge("go");
      expect(nudgeStatus().textContent).toBe(text);
      cleanup();
      vi.restoreAllMocks();
    }
  });

  it("retries a failed receipt as a new nudge but a lost response with the same id", async () => {
    feed([]);
    const post = vi
      .spyOn(api, "postJson")
      .mockRejectedValueOnce(new Error("network down"))
      .mockResolvedValueOnce({
        message_id: "n-1",
        status: "failed",
        evidence: "none",
        reason: "the worker session no longer exists",
      })
      .mockResolvedValue({
        message_id: "n-2",
        status: "sent",
        evidence: "write_only",
      });
    localDock({ nudge_hosts: ["local"] });
    const user = await sendNudge("go");
    expect(nudgeStatus().textContent).toContain("Not delivered");
    await user.click(
      within(nudgeStatus()).getByRole("button", { name: "Retry" }),
    );
    expect(nudgeStatus().textContent).toContain("Not delivered");
    expect(
      within(nudgeStatus()).getByText("Not delivered").getAttribute("title"),
    ).toBe("the worker session no longer exists");
    await user.click(
      within(nudgeStatus()).getByRole("button", { name: "Retry" }),
    );
    expect(nudgeStatus().textContent).toBe("Sent · confirming on next check");
    const [first, second, third] = clientIds(post);
    expect(second).toBe(first);
    expect(third).not.toBe(first);
  });

  it("checks an unknown outcome again with the same id and clears it on edit", async () => {
    let events: Record<string, unknown>[] = [];
    vi.spyOn(api, "useResource").mockImplementation(
      () =>
        ({
          data: { events },
          loading: false,
          error: "",
        }) as unknown as ReturnType<typeof api.useResource>,
    );
    const post = vi.spyOn(api, "postJson").mockResolvedValue({
      message_id: "n-1",
      status: "unknown",
      evidence: "none",
      reason: "timed out waiting for the session",
    });
    const c = makeConsole({}, { workers: { workers: [local] } });
    const view = (revision: number) => (
      <ConsoleProvider value={c}>
        <WorkerDock
          workers={[local]}
          onWorkers={vi.fn()}
          revision={revision}
          session={{ interactive: true, nudge_hosts: ["local"] }}
        />
      </ConsoleProvider>
    );
    const { rerender } = render(view(0));
    const user = await sendNudge("go");
    expect(nudgeStatus().textContent).toContain("Outcome unknown");
    await user.click(
      within(nudgeStatus()).getByRole("button", { name: "Check again" }),
    );
    expect(new Set(clientIds(post)).size).toBe(1);
    // Positive evidence is the only way from unknown to Delivered.
    events = [{ kind: "user", preview: "go", timestamp: "t9" }];
    rerender(view(1));
    expect(nudgeStatus().textContent).toBe("Delivered");
    cleanup();
    feed([]);
    localDock({ nudge_hosts: ["local"] });
    const again = await sendNudge("go");
    await again.type(
      screen.getByRole("textbox", { name: "Nudge message" }),
      "!",
    );
    expect(
      within(screen.getByRole("group", { name: "Nudge receipt" })).queryByRole(
        "button",
        {
          name: "Check again",
        },
      ),
    ).toBeNull();
  });
});

describe("Worker Dock work summaries", () => {
  const at = (second: number) =>
    new Date(Date.UTC(2026, 0, 1, 0, 0, second)).toISOString();
  const events = [
    { kind: "user", preview: "start", timestamp: at(0) },
    { kind: "tool", label: "shell", preview: "cargo test", timestamp: at(1) },
    { kind: "status", label: "status", preview: "ran", timestamp: at(9) },
  ];
  const dockFor = (w: Worker) => (
    <ConsoleProvider value={makeConsole()}>
      <WorkerDock workers={[w]} onWorkers={vi.fn()} revision={0} />
    </ConsoleProvider>
  );

  it("collapses work, filters it, and resets expansion for another worker", async () => {
    vi.spyOn(api, "useResource").mockImplementation(
      () =>
        ({
          data: { events },
          loading: false,
          error: "",
        }) as unknown as ReturnType<typeof api.useResource>,
    );
    const user = userEvent.setup();
    const { rerender } = render(dockFor(worker({ pid: 1 })));
    const line = () => screen.getByText("2 events · Worked for 8s");
    expect(screen.queryByText("cargo test")).toBeNull();
    // Keyboard toggling of the native summary is covered in Playwright.
    await user.click(line());
    expect(screen.getByText("cargo test")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Conversation" }));
    expect(screen.queryByText(/events · Worked/)).toBeNull();
    await user.click(screen.getByRole("button", { name: "Tools" }));
    expect(screen.queryByText("start")).toBeNull();
    // Returning to All restores this worker's expanded run.
    expect(screen.getByText("cargo test")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "All" }));
    expect(line().closest("details")?.open).toBe(true);
    expect(screen.getByText("cargo test")).toBeTruthy();
    rerender(dockFor(worker({ pid: 2 })));
    expect(screen.queryByText("cargo test")).toBeNull();
    expect(line()).toBeTruthy();
  });
});

// ------------------------------------------------------------ P2-7 / P2-10 ---
describe("Confirm motion: spinner → drawn check → receipt", () => {
  const interactive = (open: Console["open"]) =>
    makeConsole(
      { open },
      { session: { interactive: true, mode: "local_interactive" } },
    );
  const openBody = (c: Console) => {
    openPlan(c, "inspect.clean", {});
    const render_ = (c.open as ReturnType<typeof vi.fn>).mock.calls[0][2];
    return render(<>{render_(c)}</>);
  };

  it("chains the spinner into a drawn check before opening the receipt", async () => {
    media.reduce = false;
    const user = userEvent.setup();
    let finish!: (value: unknown) => void;
    vi.spyOn(api, "postJson").mockImplementation((path: string) =>
      path === "/api/actions/plan"
        ? Promise.resolve({
            plan_id: "p1",
            action_id: "inspect.clean",
            summary: "Clean",
            blast_radius: "Local only",
          })
        : new Promise((done) => (finish = done as (value: unknown) => void)),
    );
    const open = vi.fn();
    const c = interactive(open);
    openBody(c);
    const confirm = await screen.findByRole("button", {
      name: /Clean|Confirm|Run/,
    });
    await user.click(confirm);
    expect(confirm.querySelector(".keel-spinner")).toBeTruthy();
    await act(async () =>
      finish({ status: "succeeded", receipt_id: "r1", summary: "Done" }),
    );
    expect(confirm.querySelector(".keel-check")).toBeTruthy();
    expect(confirm.querySelector(".keel-spinner")).toBeNull();
    expect(open).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(2));
    expect(open.mock.calls[1][0]).toBe("Result");
  });

  it("shows Not delivered with Retry when the confirm fails", async () => {
    const user = userEvent.setup();
    const post = vi.spyOn(api, "postJson").mockImplementation((path: string) =>
      path === "/api/actions/plan"
        ? Promise.resolve({
            plan_id: "p1",
            summary: "Clean",
            blast_radius: "",
          })
        : Promise.reject(new Error("HTTP 500")),
    );
    const c = interactive(vi.fn());
    openBody(c);
    const confirm = await screen.findByRole("button", {
      name: /Clean|Confirm|Run/,
    });
    await user.click(confirm);
    const status = await screen.findByText("Not delivered");
    expect(
      status
        .closest(".delivery-receipt")
        ?.querySelector("[data-shape=square-bad]"),
    ).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(
      post.mock.calls.filter(([path]) => path === "/api/actions/confirm"),
    ).toHaveLength(2);
  });

  const confirmWith = async (
    receipt: Record<string, unknown>,
    c: Console = interactive(vi.fn()),
    params: Record<string, unknown> = {},
  ) => {
    const user = userEvent.setup();
    vi.spyOn(api, "postJson").mockImplementation((path: string) =>
      Promise.resolve(
        path === "/api/actions/plan"
          ? { plan_id: "p1", summary: "Clean", blast_radius: "" }
          : receipt,
      ),
    );
    openPlan(c, "inspect.clean", params);
    const render_ = (c.open as ReturnType<typeof vi.fn>).mock.calls[0][2];
    const view = render(<>{render_(c)}</>);
    const confirm = await screen.findByRole("button", {
      name: /Clean|Confirm|Run/,
    });
    await user.click(confirm);
    return { c, confirm, view };
  };

  it.each([
    ["failed", "Failed"],
    ["unavailable", "Unavailable"],
    ["auth_required", "Sign-in needed"],
    ["mystery", "Mystery"],
  ])("never draws the success check for a %s receipt", async (status, word) => {
    media.reduce = false;
    const { c, confirm } = await confirmWith({
      status,
      receipt_id: "r1",
      summary: "Clean",
    });
    const line = await screen.findByText(word);
    expect(confirm.querySelector(".keel-check")).toBeNull();
    expect(screen.queryByText("Done")).toBeNull();
    expect(
      line
        .closest(".delivery-receipt")
        ?.querySelector("[data-shape=square-bad]"),
    ).toBeTruthy();
    // The result opens only when asked, never as if it succeeded.
    await new Promise((done) => setTimeout(done, 250));
    expect(c.open).toHaveBeenCalledTimes(1);
    await userEvent
      .setup()
      .click(screen.getByRole("button", { name: "Open result" }));
    expect((c.open as ReturnType<typeof vi.fn>).mock.calls[1][0]).toBe(
      "Result",
    );
  });

  it("shows a running receipt as in progress, not done", async () => {
    const { c, confirm } = await confirmWith({
      status: "running",
      receipt_id: "r1",
      job_id: "j1",
    });
    await screen.findByText("Still running · follow it in the result");
    expect(confirm.querySelector(".keel-spinner")).toBeTruthy();
    expect(confirm.querySelector(".keel-check")).toBeNull();
    expect(c.open).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "Open job" })).toBeTruthy();
  });

  it("says it is confirming on the next check for an SSH-polling host", async () => {
    const c = makeConsole(
      { open: vi.fn() },
      {
        session: { interactive: true, mode: "local_interactive" },
        shell: {
          meta: { config_loaded: true },
          hosts_meta: { beta: { connection_kind: "ssh" } },
        },
      },
    );
    const { confirm } = await confirmWith({ status: "queued" }, c, {
      host: "beta",
    });
    await screen.findByText("Sent · confirming on next check");
    expect(confirm.querySelector(".keel-check")).toBeNull();
  });

  it("never opens a delayed result over a newer drawer or after unmount", async () => {
    media.reduce = false;
    const { c, view } = await confirmWith({
      status: "succeeded",
      receipt_id: "r1",
    });
    await screen.findByText("Done");
    view.unmount();
    await new Promise((done) => setTimeout(done, 300));
    expect(c.open).toHaveBeenCalledTimes(1);
  });

  it("drops a confirmation that resolves after the drawer changed", async () => {
    media.reduce = false;
    const user = userEvent.setup();
    let finish!: (value: unknown) => void;
    vi.spyOn(api, "postJson").mockImplementation((path: string) =>
      path === "/api/actions/plan"
        ? Promise.resolve({ plan_id: "p1", summary: "Clean", blast_radius: "" })
        : new Promise((done) => (finish = done as (value: unknown) => void)),
    );
    const open = vi.fn();
    const first = makeConsole(
      { open, drawer: { seq: 1 } as never },
      { session: { interactive: true, mode: "local_interactive" } },
    );
    openPlan(first, "inspect.clean", {});
    const render_ = open.mock.calls[0][2];
    const { rerender } = render(<>{render_(first)}</>);
    await user.click(
      await screen.findByRole("button", { name: /Clean|Confirm|Run/ }),
    );
    // Another drawer replaced this one while the confirm was in flight.
    const second = { ...first, drawer: { seq: 2 } } as unknown as Console;
    rerender(<>{render_(second)}</>);
    await act(async () => finish({ status: "succeeded", receipt_id: "r1" }));
    await new Promise((done) => setTimeout(done, 300));
    expect(open).toHaveBeenCalledTimes(1);
    expect(screen.queryByText("Done")).toBeNull();
  });

  it("classifies receipt statuses", () => {
    expect(confirmOutcome("succeeded", false)).toEqual({ kind: "done" });
    expect(confirmOutcome("OK", true)).toEqual({ kind: "done" });
    expect(confirmOutcome("running", false).kind).toBe("pending");
    expect(confirmOutcome("failed", false)).toEqual({
      kind: "failed",
      word: "Failed",
    });
    expect(confirmOutcome(undefined, false)).toEqual({
      kind: "failed",
      word: "No result",
    });
  });
});
