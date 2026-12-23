// The structured decision contract (issue 222): priority words and queue
// order, fail-closed options, quiet recommendations, bounded free-text
// answers with honest receipts, keyboard isolation, and one shared queue.
import { act, cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import * as api from "../api";
import { WorkerDock } from "../components/WorkerDock";
import type { Worker } from "../model";
import {
  checkAnswer,
  clearAnswers,
  compareDecisions,
  contractOptions,
  MAX_ANSWER_BYTES,
  priorityWord,
  recommendationText,
  replyTarget,
} from "./decisionContract";
import { needsYouQueue } from "./headline";
import { DecisionCard, DecisionQueue } from "./inspectors";
import { ConsoleProvider, type Console } from "./store";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
});
afterEach(() => {
  cleanup();
  clearAnswers();
  vi.restoreAllMocks();
});
afterAll(() => vi.unstubAllGlobals());

type Item = Record<string, unknown>;

function makeConsole(items: Item[], nudgeHosts: string[] = []): Console {
  return {
    view: "decisions",
    factory: "",
    open: vi.fn(),
    show: vi.fn(),
    plan: vi.fn(),
    refresh: vi.fn(),
    leases: {},
    e: {
      shell: { meta: { config_loaded: true }, hosts_meta: {} },
      decisions: { items },
      workers: { workers: [] },
      factories: [],
      loops: [],
      session: { interactive: true, nudge_hosts: nudgeHosts },
    },
  } as unknown as Console;
}
const mount = (view: ReactElement, c: Console) =>
  render(<ConsoleProvider value={c}>{view}</ConsoleProvider>);

/** A worker question as the server derives it: partial, no options. */
const question: Item = {
  id: "worker:host-a:7",
  source: "keel_worker",
  severity: "urgent",
  category: "product_ambiguity",
  host: "host-a",
  title: "Codex worker on host-a needs you",
  why: "The worker is waiting for a person.",
  command_hint: "Open the worker and answer in its session.",
  action_id: null,
  action_params: { host: "host-a", pid: 7 },
  priority: "p0",
  context: "Asked whether to run the migration.",
  allow_free_text: true,
  worker_ref: { host: "host-a", worker_id: "host-a:7" },
  evidence: {
    derived_from: ["lifecycle", "structured_activity"],
    complete: false,
  },
};

/** A Keel-owned decision with declared options and a recommendation. */
const owned: Item = {
  id: "mcp_proposal:p1",
  source: "keel_mcp_proposal",
  severity: "warning",
  host: "host-a",
  title: "Raise the retry budget",
  why: "Derived why line.",
  context: "Retries fail twice a day. Raising the budget to 3 stops that.",
  priority: "p2",
  action_id: "mcp.proposal_decide",
  action_params: { proposal_id: "p1", approve: true },
  recommendation: { option_id: "approve", text: "" },
  options: [
    {
      id: "approve",
      label: "Approve",
      kind: "action",
      action_id: "mcp.proposal_decide",
      action_params: { proposal_id: "p1", approve: true },
    },
    {
      id: "dismiss",
      label: "Dismiss",
      kind: "action",
      action_id: "mcp.proposal_decide",
      action_params: { proposal_id: "p1", approve: false },
    },
  ],
  evidence: { derived_from: ["pending_proposal"], complete: true },
};

const action = (id: string, extra: Item = {}): Item => ({
  id,
  label: id,
  kind: "action",
  action_id: "fleet.sync_preview",
  ...extra,
});

describe("priority words", () => {
  it("maps p0–p3 to Urgent, Soon, Soon and Can wait", () => {
    expect(priorityWord({ priority: "p0" })).toEqual(["Urgent", "bad"]);
    expect(priorityWord({ priority: "p1" })).toEqual(["Soon", "warn"]);
    expect(priorityWord({ priority: "p2" })).toEqual(["Soon", "warn"]);
    expect(priorityWord({ priority: "p3", severity: "urgent" })).toEqual([
      "Can wait",
      "",
    ]);
  });

  it("falls back to severity when priority is absent or unknown", () => {
    expect(priorityWord({ severity: "urgent" })).toEqual(["Urgent", "bad"]);
    expect(priorityWord({ severity: "warning", priority: "p9" })).toEqual([
      "Soon",
      "warn",
    ]);
    expect(priorityWord({})).toEqual(["Can wait", ""]);
  });
});

