import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ContextHealthBadge, ContextHubPanel } from "./ContextHubPanel";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function jsonResponse(body: unknown, ok = true, status = 200) {
  const encoded = new TextEncoder().encode(JSON.stringify(body));
  return {
    ok,
    status,
    body: {
      getReader() {
        let done = false;
        return {
          read: async () => {
            if (done) return { done: true, value: undefined };
            done = true;
            return { done: false, value: encoded };
          },
          cancel: async () => {},
        };
      },
    },
  };
}

const META = "https://git.example.org/team/platform-meta.git";
const API = "https://git.example.org/team/platform-api.git";
const WEB = "https://git.example.org/team/platform-web.git";
const REV = "0123456789abcdef0123456789abcdef01234567";

const candidate = {
  path: "/work/scope/platform-meta",
  name: "Example Platform",
  project_id: "87ec515d-4c38-4430-a366-8f55bd13f506",
  revision: REV,
  context_health: "valid",
  members: [
    {
      repo: API,
      identity: "x/api",
      backlink: "declared",
      checkouts: ["/work/scope/platform-api"],
    },
    { repo: WEB, identity: "x/web", backlink: "not_declared", checkouts: [] },
  ],
  issues: [],
  would_read: ["context.md", "docs/specs"],
  conflict: null,
  entry_points: [],
};
const previewBody = {
  candidates: [candidate],
  unidentified: [
    {
      path: "/work/scope/alias-repo",
      remote: "git@work-relay:team/web.git",
      linked: null,
    },
  ],
  legacy_hints: [{ path: "/work/scope/platform-web", files: ["AGENTS.md"] }],
  not_declared: [],
  audit: {
    network_operations: 0,
    fetches: 0,
    clones: 0,
    indexed_documents: 0,
    sibling_documents_read: 0,
  },
};
const grant = (overrides: Record<string, unknown> = {}) => ({
  project_id: candidate.project_id,
  name: "Example Platform",
  hub_repo: "git.example.org/team/platform-meta",
  approved_revision: REV,
  lifecycle: "active",
  context_health: "valid",
  members: { "git.example.org/team/platform-api": {} },
  suggested_members: {},
  document_scope: [{ role: "overview", path: "context.md" }],
  access: null,
  eligibility: { reads: true, sync: true },
  ...overrides,
});

type Call = { url: string; body: Record<string, unknown> | null };

function server(hubs: unknown[] = [], overrides: Record<string, unknown> = {}) {
  const calls: Call[] = [];
  let tracked = hubs;
  const fetchMock = vi.fn(
    async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const body = init?.body ? JSON.parse(String(init.body)) : null;
      calls.push({ url, body });
      if (url in overrides)
        return overrides[url] as ReturnType<typeof jsonResponse>;
      if (url === "/api/auth/session")
        return jsonResponse({ interactive: true, csrf_token: "csrf" });
      if (url === "/api/context-hub/state")
        return jsonResponse({
          hubs: tracked,
          pending_plans: [],
          mcp_exposure: false,
        });
      if (url === "/api/context-hub/preview")
        return jsonResponse(
          tracked.length ? { ...previewBody, candidates: [] } : previewBody,
        );
      if (url === "/api/context-hub/plan")
        return jsonResponse({
          token: "a".repeat(64),
          plan: {
            plan_id: "p1",
            name: "Example Platform",
            revision: REV,
            members: { "git.example.org/team/platform-api": {} },
            unselected_members: [WEB],
            document_scope: [{ role: "overview", path: "context.md" }],
          },
        });
      if (url === "/api/context-hub/confirm") {
        tracked = [grant()];
        return jsonResponse({ outcome: "approved" });
      }
      if (url === "/api/context-hub/cancel")
        return jsonResponse({ cancelled: true, grants_written: false });
      if (url === "/api/context-hub/lifecycle")
        return jsonResponse({ outcome: "paused" });
      if (url === "/api/context-hub/link-checkout")
        return jsonResponse({ outcome: "linked" });
      return jsonResponse({ error: "not found" }, false, 404);
    },
  );
  vi.stubGlobal("fetch", fetchMock);
  return calls;
}

async function previewScope(user: ReturnType<typeof userEvent.setup>) {
  await user.type(screen.getByLabelText("Discovery scope"), "/work/scope");
  await user.click(screen.getByRole("button", { name: "Read-only preview" }));
  return screen.findByRole("listitem", { name: "Candidate Example Platform" });
}

