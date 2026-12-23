// Workers detail pane decision card (W4): the structured decision contract
// answered in place. Reply options and free text go through the nudge sender
// with an honest receipt; action options still plan first; the Decisions page
// renders the same card, and an answer never resolves the decision.
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as api from "../api";
import { clearAnswers } from "../console/decisionContract";
import { needsYouQueue } from "../console/headline";
import { ConsoleProvider, type Console } from "../console/store";
import type { Worker } from "../model";
import { DecisionsView } from "./Decisions";
import { WorkerDetail } from "./WorkerDetail";

vi.hoisted(() =>
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("reduce"),
    addEventListener() {},
    removeEventListener() {},
  })),
);

const NUDGE = {
  interactive: true,
  mode: "local_interactive",
  capabilities: { nudge: true },
};
const NO_NUDGE = { interactive: true, mode: "local_interactive" };

const worker: Worker = {
  host: "alpha",
  pid: 4242,
  harness: "codex",
  state: "running",
  lifecycle: "needs_captain",
  summary: "Rename the parser module",
  current_action: "Which name should it take?",
};

type Item = Record<string, unknown>;

/** A structured question matched to its worker by `worker_ref` alone. */
const question: Item = {
  id: "decision:rename",
  source: "keel_worker",
  severity: "warning",
  priority: "p0",
  host: "alpha",
  title: "Which name should the parser module take?",
  why: "Derived why line.",
  context: "Two modules import it; the rename touches both.",
  worker_ref: { host: "alpha", worker_id: "alpha:4242" },
  allow_free_text: true,
  recommendation: { option_id: "keep" },
  options: [
    {
      id: "keep",
      label: "Keep parser",
      detail: "No imports change",
      kind: "reply",
      reply_text: "Keep the name parser.",
    },
    {
      id: "rename",
      label: "Rename to reader",
      kind: "reply",
      reply_text: "Rename it to reader.",
    },
    {
      id: "preview",
      label: "Preview the sync",
      kind: "action",
      action_id: "fleet.sync_preview",
      action_params: { host: "alpha" },
    },
  ],
  evidence: { derived_from: ["approval_request"], complete: true },
};

function makeConsole(items: Item[], session: Item = NUDGE): Console {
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
    refresh: vi.fn(),
    revision: 0,
    leases: {},
    paneControls: { session },
    e: {
      shell: { meta: { config_loaded: true }, hosts_meta: {} },
      status: { hosts: [] },
      decisions: { items },
      workers: { workers: [worker] },
      factories: [],
      loops: [],
      session,
    },
  } as unknown as Console;
}

const mount = (view: ReactElement, c: Console) =>
  render(<ConsoleProvider value={c}>{view}</ConsoleProvider>);
const detail = (c: Console) =>
  mount(<WorkerDetail worker={worker} onClose={vi.fn()} />, c);
const card = () =>
  within(
    screen.getByRole("region", { name: "Decision for this worker" }),
  ).getByRole("article");

beforeEach(() => {
  vi.spyOn(api, "useResource").mockReturnValue({
    data: { events: [] },
    loading: false,
    error: "",
  } as unknown as ReturnType<typeof api.useResource>);
});
afterEach(() => {
  cleanup();
  clearAnswers();
  vi.restoreAllMocks();
});