describe("queue order", () => {
  it("sorts by priority, oldest asked_utc, then id", () => {
    const items: Item[] = [
      { id: "z-info", severity: "info" },
      { id: "p3", priority: "p3", severity: "urgent" },
      { id: "p2", priority: "p2" },
      { id: "b-warning", severity: "warning" },
      { id: "a-warning", severity: "warning" },
      { id: "p1-undated", priority: "p1" },
      { id: "p1-bad-date", priority: "p1", asked_utc: "yesterday" },
      { id: "p1-new", priority: "p1", asked_utc: "2026-12-20T09:00:00Z" },
      { id: "p1-old", priority: "p1", asked_utc: "2026-12-20T08:00:00Z" },
      { id: "urgent", severity: "urgent" },
      { id: "p0", priority: "p0", severity: "info" },
    ];
    expect(items.sort(compareDecisions).map((item) => item.id)).toEqual([
      "p0",
      "urgent",
      "p1-old",
      "p1-new",
      "a-warning",
      "b-warning",
      "p1-bad-date",
      "p1-undated",
      "p2",
      "p3",
      "z-info",
    ]);
  });

  it("gives the banner, the queue and the cards one order and one count", () => {
    const c = makeConsole([
      { id: "c", severity: "warning", title: "Third" },
      { id: "n", severity: "info", title: "Notice" },
      { ...owned, title: "Second" },
      { ...question, title: "First" },
    ]);
    const queue = needsYouQueue(c);
    expect(queue.count).toBe(3);
    expect(queue.label).toBe("Needs you · 3");
    expect(queue.items.map((item) => item.title)).toEqual([
      "First",
      "Third",
      "Second",
    ]);
    mount(<DecisionQueue c={c} />, c);
    expect(
      screen
        .getAllByRole("article")
        .map((card) => card.getAttribute("aria-label")),
    ).toEqual(["First", "Third", "Second", "Notice"]);
  });
});

describe("contract options", () => {
  it("offers no options when the evidence is partial", () => {
    expect(
      contractOptions({ ...question, options: [action("a")] }, true),
    ).toEqual([]);
  });

  it("keeps valid, unique options, bounded to A–F", () => {
    const options = contractOptions(
      {
        options: [
          action("a"),
          action("a"),
          action("blank", { action_id: "" }),
          { id: "x", label: "Odd kind", kind: "shell", action_id: "a.b" },
          { label: "Legacy row", action_id: "fleet.sync_preview" },
          ...["c", "d", "e", "f", "g"].map((id) => action(id)),
        ],
      },
      true,
    );
    expect(options.map((option) => option.id)).toEqual([
      "a",
      "Legacy row",
      "c",
      "d",
      "e",
      "f",
    ]);
  });

  it("offers reply options only when reply delivery is available", () => {
    const item = {
      options: [
        action("plan"),
        { id: "yes", label: "Yes", kind: "reply", reply_text: "yes" },
        {
          id: "long",
          label: "Long",
          kind: "reply",
          reply_text: "x".repeat(2001),
        },
        { id: "empty", label: "Empty", kind: "reply", reply_text: " " },
      ],
    };
    expect(contractOptions(item, false).map((option) => option.id)).toEqual([
      "plan",
    ]);
    expect(contractOptions(item, true).map((option) => option.id)).toEqual([
      "plan",
      "yes",
    ]);
  });

  it("marks at most one option recommended", () => {
    const recommended = (item: Item) =>
      contractOptions(item, true)
        .filter((option) => option.recommended)
        .map((option) => option.id);
    const two = [
      action("a", { recommended: true }),
      action("b", { recommended: true }),
    ];
    expect(recommended({ options: two })).toEqual([]);
    expect(
      recommended({
        options: [action("a"), action("b", { recommended: true })],
      }),
    ).toEqual(["b"]);
    expect(
      recommended({
        options: two,
        recommendation: { option_id: "a", text: "" },
      }),
    ).toEqual(["a"]);
    expect(
      recommended({
        options: two,
        recommendation: { option_id: "zz", text: "" },
      }),
    ).toEqual([]);
  });

  it("shows recommendation text only when there are no options", () => {
    const item = { recommendation: { text: " Restart the build " } };
    expect(recommendationText(item, [])).toBe("Restart the build");
    expect(recommendationText(item, [{}])).toBeNull();
    expect(
      recommendationText({ recommendation: { option_id: "a", text: "x" } }, []),
    ).toBeNull();
  });

  it("finds the reply target from worker_ref or a worker question id", () => {
    expect(replyTarget(question)).toEqual({ host: "host-a", key: "host-a:7" });
    expect(replyTarget({ ...question, worker_ref: undefined })).toEqual({
      host: "host-a",
      key: "host-a:7",
    });
    expect(replyTarget(owned)).toBeNull();
  });
});