describe("ContextHealthBadge", () => {
  it.each([
    ["valid", "Context: Valid"],
    ["broken", "Context: Broken"],
    ["access_lost", "Context: Access Lost"],
    ["unreachable", "Context: Unreachable"],
    ["not_checked", "Context: Not Checked"],
    ["surprise", "Context: Not Checked"],
  ])("labels %s as context health, not build health", (health, label) => {
    render(<ContextHealthBadge health={health} />);
    expect(screen.getByText(label)).toBeTruthy();
  });
});

describe("ContextHubPanel", () => {
  it("authenticates state reads and removes stale grants on denial", async () => {
    server([grant()]);
    const { rerender } = render(<ContextHubPanel />);
    await screen.findByRole("listitem", {
      name: "Tracked hub Example Platform",
    });
    expect(fetch).toHaveBeenCalledWith(
      "/api/context-hub/state",
      expect.objectContaining({ headers: { "X-Keel-Token": "csrf" } }),
    );
    rerender(<ContextHubPanel active={false} />);
    server([], { "/api/context-hub/state": jsonResponse({}, false, 403) });
    rerender(<ContextHubPanel />);
    await screen.findByText(/local operator only/i);
    expect(screen.queryByRole("listitem")).toBeNull();
    expect(screen.queryByLabelText("Discovery scope")).toBeNull();
  });

  it("explains a read-only session without requesting state", async () => {
    const calls = server([], {
      "/api/auth/session": jsonResponse({
        interactive: false,
        csrf_token: null,
      }),
    });
    render(<ContextHubPanel />);
    await screen.findByText(/local operator only/i);
    expect(calls.map((call) => call.url)).toEqual(["/api/auth/session"]);
  });

  it("separates tracked hubs from candidates and states the read-only preview", async () => {
    const user = userEvent.setup();
    server([grant()]);
    render(<ContextHubPanel />);
    const tracked = await screen.findByRole("listitem", {
      name: "Tracked hub Example Platform",
    });
    expect(within(tracked).getByText("Context: Valid")).toBeTruthy();
    expect(
      within(tracked).getByText(
        /Code and build health are reported separately/,
      ),
    ).toBeTruthy();
    expect(
      screen.getByText(/No fetch, clone or indexing of sibling repos/),
    ).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Read-only preview" }),
    ).toHaveProperty("disabled", true);
    await user.type(screen.getByLabelText("Discovery scope"), "/work/scope");
    await user.click(screen.getByRole("button", { name: "Read-only preview" }));
    expect(
      await screen.findByText("No untracked hub in this scope."),
    ).toBeTruthy();
    expect(screen.getByLabelText("Preview audit").textContent).toMatch(
      /0 network\s+operations, 0 fetches/,
    );
  });

  it("plans a selected member subset, then confirms once and moves the hub to tracked", async () => {
    const user = userEvent.setup();
    const calls = server();
    render(<ContextHubPanel />);
    expect(await screen.findByText("No hub is tracked yet.")).toBeTruthy();
    const card = await previewScope(user);
    expect(within(card).getByText("Unapproved")).toBeTruthy();
    const boxes = within(card).getAllByRole("checkbox");
    expect(boxes.map((box) => (box as HTMLInputElement).checked)).toEqual([
      false,
      false,
    ]);
    await user.click(
      within(card).getByRole("checkbox", { name: new RegExp(API) }),
    );
    await user.click(
      within(card).getByRole("button", { name: "Plan tracking" }),
    );
    const plan = await within(card).findByRole("group", {
      name: "Review plan",
    });
    expect(plan.textContent).toContain(`Left unapproved: ${WEB}`);
    expect(
      calls.find((call) => call.url === "/api/context-hub/plan")?.body,
    ).toEqual({
      hub_checkout: candidate.path,
      members: [API],
      scope: "/work/scope",
    });
    await user.click(within(plan).getByRole("button", { name: "Confirm" }));
    expect(
      await screen.findByRole("listitem", {
        name: "Tracked hub Example Platform",
      }),
    ).toBeTruthy();
    expect(
      calls.filter((call) => call.url === "/api/context-hub/confirm"),
    ).toHaveLength(1);
    expect(
      calls.find((call) => call.url === "/api/context-hub/confirm")?.body,
    ).toEqual({ token: "a".repeat(64) });
    await waitFor(() =>
      expect(
        screen.queryByRole("listitem", { name: "Candidate Example Platform" }),
      ).toBeNull(),
    );
    expect(screen.getByRole("status").textContent).toContain(
      "is tracked at 0123456789ab",
    );
  });

  it("cancels a plan without approving anything", async () => {
    const user = userEvent.setup();
    const calls = server();
    render(<ContextHubPanel />);
    const card = await previewScope(user);
    await user.click(
      within(card).getByRole("button", { name: "Plan tracking" }),
    );
    await user.click(
      await within(card).findByRole("button", { name: "Cancel" }),
    );
    expect(await screen.findByText(/Nothing was approved/)).toBeTruthy();
    expect(calls.some((call) => call.url === "/api/context-hub/confirm")).toBe(
      false,
    );
    expect(
      within(card).getByRole("button", { name: "Plan tracking" }),
    ).toBeTruthy();
  });

  it("blocks planning for a broken or conflicting candidate and shows its issues", async () => {
    const user = userEvent.setup();
    server([], {
      "/api/context-hub/preview": jsonResponse({
        ...previewBody,
        candidates: [
          {
            ...candidate,
            context_health: "broken",
            issues: [
              {
                code: "broken_link",
                field: "entryPoints.overview",
                message: "context.md: link x.md is not tracked",
              },
            ],
            conflict: "project is already tracked from another hub",
          },
        ],
      }),
    });
    render(<ContextHubPanel />);
    const card = await previewScope(user);
    expect(within(card).getByText("Context: Broken")).toBeTruthy();
    expect(within(card).getByText("broken_link")).toBeTruthy();
    expect(within(card).getByRole("note").textContent).toContain(
      "already tracked",
    );
    expect(
      within(card).getByRole("button", { name: "Plan tracking" }),
    ).toHaveProperty("disabled", true);
  });

  it("links an ambiguous SSH alias checkout only through the manual form", async () => {
    const user = userEvent.setup();
    const calls = server();
    render(<ContextHubPanel />);
    await previewScope(user);
    const list = screen.getByRole("list", {
      name: "Checkouts that need a link",
    });
    expect(
      within(list).getByText(/Keel does not guess SSH aliases/),
    ).toBeTruthy();
    const link = within(list).getByRole("button", { name: "Link checkout" });
    expect(link).toHaveProperty("disabled", true);
    await user.type(within(list).getByLabelText("Canonical repo URL"), WEB);
    await user.click(link);
    await waitFor(() =>
      expect(
        calls.find((call) => call.url === "/api/context-hub/link-checkout")
          ?.body,
      ).toEqual({
        repo: WEB,
        checkout: "/work/scope/alias-repo",
      }),
    );
  });

  it("shows pause, untrack and access-lost states with their actions", async () => {
    const user = userEvent.setup();
    const calls = server([
      grant({
        lifecycle: "active",
        context_health: "access_lost",
        access: {
          repo: "git.example.org/team/platform-api",
          reason: "repository access revoked",
        },
        eligibility: { reads: false, sync: false },
        suggested_members: { "git.example.org/team/platform-docs": {} },
      }),
    ]);
    render(<ContextHubPanel />);
    const hub = await screen.findByRole("listitem", {
      name: "Tracked hub Example Platform",
    });
    expect(within(hub).getByText("Context: Access Lost")).toBeTruthy();
    expect(within(hub).getByRole("note").textContent).toContain(
      "cached content is not served",
    );
    expect(
      within(hub).getByText(/Suggested by refresh, not approved/),
    ).toBeTruthy();
    expect(within(hub).queryByRole("button", { name: "Refresh" })).toBeNull();
    await user.click(within(hub).getByRole("button", { name: "Pause" }));
    await waitFor(() =>
      expect(
        calls.find((call) => call.url === "/api/context-hub/lifecycle")?.body,
      ).toEqual({
        project_id: candidate.project_id,
        action: "pause",
      }),
    );
  });

  it("reports a server refusal without losing the panel", async () => {
    const user = userEvent.setup();
    server([], {
      "/api/context-hub/preview": jsonResponse(
        { error: "discovery scope must be an existing directory" },
        false,
        400,
      ),
    });
    render(<ContextHubPanel />);
    await user.type(screen.getByLabelText("Discovery scope"), "/missing");
    await user.click(screen.getByRole("button", { name: "Read-only preview" }));
    expect((await screen.findByRole("alert")).textContent).toContain(
      "existing directory",
    );
    expect(screen.getByRole("heading", { name: "Tracked hubs" })).toBeTruthy();
  });
});