describe("Workers detail decision card", () => {
  it("renders priority, context, reply options and one Recommended marker", () => {
    detail(makeConsole([question]));
    const article = card();
    // p0 wins over the item's severity.
    expect(within(article).getByText("Urgent").className).toContain("pill");
    expect(article.querySelector(".decision-context")?.textContent).toBe(
      question.context,
    );
    const radios = within(article).getAllByRole("radio");
    expect(radios.map((radio) => radio.textContent)).toEqual([
      expect.stringContaining("Keep parser"),
      expect.stringContaining("Rename to reader"),
      expect.stringContaining("Preview the sync"),
    ]);
    expect(
      radios.map((radio) => radio.getAttribute("aria-keyshortcuts")),
    ).toEqual(["A", "B", "C"]);
    expect(within(article).getAllByText("Recommended")).toHaveLength(1);
    expect(radios[0].getAttribute("aria-checked")).toBe("true");
    // The detail pane has room for option details; the dock does not.
    expect(within(article).getByText("No imports change")).toBeTruthy();
    expect(
      within(article).getByRole("textbox", { name: "Answer or details" }),
    ).toBeTruthy();
    for (const name of ["Send answer", "Later", "Details"])
      expect(within(article).getByRole("button", { name })).toBeTruthy();
  });

  it("delivers a reply option through the nudge path without resolving it", async () => {
    const user = userEvent.setup();
    const post = vi
      .spyOn(api, "postJson")
      .mockResolvedValue({ status: "sent", message_id: "m-9" });
    const c = makeConsole([question]);
    detail(c);
    const before = needsYouQueue(c).count;
    await user.click(
      within(card()).getByRole("button", { name: "Send answer" }),
    );
    expect(post).toHaveBeenCalledTimes(1);
    expect(post).toHaveBeenCalledWith("/api/workers/alpha%3A4242/nudge", {
      text: "Keep the name parser.",
      client_message_id: expect.any(String),
    });
    expect(c.plan).not.toHaveBeenCalled();
    const status = within(card()).getByRole("status");
    expect(status.getAttribute("aria-live")).toBe("polite");
    // Written but not acknowledged: never Delivered.
    expect(status.textContent).toBe("Sent · confirming on next check");
    expect(needsYouQueue(c).count).toBe(before);
    expect(card()).toBeTruthy();
  });

  it("hides reply options and free text when reply delivery is unavailable", () => {
    detail(makeConsole([question], NO_NUDGE));
    const article = card();
    const radios = within(article).getAllByRole("radio");
    expect(radios).toHaveLength(1);
    expect(radios[0].textContent).toContain("Preview the sync");
    expect(within(article).queryByRole("textbox")).toBeNull();
  });

  it("plans action options through review and sends nothing", async () => {
    const user = userEvent.setup();
    const post = vi.spyOn(api, "postJson");
    const c = makeConsole([question]);
    detail(c);
    const radios = within(card()).getAllByRole("radio");
    radios[0].focus();
    await user.keyboard("c");
    expect(radios[2].getAttribute("aria-checked")).toBe("true");
    expect(
      within(card()).getByRole("button", { name: "Preview the sync" }),
    ).toBeTruthy();
    await user.keyboard("{Enter}");
    expect(c.plan).toHaveBeenCalledWith("fleet.sync_preview", {
      host: "alpha",
    });
    expect(post).not.toHaveBeenCalled();
  });

  it("never treats letters typed in the answer field as option keys", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "postJson").mockResolvedValue({ status: "sent" });
    detail(makeConsole([question]));
    const radios = within(card()).getAllByRole("radio");
    await user.type(
      within(card()).getByRole("textbox", { name: "Answer or details" }),
      "cab",
    );
    expect(radios.map((radio) => radio.getAttribute("aria-checked"))).toEqual([
      "true",
      "false",
      "false",
    ]);
  });

  it("offers no invented options when the evidence is partial", () => {
    detail(
      makeConsole([
        {
          ...question,
          command_hint: "Open the worker and answer in its session.",
          evidence: { derived_from: ["lifecycle"], complete: false },
        },
      ]),
    );
    const article = card();
    expect(within(article).queryAllByRole("radio")).toHaveLength(0);
    expect(article.querySelector(".decision-context")?.textContent).toBe(
      question.context,
    );
    expect(article.querySelector(".decision-next")?.textContent).toContain(
      "Next step",
    );
  });
});

describe("Decisions page", () => {
  it("renders the same card and shows the answer given in the detail pane", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "postJson").mockResolvedValue({ status: "sent" });
    const c = makeConsole([question]);
    Object.assign(c, { view: "decisions" });
    mount(
      <>
        <WorkerDetail worker={worker} onClose={vi.fn()} />
        <DecisionsView />
      </>,
      c,
    );
    const page = screen.getByRole("region", { name: "Decisions" });
    const pageCard = within(page).getByRole("article", {
      name: String(question.title),
    });
    expect(within(pageCard).getByText("Urgent")).toBeTruthy();
    expect(within(pageCard).getAllByRole("radio")).toHaveLength(3);
    expect(within(pageCard).getAllByText("Recommended")).toHaveLength(1);
    expect(
      within(pageCard).getByRole("textbox", { name: "Answer or details" }),
    ).toBeTruthy();
    await user.type(
      within(card()).getByRole("textbox", { name: "Answer or details" }),
      "Keep it, but add an alias{Enter}",
    );
    expect(within(pageCard).getByRole("status").textContent).toBe(
      "Answered · Sent · confirming on next check",
    );
    // Still in the queue until a receipt or the worker's own state says so.
    expect(needsYouQueue(c).count).toBe(1);
  });
});