describe("free-text answers", () => {
  it("trims, rejects empty input and bounds UTF-8 bytes", () => {
    expect(checkAnswer("  go  ")).toEqual({ text: "go" });
    expect(checkAnswer("   ").error).toBeTruthy();
    // Two bytes per character: exactly at the bound, then one byte over.
    const atLimit = "é".repeat(MAX_ANSWER_BYTES / 2);
    expect(checkAnswer(` ${atLimit} `)).toEqual({ text: atLimit });
    expect(checkAnswer(`${atLimit}x`).error).toMatch(/2001 of 2000 bytes/);
  });
});

describe("structured decision card", () => {
  it("renders a legacy item exactly as before", () => {
    const c = makeConsole([], ["host-a"]);
    mount(
      <DecisionCard
        c={c}
        item={{
          id: "job:1",
          source: "keel_job",
          severity: "urgent",
          title: "Job failed",
          why: "Job 1 is failed.",
          command_hint: "keel jobs logs 1",
        }}
      />,
      c,
    );
    const card = screen.getByRole("article", { name: "Job failed" });
    expect(within(card).getByText("Urgent").className).toContain("pill");
    expect(card.querySelector(".decision-context")?.textContent).toBe(
      "Job 1 is failed.",
    );
    expect(within(card).queryByRole("textbox")).toBeNull();
    expect(within(card).queryByText(/^Recommended/)).toBeNull();
    expect(within(card).getByText("Read the job log")).toBeTruthy();
  });

  it("shows context in place of why, the priority word and a text marker", () => {
    const c = makeConsole([], ["host-a"]);
    mount(<DecisionCard c={c} item={owned} />, c);
    const card = screen.getByRole("article");
    expect(card.querySelector(".decision-context")?.textContent).toBe(
      owned.context,
    );
    expect(within(card).queryByText("Derived why line.")).toBeNull();
    expect(within(card).getByText("Soon").className).toContain("pill");
    expect(card.querySelectorAll(".pill").length).toBeLessThanOrEqual(2);
    const group = within(card).getByRole("radiogroup");
    const radios = within(group).getAllByRole("radio");
    expect(
      radios.map((radio) => radio.getAttribute("aria-keyshortcuts")),
    ).toEqual(["A", "B"]);
    expect(within(radios[0]).getByText("Recommended")).toBeTruthy();
    expect(radios[0].getAttribute("aria-checked")).toBe("true");
    for (const hint of card.querySelectorAll(".decision-key-hint"))
      expect(hint.getAttribute("aria-hidden")).toBe("true");
    // A Keel-owned decision with no worker never offers a free-text line.
    expect(within(card).queryByRole("textbox")).toBeNull();
  });

  it("shows quiet recommendation text when there are no options", () => {
    const c = makeConsole([]);
    mount(
      <DecisionCard
        c={c}
        item={{
          id: "loop:m1",
          severity: "urgent",
          title: "Milestone m1 awaits attention",
          recommendation: { text: "Restart the build" },
        }}
      />,
      c,
    );
    expect(screen.getByText("Recommended: Restart the build")).toBeTruthy();
  });

  it("keeps a partial worker question to its known context and next step", () => {
    const c = makeConsole([]);
    mount(
      <DecisionCard
        c={c}
        item={{ ...question, options: [action("invented")] }}
      />,
      c,
    );
    const card = screen.getByRole("article");
    expect(within(card).queryAllByRole("radio")).toHaveLength(0);
    expect(card.querySelector(".decision-context")?.textContent).toBe(
      question.context,
    );
    expect(
      within(card).getByText("Open the worker and answer in its session."),
    ).toBeTruthy();
    // No reply delivery to host-a: no free-text line either.
    expect(within(card).queryByRole("textbox")).toBeNull();
  });

  it("offers free text only when allowed and deliverable", () => {
    const c = makeConsole([], ["host-a"]);
    mount(
      <DecisionCard c={c} item={{ ...question, allow_free_text: false }} />,
      c,
    );
    expect(screen.queryByRole("textbox")).toBeNull();
    cleanup();
    mount(<DecisionCard c={c} item={question} />, c);
    const input = screen.getByRole("textbox", { name: "Answer or details" });
    expect(input.getAttribute("placeholder")).toBe("Answer or details…");
  });

  it("refuses empty and oversized answers without sending", async () => {
    const user = userEvent.setup();
    const post = vi.spyOn(api, "postJson");
    const c = makeConsole([], ["host-a"]);
    mount(<DecisionCard c={c} item={question} />, c);
    const input = screen.getByRole("textbox", { name: "Answer or details" });
    await user.type(input, "   {Enter}");
    expect(screen.getByText("Write an answer first.")).toBeTruthy();
    expect(input.getAttribute("aria-invalid")).toBe("true");
    await user.clear(input);
    await act(async () => {
      await user.click(input);
      await user.paste("é".repeat(MAX_ANSWER_BYTES / 2) + "x");
    });
    await user.click(screen.getByRole("button", { name: "Send" }));
    expect(screen.getByText(/2001 of 2000 bytes/)).toBeTruthy();
    expect(post).not.toHaveBeenCalled();
  });

  it("sends a free-text answer through the nudge sender with an honest receipt", async () => {
    const user = userEvent.setup();
    const post = vi
      .spyOn(api, "postJson")
      .mockResolvedValue({ status: "sent", evidence: "write_only" });
    const c = makeConsole([], ["host-a"]);
    mount(<DecisionCard c={c} item={question} />, c);
    await user.type(
      screen.getByRole("textbox", { name: "Answer or details" }),
      "  Run it on staging first  {Enter}",
    );
    expect(post).toHaveBeenCalledTimes(1);
    const [url, body] = post.mock.calls[0];
    expect(url).toBe("/api/workers/host-a%3A7/nudge");
    expect(body).toMatchObject({ text: "Run it on staging first" });
    const status = screen.getByRole("status");
    expect(status.getAttribute("aria-live")).toBe("polite");
    expect(status.textContent).toBe("Sent · confirming on next check");
    // Sending never plans an action and never resolves the decision.
    expect(c.plan).not.toHaveBeenCalled();
    expect(screen.getByRole("article")).toBeTruthy();
  });

  it("says Delivered only on acknowledgement and Not delivered with Retry", async () => {
    const user = userEvent.setup();
    const post = vi
      .spyOn(api, "postJson")
      .mockResolvedValueOnce({ status: "failed", reason: "no session" })
      .mockResolvedValueOnce({ status: "delivered", evidence: "backend_ack" });
    const c = makeConsole([], ["host-a"]);
    mount(<DecisionCard c={c} item={question} />, c);
    await user.type(
      screen.getByRole("textbox", { name: "Answer or details" }),
      "go{Enter}",
    );
    const status = screen.getByRole("status");
    expect(status.textContent).toContain("Not delivered");
    expect(status.querySelector("q")?.textContent).toBe("go");
    await user.click(within(status).getByRole("button", { name: "Retry" }));
    expect(post).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("status").textContent).toBe("Delivered");
  });

  it("sends a reply option, and plans an action option without sending", async () => {
    const user = userEvent.setup();
    const post = vi
      .spyOn(api, "postJson")
      .mockResolvedValue({ status: "sent", evidence: "write_only" });
    const c = makeConsole([], ["host-a"]);
    const item = {
      ...question,
      evidence: { derived_from: ["approval_request"], complete: true },
      options: [
        action("check", { label: "Check drift first" }),
        { id: "yes", label: "Yes, run it", kind: "reply", reply_text: "yes" },
      ],
    };
    mount(<DecisionCard c={c} item={item} />, c);
    await user.click(screen.getByRole("button", { name: "Check drift first" }));
    expect(c.plan).toHaveBeenCalledWith("fleet.sync_preview", {});
    expect(post).not.toHaveBeenCalled();
    await user.click(screen.getByRole("radio", { name: /^Yes, run it/ }));
    // A reply is an answer, so the primary says so instead of naming a plan.
    await user.click(screen.getByRole("button", { name: "Send answer" }));
    expect(post).toHaveBeenCalledWith(
      "/api/workers/host-a%3A7/nudge",
      expect.objectContaining({ text: "yes" }),
    );
  });

  it("never treats letters or Enter in the answer field as option keys", async () => {
    const user = userEvent.setup();
    const post = vi
      .spyOn(api, "postJson")
      .mockResolvedValue({ status: "sent", evidence: "write_only" });
    const c = makeConsole([], ["host-a"]);
    const item = {
      ...question,
      evidence: { derived_from: ["approval_request"], complete: true },
      options: [
        action("a", { label: "First" }),
        action("b", { label: "Second" }),
      ],
    };
    mount(<DecisionCard c={c} item={item} />, c);
    const [first, second] = screen.getAllByRole("radio");
    const input = screen.getByRole("textbox", { name: "Answer or details" });
    await user.type(input, "bad{Enter}");
    expect(first.getAttribute("aria-checked")).toBe("true");
    expect(second.getAttribute("aria-checked")).toBe("false");
    expect(c.plan).not.toHaveBeenCalled();
    expect(post).toHaveBeenCalledWith(
      "/api/workers/host-a%3A7/nudge",
      expect.objectContaining({ text: "bad" }),
    );
    // Outside the field, B picks the second option and Enter plans it.
    first.focus();
    await user.keyboard("b");
    expect(second.getAttribute("aria-checked")).toBe("true");
    await user.keyboard("{Enter}");
    expect(c.plan).toHaveBeenCalledWith("fleet.sync_preview", {});
  });
});

describe("Worker Dock decision", () => {
  const worker: Worker = {
    host: "host-a",
    pid: 7,
    harness: "codex",
    state: "working",
    lifecycle: "needs_captain",
    summary: "Task",
  };
  const feed = () =>
    vi.spyOn(api, "useResource").mockImplementation(
      () =>
        ({
          data: { events: [] },
          loading: false,
          error: "",
        }) as unknown as ReturnType<typeof api.useResource>,
    );

  it("answers in the dock and shows the answer on the Decisions card too", async () => {
    const user = userEvent.setup();
    feed();
    vi.spyOn(api, "postJson").mockResolvedValue({
      status: "sent",
      evidence: "write_only",
    });
    const c = makeConsole([question], ["host-a"]);
    mount(
      <>
        <WorkerDock
          workers={[worker]}
          onWorkers={vi.fn()}
          revision={0}
          session={{ interactive: true, mode: "local_interactive" }}
        />
        <DecisionQueue c={c} />
      </>,
      c,
    );
    const region = screen.getByRole("region", {
      name: "Decision for this worker",
    });
    const dockCard = within(region).getByRole("article");
    expect(dockCard.className).toContain("is-compact");
    expect(dockCard.querySelector(".decision-context")?.textContent).toBe(
      question.context,
    );
    await user.type(
      within(dockCard).getByRole("textbox", { name: "Answer or details" }),
      "Use the staging database{Enter}",
    );
    expect(within(dockCard).getByRole("status").textContent).toBe(
      "Sent · confirming on next check",
    );
    const pageCard = [
      ...document.querySelectorAll<HTMLElement>("article.decision-card"),
    ].find((card) => !region.contains(card));
    expect(pageCard).toBeTruthy();
    expect(within(pageCard!).getByRole("status").textContent).toBe(
      "Answered · Sent · confirming on next check",
    );
    // The answer resolves nothing: the queue still counts the question.
    expect(needsYouQueue(c).count).toBe(1);
  });
});
